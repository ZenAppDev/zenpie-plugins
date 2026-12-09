//! Anthropic Messages (`POST /v1/messages`) 编解码器与增量 SSE 状态机。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalError, CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse,
    CanonicalResponseFormat, CanonicalStreamEvent, CanonicalThinking, CanonicalTool,
    CanonicalToolChoice, CanonicalUsage, FileSource, FinishReason, INTERRUPTED_TOOL_NOTE,
    ImageSource, ProtocolKind, RequestMeta, Role, SealedThinking, WarningSink, arguments_to_string,
    decode_safe_anthropic_id, encode_safe_anthropic_id, ensure_id_prefix,
    ensure_object_root_schema, get_non_empty_str_val, parse_arguments_object,
};

/// Anthropic 规范要求 `max_tokens` 为必填正整数；源请求缺省时使用的安全默认值。
const DEFAULT_ANTHROPIC_MAX_TOKENS: u64 = 4096;

/// 历史调用补齐占位工具的说明文本。
const STUB_TOOL_DESCRIPTION: &str = "Called earlier in this conversation; not available now.";

/// 检测 JSON Schema 中是否包含动态字典结构（`additionalProperties` 为子 Schema 对象而非布尔值），
/// Anthropic `output_config.format` 原生结构化输出强制要求所有对象 `additionalProperties: false`，无法承载自由键字典。
fn schema_has_map_additional_properties(schema: &Value) -> bool {
    match schema {
        Value::Object(map) => {
            if map
                .get("additionalProperties")
                .is_some_and(Value::is_object)
            {
                return true;
            }
            for (k, v) in map {
                match k.as_str() {
                    "properties" | "$defs" | "definitions" => {
                        if let Some(pm) = v.as_object()
                            && pm.values().any(schema_has_map_additional_properties)
                        {
                            return true;
                        }
                    }
                    "items" => {
                        if schema_has_map_additional_properties(v) {
                            return true;
                        }
                    }
                    "prefixItems" | "anyOf" | "oneOf" | "allOf" => {
                        if let Some(arr) = v.as_array()
                            && arr.iter().any(schema_has_map_additional_properties)
                        {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        Value::Array(arr) => arr.iter().any(schema_has_map_additional_properties),
        _ => false,
    }
}

/// Anthropic Structured Outputs (`output_config.format.type = "json_schema"`) 强制要求每个
/// object 节点均显式声明 `"additionalProperties": false`，否则 API 返回 HTTP 400。
fn enforce_anthropic_json_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = Map::new();
            let is_obj = map.get("type").and_then(Value::as_str) == Some("object")
                || map.get("properties").is_some_and(Value::is_object);
            let has_map_additional = map
                .get("additionalProperties")
                .is_some_and(Value::is_object);
            for (k, v) in map {
                let new_val = match k.as_str() {
                    "properties" | "$defs" | "definitions" => {
                        if let Some(pm) = v.as_object() {
                            let mut new_pm = Map::new();
                            for (pk, pv) in pm {
                                new_pm.insert(pk.clone(), enforce_anthropic_json_schema(pv));
                            }
                            Value::Object(new_pm)
                        } else {
                            v.clone()
                        }
                    }
                    "items" => enforce_anthropic_json_schema(v),
                    "prefixItems" | "anyOf" | "oneOf" | "allOf" => {
                        if let Some(arr) = v.as_array() {
                            Value::Array(arr.iter().map(enforce_anthropic_json_schema).collect())
                        } else {
                            v.clone()
                        }
                    }
                    "additionalProperties" if v.is_object() => enforce_anthropic_json_schema(v),
                    _ => v.clone(),
                };
                out.insert(k.clone(), new_val);
            }
            if is_obj && !has_map_additional {
                out.insert("additionalProperties".into(), json!(false));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(enforce_anthropic_json_schema).collect()),
        other => other.clone(),
    }
}

/// 识别要求 adaptive thinking 的 Claude 4.6+ 模型（兼容 `claude-opus-4-6` 与 `claude-4.6-opus` 两种命名）。
fn is_adaptive_claude_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    let Some((_, major, minor)) = parse_claude_family_and_version(&lower) else {
        return false;
    };
    major > 4 || (major == 4 && minor >= 6)
}

fn is_claude_4_6(model: &str) -> bool {
    parse_claude_family_and_version(&model.to_ascii_lowercase())
        .is_some_and(|(_, major, minor)| (major, minor) == (4, 6))
}

/// 识别即使在未开启思考时也已彻底废弃并拒收 `temperature` / `top_p` / `top_k` 的新代 Claude 模型
/// （Anthropic 官方规则：Opus 4.7+ 与 Claude 5+ 系列传入采样参数返回 HTTP 400）。
fn claude_refuses_sampling(model: &str) -> bool {
    let Some((family, major, minor)) = parse_claude_family_and_version(&model.to_ascii_lowercase())
    else {
        return false;
    };
    match family {
        "opus" => (major == 4 && minor >= 7) || major >= 5,
        "sonnet" | "haiku" | "fable" | "mythos" => major >= 5,
        _ => false,
    }
}

fn parse_claude_family_and_version(lower: &str) -> Option<(&'static str, u32, u32)> {
    const FAMILIES: [&str; 5] = ["opus", "sonnet", "haiku", "fable", "mythos"];
    if !lower.contains("claude")
        && !FAMILIES
            .iter()
            .any(|f| lower.contains(&format!("{f}-")) || lower.contains(&format!("-{f}")))
    {
        return None;
    }
    // 1. 匹配 `{family}-{major}[.-]{minor}`（如 `claude-sonnet-4-6` / `claude-opus-4.7`）
    for family in FAMILIES {
        let pat = format!("{family}-");
        if let Some(pos) = lower.find(&pat) {
            let rest = &lower[pos + pat.len()..];
            if let Some((maj, min)) = parse_leading_ver(rest) {
                return Some((family, maj, min));
            }
        }
    }
    // 2. 匹配 `claude-{major}[.-]{minor}-{family}`（如 `claude-4.6-sonnet` / `claude-3-5-sonnet-20241022`）
    if let Some(pos) = lower.find("claude-") {
        let rest = &lower[pos + "claude-".len()..];
        if let Some((maj, min)) = parse_leading_ver(rest) {
            for family in FAMILIES {
                if rest.contains(&format!("-{family}")) {
                    return Some((family, maj, min));
                }
            }
        }
    }
    None
}

fn parse_leading_ver(s: &str) -> Option<(u32, u32)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 2 {
        return None;
    }
    let major: u32 = s[..i].parse().ok()?;
    let mut minor = 0u32;
    if i < bytes.len() && matches!(bytes[i], b'-' | b'.') {
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > start && j - start <= 2 {
            minor = s[start..j].parse().ok()?;
        }
    }
    Some((major, minor))
}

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
        Some(Value::String(s)) if !s.is_empty() => system.push(s.clone()),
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
                    system.push(t.to_string());
                }
            }
        }
        _ => {}
    }

    let mut messages = Vec::new();
    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for msg in arr {
            let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("user");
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
                                let (content, images) =
                                    extract_tool_result_content_and_images(b.get("content"));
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
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            if !parts.is_empty() {
                messages.push(CanonicalMessage { role, parts });
            }
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            if t.get("cache_control").is_some() {
                warnings.warn_or_reject(
                    "dropped:cache_control",
                    "anthropic tool cache_control cannot be mapped losslessly",
                )?;
            }
            // Anthropic 内置工具（如 web_search_20250305、computer_*、bash_*）无 input_schema，不应伪装成函数工具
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
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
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

    // Anthropic 官方规范：仅当顶层显式传入 `thinking` 时才控制思考开关；
    // 未传 `thinking` 时（即使附带 `output_config.effort`，如 Claude Code 标题/快速分类请求）思考为关闭状态。
    let thinking = obj.get("thinking").map(|t| {
        let ty = t.get("type").and_then(Value::as_str).unwrap_or("disabled");
        let enabled = matches!(ty, "enabled" | "adaptive");
        let budget_tokens = t.get("budget_tokens").and_then(Value::as_u64);
        let effort = output_effort.clone().or_else(|| {
            budget_tokens
                .filter(|&b| b > 0)
                .map(|b| CanonicalThinking::effort_for_budget(b).to_string())
        });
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

fn encode_image_block(src: &ImageSource) -> Value {
    match src {
        ImageSource::Base64 { media_type, data } => json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": media_type,
                "data": data,
            }
        }),
        ImageSource::Url(u) => json!({
            "type": "image",
            "source": {"type": "url", "url": u},
        }),
    }
}

