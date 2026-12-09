//! OpenAI Chat Completions (`POST /v1/chat/completions`) 编解码器与增量 SSE 状态机。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalError, CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse,
    CanonicalResponseFormat, CanonicalStreamEvent, CanonicalThinking, CanonicalTool,
    CanonicalToolChoice, CanonicalUsage, FileSource, FinishReason, GEMINI_SKIP_THOUGHT_SIGNATURE,
    INTERRUPTED_TOOL_NOTE, ImageSource, JsonWholeTracker, PromptUsageTracker, RequestMeta, Role,
    WarningSink, arguments_to_string, bound_call_id_max, ensure_id_prefix,
    ensure_object_root_schema, get_non_empty_str_val, get_u64_any, merge_consecutive_turns,
    parse_arguments_object, parse_data_url,
};

/// OpenAI Chat API 对 `tool_calls[].id` / `tool_call_id` 强制 40 字符上限。
const OPENAI_CHAT_CALL_ID_MAX: usize = 40;

fn bound_chat_call_id(id: &str) -> String {
    let effective = if id.is_empty() { "call_0" } else { id };
    bound_call_id_max(effective, OPENAI_CHAT_CALL_ID_MAX)
}

/// 判断目标模型是否使用 `max_completion_tokens`（OpenAI o1/o3/o4/gpt-5+ 等模型在 Chat API 拒绝 `max_tokens`）。
fn uses_max_completion_tokens(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("gpt-5")
        || bare.starts_with("gpt-6")
}

/// 判断目标模型是否为非推理 OpenAI 模型（gpt-4o / gpt-4.1 / gpt-4 / gpt-3.5 / gpt-5*-chat* 拒绝 `reasoning_effort`）。
fn is_non_reasoning_openai_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare.starts_with("gpt-4")
        || bare.starts_with("gpt-3.5")
        || bare.starts_with("chatgpt-4o")
        || (bare.starts_with("gpt-5") && (bare.contains("-chat-latest") || bare.ends_with("-chat")))
}

/// 判断目标模型是否为固定推理模型（o1/o3/o4、codex-mini、初代 gpt-5 及 codex/pro 变体拒绝采样参数与 `reasoning_effort: "none"`）。
fn is_fixed_reasoning_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("codex-mini")
        || bare == "gpt-5"
        || bare.starts_with("gpt-5-mini")
        || bare.starts_with("gpt-5-nano")
        || bare.starts_with("gpt-5-2025")
        || (bare.starts_with("gpt-5") && (bare.contains("-codex") || bare.contains("-pro")))
}

/// 判断目标模型是否为自适应推理 OpenAI 模型（gpt-5.1 / gpt-5.2 / gpt-5.3 / gpt-6+）：
/// 开启推理时拒绝 `temperature` / `top_p`。
fn is_adaptive_openai_reasoning_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    (bare.starts_with("gpt-5") || bare.starts_with("gpt-6"))
        && !is_non_reasoning_openai_model(model)
        && !is_fixed_reasoning_model(model)
}

fn is_openai_family_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare.starts_with("gpt-")
        || bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("chatgpt-")
        || bare.starts_with("codex-")
}

fn is_gemini_family_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare.starts_with("gemini") || lower.starts_with("google/")
}

fn clamp_chat_effort(model: &str, effort: &str) -> &'static str {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    let norm = effort.trim().to_ascii_lowercase();
    if bare == "gpt-5-pro" || bare.starts_with("gpt-5-pro-") {
        return "high";
    }
    if bare.starts_with("gpt-5.") && bare.contains("-pro") {
        return match norm.as_str() {
            "minimal" | "low" | "medium" => "medium",
            "high" => "high",
            "xhigh" | "max" | "ultra" => "xhigh",
            _ => "medium",
        };
    }
    let fixed = is_fixed_reasoning_model(model);
    let adaptive_openai = is_adaptive_openai_reasoning_model(model);
    // 仅明确支持 `xhigh` 的 OpenAI 5.2+ / 6+ / codex-max 保留 `xhigh`；其他 OpenAI 兼容模型统一钳制到 `high`
    let supports_xhigh = bare.contains("codex-max")
        || bare.starts_with("gpt-5.2")
        || bare.starts_with("gpt-5.3")
        || bare.starts_with("gpt-6")
        || (adaptive_openai && !bare.starts_with("gpt-5.1"));
    let rejects_minimal = fixed
        || !is_openai_family_model(model)
        || bare.starts_with("gpt-5.1")
        || bare.starts_with("gpt-5.2")
        || bare.starts_with("gpt-5.3");
    match norm.as_str() {
        "minimal" => {
            if rejects_minimal {
                "low"
            } else {
                "minimal"
            }
        }
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" | "max" | "ultra" => {
            if supports_xhigh {
                "xhigh"
            } else {
                "high"
            }
        }
        _ => "medium",
    }
}

