use super::request_decode::decode_tool_output;
use super::{
    ResponsesReasoningTier, clamp_responses_effort, instructions_after_input,
    responses_reasoning_tier,
};
use crate::ir::{
    CanonicalPart, CanonicalRequest, CanonicalResponseFormat, CanonicalToolChoice, FileSource,
    INTERRUPTED_TOOL_NOTE, ImageSource, ProtocolKind, Role, WarningSink, arguments_to_string,
    bound_call_id, ensure_object_root_schema, is_foreign_signature_envelope,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use zenpie_plugin::PluginError;

fn encode_tool_output_value(content: &str, images: &[ImageSource]) -> Value {
    if images.is_empty() {
        return Value::String(content.to_string());
    }
    let mut parts = Vec::new();
    if !content.trim().is_empty() {
        parts.push(json!({"type": "input_text", "text": content}));
    }
    for im in images {
        let url = match im {
            ImageSource::Url(u) => u.clone(),
            ImageSource::Base64 { media_type, data } => {
                format!("data:{media_type};base64,{data}")
            }
        };
        parts.push(json!({"type": "input_image", "image_url": url}));
    }
    Value::Array(parts)
}

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let mut input_items = Vec::new();
    let mut has_sealed_reasoning = false;
    for msg in &req.messages {
        match msg.role {
            Role::Tool => {
                for p in &msg.parts {
                    if let CanonicalPart::ToolResult {
                        call_id,
                        content,
                        images,
                        ..
                    } = p
                    {
                        let effective_id = if call_id.is_empty() {
                            "call_0"
                        } else {
                            call_id.as_str()
                        };
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": bound_call_id(effective_id),
                            "output": encode_tool_output_value(content, images),
                        }));
                    }
                }
            }
            Role::Assistant => {
                let mut sealed_reasoning = Vec::new();
                let mut content_parts = Vec::new();
                let mut function_calls = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            if !t.is_empty() {
                                content_parts.push(json!({"type": "output_text", "text": t}));
                            }
                        }
                        CanonicalPart::Thinking {
                            signature,
                            signature_protocol,
                            sealed,
                            ..
                        } => {
                            // 仅回传 OpenAI Responses 原生（且清除 content / status）的 sealed reasoning 项；
                            // 绝不把跨厂商思考文本伪造成无 id / 无 encrypted_content 的 reasoning 项（OpenAI 400）。
                            if let Some(s) = sealed
                                && s.protocol == ProtocolKind::OpenAiResponses
                                && s.raw
                                    .get("encrypted_content")
                                    .and_then(Value::as_str)
                                    .is_some_and(|e| {
                                        !e.is_empty() && !is_foreign_signature_envelope(e)
                                    })
                            {
                                let mut clean = s.raw.clone();
                                if let Some(m) = clean.as_object_mut() {
                                    m.remove("content");
                                    m.remove("status");
                                }
                                sealed_reasoning.push(clean);
                                has_sealed_reasoning = true;
                                continue;
                            }
                            if *signature_protocol == Some(ProtocolKind::OpenAiResponses)
                                && let Some(sig) = signature.as_deref()
                                && !is_foreign_signature_envelope(sig)
                            {
                                if let Ok(mut clean) = serde_json::from_str::<Value>(sig)
                                    && clean
                                        .get("encrypted_content")
                                        .and_then(Value::as_str)
                                        .is_some_and(|e| {
                                            !e.is_empty() && !is_foreign_signature_envelope(e)
                                        })
                                {
                                    if let Some(m) = clean.as_object_mut() {
                                        m.remove("content");
                                        m.remove("status");
                                    }
                                    sealed_reasoning.push(clean);
                                    has_sealed_reasoning = true;
                                    continue;
                                } else if !sig.trim().is_empty()
                                    && !sig.trim_start().starts_with('{')
                                {
                                    sealed_reasoning.push(json!({
                                        "type": "reasoning",
                                        "summary": [],
                                        "encrypted_content": sig.trim(),
                                    }));
                                    has_sealed_reasoning = true;
                                    continue;
                                }
                            }
                            if signature.is_some() {
                                warnings.note("dropped:thinking.signature");
                            }
                        }
                        CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            let effective_id = if id.is_empty() { "call_0" } else { id.as_str() };
                            function_calls.push(json!({
                                "type": "function_call",
                                "call_id": bound_call_id(effective_id),
                                "name": name,
                                "arguments": arguments_to_string(arguments),
                            }));
                        }
                        _ => {}
                    }
                }
                // 同一助手回合固定顺序：sealed reasoning -> assistant message -> function_call*
                // 保证 function_call 紧邻下一轮的 function_call_output。
                input_items.extend(sealed_reasoning);
                if !content_parts.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": content_parts,
                    }));
                }
                input_items.extend(function_calls);
            }
            Role::User => {
                let mut content_parts = Vec::new();
                let mut tool_outputs = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            content_parts.push(json!({"type": "input_text", "text": t}));
                        }
                        CanonicalPart::Image(src) => {
                            let url = match src {
                                ImageSource::Url(u) => u.clone(),
                                ImageSource::Base64 { media_type, data } => {
                                    format!("data:{media_type};base64,{data}")
                                }
                            };
                            content_parts.push(json!({"type": "input_image", "image_url": url}));
                        }
                        CanonicalPart::File(src) => match src {
                            FileSource::Base64 {
                                media_type,
                                data,
                                filename,
                            } if media_type.eq_ignore_ascii_case("application/pdf")
                                && !data.is_empty() =>
                            {
                                content_parts.push(json!({
                                    "type": "input_file",
                                    "filename": filename.as_deref().unwrap_or("document.pdf"),
                                    "file_data": format!("data:{media_type};base64,{data}"),
                                }));
                            }
                            FileSource::Url { url, filename, .. } if url.starts_with("file-") => {
                                let mut part = json!({
                                    "type": "input_file",
                                    "file_id": url,
                                });
                                if let Some(f) = filename {
                                    part["filename"] = json!(f);
                                }
                                content_parts.push(part);
                            }
                            FileSource::Url { url, .. }
                                if url.starts_with("https://") || url.starts_with("http://") =>
                            {
                                content_parts.push(json!({
                                    "type": "input_file",
                                    "file_url": url,
                                }));
                            }
                            _ => {
                                warnings.warn_or_reject(
                                    "degraded:file_attachment",
                                    "openai_responses natively supports base64 PDF, file_id, and http(s) file_url attachments only",
                                )?;
                                content_parts.push(json!({
                                    "type": "input_text",
                                    "text": src.attachment_text(),
                                }));
                            }
                        },
                        CanonicalPart::ToolResult {
                            call_id,
                            content,
                            images,
                            ..
                        } => {
                            let effective_id = if call_id.is_empty() {
                                "call_0"
                            } else {
                                call_id.as_str()
                            };
                            tool_outputs.push(json!({
                                "type": "function_call_output",
                                "call_id": bound_call_id(effective_id),
                                "output": encode_tool_output_value(content, images),
                            }));
                        }
                        _ => {}
                    }
                }
                // 工具输出紧随上一轮 function_call，用户文本/图片排在后面
                input_items.extend(tool_outputs);
                if !content_parts.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content_parts,
                    }));
                }
            }
        }
    }

    // 修复未配对的工具调用与孤立工具输出，防止 Responses 上游 400
    let mut input_items = pair_tool_items(input_items);

    let merged_sys = req.merged_system(warnings);
    let inline_dev_sys = instructions_after_input(&req.model);
    if inline_dev_sys && let Some(ref sys) = merged_sys {
        input_items.insert(
            0,
            json!({
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": sys}],
            }),
        );
    }
    if matches!(
        req.response_format,
        Some(CanonicalResponseFormat::JsonObject)
    ) {
        // OpenAI `/v1/responses` 强制校验 `input` 消息数组（而非顶层 `instructions`）必须包含 "json" 字样
        let input_has_json = input_items.iter().any(item_contains_json_word);
        if !input_has_json {
            let note = "Respond with a valid JSON object.";
            if let Some(last_user) = input_items.iter_mut().rev().find(|it| {
                it.get("type").and_then(Value::as_str) == Some("message")
                    && it.get("role").and_then(Value::as_str) == Some("user")
            }) && let Some(arr) = last_user.get_mut("content").and_then(Value::as_array_mut)
            {
                arr.push(json!({"type": "input_text", "text": note}));
            } else {
                input_items.insert(
                    usize::from(inline_dev_sys && merged_sys.is_some()),
                    json!({
                        "type": "message",
                        "role": "developer",
                        "content": [{"type": "input_text", "text": note}],
                    }),
                );
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("input".into(), Value::Array(input_items));
    body.insert("stream".into(), json!(req.stream));
    body.insert("store".into(), json!(false));
    if !inline_dev_sys && let Some(sys) = merged_sys {
        body.insert("instructions".into(), json!(sys));
    }
    if let Some(m) = req.max_tokens {
        // OpenAI Responses API 强校验 max_output_tokens >= 16（如 Claude Code 探活发 max_tokens=1）
        body.insert("max_output_tokens".into(), json!(m.max(16)));
    }
    let reasoning_tier = responses_reasoning_tier(&req.model);
    let reasoning_active = reasoning_tier == ResponsesReasoningTier::Fixed
        || (reasoning_tier == ResponsesReasoningTier::Adaptive
            && req.thinking.as_ref().is_some_and(|th| th.enabled));
    let mut include_fields: Vec<Value> = Vec::new();
    if reasoning_active || has_sealed_reasoning {
        include_fields.push(json!("reasoning.encrypted_content"));
    }
    if req.web_search.is_some()
        && !req.web_search_quirks.omit_include_sources
        && !req.web_search_quirks.ark_minimal_tool
    {
        include_fields.push(json!("web_search_call.action.sources"));
    }
    if !include_fields.is_empty() {
        body.insert("include".into(), Value::Array(include_fields));
    }
    if !reasoning_active {
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = req.top_p {
            body.insert("top_p".into(), json!(p));
        }
    }
    if req.top_k.is_some() {
        warnings.warn_or_reject("dropped:top_k", "openai_responses does not support top_k")?;
    }
    if !req.stop.is_empty() {
        warnings.warn_or_reject(
            "dropped:stop",
            "openai_responses does not support custom stop sequences",
        )?;
    }
    let mut out_tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            let mut o = json!({
                "type": "function",
                "name": t.name,
                "parameters": ensure_object_root_schema(&t.parameters),
                "strict": t.strict.unwrap_or(false),
            });
            if let Some(d) = &t.description {
                o["description"] = json!(d);
            }
            o
        })
        .collect();
    if let Some(ws) = &req.web_search {
        let mut ws_obj = json!({"type": "web_search"});
        if req.web_search_quirks.ark_minimal_tool {
            if let Some(loc) = &ws.user_location {
                let flat = loc.to_flat_json(false);
                if flat.as_object().is_some_and(|m| m.len() > 1) {
                    ws_obj["user_location"] = flat;
                }
            }
        } else {
            if !ws.allowed_domains.is_empty() {
                ws_obj["filters"] = json!({"allowed_domains": ws.allowed_domains});
            }
            if let Some(sz) = &ws.search_context_size {
                ws_obj["search_context_size"] = json!(sz);
            }
            if let Some(ext) = ws.external_web_access {
                ws_obj["external_web_access"] = json!(ext);
            }
            if let Some(loc) = &ws.user_location
                && !loc.is_empty()
            {
                ws_obj["user_location"] = loc.to_flat_json(true);
            }
        }
        out_tools.push(ws_obj);
    }
    if !out_tools.is_empty() {
        body.insert("tools".into(), Value::Array(out_tools));
    }
    if let Some(tc) = &req.tool_choice
        && (!req.tools.is_empty()
            || req.web_search.is_some()
            || matches!(tc, CanonicalToolChoice::None))
    {
        body.insert(
            "tool_choice".into(),
            match tc {
                CanonicalToolChoice::Auto => json!("auto"),
                CanonicalToolChoice::None => json!("none"),
                CanonicalToolChoice::Required => json!("required"),
                CanonicalToolChoice::Named(n) => json!({"type": "function", "name": n}),
            },
        );
    }
    if let Some(parallel) = req.parallel_tool_calls {
        body.insert("parallel_tool_calls".into(), json!(parallel));
    }
    if let Some(th) = &req.thinking {
        match reasoning_tier {
            ResponsesReasoningTier::None => {}
            ResponsesReasoningTier::Fixed => {
                if th.enabled {
                    let eff = clamp_responses_effort(&req.model, th.effective_effort());
                    body.insert(
                        "reasoning".into(),
                        json!({
                            "effort": eff,
                            "summary": "auto",
                        }),
                    );
                }
            }
            ResponsesReasoningTier::Adaptive => {
                if th.enabled {
                    let eff = clamp_responses_effort(&req.model, th.effective_effort());
                    body.insert(
                        "reasoning".into(),
                        json!({
                            "effort": eff,
                            "summary": "auto",
                        }),
                    );
                } else {
                    body.insert("reasoning".into(), json!({"effort": "none"}));
                }
            }
            ResponsesReasoningTier::Compatible => {
                if th.enabled {
                    let eff = clamp_responses_effort(&req.model, th.effective_effort());
                    body.insert(
                        "reasoning".into(),
                        json!({
                            "effort": eff,
                            "summary": "auto",
                        }),
                    );
                }
            }
        }
    }
    if let Some(rf) = &req.response_format {
        let format = match rf {
            CanonicalResponseFormat::Text => json!({"type": "text"}),
            CanonicalResponseFormat::JsonObject => json!({"type": "json_object"}),
            CanonicalResponseFormat::JsonSchema {
                name,
                schema,
                strict,
            } => {
                // OpenAI `/v1/responses` 省略 `strict` 时默认按 `strict: true` 强校验全部可选字段与 additionalProperties；
                // 跨协议来源未显式声明 `strict` 时统一默认 `false`，与第 944 行 `tools[].strict` 保持一致。
                json!({
                    "type": "json_schema",
                    "name": name,
                    "schema": schema,
                    "strict": strict.unwrap_or(false),
                })
            }
        };
        body.insert("text".into(), json!({"format": format}));
    }

    Ok(Value::Object(body))
}