fn extract_tool_result_content_and_images(val: Option<&Value>) -> (String, Vec<ImageSource>) {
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

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let mut out_msgs: Vec<Value> = Vec::new();
    for msg in &req.messages {
        let role_str = match msg.role {
            Role::Assistant => "assistant",
            Role::User | Role::Tool => "user",
        };
        let mut results = Vec::new();
        let mut rest = Vec::new();
        for p in &msg.parts {
            match p {
                CanonicalPart::Text(t) => {
                    // Anthropic 拒绝空 text content block
                    if !t.is_empty() {
                        rest.push(json!({"type": "text", "text": t}));
                    }
                }
                CanonicalPart::Image(src) => {
                    rest.push(encode_image_block(src));
                }
                CanonicalPart::File(src) => match src {
                    FileSource::Base64 {
                        media_type, data, ..
                    } if media_type.eq_ignore_ascii_case("application/pdf") && !data.is_empty() => {
                        rest.push(json!({
                            "type": "document",
                            "source": {
                                "type": "base64",
                                "media_type": "application/pdf",
                                "data": data,
                            }
                        }));
                    }
                    FileSource::Url {
                        media_type, url, ..
                    } if (url.starts_with("https://") || url.starts_with("http://"))
                        && (media_type
                            .as_deref()
                            .is_some_and(|m| m.eq_ignore_ascii_case("application/pdf"))
                            || url.to_ascii_lowercase().ends_with(".pdf")) =>
                    {
                        rest.push(json!({
                            "type": "document",
                            "source": {
                                "type": "url",
                                "url": url,
                            }
                        }));
                    }
                    _ => {
                        warnings.note("degraded:file_attachment");
                        rest.push(json!({"type": "text", "text": src.attachment_text()}));
                    }
                },
                CanonicalPart::Thinking {
                    text,
                    signature,
                    signature_protocol,
                    sealed,
                } => {
                    if let Some(s) = sealed
                        && s.protocol == ProtocolKind::Anthropic
                    {
                        rest.push(s.raw.clone());
                        continue;
                    }
                    if *signature_protocol == Some(ProtocolKind::Anthropic)
                        && let Some(sig) = signature.as_deref().filter(|s| !s.is_empty())
                    {
                        rest.push(json!({
                            "type": "thinking",
                            "thinking": text,
                            "signature": sig,
                        }));
                    } else {
                        warnings.note("dropped:thinking.unsigned_block");
                    }
                }
                CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } => {
                    rest.push(json!({
                        "type": "tool_use",
                        "id": encode_safe_anthropic_id(id),
                        "name": name,
                        "input": arguments,
                    }));
                }
                CanonicalPart::ToolResult {
                    call_id,
                    content,
                    images,
                    is_error,
                    ..
                } => {
                    let content_val = if images.is_empty() {
                        json!(content)
                    } else {
                        let mut sub = Vec::new();
                        if !content.trim().is_empty() {
                            sub.push(json!({"type": "text", "text": content}));
                        }
                        for im in images {
                            sub.push(encode_image_block(im));
                        }
                        Value::Array(sub)
                    };
                    let mut b = json!({
                        "type": "tool_result",
                        "tool_use_id": encode_safe_anthropic_id(call_id),
                        "content": content_val,
                    });
                    if *is_error {
                        b["is_error"] = json!(true);
                    }
                    results.push(b);
                }
            }
        }
        // tool_result 必须置于该 user 回合的 content 最前面
        results.extend(rest);
        if results.is_empty() {
            continue;
        }
        // user 连续消息先合并（聚合多条 tool_result），assistant 留给 pair_tool_blocks 处理后再合并
        if role_str == "user"
            && let Some(last) = out_msgs.last_mut()
            && last.get("role").and_then(Value::as_str) == Some("user")
            && let Some(prev_blocks) = last.get_mut("content").and_then(Value::as_array_mut)
        {
            prev_blocks.extend(results);
            continue;
        }
        out_msgs.push(json!({"role": role_str, "content": results}));
    }

    // 修复未配对的 tool_use / tool_result（防 Anthropic 400 拒收），再合并残余同角色连续消息
    let mut out_msgs = merge_adjacent_anthropic_msgs(pair_tool_blocks(out_msgs));
    if out_msgs.is_empty() {
        out_msgs.push(json!({"role": "user", "content": [{"type": "text", "text": "."}]}));
    } else if out_msgs[0].get("role").and_then(Value::as_str) != Some("user") {
        out_msgs.insert(
            0,
            json!({"role": "user", "content": [{"type": "text", "text": "[Continuing from previous context...]"}]}),
        );
    }

    // 若历史中含 tool_use 但请求未声明任何 tools，Anthropic 会报 400 "must define tools"；
    // 自动补齐 stub 工具声明并设 tool_choice=none
    let mut effective_tools = req.tools.clone();
    let mut stubbed = false;
    if effective_tools.is_empty() {
        for name in collect_history_tool_names(&out_msgs) {
            effective_tools.push(CanonicalTool {
                name,
                description: Some(STUB_TOOL_DESCRIPTION.into()),
                parameters: json!({"type": "object", "properties": {}}),
                strict: None,
                responses_shape: None,
            });
            stubbed = true;
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("messages".into(), Value::Array(out_msgs.clone()));
    body.insert("stream".into(), json!(req.stream));

    let mut merged_sys = req.merged_system(warnings);
    let mut output_config = Map::new();

    if let Some(rf) = &req.response_format {
        match rf {
            CanonicalResponseFormat::Text => {}
            CanonicalResponseFormat::JsonSchema { schema, .. } => {
                if schema_has_map_additional_properties(schema) {
                    warnings.warn_or_reject(
                        "degraded:response_format_map_schema",
                        "anthropic output_config.format requires additionalProperties: false and cannot natively enforce dynamic map/dictionary schemas",
                    )?;
                    let note = format!(
                        "Respond with a single JSON value and nothing else, matching this JSON schema:\n{schema}"
                    );
                    merged_sys = Some(match merged_sys {
                        Some(s) => format!("{s}\n\n{note}"),
                        None => note,
                    });
                } else {
                    output_config.insert(
                        "format".into(),
                        json!({
                            "type": "json_schema",
                            "schema": enforce_anthropic_json_schema(schema),
                        }),
                    );
                }
            }
            CanonicalResponseFormat::JsonObject => {
                warnings.warn_or_reject(
                    "dropped:response_format",
                    "anthropic output_config.format requires a json_schema and cannot enforce schema-less json_object natively",
                )?;
                let note = "Respond with a single JSON object and nothing else.";
                merged_sys = Some(match merged_sys {
                    Some(s) => format!("{s}\n\n{note}"),
                    None => note.into(),
                });
            }
        }
    }

    if let Some(sys) = merged_sys {
        body.insert("system".into(), json!(sys));
    }

    let mut max_tokens = req
        .max_tokens
        .unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS)
        .max(1);
    let forces_tool_use = !effective_tools.is_empty()
        && !stubbed
        && matches!(
            req.tool_choice,
            Some(CanonicalToolChoice::Required | CanonicalToolChoice::Named(_))
        );
    let adaptive_claude = is_adaptive_claude_model(&req.model);
    let history_missing_thinking_sig = history_has_unsigned_tool_turn(&out_msgs);
    let want_thinking = req.thinking.as_ref().is_some_and(|th| th.enabled);
    let explicit_cap_too_small_for_budget =
        !adaptive_claude && req.max_tokens.is_some_and(|m| m <= 1024);
    let thinking_enabled = if want_thinking && forces_tool_use {
        warnings.note("disabled:thinking_with_forced_tool_choice");
        false
    } else if want_thinking && history_missing_thinking_sig {
        warnings.note("disabled:thinking_missing_history_signature");
        false
    } else if want_thinking && explicit_cap_too_small_for_budget {
        // 调用方显式指定小 max_tokens（如探活 max_tokens=1 或短分类 <=1024）容不下最低 budget_tokens(1024) 时，
        // 关闭当次 budget thinking，严禁擅自把调用方的 max_tokens 放大至 2048
        warnings.note("disabled:thinking_max_tokens_too_small");
        false
    } else {
        want_thinking
    };

    if let Some(th) = &req.thinking {
        if thinking_enabled {
            if req.temperature.is_some() || req.top_p.is_some() || req.top_k.is_some() {
                warnings.note("omitted:sampling_with_thinking");
            }
            if adaptive_claude {
                body.insert(
                    "thinking".into(),
                    json!({"type": "adaptive", "display": "summarized"}),
                );
                let effort = match th.effective_effort() {
                    "minimal" => "low",
                    "xhigh" if is_claude_4_6(&req.model) => "max",
                    other => other,
                };
                output_config.insert("effort".into(), json!(effort));
            } else {
                let mut budget = th.effective_budget().max(1024);
                if req.max_tokens.is_some() {
                    if max_tokens >= 2048 {
                        if budget >= max_tokens {
                            budget = (max_tokens - 1024).max(1024);
                        }
                    } else {
                        // 1025..=2047：钳制到最低合法 budget=1024，严格满足 budget < max_tokens 且不篡改 max_tokens
                        budget = 1024;
                    }
                } else if max_tokens < budget + 4096 {
                    max_tokens = budget + 4096;
                }
                body.insert(
                    "thinking".into(),
                    json!({"type": "enabled", "budget_tokens": budget}),
                );
            }
        } else if !th.enabled {
            body.insert("thinking".into(), json!({"type": "disabled"}));
        }
    }

    body.insert("max_tokens".into(), json!(max_tokens));

    // Anthropic 启用 thinking 时禁止传 temperature / top_p / top_k；
    // Opus 4.7+ 与 Claude 5+ 已彻底废弃采样参数，传任意值均返回 400；
    // 其余未开 thinking 的 Claude 4.1+ 禁止同时传 temperature 和 top_p，且 temperature 上限为 1.0。
    if !thinking_enabled {
        if claude_refuses_sampling(&req.model) {
            if req.temperature.is_some() || req.top_p.is_some() || req.top_k.is_some() {
                warnings.note("omitted:sampling_deprecated_for_model");
            }
        } else {
            if let Some(t) = req.temperature {
                body.insert("temperature".into(), json!(t.clamp(0.0, 1.0)));
                if req.top_p.is_some() {
                    warnings.note("omitted:top_p_with_temperature");
                }
            } else if let Some(p) = req.top_p {
                body.insert("top_p".into(), json!(p));
            }
            if let Some(k) = req.top_k {
                body.insert("top_k".into(), json!(k));
            }
        }
    }

    if !output_config.is_empty() {
        body.insert("output_config".into(), Value::Object(output_config));
    }

    if !req.stop.is_empty() {
        body.insert("stop_sequences".into(), json!(req.stop));
    }

    if !effective_tools.is_empty() {
        let tools: Vec<Value> = effective_tools
            .iter()
            .map(|t| {
                let mut o = json!({
                    "name": t.name,
                    "input_schema": ensure_object_root_schema(&t.parameters),
                });
                if let Some(d) = &t.description {
                    o["description"] = json!(d);
                }
                o
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));

        let mut tc_obj = if stubbed {
            Some(json!({"type": "none"}))
        } else {
            req.tool_choice.as_ref().map(|tc| match tc {
                CanonicalToolChoice::Auto => json!({"type": "auto"}),
                CanonicalToolChoice::None => json!({"type": "none"}),
                CanonicalToolChoice::Required => json!({"type": "any"}),
                CanonicalToolChoice::Named(n) => json!({"type": "tool", "name": n}),
            })
        };
        if req.parallel_tool_calls == Some(false) {
            let tc = tc_obj.get_or_insert_with(|| json!({"type": "auto"}));
            if tc.get("type").and_then(Value::as_str) != Some("none") {
                tc["disable_parallel_tool_use"] = json!(true);
            }
        }
        if let Some(tc) = tc_obj {
            body.insert("tool_choice".into(), tc);
        }
    }

    Ok(Value::Object(body))
}