/// 判断目标模型在 Chat 请求历史中是否应避免附带非标准 `reasoning_content` 字段（OpenAI / Mistral / Claude / Grok / Gemini 严格校验消息字段）。
fn rejects_request_reasoning_content(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    is_openai_family_model(model)
        || is_gemini_family_model(model)
        || bare.starts_with("claude-")
        || bare.starts_with("mistral-")
        || bare.starts_with("ministral-")
        || bare.starts_with("codestral-")
        || bare.starts_with("pixtral-")
        || bare.starts_with("grok-")
}

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body
        .as_object()
        .ok_or_else(|| PluginError::invalid_input("openai_chat request must be a JSON object"))?;

    // 检查跨协议专属高级参数
    if obj.get("n").and_then(Value::as_u64).is_some_and(|n| n > 1) {
        warnings.warn_or_reject("dropped:n", "openai_chat n > 1 is not portable")?;
    }
    for key in [
        "logprobs",
        "top_logprobs",
        "seed",
        "prediction",
        "logit_bias",
    ] {
        if obj
            .get(key)
            .is_some_and(|v| !v.is_null() && v != &json!(false))
        {
            warnings.warn_or_reject(
                &format!("dropped:{key}"),
                &format!("openai_chat `{key}` cannot be mapped losslessly"),
            )?;
        }
    }

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_model)
        .to_string();
    let stream = obj
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(fallback_stream);

    let mut system = Vec::new();
    let mut messages = Vec::new();
    let mut synth_call_seq = 0usize;
    let mut open_synth_ids: VecDeque<String> = VecDeque::new();
    let mut replied = false;

    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for msg in arr {
            let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            match role_str {
                "system" | "developer" => {
                    let text = extract_text_content(msg.get("content"));
                    if !text.is_empty() {
                        if replied {
                            // 对话中段插入的 system/developer 留在原位，防止改写顶层 system 击穿 Prompt Cache
                            messages.push(CanonicalMessage {
                                role: Role::User,
                                parts: vec![CanonicalPart::Text(format!(
                                    "<system-reminder>\n{text}\n</system-reminder>"
                                ))],
                            });
                        } else {
                            system.push(text);
                        }
                    }
                }
                "tool" => {
                    replied = true;
                    let call_id = msg
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| open_synth_ids.pop_front())
                        .unwrap_or_else(|| {
                            synth_call_seq += 1;
                            format!("call_synth_{synth_call_seq}")
                        });
                    let name = msg.get("name").and_then(Value::as_str).map(str::to_string);
                    let (content, images) = decode_tool_content(msg.get("content"));
                    messages.push(CanonicalMessage {
                        role: Role::Tool,
                        parts: vec![CanonicalPart::ToolResult {
                            call_id,
                            name,
                            content,
                            images,
                            is_error: false,
                        }],
                    });
                }
                "assistant" => {
                    replied = true;
                    open_synth_ids.clear();
                    let mut parts = Vec::new();
                    if let Some(r) = extract_message_reasoning(msg) {
                        parts.push(CanonicalPart::Thinking {
                            text: r,
                            signature: None,
                            signature_protocol: None,
                            sealed: None,
                        });
                    }
                    decode_content_parts(msg.get("content"), &mut parts);
                    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                        for tc in tcs {
                            let id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    synth_call_seq += 1;
                                    let synth = format!("call_synth_{synth_call_seq}");
                                    open_synth_ids.push_back(synth.clone());
                                    synth
                                });
                            let func = tc.get("function").unwrap_or(&Value::Null);
                            let name = func
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            let arguments = parse_arguments_object(
                                func.get("arguments").unwrap_or(&Value::Null),
                            );
                            let thought_signature = extract_google_thought_signature(tc);
                            parts.push(CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature,
                            });
                        }
                    }
                    if !parts.is_empty() {
                        messages.push(CanonicalMessage {
                            role: Role::Assistant,
                            parts,
                        });
                    }
                }
                _ => {
                    replied = true;
                    let mut parts = Vec::new();
                    decode_content_parts(msg.get("content"), &mut parts);
                    if !parts.is_empty() {
                        messages.push(CanonicalMessage {
                            role: Role::User,
                            parts,
                        });
                    }
                }
            }
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
            if ty != "function" && t.get("function").is_none() {
                warnings.warn_or_reject(
                    &format!("dropped:hosted_tool:{ty}"),
                    &format!("openai_chat tool type `{ty}` is not portable"),
                )?;
                continue;
            }
            let func = t.get("function").unwrap_or(t);
            let Some(name) = func.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = func
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let parameters = func
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            let strict = func.get("strict").and_then(Value::as_bool);
            tools.push(CanonicalTool {
                name: name.to_string(),
                description,
                parameters,
                strict,
                responses_shape: None,
            });
        }
    }

    let tool_choice = obj.get("tool_choice").and_then(|tc| match tc {
        Value::String(s) => match s.as_str() {
            "auto" => Some(CanonicalToolChoice::Auto),
            "none" => Some(CanonicalToolChoice::None),
            "required" => Some(CanonicalToolChoice::Required),
            _ => None,
        },
        Value::Object(m) => m
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .map(|n| CanonicalToolChoice::Named(n.to_string())),
        _ => None,
    });

    let parallel_tool_calls = obj.get("parallel_tool_calls").and_then(Value::as_bool);
    let max_tokens = get_u64_any(body, &["max_completion_tokens", "max_tokens"]);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);
    let stop = match obj.get("stop") {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };

    let thinking = decode_chat_thinking(obj);

    let response_format = obj.get("response_format").and_then(|rf| {
        let ty = rf.get("type").and_then(Value::as_str)?;
        match ty {
            "text" => Some(CanonicalResponseFormat::Text),
            "json_object" => Some(CanonicalResponseFormat::JsonObject),
            "json_schema" => {
                let js = rf.get("json_schema")?;
                let name = js
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_string();
                let schema = js.get("schema").cloned().unwrap_or_else(|| json!({}));
                let strict = js.get("strict").and_then(Value::as_bool);
                Some(CanonicalResponseFormat::JsonSchema {
                    name,
                    schema,
                    strict,
                })
            }
            _ => None,
        }
    });

    Ok(CanonicalRequest {
        model,
        system,
        messages,
        tools,
        tool_choice,
        parallel_tool_calls,
        stream,
        max_tokens,
        temperature,
        top_p,
        top_k: None,
        stop,
        thinking,
        response_format,
    })
}

fn decode_chat_thinking(obj: &Map<String, Value>) -> Option<CanonicalThinking> {
    if let Some(raw) = obj.get("reasoning_effort").and_then(Value::as_str) {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("none") {
            return Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            });
        }
        if let Some(effort) = CanonicalThinking::normalize_effort(trimmed) {
            return Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some(effort),
            });
        }
    }
    for container in ["reasoning", "output_config"] {
        if let Some(raw) = obj
            .get(container)
            .and_then(|v| v.get("effort"))
            .and_then(Value::as_str)
        {
            if raw.trim().eq_ignore_ascii_case("none") {
                return Some(CanonicalThinking {
                    enabled: false,
                    budget_tokens: None,
                    effort: None,
                });
            }
            if let Some(effort) = CanonicalThinking::normalize_effort(raw) {
                return Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some(effort),
                });
            }
        }
    }
    if let Some(th) = obj.get("thinking").and_then(Value::as_object) {
        let ty = th.get("type").and_then(Value::as_str).unwrap_or("disabled");
        let enabled = matches!(ty, "enabled" | "adaptive");
        let budget = th.get("budget_tokens").and_then(Value::as_u64);
        let effort = th
            .get("effort")
            .and_then(Value::as_str)
            .and_then(CanonicalThinking::normalize_effort)
            .or_else(|| {
                budget
                    .filter(|&b| b > 0)
                    .map(|b| CanonicalThinking::effort_for_budget(b).to_string())
            });
        return Some(CanonicalThinking {
            enabled,
            budget_tokens: budget,
            effort,
        });
    }
    None
}