fn item_contains_json_word(item: &Value) -> bool {
    if item.get("type").and_then(Value::as_str) != Some("message") {
        return false;
    }
    match item.get("content") {
        Some(Value::String(s)) => s.to_ascii_lowercase().contains("json"),
        Some(Value::Array(arr)) => arr.iter().any(|p| {
            p.get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.to_ascii_lowercase().contains("json"))
        }),
        _ => false,
    }
}

/// 修复 Responses input 列表中不配对的 `function_call` / `function_call_output`：
/// - 去除对同一 `call_id` 的重复输出（保留第一条）；
/// - 孤立 `function_call_output`（之前无对应 call）降级为 `user` 消息；
/// - 夹在调用与同批剩余输出之间的 `<system-reminder>` / 通知消息自动暂存至该批输出之后；
/// - 未获得回答的 `function_call` 在当前调用段结束处补合成中断输出。
fn pair_tool_items(mut items: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::with_capacity(items.len());
    let mut pending: Vec<String> = Vec::new();
    let mut answered: BTreeSet<String> = BTreeSet::new();
    let mut held_between: Vec<Value> = Vec::new();

    let flush_pending = |out: &mut Vec<Value>,
                         pending: &mut Vec<String>,
                         answered: &mut BTreeSet<String>,
                         held_between: &mut Vec<Value>| {
        for id in pending.drain(..) {
            if !answered.contains(&id) {
                out.push(json!({
                    "type": "function_call_output",
                    "call_id": id,
                    "output": INTERRUPTED_TOOL_NOTE,
                }));
            }
        }
        answered.clear();
        out.append(held_between);
    };

    let len = items.len();
    for i in 0..len {
        let item = std::mem::take(&mut items[i]);
        let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "function_call" | "custom_tool_call" => {
                if !answered.is_empty() || !held_between.is_empty() {
                    flush_pending(&mut out, &mut pending, &mut answered, &mut held_between);
                }
                if let Some(cid) = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    pending.push(cid.to_string());
                }
                out.push(item);
            }
            "function_call_output" | "custom_tool_call_output" => {
                let cid = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if pending.iter().any(|p| p == cid) {
                    if answered.insert(cid.to_string()) {
                        out.push(item);
                    }
                } else {
                    let degraded = {
                        let (txt, imgs) = decode_tool_output(item.get("output"));
                        let mut parts = Vec::new();
                        if !txt.trim().is_empty() {
                            parts.push(json!({"type": "input_text", "text": txt}));
                        }
                        for im in imgs {
                            let url = match im {
                                ImageSource::Url(u) => u,
                                ImageSource::Base64 { media_type, data } => {
                                    format!("data:{media_type};base64,{data}")
                                }
                            };
                            parts.push(json!({"type": "input_image", "image_url": url}));
                        }
                        if parts.is_empty() {
                            parts.push(
                                json!({"type": "input_text", "text": "Tool result received."}),
                            );
                        }
                        json!({
                            "type": "message",
                            "role": "user",
                            "content": parts,
                        })
                    };
                    let has_later_match = !pending.is_empty()
                        && items[i + 1..]
                            .iter()
                            .take_while(|ni| {
                                let nty = ni.get("type").and_then(Value::as_str).unwrap_or("");
                                !matches!(nty, "function_call" | "custom_tool_call" | "reasoning")
                                    && !(nty == "message"
                                        && ni.get("role").and_then(Value::as_str)
                                            == Some("assistant"))
                            })
                            .any(|ni| {
                                matches!(
                                    ni.get("type").and_then(Value::as_str),
                                    Some("function_call_output" | "custom_tool_call_output")
                                ) && ni.get("call_id").and_then(Value::as_str).is_some_and(|nc| {
                                    pending.iter().any(|p| p == nc) && !answered.contains(nc)
                                })
                            });
                    if has_later_match {
                        held_between.push(degraded);
                    } else {
                        flush_pending(&mut out, &mut pending, &mut answered, &mut held_between);
                        out.push(degraded);
                    }
                }
            }
            _ => {
                let is_same_turn_assistant = ty == "reasoning"
                    || (ty == "message"
                        && item.get("role").and_then(Value::as_str) == Some("assistant"));
                if !pending.is_empty() {
                    if is_same_turn_assistant && answered.is_empty() && held_between.is_empty() {
                        out.push(item);
                        continue;
                    }
                    let has_later_match = !is_same_turn_assistant
                        && items[i + 1..]
                            .iter()
                            .take_while(|ni| {
                                let nty = ni.get("type").and_then(Value::as_str).unwrap_or("");
                                !matches!(nty, "function_call" | "custom_tool_call" | "reasoning")
                                    && !(nty == "message"
                                        && ni.get("role").and_then(Value::as_str)
                                            == Some("assistant"))
                            })
                            .any(|ni| {
                                matches!(
                                    ni.get("type").and_then(Value::as_str),
                                    Some("function_call_output" | "custom_tool_call_output")
                                ) && ni.get("call_id").and_then(Value::as_str).is_some_and(|nc| {
                                    pending.iter().any(|p| p == nc) && !answered.contains(nc)
                                })
                            });
                    if has_later_match {
                        held_between.push(item);
                        continue;
                    }
                    flush_pending(&mut out, &mut pending, &mut answered, &mut held_between);
                }
                out.push(item);
            }
        }
    }
    flush_pending(&mut out, &mut pending, &mut answered, &mut held_between);
    out
}
