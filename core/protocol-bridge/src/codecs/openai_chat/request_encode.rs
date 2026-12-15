use super::models::{
    bare_model_lower, bound_chat_call_id, build_gemini_openai_thinking_config, clamp_chat_effort,
    is_adaptive_openai_reasoning_model, is_deepseek_always_thinking_model, is_deepseek_model,
    is_deepseek_reasoner_model, is_fixed_reasoning_model, is_gemini_family_model,
    is_glm_always_thinking_model, is_glm_effort_model, is_glm_model, is_kimi_effort_model,
    is_kimi_locked_sampling_model, is_kimi_or_moonshot_model, is_kimi_thinking_switch_model,
    is_minimax_model, is_non_reasoning_openai_model, is_qwen_model,
    rejects_request_reasoning_content, uses_max_completion_tokens, wants_tool_reasoning_fallback,
};
use super::request_decode::extract_text_content;
use super::schema::{sanitize_deepseek_schema, sanitize_kimi_schema};
use crate::ir::{
    CanonicalPart, CanonicalRequest, CanonicalResponseFormat, CanonicalToolChoice, FileSource,
    GEMINI_SKIP_THOUGHT_SIGNATURE, INTERRUPTED_TOOL_NOTE, ImageSource, Role, WarningSink,
    arguments_to_string, ensure_object_root_schema, is_foreign_signature_envelope,
    merge_consecutive_turns,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use zenpie_plugin::PluginError;

fn encode_image_part(src: &ImageSource) -> Value {
    let url = match src {
        ImageSource::Url(u) => u.clone(),
        ImageSource::Base64 { media_type, data } => format!("data:{media_type};base64,{data}"),
    };
    json!({"type": "image_url", "image_url": {"url": url}})
}

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let mut out_msgs = Vec::new();
    let mut merged_sys = req.merged_system(warnings);
    if matches!(
        req.response_format,
        Some(CanonicalResponseFormat::JsonObject)
    ) {
        let has_json_word = merged_sys
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("json"));
        if !has_json_word {
            let note = "Respond with a valid JSON object.";
            merged_sys = Some(match merged_sys {
                Some(s) => format!("{s}\n\n{note}"),
                None => note.into(),
            });
        }
    }
    if let Some(sys) = merged_sys {
        out_msgs.push(json!({"role": "system", "content": sys}));
    }

    let allow_reasoning_field = !rejects_request_reasoning_content(&req.model);
    let allow_google_extra = is_gemini_family_model(&req.model);
    let is_deepseek = is_deepseek_model(&req.model);
    let is_glm = is_glm_model(&req.model);
    let is_minimax = is_minimax_model(&req.model);
    let is_kimi_or_moonshot = is_kimi_or_moonshot_model(&req.model);
    let is_qwen = is_qwen_model(&req.model);
    let tool_reasoning_fallback = wants_tool_reasoning_fallback(&req.model, req.thinking.as_ref());
    let turns = merge_consecutive_turns(req.messages.clone());

    // 工具返回的图片暂存，附在下一条 user 消息开头（或独立 user 消息），避免连续两个 user 消息
    let mut pending_tool_images: Vec<Value> = Vec::new();
    let mut call_names: BTreeMap<String, String> = BTreeMap::new();

    let flush_pending_images = |out_msgs: &mut Vec<Value>, pending: &mut Vec<Value>| {
        if !pending.is_empty() {
            out_msgs.push(json!({
                "role": "user",
                "content": std::mem::take(pending),
            }));
        }
    };

    for msg in &turns {
        match msg.role {
            Role::Tool => {
                for p in &msg.parts {
                    if let CanonicalPart::ToolResult {
                        call_id,
                        name,
                        content,
                        images,
                        ..
                    } = p
                    {
                        let bounded_id = bound_chat_call_id(call_id);
                        let mut text_out = content.clone();
                        if !images.is_empty() {
                            let note = if images.len() == 1 {
                                "[The tool returned an image; it follows in the next message.]"
                                    .to_string()
                            } else {
                                format!(
                                    "[The tool returned {} images; they follow in the next message.]",
                                    images.len()
                                )
                            };
                            if !text_out.trim().is_empty() {
                                text_out.push_str("\n\n");
                            }
                            text_out.push_str(&note);
                            let label = name
                                .as_deref()
                                .or_else(|| call_names.get(&bounded_id).map(String::as_str))
                                .map(|n| {
                                    format!("[From the result of {n} (tool call {bounded_id}):]")
                                })
                                .unwrap_or_else(|| {
                                    format!("[From the result of tool call {bounded_id}:]")
                                });
                            pending_tool_images.push(json!({"type": "text", "text": label}));
                            for im in images {
                                pending_tool_images.push(encode_image_part(im));
                            }
                        }
                        let mut m = json!({
                            "role": "tool",
                            "tool_call_id": bounded_id,
                            "content": text_out,
                        });
                        if let Some(n) = name {
                            m["name"] = Value::String(n.clone());
                        }
                        out_msgs.push(m);
                    }
                }
            }
            Role::Assistant => {
                flush_pending_images(&mut out_msgs, &mut pending_tool_images);
                let mut texts = Vec::new();
                let mut thinking = Vec::new();
                let mut tool_calls = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            if !t.is_empty() {
                                texts.push(t.clone());
                            }
                        }
                        CanonicalPart::Thinking {
                            text, signature, ..
                        } => {
                            if signature.is_some() {
                                warnings.note("dropped:thinking.signature");
                            }
                            if !text.is_empty() {
                                thinking.push(text.clone());
                            }
                        }
                        CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            thought_signature,
                        } => {
                            let bounded_id = bound_chat_call_id(id);
                            call_names.insert(bounded_id.clone(), name.clone());
                            let is_first_call = tool_calls.is_empty();
                            let mut tc = json!({
                                "id": bounded_id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": arguments_to_string(arguments),
                                }
                            });
                            if allow_google_extra {
                                if let Some(sig) = thought_signature
                                    .as_deref()
                                    .filter(|s| !s.is_empty() && !is_foreign_signature_envelope(s))
                                {
                                    tc["extra_content"] =
                                        json!({"google": {"thought_signature": sig}});
                                } else if is_first_call {
                                    tc["extra_content"] = json!({"google": {"thought_signature": GEMINI_SKIP_THOUGHT_SIGNATURE}});
                                }
                            }
                            tool_calls.push(tc);
                        }
                        CanonicalPart::Image(src) => match src {
                            ImageSource::Base64 { media_type, data } => {
                                texts.push(format!("![image](data:{media_type};base64,{data})"));
                            }
                            ImageSource::Url(u) => {
                                texts.push(format!("![image]({u})"));
                            }
                        },
                        _ => {}
                    }
                }
                let mut m = Map::new();
                m.insert("role".into(), json!("assistant"));
                let mut joined_text = texts.join("");
                if is_minimax && !thinking.is_empty() {
                    // MiniMax Chat 端点要求多轮 Interleaved Thinking 以内联 `<think>` 标签回传在 assistant.content 中
                    let inline_think = format!("<think>{}</think>\n\n", thinking.join(""));
                    joined_text = format!("{inline_think}{joined_text}");
                }
                if !joined_text.is_empty() {
                    m.insert("content".into(), json!(joined_text));
                } else if tool_calls.is_empty() {
                    m.insert("content".into(), json!(""));
                } else {
                    m.insert("content".into(), Value::Null);
                }
                if !is_minimax && allow_reasoning_field && !thinking.is_empty() {
                    m.insert("reasoning_content".into(), json!(thinking.join("")));
                }
                if !tool_calls.is_empty() {
                    m.insert("tool_calls".into(), Value::Array(tool_calls));
                }
                out_msgs.push(Value::Object(m));
            }
            Role::User => {
                // 如果用户消息里混入 ToolResult（如 Anthropic / Gemini 风格），拆成标准 tool 消息放在最前面
                let mut content_parts = Vec::new();
                let mut only_text = true;
                let mut tool_results = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            content_parts.push(json!({"type": "text", "text": t}));
                        }
                        CanonicalPart::Image(src) => {
                            only_text = false;
                            content_parts.push(encode_image_part(src));
                        }
                        CanonicalPart::File(src) => match encode_chat_file_part(src) {
                            Some(part) => {
                                only_text = false;
                                content_parts.push(part);
                            }
                            None => {
                                warnings.warn_or_reject(
                                    "degraded:file_attachment",
                                    "openai_chat natively supports base64 PDF (`file`), OpenAI `file_id`, and WAV/MP3 (`input_audio`) attachments only",
                                )?;
                                content_parts
                                    .push(json!({"type": "text", "text": src.attachment_text()}));
                            }
                        },
                        CanonicalPart::ToolResult {
                            call_id,
                            name,
                            content,
                            images,
                            ..
                        } => {
                            let bounded_id = bound_chat_call_id(call_id);
                            let mut text_out = content.clone();
                            if !images.is_empty() {
                                let note = if images.len() == 1 {
                                    "[The tool returned an image; it follows in the next message.]"
                                        .to_string()
                                } else {
                                    format!(
                                        "[The tool returned {} images; they follow in the next message.]",
                                        images.len()
                                    )
                                };
                                if !text_out.trim().is_empty() {
                                    text_out.push_str("\n\n");
                                }
                                text_out.push_str(&note);
                                let label = name
                                    .as_deref()
                                    .or_else(|| call_names.get(&bounded_id).map(String::as_str))
                                    .map(|n| {
                                        format!(
                                            "[From the result of {n} (tool call {bounded_id}):]"
                                        )
                                    })
                                    .unwrap_or_else(|| {
                                        format!("[From the result of tool call {bounded_id}:]")
                                    });
                                pending_tool_images.push(json!({"type": "text", "text": label}));
                                for im in images {
                                    pending_tool_images.push(encode_image_part(im));
                                }
                            }
                            let mut tm = json!({
                                "role": "tool",
                                "tool_call_id": bounded_id,
                                "content": text_out,
                            });
                            if let Some(n) = name {
                                tm["name"] = Value::String(n.clone());
                            }
                            tool_results.push(tm);
                        }
                        _ => {}
                    }
                }
                out_msgs.extend(tool_results);
                if !pending_tool_images.is_empty() {
                    only_text = false;
                    let mut combined = std::mem::take(&mut pending_tool_images);
                    combined.extend(content_parts);
                    content_parts = combined;
                }
                if !content_parts.is_empty() {
                    if only_text && content_parts.len() == 1 {
                        out_msgs.push(json!({
                            "role": "user",
                            "content": content_parts[0]["text"],
                        }));
                    } else {
                        out_msgs.push(json!({
                            "role": "user",
                            "content": content_parts,
                        }));
                    }
                }
            }
        }
    }
    flush_pending_images(&mut out_msgs, &mut pending_tool_images);

    // 清理无内容无调用的空 assistant 回合，并修复 tool_calls / tool 配对顺序
    let out_msgs = without_silent_assistants(out_msgs);
    let mut out_msgs = pair_tool_messages(out_msgs);
    if tool_reasoning_fallback && !is_minimax {
        fill_tool_loop_reasoning_fallback(&mut out_msgs);
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("messages".into(), Value::Array(out_msgs));
    body.insert("stream".into(), json!(req.stream));
    if req.stream {
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
    if let Some(m) = req.max_tokens {
        let key = if uses_max_completion_tokens(&req.model) {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body.insert(key.into(), json!(m));
    } else if is_deepseek_reasoner_model(&req.model) {
        // DeepSeek Reasoner 缺省上限偏小（8K），未显式传 max_tokens 时默认抬升至 32768 防长推理截断
        body.insert("max_tokens".into(), json!(32_768));
    }
    let non_reasoning_openai = is_non_reasoning_openai_model(&req.model);
    let fixed_reasoning = is_fixed_reasoning_model(&req.model);
    let adaptive_openai_reasoning_active = is_adaptive_openai_reasoning_model(&req.model)
        && req.thinking.as_ref().is_some_and(|th| th.enabled);
    let deepseek_thinking_active = is_deepseek_always_thinking_model(&req.model)
        || (is_deepseek && req.thinking.as_ref().is_some_and(|th| th.enabled));
    let kimi_locked_sampling = is_kimi_locked_sampling_model(&req.model);
    if !fixed_reasoning
        && !adaptive_openai_reasoning_active
        && !deepseek_thinking_active
        && !kimi_locked_sampling
    {
        if let Some(t) = req.temperature {
            let clamped = if is_minimax {
                // MiniMax 硬性要求 temperature ∈ (0.0, 1.0]，传入 0.0 会触发 HTTP 400
                if t <= 0.0 {
                    0.01
                } else if t > 1.0 {
                    1.0
                } else {
                    t
                }
            } else {
                t
            };
            body.insert("temperature".into(), json!(clamped));
        }
        if let Some(p) = req.top_p {
            body.insert("top_p".into(), json!(p));
        }
    }
    if !fixed_reasoning && !req.stop.is_empty() {
        // OpenAI Chat API 对 stop 序列最多允许 4 条
        let capped: Vec<&String> = req.stop.iter().take(4).collect();
        body.insert("stop".into(), json!(capped));
    }
    if req.top_k.is_some() {
        warnings.warn_or_reject("dropped:top_k", "openai_chat does not support top_k")?;
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut params = ensure_object_root_schema(&t.parameters);
                if is_deepseek {
                    params = sanitize_deepseek_schema(&params);
                } else if is_kimi_or_moonshot {
                    params = sanitize_kimi_schema(&params);
                }
                let mut f = json!({
                    "name": t.name,
                    "parameters": params,
                });
                if let Some(d) = &t.description {
                    f["description"] = json!(d);
                }
                if let Some(s) = t.strict {
                    f["strict"] = json!(s);
                }
                json!({"type": "function", "function": f})
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
        if let Some(parallel) = req.parallel_tool_calls {
            body.insert("parallel_tool_calls".into(), json!(parallel));
        }
        if let Some(tc) = &req.tool_choice {
            body.insert(
                "tool_choice".into(),
                match tc {
                    CanonicalToolChoice::Auto => json!("auto"),
                    CanonicalToolChoice::None => json!("none"),
                    CanonicalToolChoice::Required => json!("required"),
                    CanonicalToolChoice::Named(n) => {
                        json!({"type": "function", "function": {"name": n}})
                    }
                },
            );
        }
    }

    if is_qwen {
        // 严格遵循决策 #2：Qwen 非流式调用（stream == false）必须固定写 enable_thinking: false，绝不擅自升级 stream
        if !req.stream {
            body.insert("enable_thinking".into(), json!(false));
        } else if let Some(th) = &req.thinking {
            if th.enabled {
                body.insert("enable_thinking".into(), json!(true));
                body.insert("thinking_budget".into(), json!(th.effective_budget()));
            } else {
                body.insert("enable_thinking".into(), json!(false));
            }
        }
    } else if allow_google_extra {
        if let Some(th) = &req.thinking {
            let tc = build_gemini_openai_thinking_config(&req.model, th);
            body.insert(
                "extra_body".into(),
                json!({"google": {"thinking_config": tc}}),
            );
        }
    } else if is_glm {
        if let Some(th) = &req.thinking {
            if th.enabled {
                if is_glm_effort_model(&req.model) {
                    body.insert(
                        "thinking".into(),
                        json!({"type": "enabled", "clear_thinking": false}),
                    );
                    // 未指定强度（如 adaptive 无 effort）时不发档位，交由厂商默认
                    if let Some(eff) = th.explicit_effort() {
                        body.insert(
                            "reasoning_effort".into(),
                            json!(clamp_chat_effort(&req.model, eff)),
                        );
                    }
                } else {
                    body.insert("thinking".into(), json!({"type": "enabled"}));
                }
            } else if !is_glm_always_thinking_model(&req.model) {
                body.insert("thinking".into(), json!({"type": "disabled"}));
            }
        }
    } else if is_kimi_thinking_switch_model(&req.model) {
        if let Some(th) = &req.thinking {
            body.insert(
                "thinking".into(),
                json!({"type": if th.enabled { "enabled" } else { "disabled" }}),
            );
        }
    } else if is_kimi_effort_model(&req.model) {
        if let Some(th) = &req.thinking {
            if th.enabled {
                if let Some(eff) = th.explicit_effort() {
                    body.insert(
                        "reasoning_effort".into(),
                        json!(clamp_chat_effort(&req.model, eff)),
                    );
                }
            } else if !bare_model_lower(&req.model).starts_with("kimi-k2") {
                // K2.7 在部分端点上是常开思考模型（`kimi-k2-thinking`），不能传 disabled
                body.insert("thinking".into(), json!({"type": "disabled"}));
            }
        }
    } else if is_deepseek {
        if let Some(th) = &req.thinking {
            if th.enabled {
                body.insert("thinking".into(), json!({"type": "enabled"}));
                if let Some(eff) = th.explicit_effort() {
                    body.insert(
                        "reasoning_effort".into(),
                        json!(clamp_chat_effort(&req.model, eff)),
                    );
                }
            } else if !is_deepseek_always_thinking_model(&req.model) {
                body.insert("thinking".into(), json!({"type": "disabled"}));
            }
        }
    } else if let Some(th) = &req.thinking
        && !non_reasoning_openai
        && !bare_model_lower(&req.model).starts_with("kimi-k2-thinking")
    {
        if th.enabled {
            if let Some(eff) = th.explicit_effort() {
                body.insert(
                    "reasoning_effort".into(),
                    json!(clamp_chat_effort(&req.model, eff)),
                );
            }
        } else if is_adaptive_openai_reasoning_model(&req.model) {
            body.insert("reasoning_effort".into(), json!("none"));
        }
    }

    if let Some(rf) = &req.response_format {
        body.insert(
            "response_format".into(),
            match rf {
                CanonicalResponseFormat::Text => json!({"type": "text"}),
                CanonicalResponseFormat::JsonObject => json!({"type": "json_object"}),
                CanonicalResponseFormat::JsonSchema {
                    name,
                    schema,
                    strict,
                } => {
                    let mut cleaned = schema.clone();
                    if is_deepseek {
                        cleaned = sanitize_deepseek_schema(&cleaned);
                    } else if is_kimi_or_moonshot {
                        cleaned = sanitize_kimi_schema(&cleaned);
                    }
                    let mut js = json!({"name": name, "schema": cleaned});
                    if let Some(s) = strict {
                        js["strict"] = json!(s);
                    }
                    json!({"type": "json_schema", "json_schema": js})
                }
            },
        );
    }

    if let Some(ws) = &req.web_search {
        if req.web_search_quirks.openrouter_web_plugin {
            body.insert("plugins".into(), json!([{"id": "web"}]));
        } else {
            let mut opts = Map::new();
            if let Some(sz) = &ws.search_context_size {
                opts.insert("search_context_size".into(), json!(sz));
            }
            if let Some(loc) = &ws.user_location
                && !loc.is_empty()
            {
                opts.insert("user_location".into(), loc.to_chat_json());
            }
            body.insert("web_search_options".into(), Value::Object(opts));
        }
    }

    Ok(Value::Object(body))
}

fn is_silent_assistant(m: &Value) -> bool {
    if m.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    if m.get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return false;
    }
    if m.get("reasoning_content")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return false;
    }
    match m.get("content") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(Value::Array(arr)) => arr.is_empty(),
        _ => false,
    }
}