fn extract_google_thought_signature(tc: &Value) -> Option<String> {
    tc.get("extra_content")
        .and_then(|ec| ec.get("google"))
        .and_then(|g| g.get("thought_signature"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_message_reasoning(msg: &Value) -> Option<String> {
    for key in ["reasoning_content", "reasoning", "reasoning_text"] {
        if let Some(s) = msg
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    if let Some(details) = msg.get("reasoning_details").and_then(Value::as_array) {
        let mut out = Vec::new();
        for d in details {
            if let Some(t) = get_non_empty_str_val(d, &["text", "summary"]) {
                out.push(t.to_string());
            }
        }
        if !out.is_empty() {
            return Some(out.join("\n"));
        }
    }
    None
}

fn extract_text_content(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn decode_tool_content(val: Option<&Value>) -> (String, Vec<ImageSource>) {
    match val {
        Some(Value::String(s)) => (s.clone(), Vec::new()),
        Some(Value::Array(arr)) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for item in arr {
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("text");
                match ty {
                    "text" => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            texts.push(t.to_string());
                        }
                    }
                    "image_url" => {
                        if let Some(url) = item
                            .get("image_url")
                            .and_then(|u| u.get("url").or(Some(u)))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            if let Some((media_type, data)) = parse_data_url(url) {
                                images.push(ImageSource::Base64 { media_type, data });
                            } else {
                                images.push(ImageSource::Url(url.to_string()));
                            }
                        }
                    }
                    _ => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            texts.push(t.to_string());
                        }
                    }
                }
            }
            (texts.join("\n"), images)
        }
        _ => (String::new(), Vec::new()),
    }
}