fn collect_history_tool_names(msgs: &[Value]) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = BTreeSet::new();
    for m in msgs {
        if let Some(blocks) = m.get("content").and_then(Value::as_array) {
            for b in blocks {
                if b.get("type").and_then(Value::as_str) == Some("tool_use")
                    && let Some(n) = b.get("name").and_then(Value::as_str)
                    && !n.is_empty()
                    && seen.insert(n.to_string())
                {
                    names.push(n.to_string());
                }
            }
        }
    }
    names
}

/// 修复 Anthropic messages 中的 `tool_use` / `tool_result` 配对，防止中断/孤立块引发 400。
fn pair_tool_blocks(msgs: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(msgs.len());
    let mut pending: Vec<String> = Vec::new();
    let mut open: BTreeSet<String> = BTreeSet::new();
    let mut answered: BTreeSet<String> = BTreeSet::new();

    let synthetic = |id: &str| {
        json!({
            "type": "tool_result",
            "tool_use_id": id,
            "content": INTERRUPTED_TOOL_NOTE,
            "is_error": true,
        })
    };

    let close_exchange = |out: &mut Vec<Value>,
                          pending: &mut Vec<String>,
                          open: &mut BTreeSet<String>,
                          answered: &mut BTreeSet<String>| {
        let mut synth = Vec::new();
        for id in pending.drain(..) {
            if !answered.contains(&id) {
                synth.push(synthetic(&id));
            }
        }
        if !synth.is_empty() {
            out.push(json!({"role": "user", "content": synth}));
        }
        open.clear();
        answered.clear();
    };

    for m in msgs {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
        let blocks = m
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if role == "assistant" {
            close_exchange(&mut out, &mut pending, &mut open, &mut answered);
            let ordered = order_assistant_blocks_calls_last(blocks);
            for b in &ordered {
                if b.get("type").and_then(Value::as_str) == Some("tool_use")
                    && let Some(id) = b.get("id").and_then(Value::as_str)
                {
                    pending.push(id.to_string());
                    open.insert(id.to_string());
                }
            }
            out.push(json!({"role": "assistant", "content": ordered}));
            continue;
        }

        let mut kept_results = Vec::new();
        let mut rest = Vec::new();
        for b in blocks {
            if b.get("type").and_then(Value::as_str) != Some("tool_result") {
                rest.push(b);
                continue;
            }
            let tid = b
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !open.contains(tid) {
                // 孤立 tool_result 降级为普通内容块，保留信息不丢
                rest.extend(tool_result_as_blocks(&b));
                continue;
            }
            if answered.insert(tid.to_string()) {
                kept_results.push(b);
            }
        }
        for id in pending.drain(..) {
            if !answered.contains(&id) {
                kept_results.push(synthetic(&id));
            }
        }
        open.clear();
        answered.clear();
        kept_results.extend(rest);
        if !kept_results.is_empty() {
            out.push(json!({"role": "user", "content": kept_results}));
        }
    }
    close_exchange(&mut out, &mut pending, &mut open, &mut answered);
    out
}