/// 移除无内容且无 tool_calls 的空 assistant 消息（防止 DeepSeek/Kimi 报 400），并合并因此相邻的 user 消息。
fn without_silent_assistants(msgs: Vec<Value>) -> Vec<Value> {
    if !msgs.iter().any(is_silent_assistant) {
        return msgs;
    }
    let mut out: Vec<Value> = Vec::with_capacity(msgs.len());
    let mut dropped = false;
    for m in msgs {
        if is_silent_assistant(&m) {
            dropped = true;
            continue;
        }
        if dropped
            && m.get("role").and_then(Value::as_str) == Some("user")
            && let Some(prev) = out.last_mut()
            && prev.get("role").and_then(Value::as_str) == Some("user")
            && let Some(merged) = merge_user_content(prev.get("content"), m.get("content"))
        {
            prev["content"] = merged;
            continue;
        }
        dropped = false;
        out.push(m);
    }
    out
}

fn merge_user_content(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    match (a, b) {
        (Some(Value::String(sa)), Some(Value::String(sb))) => Some(json!(format!("{sa}\n\n{sb}"))),
        (Some(va), Some(vb)) => {
            let mut parts = content_to_part_vec(va)?;
            parts.extend(content_to_part_vec(vb)?);
            Some(Value::Array(parts))
        }
        _ => None,
    }
}