fn decode_content_parts(val: Option<&Value>, out: &mut Vec<CanonicalPart>) {
    match val {
        Some(Value::String(s)) if !s.is_empty() => out.push(CanonicalPart::Text(s.clone())),
        Some(Value::Array(arr)) => {
            for item in arr {
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("text");
                match ty {
                    "text" => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            out.push(CanonicalPart::Text(t.to_string()));
                        }
                    }
                    "thinking" => {
                        if let Some(t) = get_non_empty_str_val(item, &["thinking", "text"]) {
                            out.push(CanonicalPart::Thinking {
                                text: t.to_string(),
                                signature: None,
                                signature_protocol: None,
                                sealed: None,
                            });
                        }
                    }
                    "image_url" => {
                        if let Some(url) = item
                            .get("image_url")
                            .and_then(|u| u.get("url").or(Some(u)))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            if let Some((media_type, data)) = parse_data_url(url) {
                                out.push(CanonicalPart::Image(ImageSource::Base64 {
                                    media_type,
                                    data,
                                }));
                            } else {
                                out.push(CanonicalPart::Image(ImageSource::Url(url.to_string())));
                            }
                        }
                    }
                    "file" => {
                        if let Some(file_obj) = item.get("file") {
                            let filename = file_obj
                                .get("filename")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            if let Some(fd) = file_obj
                                .get("file_data")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                if let Some((media_type, data)) = parse_data_url(fd) {
                                    out.push(CanonicalPart::File(FileSource::Base64 {
                                        media_type,
                                        data,
                                        filename,
                                    }));
                                } else {
                                    out.push(CanonicalPart::File(FileSource::Base64 {
                                        media_type: infer_file_media_type(filename.as_deref()),
                                        data: fd.to_string(),
                                        filename,
                                    }));
                                }
                            } else if let Some(fid) = file_obj
                                .get("file_id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                out.push(CanonicalPart::File(FileSource::Url {
                                    media_type: filename
                                        .as_deref()
                                        .map(|f| infer_file_media_type(Some(f))),
                                    url: fid.to_string(),
                                    filename,
                                }));
                            }
                        }
                    }
                    "input_audio" => {
                        if let Some(ia) = item.get("input_audio")
                            && let Some(data) = ia
                                .get("data")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                        {
                            let fmt = ia.get("format").and_then(Value::as_str).unwrap_or("wav");
                            let media_type = if fmt.contains('/') {
                                fmt.to_ascii_lowercase()
                            } else if fmt.eq_ignore_ascii_case("mpeg") {
                                "audio/mp3".into()
                            } else {
                                format!("audio/{}", fmt.to_ascii_lowercase())
                            };
                            out.push(CanonicalPart::File(FileSource::Base64 {
                                media_type,
                                data: data.to_string(),
                                filename: None,
                            }));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn infer_file_media_type(filename: Option<&str>) -> String {
    let lower = filename.unwrap_or_default().to_ascii_lowercase();
    if lower.ends_with(".pdf") {
        "application/pdf".into()
    } else if lower.ends_with(".txt") {
        "text/plain".into()
    } else if lower.ends_with(".json") {
        "application/json".into()
    } else {
        "application/octet-stream".into()
    }
}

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
                                if let Some(sig) =
                                    thought_signature.as_deref().filter(|s| !s.is_empty())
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
                if !texts.is_empty() {
                    m.insert("content".into(), json!(texts.join("")));
                } else if tool_calls.is_empty() {
                    m.insert("content".into(), json!(""));
                } else {
                    m.insert("content".into(), Value::Null);
                }
                if allow_reasoning_field && !thinking.is_empty() {
                    m.insert("reasoning_content".into(), json!(thinking.join("")));
                }
                if !tool_calls.is_empty() {
                    m.insert("tool_calls".into(), Value::Array(tool_calls));
                }
                out_msgs.push(Value::Object(m));
            }
            Role::User => {
                // 如果用户消息里混入 ToolResult（如 Anthropic 风格），拆成标准 tool 消息放在最前面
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
    let out_msgs = pair_tool_messages(out_msgs);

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
    }
    let non_reasoning_openai = is_non_reasoning_openai_model(&req.model);
    let fixed_reasoning = is_fixed_reasoning_model(&req.model);
    let adaptive_openai_reasoning_active = is_adaptive_openai_reasoning_model(&req.model)
        && req.thinking.as_ref().is_some_and(|th| th.enabled);
    if !fixed_reasoning && !adaptive_openai_reasoning_active {
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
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
                let mut f = json!({
                    "name": t.name,
                    "parameters": ensure_object_root_schema(&t.parameters),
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
    if let Some(th) = &req.thinking
        && !non_reasoning_openai
    {
        if th.enabled {
            let eff = clamp_chat_effort(&req.model, th.effective_effort());
            body.insert("reasoning_effort".into(), json!(eff));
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
                    let mut js = json!({"name": name, "schema": schema});
                    if let Some(s) = strict {
                        js["strict"] = json!(s);
                    }
                    json!({"type": "json_schema", "json_schema": js})
                }
            },
        );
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

/// 修复 OpenAI Chat messages 中 `tool_calls` 与 `tool` 消息的严格配对约束（对齐 magpie `pairToolMessages`）。
fn pair_tool_messages(msgs: Vec<Value>) -> Vec<Value> {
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
        let m = msgs[i].clone();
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

/// 逐块跟踪 Markdown 行内代码（单行内成对反引号）与围栏代码块（行首 `>=3` 反引号），
/// 防止模型在思考过程中讨论 `` `</think>` `` 代码字面量时提前截断思考块。
#[derive(Debug, Default, Clone)]
struct MdCodeTracker {
    span: usize,
    fence: usize,
    mid: bool,
}

impl MdCodeTracker {
    /// 在非代码上下文中查找首个 `close` 标签位置；若 `last == false`，返回尾部需保留待下一块拼合的字节数。
    fn find_outside_code(&mut self, s: &str, close: &str, last: bool) -> (Option<usize>, usize) {
        let bytes = s.as_bytes();
        let mut j = 0usize;
        while j < bytes.len() {
            match bytes[j] {
                b'`' => {
                    let mut k = j;
                    while k < bytes.len() && bytes[k] == b'`' {
                        k += 1;
                    }
                    if k == bytes.len() && !last {
                        return (None, bytes.len() - j);
                    }
                    let n = k - j;
                    if self.fence > 0 {
                        if !self.mid && n >= self.fence {
                            self.fence = 0;
                        }
                    } else if self.span > 0 {
                        if n == self.span {
                            self.span = 0;
                        }
                    } else if !self.mid && n >= 3 {
                        self.fence = n;
                    } else {
                        self.span = n;
                    }
                    self.mid = true;
                    j = k;
                }
                b'\n' => {
                    self.span = 0;
                    self.mid = false;
                    j += 1;
                }
                b' ' | b'\t' | b'\r' => {
                    j += 1;
                }
                b'<' if self.span == 0 && self.fence == 0 => {
                    let tail = &s[j..];
                    if tail.starts_with(close) {
                        return (Some(j), 0);
                    }
                    if !last && close.starts_with(tail) {
                        return (None, bytes.len() - j);
                    }
                    self.mid = true;
                    j += 1;
                }
                _ => {
                    self.mid = true;
                    j += 1;
                }
            }
        }
        (None, 0)
    }
}

fn choice_index_is_zero(c: &Value) -> bool {
    match c.get("index") {
        None | Some(Value::Null) => true,
        Some(Value::Number(n)) => n.as_u64() == Some(0) || n.as_f64() == Some(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok() == Some(0.0),
        _ => false,
    }
}

fn select_primary_choice(v: &Value) -> Option<&Value> {
    v.get("choices")?
        .as_array()?
        .iter()
        .find(|c| choice_index_is_zero(c))
}

/// 拆分文本前导的 `<think>...</think>` / `<thought>...</thought>` / `<thinking>...</thinking>` 标签
/// （感知 Markdown 代码块，兼容因 `max_tokens` 截断而未闭合的思考块）。
fn split_leading_thought_tag(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim_start_matches([' ', '\t', '\r', '\n']);
    for (open, close) in [
        ("<think>", "</think>"),
        ("<thought>", "</thought>"),
        ("<thinking>", "</thinking>"),
    ] {
        if let Some(rest) = trimmed.strip_prefix(open) {
            let mut tracker = MdCodeTracker::default();
            if let (Some(end), _) = tracker.find_outside_code(rest, close, true) {
                let thought = rest[..end].to_string();
                let after = rest[end + close.len()..]
                    .trim_start_matches(['\r', '\n'])
                    .to_string();
                return (Some(thought), after);
            }
            return (Some(rest.to_string()), String::new());
        }
    }
    (None, raw.to_string())
}

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    if let Some(err) = body.get("error").filter(|e| !e.is_null()) {
        let msg = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
            .unwrap_or("openai_chat returned error payload");
        return Err(PluginError::internal(format!("upstream error: {msg}")));
    }
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&meta.response_id)
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let choice = select_primary_choice(body).cloned().unwrap_or(Value::Null);
    let msg = choice.get("message").unwrap_or(&Value::Null);
    let mut parts = Vec::new();
    let has_explicit_reasoning = if let Some(r) = extract_message_reasoning(msg) {
        parts.push(CanonicalPart::Thinking {
            text: r,
            signature: None,
            signature_protocol: None,
            sealed: None,
        });
        true
    } else {
        false
    };

    match msg.get("content") {
        Some(Value::String(c)) if !c.is_empty() => {
            if !has_explicit_reasoning {
                let (thought, rest) = split_leading_thought_tag(c);
                if let Some(th) = thought
                    && !th.is_empty()
                {
                    parts.push(CanonicalPart::Thinking {
                        text: th,
                        signature: None,
                        signature_protocol: None,
                        sealed: None,
                    });
                }
                if !rest.is_empty() {
                    parts.push(CanonicalPart::Text(rest));
                }
            } else {
                parts.push(CanonicalPart::Text(c.clone()));
            }
        }
        Some(Value::Array(_)) => {
            decode_content_parts(msg.get("content"), &mut parts);
        }
        _ => {}
    }

    if let Some(refusal) = msg
        .get("refusal")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(CanonicalPart::Text(refusal.to_string()));
    }

    let mut has_tool = false;
    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
        for (idx, tc) in tcs.iter().enumerate() {
            has_tool = true;
            let call_id = tc
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{idx}"));
            let func = tc.get("function").unwrap_or(&Value::Null);
            let name = func
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = parse_arguments_object(func.get("arguments").unwrap_or(&Value::Null));
            let thought_signature = extract_google_thought_signature(tc);
            parts.push(CanonicalPart::ToolCall {
                id: call_id,
                name,
                arguments,
                thought_signature,
            });
        }
    }
    let mut finish_reason =
        parse_finish_reason(choice.get("finish_reason").and_then(Value::as_str));
    if has_tool && finish_reason == FinishReason::Stop {
        finish_reason = FinishReason::ToolCalls;
    }
    let usage = parse_usage(body.get("usage"));

    Ok(CanonicalResponse {
        id,
        model,
        parts,
        finish_reason,
        usage,
    })
}

pub fn encode_response(
    resp: &CanonicalResponse,
    meta: &RequestMeta,
    warnings: &mut WarningSink,
) -> Value {
    let mut texts = Vec::new();
    let mut thinking = Vec::new();
    let mut tool_calls = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Text(t) => texts.push(t.clone()),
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
                let mut tc = json!({
                    "id": bound_chat_call_id(id),
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": arguments_to_string(arguments),
                    }
                });
                if let Some(sig) = thought_signature.as_deref().filter(|s| !s.is_empty()) {
                    tc["extra_content"] = json!({"google": {"thought_signature": sig}});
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
    let mut msg = Map::new();
    msg.insert("role".into(), json!("assistant"));
    if !texts.is_empty() {
        msg.insert("content".into(), json!(texts.join("")));
    } else if tool_calls.is_empty() {
        msg.insert("content".into(), json!(""));
    } else {
        msg.insert("content".into(), Value::Null);
    }
    if !thinking.is_empty() {
        msg.insert("reasoning_content".into(), json!(thinking.join("")));
    }
    let has_tool_calls = !tool_calls.is_empty();
    if has_tool_calls {
        msg.insert("tool_calls".into(), Value::Array(tool_calls));
    }

    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    let final_reason = if has_tool_calls && resp.finish_reason == FinishReason::Stop {
        FinishReason::ToolCalls
    } else {
        resp.finish_reason
    };
    let mut out = json!({
        "id": ensure_id_prefix(&resp.id, "chatcmpl-", &meta.response_id),
        "object": "chat.completion",
        "created": 0,
        "model": model,
        "choices": [{
            "index": 0,
            "message": Value::Object(msg),
            "finish_reason": encode_finish_reason(final_reason),
        }],
    });
    if !resp.usage.is_empty() {
        out["usage"] = encode_usage(resp.usage);
    }
    out
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    if let Some(v) = parsed
        && let Some(err) = v.get("error").filter(|e| !e.is_null())
    {
        let code = get_non_empty_str_val(err, &["code", "type"])
            .unwrap_or("upstream_error")
            .to_string();
        let message = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
            .unwrap_or("upstream error")
            .to_string();
        return CanonicalError {
            status,
            code,
            message,
        };
    }
    CanonicalError {
        status,
        code: default_error_type(status).into(),
        message: String::from_utf8_lossy(raw).trim().to_string(),
    }
}

pub fn encode_error(err: &CanonicalError) -> Value {
    json!({
        "error": {
            "type": default_error_type(err.status),
            "code": err.code,
            "message": err.message,
        }
    })
}

fn default_error_type(status: u16) -> &'static str {
    match status {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        429 => "rate_limit_error",
        _ => "api_error",
    }
}