/// 检查当前工具循环中的 assistant `tool_use` 回合是否缺少前置签名思考块。
/// Anthropic 启用 thinking 时要求最新工具循环中的 assistant 回合以 `thinking`/`redacted_thinking` 开头。
fn history_has_unsigned_tool_turn(msgs: &[Value]) -> bool {
    // 从后往前检查最近一段尚未被纯用户消息截断的工具循环
    for m in msgs.iter().rev() {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("");
        let Some(blocks) = m.get("content").and_then(Value::as_array) else {
            continue;
        };
        if role == "user" {
            let has_tool_result = blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"));
            if !has_tool_result {
                // 已经越过当前工具循环，更早轮次不阻断新一轮 thinking
                break;
            }
            continue;
        }
        if role == "assistant" {
            // 工具循环内的 assistant 回合以及末尾 assistant 续写（prefill）均要求以 thinking/redacted_thinking 开头
            let starts_with_thinking = blocks
                .first()
                .and_then(|b| b.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|t| matches!(t, "thinking" | "redacted_thinking"));
            if !starts_with_thinking {
                return true;
            }
        }
    }
    false
}

fn merge_adjacent_anthropic_msgs(msgs: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(msgs.len());
    for m in msgs {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
        let blocks = m
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if blocks.is_empty() {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.get("role").and_then(Value::as_str) == Some(role)
            && let Some(prev) = last.get_mut("content").and_then(Value::as_array_mut)
        {
            if role == "assistant" {
                let mut combined = std::mem::take(prev);
                combined.extend(blocks);
                *prev = order_assistant_blocks_calls_last(combined);
            } else {
                prev.extend(blocks);
            }
            continue;
        }
        out.push(json!({"role": role, "content": blocks}));
    }
    out
}

/// 严格按 Anthropic 顺序整理 assistant 内容块：`[thinking/redacted_thinking*, text/other*, tool_use*]`。
fn order_assistant_blocks_calls_last(blocks: Vec<Value>) -> Vec<Value> {
    let mut thoughts = Vec::new();
    let mut middle = Vec::new();
    let mut calls = Vec::new();
    for b in blocks {
        let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "thinking" | "redacted_thinking" => thoughts.push(b),
            "tool_use" => calls.push(b),
            _ => middle.push(b),
        }
    }
    thoughts.extend(middle);
    thoughts.extend(calls);
    thoughts
}

