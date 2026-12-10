use super::{
    extract_inline_tool_def, is_deferred_placeholder_tool, strip_billing_header, tool_loaded_text,
};
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponseFormat, CanonicalThinking,
    CanonicalTool, CanonicalToolChoice, CanonicalUserLocation, CanonicalWebSearch, FileSource,
    ImageSource, ProtocolKind, Role, SealedThinking, WarningSink, WebSearchQuirks,
    decode_safe_anthropic_id, parse_arguments_object,
};
use crate::web_search::{is_anthropic_web_search_type, parse_string_list};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use zenpie_plugin::PluginError;

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body
        .as_object()
        .ok_or_else(|| PluginError::invalid_input("anthropic request must be a JSON object"))?;

    if obj.get("cache_control").is_some() {
        warnings.warn_or_reject(
            "dropped:cache_control",
            "anthropic cache_control cannot be mapped losslessly",
        )?;
    }
    if obj.get("service_tier").is_some() {
        warnings.warn_or_reject(
            "dropped:service_tier",
            "anthropic service_tier is provider-specific",
        )?;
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
    match obj.get("system") {
        Some(Value::String(s)) if !s.is_empty() => {
            let cleaned = strip_billing_header(s);
            if !cleaned.is_empty() {
                system.push(cleaned.to_string());
            }
        }
        Some(Value::Array(blocks)) => {
            for b in blocks {
                if b.get("cache_control").is_some() {
                    warnings.warn_or_reject(
                        "dropped:cache_control",
                        "anthropic system block cache_control cannot be mapped losslessly",
                    )?;
                }
                if let Some(t) = b.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    let cleaned = strip_billing_header(t);
                    if !cleaned.is_empty() {
                        system.push(cleaned.to_string());
                    }
                }
            }
        }
        _ => {}
    }

    let mut messages = Vec::new();
    let mut inline_tools: Vec<CanonicalTool> = Vec::new();
    let mut turn_output_effort: Option<String> = None;
    let mut replied = false;
    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for msg in arr {
            if let Some(eff) = msg
                .get("output_config")
                .and_then(|oc| oc.get("effort"))
                .and_then(Value::as_str)
                .and_then(CanonicalThinking::normalize_effort)
            {
                turn_output_effort = Some(eff);
            }

            let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            if matches!(role_str, "system" | "developer") {
                let mut sys_texts = Vec::new();
                match msg.get("content") {
                    Some(Value::String(s)) if !s.is_empty() => {
                        let cleaned = strip_billing_header(s);
                        if !cleaned.is_empty() {
                            sys_texts.push(cleaned.to_string());
                        }
                    }
                    Some(Value::Array(blocks)) => {
                        for b in blocks {
                            if b.get("cache_control").is_some() {
                                warnings.warn_or_reject(
                                    "dropped:cache_control",
                                    "anthropic message block cache_control cannot be mapped losslessly",
                                )?;
                            }
                            let ty = b.get("type").and_then(Value::as_str).unwrap_or("text");
                            match ty {
                                "text" => {
                                    if let Some(t) = b.get("text").and_then(Value::as_str)
                                        && !t.is_empty()
                                    {
                                        let cleaned = strip_billing_header(t);
                                        if !cleaned.is_empty() {
                                            sys_texts.push(cleaned.to_string());
                                        }
                                    }
                                }
                                "tool_definition" | "tool_addition" => {
                                    if let Some(tool) = extract_inline_tool_def(b) {
                                        inline_tools.push(tool);
                                    }
                                }
                                "tool_removal" | "tool_reference" => {}
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                if !sys_texts.is_empty() {
                    if replied {
                        let text = sys_texts.join("\n");
                        messages.push(CanonicalMessage {
                            role: Role::User,
                            parts: vec![CanonicalPart::Text(format!(
                                "<system-reminder>\n{text}\n</system-reminder>"
                            ))],
                        });
                    } else {
                        system.extend(sys_texts);
                    }
                }
                continue;
            }

            let role = if role_str == "assistant" {
                Role::Assistant
            } else {
                Role::User
            };
            let mut parts = Vec::new();
            match msg.get("content") {
                Some(Value::String(s)) if !s.is_empty() => {
                    parts.push(CanonicalPart::Text(s.clone()));
                }
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        if b.get("cache_control").is_some() {
                            warnings.warn_or_reject(
                                "dropped:cache_control",
                                "anthropic message block cache_control cannot be mapped losslessly",
                            )?;
                        }
                        let ty = b.get("type").and_then(Value::as_str).unwrap_or("text");
                        match ty {
                            "text" => {
                                if let Some(t) = b.get("text").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    parts.push(CanonicalPart::Text(t.to_string()));
                                }
                            }
                            "image" => {
                                if let Some(src) = decode_image_source(b.get("source")) {
                                    parts.push(CanonicalPart::Image(src));
                                }
                            }
                            "video" => {
                                if let Some(src) = b.get("source") {
                                    let sty = src.get("type").and_then(Value::as_str).unwrap_or("");
                                    let media_type = src
                                        .get("media_type")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or("video/mp4");
                                    if sty == "base64"
                                        || (sty.is_empty() && src.get("data").is_some())
                                    {
                                        let data = src
                                            .get("data")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default();
                                        if !data.is_empty() {
                                            parts.push(CanonicalPart::File(FileSource::Base64 {
                                                media_type: media_type.to_string(),
                                                data: data.to_string(),
                                                filename: None,
                                            }));
                                        }
                                    } else if (sty == "url" || sty.is_empty())
                                        && let Some(u) = src.get("url").and_then(Value::as_str)
                                        && !u.is_empty()
                                    {
                                        parts.push(CanonicalPart::File(FileSource::Url {
                                            media_type: Some(media_type.to_string()),
                                            url: u.to_string(),
                                            filename: None,
                                        }));
                                    }
                                }
                            }
                            "document" => {
                                if let Some(src) = b.get("source") {
                                    let sty = src.get("type").and_then(Value::as_str).unwrap_or("");
                                    match sty {
                                        "text" => {
                                            if let Some(t) = src.get("data").and_then(Value::as_str)
                                                && !t.is_empty()
                                            {
                                                parts.push(CanonicalPart::Text(t.to_string()));
                                            }
                                        }
                                        "base64" => {
                                            let data = src
                                                .get("data")
                                                .and_then(Value::as_str)
                                                .unwrap_or_default();
                                            if !data.is_empty() {
                                                let media_type = src
                                                    .get("media_type")
                                                    .and_then(Value::as_str)
                                                    .unwrap_or("application/pdf")
                                                    .to_string();
                                                parts.push(CanonicalPart::File(
                                                    FileSource::Base64 {
                                                        media_type,
                                                        data: data.to_string(),
                                                        filename: None,
                                                    },
                                                ));
                                            }
                                        }
                                        "url" => {
                                            if let Some(u) = src.get("url").and_then(Value::as_str)
                                                && !u.is_empty()
                                            {
                                                let media_type = src
                                                    .get("media_type")
                                                    .and_then(Value::as_str)
                                                    .map(str::to_string);
                                                parts.push(CanonicalPart::File(FileSource::Url {
                                                    media_type,
                                                    url: u.to_string(),
                                                    filename: None,
                                                }));
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            "thinking" => {
                                let text = b
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let signature = b
                                    .get("signature")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                parts.push(CanonicalPart::Thinking {
                                    text,
                                    signature_protocol: signature
                                        .as_ref()
                                        .map(|_| ProtocolKind::Anthropic),
                                    signature,
                                    sealed: None,
                                });
                            }
                            "redacted_thinking" => {
                                warnings.note("dropped:redacted_thinking");
                                parts.push(CanonicalPart::Thinking {
                                    text: String::new(),
                                    signature: None,
                                    signature_protocol: Some(ProtocolKind::Anthropic),
                                    sealed: Some(SealedThinking {
                                        protocol: ProtocolKind::Anthropic,
                                        raw: b.clone(),
                                    }),
                                });
                            }
                            "tool_use" => {
                                let raw_id =
                                    b.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
                                let id = decode_safe_anthropic_id(raw_id);
                                let name = b
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let arguments =
                                    parse_arguments_object(b.get("input").unwrap_or(&Value::Null));
                                parts.push(CanonicalPart::ToolCall {
                                    id,
                                    name,
                                    arguments,
                                    thought_signature: None,
                                });
                            }
                            "tool_result" => {
                                let raw_id = b
                                    .get("tool_use_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("toolu_0");
                                let call_id = decode_safe_anthropic_id(raw_id);
                                let (content, images) = extract_tool_result_content_and_images(
                                    b.get("content"),
                                    &mut inline_tools,
                                );
                                let is_error =
                                    b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                                parts.push(CanonicalPart::ToolResult {
                                    call_id,
                                    name: None,
                                    content,
                                    images,
                                    is_error,
                                });
                            }
                            "tool_definition" | "tool_addition" => {
                                if let Some(tool) = extract_inline_tool_def(b) {
                                    inline_tools.push(tool);
                                }
                            }
                            "tool_removal" | "tool_reference" => {}
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            if !parts.is_empty() {
                replied = true;
                messages.push(CanonicalMessage { role, parts });
            }
        }
    }

    let mut tools = Vec::new();
    let mut seen_tools = BTreeSet::new();
    let mut web_search: Option<CanonicalWebSearch> = None;
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            if t.get("name")
                .and_then(Value::as_str)
                .is_some_and(is_deferred_placeholder_tool)
            {
                continue;
            }
            if t.get("cache_control").is_some() {
                warnings.warn_or_reject(
                    "dropped:cache_control",
                    "anthropic tool cache_control cannot be mapped losslessly",
                )?;
            }
            // Anthropic 原生 WebSearch 工具（web_search_20250305 / 20260209 / 20260318 / deepseek_web_search）解码为一等 IR
            if let Some(ty) = t.get("type").and_then(Value::as_str)
                && is_anthropic_web_search_type(ty)
            {
                web_search = Some(CanonicalWebSearch {
                    raw_version: Some(ty.to_string()),
                    max_uses: t.get("max_uses").and_then(Value::as_u64),
                    allowed_domains: parse_string_list(t.get("allowed_domains")),
                    blocked_domains: parse_string_list(t.get("blocked_domains")),
                    search_context_size: None,
                    external_web_access: None,
                    user_location: t
                        .get("user_location")
                        .and_then(CanonicalUserLocation::from_json),
                });
                continue;
            }
            // 其余 Anthropic 内置工具（computer_*、bash_*、code_execution_*）无 input_schema，不应伪装成函数工具
            if let Some(ty) = t.get("type").and_then(Value::as_str)
                && !ty.is_empty()
                && ty != "custom"
                && t.get("input_schema").is_none()
            {
                warnings.warn_or_reject(
                    &format!("dropped:hosted_tool:{ty}"),
                    &format!("anthropic server tool `{ty}` is not portable"),
                )?;
                continue;
            }
            let Some(name) = t
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !seen_tools.insert(name.to_string()) {
                continue;
            }
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let parameters = t
                .get("input_schema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            tools.push(CanonicalTool {
                name: name.to_string(),
                description,
                parameters,
                strict: None,
                responses_shape: None,
            });
        }
    }
    for tool in inline_tools {
        if seen_tools.insert(tool.name.clone()) {
            tools.push(tool);
        }
    }

    let mut parallel_tool_calls = None;
    let tool_choice = obj.get("tool_choice").and_then(|tc| {
        if tc.get("disable_parallel_tool_use").and_then(Value::as_bool) == Some(true) {
            parallel_tool_calls = Some(false);
        }
        let ty = tc.get("type").and_then(Value::as_str)?;
        match ty {
            "auto" => Some(CanonicalToolChoice::Auto),
            "none" => Some(CanonicalToolChoice::None),
            "any" => Some(CanonicalToolChoice::Required),
            "tool" => tc
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !is_deferred_placeholder_tool(n))
                .map(|n| CanonicalToolChoice::Named(n.to_string())),
            _ => None,
        }
    });

    let max_tokens = obj.get("max_tokens").and_then(Value::as_u64);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);
    let top_k = obj.get("top_k").and_then(Value::as_u64);
    let stop = obj
        .get("stop_sequences")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let output_effort = obj
        .get("output_config")
        .and_then(|oc| oc.get("effort"))
        .and_then(Value::as_str)
        .and_then(CanonicalThinking::normalize_effort);
    let effective_output_effort = output_effort.or(turn_output_effort);

    // Anthropic 官方规范：仅当顶层显式传入 `thinking` 时才控制思考开关；
    // 未传 `thinking` 时（即使附带 `output_config.effort`，如 Claude Code 标题/快速分类请求）思考为关闭状态；
    // `between_tools`（Sonnet 5.5 关思考模式）与 `disabled` 均解码为 `enabled: false`。
    let thinking = obj.get("thinking").map(|t| {
        let ty = t.get("type").and_then(Value::as_str).unwrap_or("disabled");
        let enabled = matches!(ty, "enabled" | "adaptive");
        let budget_tokens = t.get("budget_tokens").and_then(Value::as_u64);
        let effort = if enabled {
            effective_output_effort.clone().or_else(|| {
                budget_tokens
                    .filter(|&b| b > 0)
                    .map(|b| CanonicalThinking::effort_for_budget(b).to_string())
            })
        } else {
            effective_output_effort.clone()
        };
        CanonicalThinking {
            enabled,
            budget_tokens,
            effort,
        }
    });

    let response_format = obj
        .get("output_config")
        .and_then(|oc| oc.get("format"))
        .and_then(|f| {
            if f.get("type").and_then(Value::as_str) == Some("json_schema")
                && let Some(schema) = f.get("schema").filter(|s| !s.is_null())
            {
                return Some(CanonicalResponseFormat::JsonSchema {
                    name: "output".into(),
                    schema: schema.clone(),
                    strict: None,
                });
            }
            None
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
        top_k,
        stop,
        thinking,
        response_format,
        web_search,
        web_search_quirks: WebSearchQuirks::default(),
    })
}

fn decode_image_source(val: Option<&Value>) -> Option<ImageSource> {
    let src = val?;
    let sty = src.get("type").and_then(Value::as_str).unwrap_or("");
    if sty == "base64" {
        let media_type = src
            .get("media_type")
            .and_then(Value::as_str)
            .unwrap_or("image/png")
            .to_string();
        let data = src
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !data.is_empty() {
            return Some(ImageSource::Base64 { media_type, data });
        }
    } else if sty == "url"
        && let Some(u) = src.get("url").and_then(Value::as_str)
        && !u.is_empty()
    {
        return Some(ImageSource::Url(u.to_string()));
    }
    None
}

fn extract_tool_result_content_and_images(
    val: Option<&Value>,
    inline_tools: &mut Vec<CanonicalTool>,
) -> (String, Vec<ImageSource>) {
    match val {
        Some(Value::String(s)) => (s.clone(), Vec::new()),
        Some(Value::Array(arr)) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for p in arr {
                let ty = p.get("type").and_then(Value::as_str).unwrap_or("");
                match ty {
                    "text" => {
                        if let Some(t) = p.get("text").and_then(Value::as_str) {
                            texts.push(t.to_string());
                        }
                    }
                    "image" => {
                        if let Some(src) = decode_image_source(p.get("source")) {
                            images.push(src);
                        }
                    }
                    "tool_reference" => {
                        if let Some(name) = p
                            .get("tool_name")
                            .or_else(|| p.get("name"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty() && !is_deferred_placeholder_tool(s))
                        {
                            texts.push(tool_loaded_text(name));
                        }
                    }
                    "tool_definition" | "tool_addition" => {
                        if let Some(tool) = extract_inline_tool_def(p) {
                            texts.push(tool_loaded_text(&tool.name));
                            inline_tools.push(tool);
                        }
                    }
                    "tool_removal" => {}
                    _ => {
                        if let Some(t) = p.get("text").and_then(Value::as_str) {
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