fn content_to_part_vec(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::String(s) => {
            if s.trim().is_empty() {
                Some(Vec::new())
            } else {
                Some(vec![json!({"type": "text", "text": s})])
            }
        }
        Value::Array(arr) => Some(arr.clone()),
        _ => None,
    }
}

/// 修复 OpenAI Chat messages 中 `tool_calls` 与 `tool` 消息的严格配对约束。
fn pair_tool_messages(mut msgs: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(msgs.len());
    let mut pending: Vec<String> = Vec::new();
    let mut order: BTreeMap<String, usize> = BTreeMap::new();
    let mut answered: BTreeSet<String> = BTreeSet::new();
    let mut tools: Vec<Value> = Vec::new();
    let mut held_sys: Vec<Value> = Vec::new();
    let mut held_users: Vec<Value> = Vec::new();
    let mut held_orphans: Vec<Value> = Vec::new();

    let push_user_merged = |out: &mut Vec<Value>, user_msg: Value| {
        if let Some(prev) = out.last_mut()
            && prev.get("role").and_then(Value::as_str) == Some("user")
            && let Some(merged) = merge_user_content(prev.get("content"), user_msg.get("content"))
        {
            prev["content"] = merged;
            return;
        }
        out.push(user_msg);
    };

    let push_orphan_tool_as_user = |out: &mut Vec<Value>, m: &Value| {
        let mut txt = extract_text_content(m.get("content"));
        if txt.trim().is_empty() {
            txt = "Tool result received.".into();
        }
        push_user_merged(out, json!({"role": "user", "content": txt}));
    };

    let flush_pending = |out: &mut Vec<Value>,
                         pending: &mut Vec<String>,
                         order: &mut BTreeMap<String, usize>,
                         answered: &mut BTreeSet<String>,
                         tools: &mut Vec<Value>,
                         held_sys: &mut Vec<Value>,
                         held_users: &mut Vec<Value>,
                         held_orphans: &mut Vec<Value>| {
        if !tools.is_empty() {
            tools.sort_by_key(|m| {
                m.get("tool_call_id")
                    .and_then(Value::as_str)
                    .and_then(|id| order.get(id).copied())
                    .unwrap_or(usize::MAX)
            });
            out.append(tools);
        }
        for id in pending.drain(..) {
            if !answered.contains(&id) {
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "content": INTERRUPTED_TOOL_NOTE,
                }));
            }
        }
        order.clear();
        answered.clear();
        out.append(held_sys);
        for u in held_users.drain(..) {
            push_user_merged(out, u);
        }
        for orphan in held_orphans.drain(..) {
            push_orphan_tool_as_user(out, &orphan);
        }
    };

    let len = msgs.len();
    for i in 0..len {
        let m = std::mem::take(&mut msgs[i]);
        let role = m.get("role").and_then(Value::as_str).unwrap_or("");
        match role {
            "assistant" => {
                flush_pending(
                    &mut out,
                    &mut pending,
                    &mut order,
                    &mut answered,
                    &mut tools,
                    &mut held_sys,
                    &mut held_users,
                    &mut held_orphans,
                );
                if let Some(calls) = m.get("tool_calls").and_then(Value::as_array)
                    && !calls.is_empty()
                {
                    for (idx, c) in calls.iter().enumerate() {
                        if let Some(id) = c.get("id").and_then(Value::as_str)
                            && !id.is_empty()
                        {
                            pending.push(id.to_string());
                            order.entry(id.to_string()).or_insert(idx);
                        }
                    }
                }
                out.push(m);
            }
            "tool" => {
                let id = m
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !order.contains_key(id) {
                    if !pending.is_empty() {
                        // 正在收集同批并行 tool 结果时遇到孤儿 tool，延后到该批结束后降级，不破坏同批后续合法 tool
                        held_orphans.push(m);
                    } else {
                        push_orphan_tool_as_user(&mut out, &m);
                    }
                    continue;
                }
                if answered.insert(id.to_string()) {
                    tools.push(m);
                }
            }
            "system" | "developer" => {
                if !pending.is_empty() {
                    held_sys.push(m);
                } else {
                    out.push(m);
                }
            }
            "user" => {
                // 若当前仍有未回答的 tool_call，且在下一条 assistant 之前还存在匹配本批次的真实 tool 响应
                // （如夹在并行 tool 之间的 <system-reminder> 或工具图片附言），暂存该 user 消息到本批 tool 之后，
                // 避免误补合成 INTERRUPTED_TOOL_NOTE 并把后续真实 tool 降级。
                let has_later_matching_tool = !pending.is_empty()
                    && msgs[i + 1..]
                        .iter()
                        .take_while(|nm| {
                            nm.get("role").and_then(Value::as_str) != Some("assistant")
                        })
                        .any(|nm| {
                            nm.get("role").and_then(Value::as_str) == Some("tool")
                                && nm.get("tool_call_id").and_then(Value::as_str).is_some_and(
                                    |tid| order.contains_key(tid) && !answered.contains(tid),
                                )
                        });
                if has_later_matching_tool {
                    held_users.push(m);
                } else {
                    flush_pending(
                        &mut out,
                        &mut pending,
                        &mut order,
                        &mut answered,
                        &mut tools,
                        &mut held_sys,
                        &mut held_users,
                        &mut held_orphans,
                    );
                    push_user_merged(&mut out, m);
                }
            }
            _ => {
                flush_pending(
                    &mut out,
                    &mut pending,
                    &mut order,
                    &mut answered,
                    &mut tools,
                    &mut held_sys,
                    &mut held_users,
                    &mut held_orphans,
                );
                out.push(m);
            }
        }
    }
    flush_pending(
        &mut out,
        &mut pending,
        &mut order,
        &mut answered,
        &mut tools,
        &mut held_sys,
        &mut held_users,
        &mut held_orphans,
    );
    out
}

