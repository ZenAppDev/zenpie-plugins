use super::qualify_tool_name;
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponseFormat, CanonicalThinking,
    CanonicalTool, CanonicalToolChoice, CanonicalUserLocation, CanonicalWebSearch, FileSource,
    ImageSource, ProtocolKind, ResponsesToolShape, Role, SealedThinking, WarningSink,
    WebSearchQuirks, arguments_to_string, get_non_empty_str_val, is_foreign_signature_envelope,
    merge_consecutive_turns, parse_arguments_object, parse_data_url, unwrap_foreign_signature,
};
use crate::web_search::{is_responses_web_search_type, parse_string_list};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use zenpie_plugin::PluginError;

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body.as_object().ok_or_else(|| {
        PluginError::invalid_input("openai_responses request must be a JSON object")
    })?;

    for key in ["previous_response_id", "store", "background", "include"] {
        if let Some(v) = obj.get(key)
            && !v.is_null()
            && v != &json!(false)
        {
            if key == "include"
                && let Some(arr) = v.as_array()
                && arr
                    .iter()
                    .all(|x| x.as_str() == Some("reasoning.encrypted_content"))
            {
                continue;
            }
            warnings.warn_or_reject(
                &format!("dropped:{key}"),
                &format!("openai_responses `{key}` cannot be mapped losslessly"),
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
    if let Some(instr) = obj
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        system.push(instr.to_string());
    }

    let mut messages = Vec::new();
    let mut replied = false;
    match obj.get("input") {
        Some(Value::String(s)) => {
            if !s.is_empty() {
                messages.push(CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text(s.clone())],
                });
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                let ty = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("message");
                let role_str = item.get("role").and_then(Value::as_str).unwrap_or("user");
                if matches!(role_str, "assistant" | "user") && !matches!(ty, "system" | "developer")
                    || ty.starts_with("function_call")
                    || ty.starts_with("custom_tool_call")
                    || ty == "reasoning"
                {
                    replied = true;
                }
                match ty {
                    "function_call" => {
                        let id = get_non_empty_str_val(item, &["call_id", "id"])
                            .unwrap_or("call_0")
                            .to_string();
                        let name = qualify_tool_name(item);
                        let arguments =
                            parse_arguments_object(item.get("arguments").unwrap_or(&Value::Null));
                        messages.push(CanonicalMessage {
                            role: Role::Assistant,
                            parts: vec![CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature: None,
                            }],
                        });
                    }
                    "custom_tool_call" => {
                        let id = get_non_empty_str_val(item, &["call_id", "id"])
                            .unwrap_or("call_0")
                            .to_string();
                        let name = qualify_tool_name(item);
                        let arguments = match item.get("input") {
                            Some(Value::String(s)) => json!({"input": s}),
                            Some(v) => parse_arguments_object(v),
                            None => json!({}),
                        };
                        messages.push(CanonicalMessage {
                            role: Role::Assistant,
                            parts: vec![CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature: None,
                            }],
                        });
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let (content, images) = decode_tool_output(item.get("output"));
                        if call_id.is_empty() {
                            // 独立通知项（无 call_id）保留文本/图片为用户消息，避免下游因空 call_id 拒收
                            let mut parts = Vec::new();
                            if !content.is_empty() {
                                parts.push(CanonicalPart::Text(content));
                            }
                            for im in images {
                                parts.push(CanonicalPart::Image(im));
                            }
                            if !parts.is_empty() {
                                messages.push(CanonicalMessage {
                                    role: Role::User,
                                    parts,
                                });
                            }
                        } else {
                            messages.push(CanonicalMessage {
                                role: Role::Tool,
                                parts: vec![CanonicalPart::ToolResult {
                                    call_id,
                                    name: None,
                                    content,
                                    images,
                                    is_error: false,
                                }],
                            });
                        }
                    }
                    "reasoning" => {
                        let text = extract_reasoning_text(item);
                        let has_plain_content = item
                            .get("content")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty());
                        let enc = item
                            .get("encrypted_content")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty());
                        let (signature, signature_protocol, sealed) = match enc {
                            Some(enc_str) => {
                                if let Some((proto, decoded)) = unwrap_foreign_signature(enc_str) {
                                    (Some(decoded), Some(proto), None)
                                } else if is_foreign_signature_envelope(enc_str) {
                                    (None, None, None)
                                } else {
                                    // OpenAI 官方 `/v1/responses` 仅接受 `content` 为空的原生加密 reasoning 项；
                                    // 若第三方 Responses 端点写入了非空 `content` (`reasoning_text`)，不将其作为原样 Sealed 回放，防 OpenAI 400
                                    let sealed = (!has_plain_content).then(|| SealedThinking {
                                        protocol: ProtocolKind::OpenAiResponses,
                                        raw: item.clone(),
                                    });
                                    (None, None, sealed)
                                }
                            }
                            None => (None, None, None),
                        };
                        if !text.is_empty() || signature.is_some() || sealed.is_some() {
                            messages.push(CanonicalMessage {
                                role: Role::Assistant,
                                parts: vec![CanonicalPart::Thinking {
                                    text,
                                    signature,
                                    signature_protocol,
                                    sealed,
                                }],
                            });
                        }
                    }
                    "input_file" => {
                        if let Some(file) = decode_input_file(item) {
                            messages.push(CanonicalMessage {
                                role: Role::User,
                                parts: vec![CanonicalPart::File(file)],
                            });
                        }
                    }
                    "web_search_call" => {
                        // Responses 服务端搜索调用不转成客户端 function_call，防止跨协议桥接产生未配对 tool_calls
                    }
                    _ => {
                        let role_str = item.get("role").and_then(Value::as_str).unwrap_or("user");
                        match role_str {
                            "system" | "developer" => {
                                let t = extract_item_text(item.get("content"));
                                if !t.is_empty() {
                                    if replied {
                                        // 对话中段插入的 developer/system 留在原位，避免改写顶层 system 击穿 Prompt Cache
                                        messages.push(CanonicalMessage {
                                            role: Role::User,
                                            parts: vec![CanonicalPart::Text(format!(
                                                "<system-reminder>\n{t}\n</system-reminder>"
                                            ))],
                                        });
                                    } else {
                                        system.push(t);
                                    }
                                }
                            }
                            "assistant" => {
                                let mut parts = Vec::new();
                                decode_item_content(item.get("content"), &mut parts);
                                if !parts.is_empty() {
                                    messages.push(CanonicalMessage {
                                        role: Role::Assistant,
                                        parts,
                                    });
                                }
                            }
                            _ => {
                                let mut parts = Vec::new();
                                decode_item_content(item.get("content"), &mut parts);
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
            }
        }
        _ => {}
    }

    // 合并 Responses 拆碎的连续同角色（尤其是 assistant: reasoning + message + function_call*）
    let messages = merge_consecutive_turns(messages);

    let mut tools = Vec::new();
    let mut web_search: Option<CanonicalWebSearch> = None;
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
            match ty {
                "function" => {
                    if let Some(tool) = decode_function_tool(t, None) {
                        tools.push(tool);
                    }
                }
                "custom" => {
                    if let Some(tool) = decode_custom_tool(t, None) {
                        tools.push(tool);
                    }
                }
                "namespace" => {
                    let ns = t.get("name").and_then(Value::as_str).unwrap_or_default();
                    let ns_opt = (!ns.is_empty()).then_some(ns);
                    if let Some(nested) = t.get("tools").and_then(Value::as_array) {
                        for nt in nested {
                            match nt.get("type").and_then(Value::as_str).unwrap_or("function") {
                                "function" => {
                                    if let Some(tool) = decode_function_tool(nt, ns_opt) {
                                        tools.push(tool);
                                    }
                                }
                                "custom" => {
                                    if let Some(tool) = decode_custom_tool(nt, ns_opt) {
                                        tools.push(tool);
                                    }
                                }
                                other if is_responses_web_search_type(other) => {
                                    web_search = Some(decode_responses_web_search(nt, other));
                                }
                                other => {
                                    warnings.warn_or_reject(
                                        &format!("dropped:hosted_tool:{other}"),
                                        &format!(
                                            "openai_responses built-in tool `{other}` is not portable"
                                        ),
                                    )?;
                                }
                            }
                        }
                    }
                }
                other if is_responses_web_search_type(other) => {
                    web_search = Some(decode_responses_web_search(t, other));
                }
                _ => {
                    warnings.warn_or_reject(
                        &format!("dropped:hosted_tool:{ty}"),
                        &format!("openai_responses built-in tool `{ty}` is not portable"),
                    )?;
                }
            }
        }
    }

    let mut tool_choice = None;
    if let Some(tc) = obj.get("tool_choice") {
        match tc {
            Value::String(s) => {
                tool_choice = match s.as_str() {
                    "auto" => Some(CanonicalToolChoice::Auto),
                    "none" => Some(CanonicalToolChoice::None),
                    "required" => Some(CanonicalToolChoice::Required),
                    _ => None,
                };
            }
            Value::Object(m) => {
                let ty = m.get("type").and_then(Value::as_str).unwrap_or("");
                if ty == "allowed_tools" {
                    let mode = m.get("mode").and_then(Value::as_str).unwrap_or("auto");
                    tool_choice = match mode {
                        "required" => Some(CanonicalToolChoice::Required),
                        _ => Some(CanonicalToolChoice::Auto),
                    };
                    if let Some(allowed_arr) = m.get("tools").and_then(Value::as_array) {
                        let mut allowed = BTreeSet::new();
                        for at in allowed_arr {
                            if let Some(name) = at.get("name").and_then(Value::as_str) {
                                let full = match at
                                    .get("namespace")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    Some(ns) => format!("{ns}__{name}"),
                                    None => name.to_string(),
                                };
                                allowed.insert(full);
                            }
                        }
                        if !allowed_arr.is_empty() {
                            tools.retain(|t| allowed.contains(&t.name));
                        }
                    }
                } else if (ty.is_empty() || ty == "function")
                    && let Some(n) = m.get("name").and_then(Value::as_str)
                    && !n.is_empty()
                {
                    let full = match m
                        .get("namespace")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        Some(ns) => format!("{ns}__{n}"),
                        None => n.to_string(),
                    };
                    tool_choice = Some(CanonicalToolChoice::Named(full));
                }
            }
            _ => {}
        }
    }

    let parallel_tool_calls = obj.get("parallel_tool_calls").and_then(Value::as_bool);
    let max_tokens = obj.get("max_output_tokens").and_then(Value::as_u64);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);

    let thinking = obj.get("reasoning").and_then(|r| {
        let rm = r.as_object()?;
        let raw_effort = rm
            .get("effort")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        let has_summary = rm
            .get("summary")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if raw_effort.is_none() && !has_summary {
            return None;
        }
        let is_off = raw_effort.is_some_and(|e| {
            let trimmed = e.trim();
            trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("off")
        });
        let effort = raw_effort.and_then(CanonicalThinking::normalize_effort);
        Some(CanonicalThinking {
            enabled: !is_off,
            budget_tokens: None,
            effort,
        })
    });

    let response_format = obj.get("text").and_then(|t| t.get("format")).and_then(|f| {
        let ty = f.get("type").and_then(Value::as_str)?;
        match ty {
            "text" => Some(CanonicalResponseFormat::Text),
            "json_object" => Some(CanonicalResponseFormat::JsonObject),
            "json_schema" => Some(CanonicalResponseFormat::JsonSchema {
                name: f
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_string(),
                schema: f.get("schema").cloned().unwrap_or_else(|| json!({})),
                strict: f.get("strict").and_then(Value::as_bool),
            }),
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
        stop: Vec::new(),
        thinking,
        response_format,
        web_search,
        web_search_quirks: WebSearchQuirks::default(),
    })
}