fn parse_finish_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("length") => FinishReason::Length,
        Some("tool_calls") | Some("function_call") => FinishReason::ToolCalls,
        Some("content_filter") | Some("content-filter") | Some("sensitive") => {
            FinishReason::ContentFilter
        }
        Some("stop") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

fn encode_finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop | FinishReason::Other => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::ContentFilter => "content_filter",
    }
}

struct RawChatUsage {
    prompt_tokens: u64,
    output_tokens: u64,
    total_tokens: Option<u64>,
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    total_prompt_includes_cache: bool,
}

fn parse_usage_raw(v: Option<&Value>) -> Option<RawChatUsage> {
    let u = v?;
    let prompt_tokens = get_u64_any(u, &["prompt_tokens", "input_tokens"]).unwrap_or(0);
    let output_tokens = get_u64_any(u, &["completion_tokens", "output_tokens"]).unwrap_or(0);
    let total_tokens = u.get("total_tokens").and_then(Value::as_u64);
    let mut cached_tokens = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| u.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
        .or_else(|| u.get("cached_tokens").and_then(Value::as_u64))
        .or_else(|| u.get("num_cached_tokens").and_then(Value::as_u64));
    let mut cache_write_tokens = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64);

    // 某些 Anthropic 中转在 Chat 格式下仍沿用 Anthropic 缓存字段名
    let mut total_prompt_includes_cache = true;
    if cached_tokens.is_none() && cache_write_tokens.is_none() {
        let cr = u.get("cache_read_input_tokens").and_then(Value::as_u64);
        let cw = u.get("cache_creation_input_tokens").and_then(Value::as_u64);
        if cr.is_some() || cw.is_some() {
            cached_tokens = cr;
            cache_write_tokens = cw;
            total_prompt_includes_cache =
                prompt_tokens >= cr.unwrap_or(0).saturating_add(cw.unwrap_or(0));
        }
    }

    let reasoning_tokens = u
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| u.get("reasoning_tokens").and_then(Value::as_u64));

    if prompt_tokens == 0
        && output_tokens == 0
        && total_tokens.is_none()
        && cached_tokens.is_none()
        && cache_write_tokens.is_none()
        && reasoning_tokens.is_none()
    {
        return None;
    }
    Some(RawChatUsage {
        prompt_tokens,
        output_tokens,
        total_tokens,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
        total_prompt_includes_cache,
    })
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(raw) = parse_usage_raw(v) else {
        return CanonicalUsage::default();
    };
    if raw.total_prompt_includes_cache {
        CanonicalUsage::from_total_prompt(
            raw.prompt_tokens,
            raw.output_tokens,
            raw.total_tokens,
            raw.cached_tokens,
            raw.cache_write_tokens,
            raw.reasoning_tokens,
        )
    } else {
        CanonicalUsage {
            input_tokens: raw.prompt_tokens,
            output_tokens: raw.output_tokens,
            total_tokens: raw.total_tokens,
            cached_tokens: raw.cached_tokens,
            cache_write_tokens: raw.cache_write_tokens,
            reasoning_tokens: raw.reasoning_tokens,
        }
    }
}