fn encode_chat_file_part(src: &FileSource) -> Option<Value> {
    match src {
        FileSource::Base64 {
            media_type,
            data,
            filename,
        } if !data.is_empty() => {
            if media_type.eq_ignore_ascii_case("application/pdf") {
                return Some(json!({
                    "type": "file",
                    "file": {
                        "filename": filename.as_deref().unwrap_or("document.pdf"),
                        "file_data": format!("data:application/pdf;base64,{data}"),
                    }
                }));
            }
            let lower = media_type.trim().to_ascii_lowercase();
            let audio_fmt = match lower.as_str() {
                "audio/wav" | "audio/x-wav" | "audio/wave" => Some("wav"),
                "audio/mp3" | "audio/mpeg" => Some("mp3"),
                _ => None,
            };
            audio_fmt.map(|fmt| {
                json!({
                    "type": "input_audio",
                    "input_audio": {
                        "data": data,
                        "format": fmt,
                    }
                })
            })
        }
        FileSource::Url { url, filename, .. } if url.starts_with("file-") => {
            let mut f = json!({"file_id": url});
            if let Some(name) = filename {
                f["filename"] = json!(name);
            }
            Some(json!({"type": "file", "file": f}))
        }
        _ => None,
    }
}

/// 在最终配对后的消息序列上为 DeepSeek / Kimi 工具循环注入单空格 `"reasoning_content": " "` 兜底：
/// 仅命中携带 `tool_calls` 或紧跟 `role: "tool"` 之后且尚无 `reasoning_content` 的 `assistant` 消息，
/// 普通无工具问答回合保持原貌。
fn fill_tool_loop_reasoning_fallback(msgs: &mut [Value]) {
    let mut after_tool = false;
    for msg in msgs.iter_mut() {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or_default();
        match role {
            "tool" => {
                after_tool = true;
            }
            "assistant" => {
                let has_calls = msg
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .is_some_and(|a| !a.is_empty());
                let has_reasoning = msg
                    .get("reasoning_content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
                if !has_reasoning
                    && (has_calls || after_tool)
                    && let Some(obj) = msg.as_object_mut()
                {
                    obj.insert("reasoning_content".into(), json!(" "));
                }
                after_tool = false;
            }
            _ => {
                after_tool = false;
            }
        }
    }
}