fn tool_result_as_blocks(b: &Value) -> Vec<Value> {
    match b.get("content") {
        Some(Value::String(s)) => {
            let txt = if s.trim().is_empty() {
                "Tool result received."
            } else {
                s.as_str()
            };
            vec![json!({"type": "text", "text": txt})]
        }
        Some(Value::Array(arr)) if !arr.is_empty() => arr.clone(),
        _ => vec![json!({"type": "text", "text": "Tool result received."})],
    }
}

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(&meta.response_id)
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let mut parts = Vec::new();
    let mut has_tool_use = false;
    if let Some(blocks) = body.get("content").and_then(Value::as_array) {
        for b in blocks {
            let ty = b.get("type").and_then(Value::as_str).unwrap_or("text");
            match ty {
                "text" => {
                    if let Some(t) = b.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        parts.push(CanonicalPart::Text(t.to_string()));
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
                    if !text.is_empty() || signature.is_some() {
                        parts.push(CanonicalPart::Thinking {
                            text,
                            signature_protocol: signature.as_ref().map(|_| ProtocolKind::Anthropic),
                            signature,
                            sealed: None,
                        });
                    }
                }
                "redacted_thinking" => {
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
                    has_tool_use = true;
                    let raw_id = b.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
                    let call_id = decode_safe_anthropic_id(raw_id);
                    let name = b
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let arguments = parse_arguments_object(b.get("input").unwrap_or(&Value::Null));
                    parts.push(CanonicalPart::ToolCall {
                        id: call_id,
                        name,
                        arguments,
                        thought_signature: None,
                    });
                }
                _ => {}
            }
        }
    }
    let mut finish_reason = parse_stop_reason(body.get("stop_reason").and_then(Value::as_str));
    if has_tool_use && finish_reason == FinishReason::Stop {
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
    _warnings: &mut WarningSink,
) -> Value {
    let mut content = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                sealed,
            } => {
                if let Some(s) = sealed
                    && s.protocol == ProtocolKind::Anthropic
                {
                    content.push(s.raw.clone());
                    continue;
                }
                let sig = if *signature_protocol == Some(ProtocolKind::Anthropic) {
                    signature.as_deref().unwrap_or("")
                } else {
                    ""
                };
                if text.is_empty() && sig.is_empty() {
                    continue;
                }
                // Anthropic 强类型客户端要求 thinking 块始终带 signature 字段（无签名时写 ""）
                content.push(json!({
                    "type": "thinking",
                    "thinking": text,
                    "signature": sig,
                }));
            }
            CanonicalPart::Text(t) => {
                if !t.is_empty() {
                    content.push(json!({"type": "text", "text": t}));
                }
            }
            CanonicalPart::Image(src) => {
                let md = match src {
                    ImageSource::Base64 { media_type, data } => {
                        format!("![image](data:{media_type};base64,{data})")
                    }
                    ImageSource::Url(u) => format!("![image]({u})"),
                };
                content.push(json!({"type": "text", "text": md}));
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                content.push(json!({
                    "type": "tool_use",
                    "id": encode_safe_anthropic_id(id),
                    "name": name,
                    "input": arguments,
                }));
            }
            _ => {}
        }
    }
    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    json!({
        "id": ensure_id_prefix(&resp.id, "msg_", &meta.response_id),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": encode_stop_reason(resp.finish_reason),
        "stop_sequence": Value::Null,
        "usage": encode_usage(resp.usage),
    })
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    if let Some(v) = parsed
        && let Some(err) = v.get("error")
    {
        let code = err
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("api_error")
            .to_string();
        let message = err
            .get("message")
            .and_then(Value::as_str)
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
        "type": "error",
        "error": {
            "type": default_error_type(err.status),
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
        529 => "overloaded_error",
        _ => "api_error",
    }
}