fn encode_usage(u: CanonicalUsage) -> Value {
    let mut obj = json!({
        "prompt_tokens": u.prompt_tokens(),
        "completion_tokens": u.output_tokens,
        "total_tokens": u.total(),
    });
    if u.cached_tokens.is_some() || u.cache_write_tokens.is_some() {
        let mut details = Map::new();
        if let Some(c) = u.cached_tokens {
            details.insert("cached_tokens".into(), json!(c));
        }
        if let Some(w) = u.cache_write_tokens {
            details.insert("cache_write_tokens".into(), json!(w));
        }
        obj["prompt_tokens_details"] = Value::Object(details);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["completion_tokens_details"] = json!({"reasoning_tokens": r});
    }
    obj
}

#[derive(Debug)]
struct ActiveChatTool {
    wire_index: usize,
    out_index: usize,
    id: String,
    id_synthesized: bool,
    whole: JsonWholeTracker,
    is_complete: bool,
}

#[derive(Debug)]
struct HeldChatTool {
    wire_index: usize,
    id: String,
    name: String,
    thought_signature: Option<String>,
    args: String,
}

/// OpenAI Chat Completions 增量 SSE 解码器（支持交错并行工具调用缓冲、流内错误识别与前导 `<think>` 标签切分）。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    started: bool,
    finished: bool,
    had_tool: bool,
    active_tool: Option<ActiveChatTool>,
    held_tools: Vec<HeldChatTool>,
    next_out_tool_index: usize,
    pending_finish: Option<FinishReason>,
    usage_tracker: PromptUsageTracker,
    last_usage: Option<CanonicalUsage>,
    // 前导 <think> / <thought> / <thinking> 增量切分状态
    lead_buf: String,
    in_thought_tag: bool,
    thought_close_tag: &'static str,
    thought_code_tracker: MdCodeTracker,
    past_lead: bool,
    trim_after_thought: bool,
}

impl StreamDecoder {
    fn feed_text(&mut self, s: &str, events: &mut Vec<CanonicalStreamEvent>) {
        let mut piece = s.to_string();
        if !self.past_lead && !self.in_thought_tag {
            self.lead_buf.push_str(&piece);
            let trimmed = self.lead_buf.trim_start_matches([' ', '\t', '\r', '\n']);
            let tags = [
                ("<think>", "</think>"),
                ("<thought>", "</thought>"),
                ("<thinking>", "</thinking>"),
            ];
            if tags
                .iter()
                .any(|(open, _)| trimmed.len() < open.len() && open.starts_with(trimmed))
            {
                return;
            }
            if let Some(&(open, close)) = tags.iter().find(|(open, _)| trimmed.starts_with(open)) {
                piece = trimmed[open.len()..].to_string();
                self.lead_buf.clear();
                self.in_thought_tag = true;
                self.thought_close_tag = close;
                self.thought_code_tracker = MdCodeTracker::default();
            } else {
                self.past_lead = true;
                let flushed = std::mem::take(&mut self.lead_buf);
                if !flushed.is_empty() {
                    events.push(CanonicalStreamEvent::TextDelta(flushed));
                }
                return;
            }
        }
        if self.in_thought_tag {
            let combined = if self.lead_buf.is_empty() {
                piece
            } else {
                let mut tmp = std::mem::take(&mut self.lead_buf);
                tmp.push_str(&piece);
                tmp
            };
            let (found, hold) = self.thought_code_tracker.find_outside_code(
                &combined,
                self.thought_close_tag,
                false,
            );
            if let Some(pos) = found {
                if pos > 0 {
                    events.push(CanonicalStreamEvent::ThinkingDelta(
                        combined[..pos].to_string(),
                    ));
                }
                self.in_thought_tag = false;
                self.past_lead = true;
                self.trim_after_thought = true;
                piece = combined[pos + self.thought_close_tag.len()..].to_string();
            } else {
                // 仅保留尾部可能跨块闭合的反引号序列或标签前缀，其余已推进状态机的文本立即作为 ThinkingDelta 刷出
                let split = combined.len().saturating_sub(hold);
                if split > 0 {
                    events.push(CanonicalStreamEvent::ThinkingDelta(
                        combined[..split].to_string(),
                    ));
                }
                self.lead_buf = combined[split..].to_string();
                return;
            }
        }
        if self.trim_after_thought {
            let trimmed = piece.trim_start_matches(['\r', '\n']);
            if !trimmed.is_empty() {
                self.trim_after_thought = false;
            }
            piece = trimmed.to_string();
        }
        if !piece.is_empty() {
            events.push(CanonicalStreamEvent::TextDelta(piece));
        }
    }

    fn flush_lead_text(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        if !self.lead_buf.is_empty() {
            let leftover = std::mem::take(&mut self.lead_buf);
            if self.in_thought_tag {
                events.push(CanonicalStreamEvent::ThinkingDelta(leftover));
            } else {
                events.push(CanonicalStreamEvent::TextDelta(leftover));
            }
        }
        self.in_thought_tag = false;
        self.past_lead = true;
    }