fn decode_responses_web_search(t: &Value, ty: &str) -> CanonicalWebSearch {
    let allowed_domains = t
        .get("filters")
        .and_then(|f| f.get("allowed_domains"))
        .map(|v| parse_string_list(Some(v)))
        .unwrap_or_default();
    let search_context_size = t
        .get("search_context_size")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let external_web_access = t.get("external_web_access").and_then(Value::as_bool);
    let user_location = t
        .get("user_location")
        .and_then(CanonicalUserLocation::from_json);
    CanonicalWebSearch {
        raw_version: Some(ty.to_string()),
        max_uses: None,
        allowed_domains,
        blocked_domains: Vec::new(),
        search_context_size,
        external_web_access,
        user_location,
    }
}

fn strip_encrypted_schema_marks(val: &mut Value) {
    match val {
        Value::Object(m) => {
            if m.get("encrypted").is_some_and(Value::is_boolean) {
                m.remove("encrypted");
            }
            for v in m.values_mut() {
                strip_encrypted_schema_marks(v);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                strip_encrypted_schema_marks(v);
            }
        }
        _ => {}
    }
}

fn decode_function_tool(t: &Value, namespace: Option<&str>) -> Option<CanonicalTool> {
    let raw_name = t.get("name").and_then(Value::as_str)?;
    let name = match namespace {
        Some(ns) => format!("{ns}__{raw_name}"),
        None => raw_name.to_string(),
    };
    let description = t
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut parameters = t
        .get("parameters")
        .cloned()
        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
    strip_encrypted_schema_marks(&mut parameters);
    let strict = t.get("strict").and_then(Value::as_bool);
    let responses_shape = namespace.map(|ns| ResponsesToolShape {
        is_custom: false,
        namespace: Some(ns.to_string()),
        raw_name: raw_name.to_string(),
    });
    Some(CanonicalTool {
        name,
        description,
        parameters,
        strict,
        responses_shape,
    })
}