fn parse_stop_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("max_tokens") | Some("model_context_window_exceeded") | Some("length") => {
            FinishReason::Length
        }
        Some("tool_use") | Some("tool_calls") | Some("function_call") => FinishReason::ToolCalls,
        Some("refusal") | Some("content_filter") | Some("content-filter") => {
            FinishReason::ContentFilter
        }
        Some("end_turn") | Some("stop_sequence") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

fn encode_stop_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop | FinishReason::Other => "end_turn",
        FinishReason::Length => "max_tokens",
        FinishReason::ToolCalls => "tool_use",
        FinishReason::ContentFilter => "refusal",
    }
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cached_tokens = u.get("cache_read_input_tokens").and_then(Value::as_u64);
    let cache_write_tokens = u.get("cache_creation_input_tokens").and_then(Value::as_u64);
    let reasoning_tokens = u
        .get("output_tokens_details")
        .and_then(|d| d.get("thinking_tokens"))
        .and_then(Value::as_u64);
    CanonicalUsage {
        input_tokens,
        output_tokens,
        total_tokens: None,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
    }
}

fn encode_usage(u: CanonicalUsage) -> Value {
    let mut obj = json!({
        "input_tokens": u.input_tokens,
        "output_tokens": u.output_tokens,
    });
    if let Some(c) = u.cached_tokens {
        obj["cache_read_input_tokens"] = json!(c);
    }
    if let Some(w) = u.cache_write_tokens {
        obj["cache_creation_input_tokens"] = json!(w);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["output_tokens_details"] = json!({"thinking_tokens": r});
    }
    obj
}

/// Anthropic Messages 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    finished: bool,
    had_tool: bool,
    usage: CanonicalUsage,
    block_to_tool_index: BTreeMap<usize, usize>,
    block_had_full_input: BTreeSet<usize>,
    block_sent_args: BTreeSet<usize>,
    server_blocks: BTreeSet<usize>,
    next_tool_index: usize,
    stop_reason: FinishReason,
}

impl StreamDecoder {
    fn close_open_tools(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        let open: Vec<(usize, usize)> = self
            .block_to_tool_index
            .iter()
            .map(|(&b, &t)| (b, t))
            .collect();
        self.block_to_tool_index.clear();
        for (block_idx, tool_idx) in open {
            if !self.block_sent_args.remove(&block_idx) {
                events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                    index: tool_idx,
                    arguments_delta: "{}".into(),
                });
            }
            self.block_had_full_input.remove(&block_idx);
            events.push(CanonicalStreamEvent::ToolCallEnd { index: tool_idx });
        }
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        let data = frame.data.trim();
        if data.is_empty() {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        let ev_type = frame
            .event
            .as_deref()
            .filter(|e| !e.is_empty() && *e != "message")
            .or_else(|| v.get("type").and_then(Value::as_str))
            .unwrap_or("");
        let mut events = Vec::new();
        match ev_type {
            "message_start" => {
                let m = v.get("message").unwrap_or(&Value::Null);
                let u = parse_usage(m.get("usage"));
                self.usage.merge_from(u);
                events.push(CanonicalStreamEvent::Start {
                    id: get_non_empty_str_val(m, &["id"]).map(str::to_string),
                    model: get_non_empty_str_val(m, &["model"]).map(str::to_string),
                });
                if !u.is_empty() {
                    events.push(CanonicalStreamEvent::Usage(u));
                }
            }
            "content_block_start" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let block = v.get("content_block").unwrap_or(&Value::Null);
                let bty = block.get("type").and_then(Value::as_str).unwrap_or("");
                match bty {
                    "text" => {
                        if let Some(t) = block.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    "thinking" => {
                        if let Some(t) = block.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                        }
                        if let Some(sig) = block.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                protocol: ProtocolKind::Anthropic,
                                signature: sig.to_string(),
                            });
                        }
                    }
                    "tool_use" => {
                        self.had_tool = true;
                        let tool_idx = self.next_tool_index;
                        self.next_tool_index += 1;
                        self.block_to_tool_index.insert(block_idx, tool_idx);
                        let raw_id = block.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
                        let id = decode_safe_anthropic_id(raw_id);
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: tool_idx,
                            id,
                            name,
                            thought_signature: None,
                        });
                        if let Some(inp) = block.get("input").and_then(Value::as_object)
                            && !inp.is_empty()
                        {
                            self.block_had_full_input.insert(block_idx);
                            self.block_sent_args.insert(block_idx);
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: tool_idx,
                                arguments_delta: arguments_to_string(&Value::Object(inp.clone())),
                            });
                        }
                    }
                    other => {
                        // 所有服务端内置块（server_tool_use / mcp_tool_use / code_execution_tool_use 等）统一隔离
                        if other.ends_with("_tool_use") || other.ends_with("_tool_result") {
                            self.server_blocks.insert(block_idx);
                        }
                    }
                }
            }
            "content_block_delta" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if self.server_blocks.contains(&block_idx) {
                    return events;
                }
                let delta = v.get("delta").unwrap_or(&Value::Null);
                let dty = delta.get("type").and_then(Value::as_str).unwrap_or("");
                match dty {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = delta.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                protocol: ProtocolKind::Anthropic,
                                signature: sig.to_string(),
                            });
                        }
                    }
                    "input_json_delta" => {
                        // 仅当 block_idx 已注册为真实 tool_use 才发射，彻底防止未识别服务端工具污染 tool 0
                        if !self.block_had_full_input.contains(&block_idx)
                            && let Some(&tool_idx) = self.block_to_tool_index.get(&block_idx)
                            && let Some(pj) = delta.get("partial_json").and_then(Value::as_str)
                            && !pj.is_empty()
                        {
                            self.block_sent_args.insert(block_idx);
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: tool_idx,
                                arguments_delta: pj.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                self.server_blocks.remove(&block_idx);
                self.block_had_full_input.remove(&block_idx);
                let had_args = self.block_sent_args.remove(&block_idx);
                if let Some(tool_idx) = self.block_to_tool_index.remove(&block_idx) {
                    if !had_args {
                        // 无参 tool_use 块补发 "{}"，避免下游 OpenAI Chat 等协议拼接出非法空 arguments
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: tool_idx,
                            arguments_delta: "{}".into(),
                        });
                    }
                    events.push(CanonicalStreamEvent::ToolCallEnd { index: tool_idx });
                }
            }
            "message_delta" => {
                if let Some(sr) = v
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = parse_stop_reason(Some(sr));
                }
                let u = parse_usage(v.get("usage"));
                self.usage.merge_from(u);
                if !u.is_empty() {
                    events.push(CanonicalStreamEvent::Usage(self.usage));
                }
            }
            "message_stop" => {
                self.finished = true;
                self.close_open_tools(&mut events);
                let reason = if self.had_tool && self.stop_reason == FinishReason::Stop {
                    FinishReason::ToolCalls
                } else {
                    self.stop_reason
                };
                events.push(CanonicalStreamEvent::Finish {
                    reason,
                    usage: (!self.usage.is_empty()).then_some(self.usage),
                });
            }
            "error" => {
                let err = v.get("error").unwrap_or(&Value::Null);
                self.finished = true;
                events.push(CanonicalStreamEvent::Error {
                    error_type: get_non_empty_str_val(err, &["type", "code"])
                        .unwrap_or("api_error")
                        .to_string(),
                    message: get_non_empty_str_val(err, &["message"])
                        .or_else(|| err.as_str())
                        .unwrap_or("upstream error")
                        .to_string(),
                });
            }
            _ => {
                if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                    self.finished = true;
                    events.push(CanonicalStreamEvent::Error {
                        error_type: get_non_empty_str_val(err, &["type", "status", "code"])
                            .unwrap_or("api_error")
                            .to_string(),
                        message: get_non_empty_str_val(err, &["message"])
                            .or_else(|| err.as_str())
                            .unwrap_or("upstream error")
                            .to_string(),
                    });
                }
            }
        }
        events
    }

    pub fn finish(&mut self) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut events = Vec::new();
        self.close_open_tools(&mut events);
        let reason = if self.had_tool && self.stop_reason == FinishReason::Stop {
            FinishReason::ToolCalls
        } else {
            self.stop_reason
        };
        events.push(CanonicalStreamEvent::Finish {
            reason,
            usage: (!self.usage.is_empty()).then_some(self.usage),
        });
        events
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveBlock {
    Text(usize),
    Thinking(usize),
    Tool {
        block_idx: usize,
        tool_idx: usize,
        sent_args: bool,
    },
}

