use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponseFormat, CanonicalThinking,
    CanonicalTool, CanonicalToolChoice, CanonicalUserLocation, CanonicalWebSearch, FileSource,
    ImageSource, ProtocolKind, Role, WarningSink, WebSearchQuirks, get_non_empty_str_val,
    get_u64_any, is_foreign_signature_envelope, parse_arguments_object, parse_data_url,
    unwrap_foreign_signature,
};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use zenpie_plugin::PluginError;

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
                    let mut unwrapped_anth_sig: Option<String> = None;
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
                            let raw_sig = extract_google_thought_signature(tc);
                            let thought_signature = match raw_sig.as_deref() {
                                Some(s) if is_foreign_signature_envelope(s) => {
                                    match unwrap_foreign_signature(s) {
                                        Some((ProtocolKind::Anthropic, anth_sig)) => {
                                            if unwrapped_anth_sig.is_none() {
                                                unwrapped_anth_sig = Some(anth_sig);
                                            }
                                            None
                                        }
                                        Some((ProtocolKind::Gemini, gem_sig)) => Some(gem_sig),
                                        _ => None,
                                    }
                                }
                                other => other.map(str::to_string),
                            };
                            parts.push(CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature,
                            });
                        }
                    }
                    if let Some(raw_sig) = unwrapped_anth_sig {
                        if let Some(CanonicalPart::Thinking {
                            signature,
                            signature_protocol,
                            ..
                        }) = parts.iter_mut().find(|p| {
                            matches!(
                                p,
                                CanonicalPart::Thinking {
                                    signature: None,
                                    sealed: None,
                                    ..
                                }
                            )
                        }) {
                            *signature = Some(raw_sig);
                            *signature_protocol = Some(ProtocolKind::Anthropic);
                        } else {
                            parts.insert(
                                0,
                                CanonicalPart::Thinking {
                                    text: String::new(),
                                    signature: Some(raw_sig),
                                    signature_protocol: Some(ProtocolKind::Anthropic),
                                    sealed: None,
                                },
                            );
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
    let mut web_search: Option<CanonicalWebSearch> = None;
    if let Some(wso) = obj.get("web_search_options").and_then(Value::as_object) {
        web_search = Some(CanonicalWebSearch {
            raw_version: Some("web_search_options".into()),
            max_uses: None,
            allowed_domains: Vec::new(),
            blocked_domains: Vec::new(),
            search_context_size: wso
                .get("search_context_size")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            external_web_access: None,
            user_location: wso
                .get("user_location")
                .and_then(CanonicalUserLocation::from_json),
        });
    }
    if web_search.is_none()
        && let Some(plugins) = obj.get("plugins").and_then(Value::as_array)
        && plugins
            .iter()
            .any(|p| p.get("id").and_then(Value::as_str) == Some("web"))
    {
        web_search = Some(CanonicalWebSearch {
            raw_version: Some("openrouter_web".into()),
            ..CanonicalWebSearch::default()
        });
    }
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
            if (ty == "web_search" || ty.starts_with("web_search_")) && t.get("function").is_none()
            {
                web_search = Some(CanonicalWebSearch {
                    raw_version: Some(ty.to_string()),
                    ..CanonicalWebSearch::default()
                });
                continue;
            }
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
        web_search,
        web_search_quirks: WebSearchQuirks::default(),
    })
}

fn decode_chat_thinking(obj: &Map<String, Value>) -> Option<CanonicalThinking> {
    if let Some(raw) = obj.get("reasoning_effort").and_then(Value::as_str) {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("off") {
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
            if raw.trim().eq_ignore_ascii_case("none") || raw.trim().eq_ignore_ascii_case("off") {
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

    // Qwen / DashScope: 顶层或 extra_body / chat_template_kwargs 中的 enable_thinking + thinking_budget
    let enable_thinking = obj
        .get("enable_thinking")
        .and_then(Value::as_bool)
        .or_else(|| {
            obj.get("extra_body")
                .and_then(|eb| eb.get("enable_thinking"))
                .and_then(Value::as_bool)
        })
        .or_else(|| {
            obj.get("chat_template_kwargs")
                .and_then(|kw| kw.get("enable_thinking"))
                .and_then(Value::as_bool)
        });
    let qwen_budget = obj
        .get("thinking_budget")
        .and_then(Value::as_u64)
        .or_else(|| {
            obj.get("extra_body")
                .and_then(|eb| eb.get("thinking_budget"))
                .and_then(Value::as_u64)
        });
    if let Some(enabled) = enable_thinking {
        if !enabled {
            return Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            });
        }
        let budget = qwen_budget.filter(|&b| b > 0);
        let effort = budget.map(|b| CanonicalThinking::effort_for_budget(b).to_string());
        return Some(CanonicalThinking {
            enabled: true,
            budget_tokens: budget,
            effort,
        });
    }
    if let Some(b) = qwen_budget {
        return Some(if b == 0 {
            CanonicalThinking {
                enabled: false,
                budget_tokens: Some(0),
                effort: None,
            }
        } else {
            CanonicalThinking {
                enabled: true,
                budget_tokens: Some(b),
                effort: Some(CanonicalThinking::effort_for_budget(b).to_string()),
            }
        });
    }

    // Google AI Studio `/v1beta/openai`: extra_body.google.thinking_config（兼容顶层 google.thinking_config）
    let google_tc = obj
        .get("extra_body")
        .and_then(|eb| eb.get("google"))
        .or_else(|| obj.get("google"))
        .and_then(|g| g.get("thinking_config").or_else(|| g.get("thinkingConfig")));
    if let Some(tc) = google_tc.filter(|v| v.is_object()) {
        let raw_level = get_non_empty_str_val(tc, &["thinking_level", "thinkingLevel"]);
        let level_is_off = raw_level.is_some_and(|l| l.trim().eq_ignore_ascii_case("none"));
        let level = raw_level.and_then(CanonicalThinking::normalize_effort);
        let raw_budget = tc
            .get("thinking_budget")
            .or_else(|| tc.get("thinkingBudget"))
            .and_then(Value::as_i64);
        let include = tc
            .get("include_thoughts")
            .or_else(|| tc.get("includeThoughts"))
            .and_then(Value::as_bool);
        if include == Some(false) || level_is_off {
            return Some(CanonicalThinking {
                enabled: false,
                budget_tokens: raw_budget.filter(|&b| b >= 0).map(|b| b as u64),
                effort: None,
            });
        }
        return match (level, raw_budget, include) {
            (Some(lv), _, _) => Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some(lv),
            }),
            (None, Some(0), _) => Some(CanonicalThinking {
                enabled: false,
                budget_tokens: Some(0),
                effort: None,
            }),
            (None, Some(b), _) if b < 0 => Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("medium".into()),
            }),
            (None, Some(b), _) => {
                let bu = b as u64;
                Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: Some(bu),
                    effort: Some(CanonicalThinking::effort_for_budget(bu).to_string()),
                })
            }
            (None, None, Some(true)) => Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: None,
            }),
            (None, None, _) => None,
        };
    }

    None
}

pub(super) fn extract_google_thought_signature(tc: &Value) -> Option<String> {
    tc.get("extra_content")
        .and_then(|ec| ec.get("google"))
        .and_then(|g| g.get("thought_signature"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) fn extract_message_reasoning(msg: &Value) -> Option<String> {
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

pub(super) fn extract_text_content(val: Option<&Value>) -> String {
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

pub(super) fn decode_content_parts(val: Option<&Value>, out: &mut Vec<CanonicalPart>) {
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