/// 将 Responses `"type": "custom"` 客户端自由文本/语法工具（如 Codex `apply_patch`）映射为标准单字符串参数工具。
fn decode_custom_tool(t: &Value, namespace: Option<&str>) -> Option<CanonicalTool> {
    let raw_name = t.get("name").and_then(Value::as_str)?;
    let name = match namespace {
        Some(ns) => format!("{ns}__{raw_name}"),
        None => raw_name.to_string(),
    };
    let mut desc = t
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if let Some(fmt) = t.get("format") {
        let syntax = fmt
            .get("syntax")
            .and_then(Value::as_str)
            .unwrap_or("grammar");
        if let Some(def) = fmt
            .get("definition")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let grammar_note = format!(
                "Pass the raw tool payload in `input` following this {syntax} specification:\n{def}"
            );
            if desc.is_empty() {
                desc = grammar_note;
            } else {
                desc = format!("{desc}\n\n{grammar_note}");
            }
        }
    }
    Some(CanonicalTool {
        name,
        description: (!desc.is_empty()).then_some(desc),
        parameters: json!({
            "type": "object",
            "properties": {
                "input": {
                    "type": "string",
                    "description": "Raw input text passed directly to the custom tool."
                }
            },
            "required": ["input"],
            "additionalProperties": false
        }),
        strict: None,
        responses_shape: Some(ResponsesToolShape {
            is_custom: true,
            namespace: namespace.map(str::to_string),
            raw_name: raw_name.to_string(),
        }),
    })
}