struct QueuedTool {
    id: String,
    name: String,
    args: String,
    ended: bool,
}

/// Anthropic Messages 增量 SSE 编码器。
pub struct StreamEncoder {
    id: String,
    model: String,
    started: bool,
    finished: bool,
    had_tool: bool,
    next_block_idx: usize,
    active_block: Option<ActiveBlock>,
    /// 交错并行工具调用等待队列（防止向已关闭的 block 发送 delta）
    queued_tools: BTreeMap<usize, QueuedTool>,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: ensure_id_prefix(&meta.response_id, "msg_", "msg_zenpie"),
            model: meta.inbound_model,
            started: false,
            finished: false,
            had_tool: false,
            next_block_idx: 0,
            active_block: None,
            queued_tools: BTreeMap::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn ensure_started(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.started {
            self.started = true;
            let mut u = json!({
                "input_tokens": self.usage.input_tokens,
                "output_tokens": 0,
            });
            if let Some(c) = self.usage.cached_tokens {
                u["cache_read_input_tokens"] = json!(c);
            }
            if let Some(w) = self.usage.cache_write_tokens {
                u["cache_creation_input_tokens"] = json!(w);
            }
            let payload = json!({
                "type": "message_start",
                "message": {
                    "id": self.id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": u,
                }
            });
            out.push(format_sse(Some("message_start"), &payload.to_string()));
        }
    }

    fn close_active_block(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some(active) = self.active_block.take() {
            let idx = match active {
                ActiveBlock::Text(i) | ActiveBlock::Thinking(i) => i,
                ActiveBlock::Tool {
                    block_idx,
                    sent_args,
                    ..
                } => {
                    if !sent_args {
                        let empty_args = json!({
                            "type": "content_block_delta",
                            "index": block_idx,
                            "delta": {"type": "input_json_delta", "partial_json": "{}"},
                        });
                        out.push(format_sse(
                            Some("content_block_delta"),
                            &empty_args.to_string(),
                        ));
                    }
                    block_idx
                }
            };
            let payload = json!({"type": "content_block_stop", "index": idx});
            out.push(format_sse(Some("content_block_stop"), &payload.to_string()));
        }
    }

    fn open_tool_block(
        &mut self,
        tool_idx: usize,
        id: &str,
        name: &str,
        out: &mut Vec<Vec<u8>>,
    ) -> usize {
        self.close_active_block(out);
        let b_idx = self.next_block_idx;
        self.next_block_idx += 1;
        self.active_block = Some(ActiveBlock::Tool {
            block_idx: b_idx,
            tool_idx,
            sent_args: false,
        });
        let start = json!({
            "type": "content_block_start",
            "index": b_idx,
            "content_block": {
                "type": "tool_use",
                "id": encode_safe_anthropic_id(id),
                "name": name,
                "input": {},
            },
        });
        out.push(format_sse(Some("content_block_start"), &start.to_string()));
        b_idx
    }

    fn flush_queued_tools(&mut self, out: &mut Vec<Vec<u8>>) {
        let keys: Vec<usize> = self.queued_tools.keys().copied().collect();
        for tool_idx in keys {
            if let Some(qt) = self.queued_tools.remove(&tool_idx) {
                let b_idx = self.open_tool_block(tool_idx, &qt.id, &qt.name, out);
                if !qt.args.is_empty() {
                    if let Some(ActiveBlock::Tool { sent_args, .. }) = self.active_block.as_mut() {
                        *sent_args = true;
                    }
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": b_idx,
                        "delta": {"type": "input_json_delta", "partial_json": qt.args},
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                }
                self.close_active_block(out);
            }
        }
    }