    fn flush_all_tools(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        if let Some(active) = self.active_tool.take() {
            events.push(CanonicalStreamEvent::ToolCallEnd {
                index: active.out_index,
            });
        }
        if self.held_tools.is_empty() {
            return;
        }
        self.held_tools.sort_by_key(|h| h.wire_index);
        let held = std::mem::take(&mut self.held_tools);
        for h in held {
            let out_idx = self.next_out_tool_index;
            self.next_out_tool_index += 1;
            events.push(CanonicalStreamEvent::ToolCallStart {
                index: out_idx,
                id: if h.id.is_empty() {
                    format!("call_{out_idx}")
                } else {
                    h.id
                },
                name: h.name,
                thought_signature: h.thought_signature,
            });
            if !h.args.is_empty() {
                events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                    index: out_idx,
                    arguments_delta: h.args,
                });
            }
            events.push(CanonicalStreamEvent::ToolCallEnd { index: out_idx });
        }
    }

    fn handle_tool_delta(
        &mut self,
        wire_index: usize,
        tc: &Value,
        events: &mut Vec<CanonicalStreamEvent>,
    ) {
        let tc_id = tc.get("id").and_then(Value::as_str).unwrap_or_default();
        let func = tc.get("function").unwrap_or(&Value::Null);
        let name = func.get("name").and_then(Value::as_str).unwrap_or_default();
        let args = func
            .get("arguments")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let thought_sig = extract_google_thought_signature(tc);

        // 忽略无任何有效载荷的尾部空 tool_calls 碎片，避免伪造幽灵工具
        if tc_id.is_empty() && name.is_empty() && args.is_empty() && thought_sig.is_none() {
            return;
        }
        self.had_tool = true;

        // 1. 优先匹配当前活跃流式工具调用（防止无 index / 固定 index:0 时被 held_tools 劫持续片）
        if let Some(active) = self.active_tool.as_mut() {
            let is_new_id = !tc_id.is_empty() && !active.id_synthesized && tc_id != active.id;
            if active.wire_index == wire_index && !is_new_id {
                if active.id_synthesized && !tc_id.is_empty() {
                    active.id = tc_id.to_string();
                    active.id_synthesized = false;
                }
                if !args.is_empty() {
                    active.is_complete = active.whole.feed(args);
                    events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                        index: active.out_index,
                        arguments_delta: args.to_string(),
                    });
                }
                return;
            }
        }

        // 2. 匹配已缓冲的交错工具调用（从后往前找同 wire_index，补收后到达的 id / name / thought_signature）
        for h in self.held_tools.iter_mut().rev() {
            if h.wire_index == wire_index {
                let is_new_id = !tc_id.is_empty() && !h.id.is_empty() && tc_id != h.id;
                if !is_new_id {
                    if h.id.is_empty() && !tc_id.is_empty() {
                        h.id = tc_id.to_string();
                    }
                    if !name.is_empty() {
                        if h.name.is_empty() {
                            h.name = name.to_string();
                        } else if name != h.name {
                            h.name.push_str(name);
                        }
                    }
                    if h.thought_signature.is_none() && thought_sig.is_some() {
                        h.thought_signature = thought_sig;
                    }
                    if !args.is_empty() {
                        h.args.push_str(args);
                    }
                    return;
                }
                break;
            }
        }

        // 3. 若当前活跃工具 JSON 尚未完整或已有缓冲，新工具入缓冲等待
        if let Some(active) = self.active_tool.as_ref() {
            if !active.is_complete || !self.held_tools.is_empty() {
                self.held_tools.push(HeldChatTool {
                    wire_index,
                    id: tc_id.to_string(),
                    name: name.to_string(),
                    thought_signature: thought_sig,
                    args: args.to_string(),
                });
                return;
            }
            let prev_out = active.out_index;
            self.active_tool = None;
            events.push(CanonicalStreamEvent::ToolCallEnd { index: prev_out });
        }

        let out_index = self.next_out_tool_index;
        self.next_out_tool_index += 1;
        let id_synthesized = tc_id.is_empty();
        let id = if id_synthesized {
            format!("call_{out_index}")
        } else {
            tc_id.to_string()
        };
        let mut whole = JsonWholeTracker::default();
        let is_complete = if !args.is_empty() {
            whole.feed(args)
        } else {
            false
        };
        events.push(CanonicalStreamEvent::ToolCallStart {
            index: out_index,
            id: id.clone(),
            name: name.to_string(),
            thought_signature: thought_sig,
        });
        if !args.is_empty() {
            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                index: out_index,
                arguments_delta: args.to_string(),
            });
        }
        self.active_tool = Some(ActiveChatTool {
            wire_index,
            out_index,
            id,
            id_synthesized,
            whole,
            is_complete,
        });
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        let data = frame.data.trim();
        if data.is_empty() {
            return Vec::new();
        }
        if data == "[DONE]" {
            return self.finish();
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        let mut events = Vec::new();

        // 识别流中内嵌或裸 JSON 错误对象
        if let Some(err_obj) = v.get("error").filter(|e| !e.is_null()) {
            self.flush_lead_text(&mut events);
            self.flush_all_tools(&mut events);
            self.finished = true;
            let error_type = get_non_empty_str_val(err_obj, &["type", "code"])
                .unwrap_or("api_error")
                .to_string();
            let message = get_non_empty_str_val(err_obj, &["message"])
                .or_else(|| err_obj.as_str())
                .unwrap_or("upstream error")
                .to_string();
            events.push(CanonicalStreamEvent::Error {
                error_type,
                message,
            });
            return events;
        }

        if !self.started {
            self.started = true;
            events.push(CanonicalStreamEvent::Start {
                id: get_non_empty_str_val(&v, &["id"]).map(str::to_string),
                model: get_non_empty_str_val(&v, &["model"]).map(str::to_string),
            });
        }
        if let Some(raw) = parse_usage_raw(v.get("usage").filter(|u| !u.is_null())) {
            let prompt_total = if raw.total_prompt_includes_cache {
                raw.prompt_tokens
            } else {
                raw.prompt_tokens
                    .saturating_add(raw.cached_tokens.unwrap_or(0))
                    .saturating_add(raw.cache_write_tokens.unwrap_or(0))
            };
            let u = self.usage_tracker.fit(
                prompt_total,
                raw.output_tokens,
                raw.total_tokens,
                raw.cached_tokens,
                raw.cache_write_tokens,
                raw.reasoning_tokens,
            );
            if !u.is_empty() {
                self.last_usage = Some(u);
                events.push(CanonicalStreamEvent::Usage(u));
            }
        }
        if let Some(choice) = select_primary_choice(&v) {
            if let Some(delta) = choice.get("delta") {
                if let Some(r) = get_non_empty_str_val(
                    delta,
                    &["reasoning_content", "reasoning", "reasoning_text"],
                ) {
                    if !self.in_thought_tag {
                        self.flush_lead_text(&mut events);
                    }
                    events.push(CanonicalStreamEvent::ThinkingDelta(r.to_string()));
                }
                let is_google_thought = delta
                    .get("extra_content")
                    .and_then(|e| e.get("google"))
                    .and_then(|g| g.get("thought"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                match delta.get("content") {
                    Some(Value::String(c)) if !c.is_empty() => {
                        if is_google_thought {
                            self.flush_lead_text(&mut events);
                            events.push(CanonicalStreamEvent::ThinkingDelta(c.clone()));
                        } else {
                            self.feed_text(c, &mut events);
                        }
                    }
                    Some(Value::Array(arr)) => {
                        for item in arr {
                            let ty = item.get("type").and_then(Value::as_str).unwrap_or("text");
                            match ty {
                                "thinking" => {
                                    if let Some(t) =
                                        get_non_empty_str_val(item, &["thinking", "text"])
                                    {
                                        self.flush_lead_text(&mut events);
                                        events.push(CanonicalStreamEvent::ThinkingDelta(
                                            t.to_string(),
                                        ));
                                    }
                                }
                                _ => {
                                    if let Some(t) = item.get("text").and_then(Value::as_str)
                                        && !t.is_empty()
                                    {
                                        self.feed_text(t, &mut events);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(refusal) = delta
                    .get("refusal")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    // refusal 直接作为文本输出，避免误入 <think> 缓冲
                    self.flush_lead_text(&mut events);
                    events.push(CanonicalStreamEvent::TextDelta(refusal.to_string()));
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                    if !tcs.is_empty() {
                        self.flush_lead_text(&mut events);
                    }
                    for (pos, tc) in tcs.iter().enumerate() {
                        let idx = tc
                            .get("index")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize)
                            .unwrap_or(pos);
                        self.handle_tool_delta(idx, tc, &mut events);
                    }
                }
            }
            if let Some(fr) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.flush_lead_text(&mut events);
                self.flush_all_tools(&mut events);
                let mut parsed = parse_finish_reason(Some(fr));
                if self.had_tool && parsed == FinishReason::Stop {
                    parsed = FinishReason::ToolCalls;
                }
                // 延迟到尾部 usage 块或 [DONE] 再发 Finish，确保 stream_options.include_usage 不丢失
                self.pending_finish = Some(parsed);
            }
        }
        events
    }

    pub fn finish(&mut self) -> Vec<CanonicalStreamEvent> {
        let mut events = Vec::new();
        self.flush_lead_text(&mut events);
        self.flush_all_tools(&mut events);
        if !self.finished {
            self.finished = true;
            let mut reason = self.pending_finish.take().unwrap_or(FinishReason::Stop);
            if self.had_tool && reason == FinishReason::Stop {
                reason = FinishReason::ToolCalls;
            }
            events.push(CanonicalStreamEvent::Finish {
                reason,
                usage: self.last_usage,
            });
        }
        events
    }
}

/// OpenAI Chat Completions 增量 SSE 编码器。
pub struct StreamEncoder {
    id: String,
    model: String,
    sent_role: bool,
    had_tool: bool,
    finished: bool,
    tool_sent_args: BTreeMap<usize, bool>,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: ensure_id_prefix(&meta.response_id, "chatcmpl-", "chatcmpl-zenpie"),
            model: meta.inbound_model,
            sent_role: false,
            had_tool: false,
            finished: false,
            tool_sent_args: BTreeMap::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn flush_argless_tools(&mut self, out: &mut Vec<Vec<u8>>) {
        let open: Vec<usize> = self
            .tool_sent_args
            .iter()
            .filter_map(|(&idx, &sent)| (!sent).then_some(idx))
            .collect();
        for idx in open {
            self.tool_sent_args.insert(idx, true);
            out.push(self.chunk_json(
                json!({
                    "tool_calls": [{
                        "index": idx,
                        "function": {"arguments": "{}"},
                    }]
                }),
                None,
            ));
        }
    }

    fn chunk_json(&self, delta: Value, finish_reason: Option<&str>) -> Vec<u8> {
        let payload = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": 0,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }],
        });
        format_sse(None, &payload.to_string())
    }

    fn ensure_role(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.sent_role {
            self.sent_role = true;
            out.push(self.chunk_json(json!({"role": "assistant", "content": ""}), None));
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                if !self.sent_role {
                    if let Some(i) = id.filter(|s| !s.is_empty()) {
                        self.id = ensure_id_prefix(&i, "chatcmpl-", &self.id);
                    }
                    if self.model.is_empty()
                        && let Some(m) = model
                    {
                        self.model = m;
                    }
                }
                self.ensure_role(&mut out);
            }
            CanonicalStreamEvent::TextDelta(t) => {
                if !t.is_empty() {
                    self.ensure_role(&mut out);
                    out.push(self.chunk_json(json!({"content": t}), None));
                }
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if !t.is_empty() {
                    self.ensure_role(&mut out);
                    out.push(self.chunk_json(json!({"reasoning_content": t}), None));
                }
            }
            CanonicalStreamEvent::ThinkingSignatureDelta { .. } => {}
            CanonicalStreamEvent::ToolCallStart {
                index,
                id,
                name,
                thought_signature,
            } => {
                self.had_tool = true;
                self.tool_sent_args.insert(index, false);
                self.ensure_role(&mut out);
                let mut tc = json!({
                    "index": index,
                    "id": bound_chat_call_id(&id),
                    "type": "function",
                    "function": {"name": name, "arguments": ""},
                });
                if let Some(sig) = thought_signature.filter(|s| !s.is_empty()) {
                    tc["extra_content"] = json!({"google": {"thought_signature": sig}});
                }
                out.push(self.chunk_json(json!({"tool_calls": [tc]}), None));
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if !arguments_delta.is_empty() {
                    self.tool_sent_args.insert(index, true);
                    self.ensure_role(&mut out);
                    out.push(self.chunk_json(
                        json!({
                            "tool_calls": [{
                                "index": index,
                                "function": {"arguments": arguments_delta},
                            }]
                        }),
                        None,
                    ));
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                if self.tool_sent_args.remove(&index) == Some(false) {
                    self.ensure_role(&mut out);
                    out.push(self.chunk_json(
                        json!({
                            "tool_calls": [{
                                "index": index,
                                "function": {"arguments": "{}"},
                            }]
                        }),
                        None,
                    ));
                }
            }
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                self.finished = true;
                self.ensure_role(&mut out);
                self.flush_argless_tools(&mut out);
                let final_reason = if self.had_tool && reason == FinishReason::Stop {
                    FinishReason::ToolCalls
                } else {
                    reason
                };
                out.push(self.chunk_json(json!({}), Some(encode_finish_reason(final_reason))));
                if !self.usage.is_empty() {
                    let u_chunk = json!({
                        "id": self.id,
                        "object": "chat.completion.chunk",
                        "created": 0,
                        "model": self.model,
                        "choices": [],
                        "usage": encode_usage(self.usage),
                    });
                    out.push(format_sse(None, &u_chunk.to_string()));
                }
                out.push(format_sse(None, "[DONE]"));
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                let payload = json!({"error": {"type": error_type, "message": message}});
                out.push(format_sse(None, &payload.to_string()));
                out.push(format_sse(None, "[DONE]"));
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        self.encode_event(CanonicalStreamEvent::Finish {
            reason: if self.had_tool {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            },
            usage: None,
        })
    }
}