pub(super) fn extract_custom_tool_input_from_value(arguments: &Value) -> String {
    match arguments {
        Value::String(s) => {
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(s.trim())
                && let Some(inp) = m.get("input").and_then(Value::as_str)
            {
                return inp.to_string();
            }
            s.clone()
        }
        Value::Object(m) => {
            if let Some(inp) = m.get("input").and_then(Value::as_str) {
                return inp.to_string();
            }
            if let Some(raw) = m.get("_raw").and_then(Value::as_str) {
                return raw.to_string();
            }
            arguments_to_string(arguments)
        }
        _ => arguments_to_string(arguments),
    }
}

pub(super) fn extract_custom_tool_input_from_str(raw_args: &str) -> String {
    let trimmed = raw_args.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return extract_custom_tool_input_from_value(&v);
    }
    raw_args.to_string()
}

pub(super) fn decode_tool_output(val: Option<&Value>) -> (String, Vec<ImageSource>) {
    match val {
        Some(Value::String(s)) => (s.clone(), Vec::new()),
        Some(Value::Array(arr)) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for item in arr {
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                match ty {
                    "input_text" | "output_text" | "text" => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            texts.push(t.to_string());
                        }
                    }
                    "input_image" | "image_url" => {
                        if let Some(src) = extract_image_source(item) {
                            images.push(src);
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
        Some(Value::Null) | None => (String::new(), Vec::new()),
        Some(other) => (other.to_string(), Vec::new()),
    }
}

fn extract_image_source(item: &Value) -> Option<ImageSource> {
    let url = item
        .get("image_url")
        .and_then(|u| u.as_str().or_else(|| u.get("url").and_then(Value::as_str)))?;
    if url.is_empty() {
        return None;
    }
    if let Some((media_type, data)) = parse_data_url(url) {
        Some(ImageSource::Base64 { media_type, data })
    } else {
        Some(ImageSource::Url(url.to_string()))
    }
}

fn decode_input_file(item: &Value) -> Option<FileSource> {
    let nested = item.get("file");
    let filename = get_non_empty_str_val(item, &["filename"])
        .or_else(|| nested.and_then(|f| get_non_empty_str_val(f, &["filename"])))
        .map(str::to_string);
    let file_data = get_non_empty_str_val(item, &["file_data"])
        .or_else(|| nested.and_then(|f| get_non_empty_str_val(f, &["file_data"])));
    if let Some(fd) = file_data {
        if let Some((media_type, data)) = parse_data_url(fd) {
            return Some(FileSource::Base64 {
                media_type,
                data,
                filename,
            });
        }
        let media_type = infer_media_type(filename.as_deref());
        return Some(FileSource::Base64 {
            media_type,
            data: fd.to_string(),
            filename,
        });
    }
    let file_id = get_non_empty_str_val(item, &["file_id"])
        .or_else(|| nested.and_then(|f| get_non_empty_str_val(f, &["file_id"])));
    if let Some(fid) = file_id {
        return Some(FileSource::Url {
            media_type: filename.as_deref().map(|n| infer_media_type(Some(n))),
            url: fid.to_string(),
            filename,
        });
    }
    let file_url = get_non_empty_str_val(item, &["file_url"])
        .or_else(|| nested.and_then(|f| get_non_empty_str_val(f, &["file_url"])));
    file_url.map(|u| FileSource::Url {
        media_type: filename.as_deref().map(|n| infer_media_type(Some(n))),
        url: u.to_string(),
        filename,
    })
}

fn infer_media_type(filename: Option<&str>) -> String {
    let lower = filename.unwrap_or_default().to_ascii_lowercase();
    if lower.ends_with(".pdf") {
        "application/pdf".into()
    } else if lower.ends_with(".txt") {
        "text/plain".into()
    } else if lower.ends_with(".json") {
        "application/json".into()
    } else if lower.ends_with(".mp3") {
        "audio/mp3".into()
    } else if lower.ends_with(".wav") {
        "audio/wav".into()
    } else if lower.ends_with(".mp4") {
        "video/mp4".into()
    } else {
        "application/octet-stream".into()
    }
}

fn extract_item_text(val: Option<&Value>) -> String {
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

pub(super) fn extract_reasoning_text(item: &Value) -> String {
    // 优先读取 content[].reasoning_text，缺失时回退 summary[].text
    if let Some(arr) = item.get("content").and_then(Value::as_array) {
        let joined: Vec<&str> = arr
            .iter()
            .filter(|c| c.get("type").and_then(Value::as_str) == Some("reasoning_text"))
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .collect();
        if !joined.is_empty() {
            return joined.join("\n");
        }
    }
    if let Some(arr) = item.get("summary").and_then(Value::as_array) {
        let joined: Vec<&str> = arr
            .iter()
            .filter_map(|s| s.get("text").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .collect();
        if !joined.is_empty() {
            return joined.join("\n\n");
        }
    }
    item.get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn decode_item_content(val: Option<&Value>, out: &mut Vec<CanonicalPart>) {
    match val {
        Some(Value::String(s)) if !s.is_empty() => out.push(CanonicalPart::Text(s.clone())),
        Some(Value::Array(arr)) => {
            for item in arr {
                let ty = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("input_text");
                match ty {
                    "input_text" | "output_text" | "text" => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            out.push(CanonicalPart::Text(t.to_string()));
                        }
                    }
                    "refusal" => {
                        if let Some(t) = get_non_empty_str_val(item, &["refusal", "text"]) {
                            out.push(CanonicalPart::Text(t.to_string()));
                        }
                    }
                    "input_image" | "image_url" => {
                        if let Some(src) = extract_image_source(item) {
                            out.push(CanonicalPart::Image(src));
                        }
                    }
                    "input_file" => {
                        if let Some(file) = decode_input_file(item) {
                            out.push(CanonicalPart::File(file));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}