    fn ensure_thinking_block(&mut self, out: &mut Vec<Vec<u8>>) -> usize {
        match self.active_block {
            Some(ActiveBlock::Thinking(i)) => i,
            _ => {
                self.close_active_block(out);
                self.flush_queued_tools(out);
                let i = self.next_block_idx;
                self.next_block_idx += 1;
                self.active_block = Some(ActiveBlock::Thinking(i));
                // Anthropic 规范：thinking content_block_start 始终包含 "signature": ""
                let start = json!({
                    "type": "content_block_start",
                    "index": i,
                    "content_block": {"type": "thinking", "thinking": "", "signature": ""},
                });
                out.push(format_sse(Some("content_block_start"), &start.to_string()));
                i
            }
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                // 延迟到首条内容/工具/结束事件再发 message_start，以便把首帧 Usage 写入 message_start.message.usage
                if !self.started {
                    if let Some(i) = id.filter(|s| !s.is_empty()) {
                        self.id = ensure_id_prefix(&i, "msg_", &self.id);
                    }
                    if self.model.is_empty()
                        && let Some(m) = model
                    {
                        self.model = m;
                    }
                }
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                self.ensure_started(&mut out);
                let idx = self.ensure_thinking_block(&mut out);
                let delta = json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {"type": "thinking_delta", "thinking": t},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
            }
            CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if protocol != ProtocolKind::Anthropic || signature.is_empty() {
                    return out;
                }
                // 仅在 thinking 块已开启时追加 signature_delta，避免凭空开启空 thinking 块
                if let Some(ActiveBlock::Thinking(idx)) = self.active_block {
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": idx,
                        "delta": {"type": "signature_delta", "signature": signature},
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                }
            }
            CanonicalStreamEvent::TextDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                self.ensure_started(&mut out);
                let idx = match self.active_block {
                    Some(ActiveBlock::Text(i)) => i,
                    _ => {
                        self.close_active_block(&mut out);
                        self.flush_queued_tools(&mut out);
                        let i = self.next_block_idx;
                        self.next_block_idx += 1;
                        self.active_block = Some(ActiveBlock::Text(i));
                        let start = json!({
                            "type": "content_block_start",
                            "index": i,
                            "content_block": {"type": "text", "text": ""},
                        });
                        out.push(format_sse(Some("content_block_start"), &start.to_string()));
                        i
                    }
                };
                let delta = json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {"type": "text_delta", "text": t},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
            }
            CanonicalStreamEvent::ToolCallStart {
                index, id, name, ..
            } => {
                self.ensure_started(&mut out);
                self.had_tool = true;
                let same_active_idx = matches!(
                    self.active_block,
                    Some(ActiveBlock::Tool { tool_idx, .. }) if tool_idx == index
                );
                if same_active_idx {
                    self.close_active_block(&mut out);
                    self.open_tool_block(index, &id, &name, &mut out);
                } else if matches!(self.active_block, Some(ActiveBlock::Tool { .. })) {
                    self.queued_tools.insert(
                        index,
                        QueuedTool {
                            id,
                            name,
                            args: String::new(),
                            ended: false,
                        },
                    );
                } else {
                    self.open_tool_block(index, &id, &name, &mut out);
                }
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if arguments_delta.is_empty() {
                    return out;
                }
                self.ensure_started(&mut out);
                if let Some(ActiveBlock::Tool {
                    block_idx,
                    tool_idx,
                    sent_args,
                }) = self.active_block.as_mut()
                    && *tool_idx == index
                {
                    *sent_args = true;
                    let b_idx = *block_idx;
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": b_idx,
                        "delta": {"type": "input_json_delta", "partial_json": arguments_delta},
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                } else if let Some(qt) = self.queued_tools.get_mut(&index) {
                    qt.args.push_str(&arguments_delta);
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                if let Some(ActiveBlock::Tool { tool_idx, .. }) = self.active_block
                    && tool_idx == index
                {
                    self.close_active_block(&mut out);
                    while let Some((&next_idx, _)) = self.queued_tools.iter().next() {
                        let Some(qt) = self.queued_tools.remove(&next_idx) else {
                            break;
                        };
                        let b_idx = self.open_tool_block(next_idx, &qt.id, &qt.name, &mut out);
                        if !qt.args.is_empty() {
                            if let Some(ActiveBlock::Tool { sent_args, .. }) =
                                self.active_block.as_mut()
                            {
                                *sent_args = true;
                            }
                            let delta = json!({
                                "type": "content_block_delta",
                                "index": b_idx,
                                "delta": {"type": "input_json_delta", "partial_json": qt.args},
                            });
                            out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                        }
                        if qt.ended {
                            self.close_active_block(&mut out);
                        } else {
                            break;
                        }
                    }
                } else if let Some(qt) = self.queued_tools.get_mut(&index) {
                    qt.ended = true;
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
                self.ensure_started(&mut out);
                self.close_active_block(&mut out);
                self.flush_queued_tools(&mut out);
                let final_reason = if self.had_tool && reason == FinishReason::Stop {
                    FinishReason::ToolCalls
                } else {
                    reason
                };
                let md = json!({
                    "type": "message_delta",
                    "delta": {
                        "stop_reason": encode_stop_reason(final_reason),
                        "stop_sequence": Value::Null,
                    },
                    "usage": encode_usage(self.usage),
                });
                out.push(format_sse(Some("message_delta"), &md.to_string()));
                let ms = json!({"type": "message_stop"});
                out.push(format_sse(Some("message_stop"), &ms.to_string()));
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                // 中断报错时不再给半成品 tool_use 补发 "{}" 或伪造闭合块
                self.active_block = None;
                self.queued_tools.clear();
                let payload = json!({
                    "type": "error",
                    "error": {"type": error_type, "message": message},
                });
                out.push(format_sse(Some("error"), &payload.to_string()));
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
