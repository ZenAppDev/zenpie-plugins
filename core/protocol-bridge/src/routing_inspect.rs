//! 协议感知路由特征提取（经 `inspect-inbound` 暴露给宿主路由，避免宿主硬编码消息结构、Agent 头与压缩短语）。

use serde_json::{Value, json};
use zenpie_plugins_kit::{header_value, hex_lower, sha256_digest};

use crate::ir::ProtocolKind;

/// 6 家 Agent 客户端的显式会话请求头（大小写不敏感，按提取优先级排序）。
pub const SESSION_HEADERS: &[&str] = &[
    "session_id",
    "session-id",
    "x-session-id",
    "x-claude-code-session-id",
    "x-opencode-session",
    "x-session-affinity",
];

const COMPACT_SYSTEM_PHRASES: &[&str] = &[
    "tasked with summarizing conversations",
    "detailed summary of the conversation so far",
    "summarize the conversation so far",
    "summary of the conversation so far",
    "context compaction",
    "conversation compaction",
    "压缩对话上下文",
    "会话摘要压缩",
];

/// 从 `metadata.user_id` 中提取会话片段；纯静态用户 ID 返回 `None`。
#[inline(never)]
pub fn extract_session_from_user_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) else {
            return None;
        };
        return map
            .get("session_id")
            .or_else(|| map.get("sessionId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    let bytes = trimmed.as_bytes();
    let needle = "session_";
    let mut search_from = 0usize;
    while let Some(rel) = trimmed[search_from..].find(needle) {
        let idx = search_from + rel;
        let boundary_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        if boundary_ok {
            let start = idx + needle.len();
            let mut end = start;
            while end < bytes.len() {
                let b = bytes[end];
                if b == b'_' {
                    let rest = &trimmed[end + 1..];
                    if rest.starts_with("account_")
                        || rest.starts_with("user_")
                        || rest.starts_with("device_")
                    {
                        break;
                    }
                    end += 1;
                } else if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-') {
                    end += 1;
                } else {
                    break;
                }
            }
            let token = trimmed[idx..end].trim_end_matches('_');
            if token.len() > needle.len() {
                return Some(token.to_string());
            }
        }
        search_from = idx + needle.len();
    }
    None
}

#[inline(never)]
fn collect_system_segments(request: &Value, protocol: ProtocolKind) -> Vec<&str> {
    let mut segs = Vec::new();
    match protocol {
        ProtocolKind::Anthropic => match request.get("system") {
            Some(Value::String(s)) if !s.is_empty() => segs.push(s.as_str()),
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    match b {
                        Value::String(s) if !s.is_empty() => segs.push(s.as_str()),
                        Value::Object(_)
                            if b.get("type").and_then(Value::as_str) == Some("text") =>
                        {
                            if let Some(t) = b
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                segs.push(t);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        },
        ProtocolKind::Gemini => {
            if let Some(parts) = request
                .pointer("/systemInstruction/parts")
                .or_else(|| request.pointer("/system_instruction/parts"))
                .and_then(Value::as_array)
            {
                for p in parts {
                    if let Some(t) = p
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        segs.push(t);
                    }
                }
            }
        }
        ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses => {
            if protocol == ProtocolKind::OpenAiResponses
                && let Some(instr) = request
                    .get("instructions")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                segs.push(instr);
            }
            let list = request
                .get("messages")
                .or_else(|| {
                    (protocol == ProtocolKind::OpenAiResponses)
                        .then(|| request.get("input"))
                        .flatten()
                })
                .and_then(Value::as_array);
            if let Some(messages) = list {
                for msg in messages {
                    let role = msg.get("role").and_then(Value::as_str).unwrap_or_default();
                    if role != "system" && role != "developer" {
                        continue;
                    }
                    match msg.get("content") {
                        Some(Value::String(s)) if !s.is_empty() => segs.push(s.as_str()),
                        Some(Value::Array(parts)) => {
                            for part in parts {
                                let ty = part.get("type").and_then(Value::as_str);
                                if matches!(ty, Some("text" | "input_text"))
                                    && let Some(t) = part
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                {
                                    segs.push(t);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    segs
}

fn is_image_block_type(ty: Option<&str>) -> bool {
    matches!(ty, Some("image" | "image_url" | "input_image"))
}

fn value_has_images(val: &Value) -> bool {
    match val {
        Value::Array(arr) => array_has_images(arr),
        Value::Object(_) => array_has_images(std::slice::from_ref(val)),
        _ => false,
    }
}

#[inline(never)]
fn array_has_images(blocks: &[Value]) -> bool {
    for block in blocks {
        let ty = block.get("type").and_then(Value::as_str);
        if is_image_block_type(ty) {
            return true;
        }
        if ty == Some("tool_result")
            && let Some(nested) = block.get("content")
            && value_has_images(nested)
        {
            return true;
        }
        if matches!(ty, Some("function_call_output" | "custom_tool_call_output"))
            && let Some(nested) = block.get("output")
            && value_has_images(nested)
        {
            return true;
        }
        if let Some(fr) = block
            .get("functionResponse")
            .or_else(|| block.get("function_response"))
            .and_then(Value::as_object)
            && let Some(parts) = fr.get("parts").and_then(Value::as_array)
            && array_has_images(parts)
        {
            return true;
        }
        if let Some(inline) = block
            .get("inlineData")
            .or_else(|| block.get("inline_data"))
            .and_then(Value::as_object)
        {
            let mime = inline
                .get("mimeType")
                .or_else(|| inline.get("mime_type"))
                .and_then(Value::as_str)
                .unwrap_or("image/png");
            if mime.to_ascii_lowercase().starts_with("image/") {
                return true;
            }
        }
        if let Some(file) = block
            .get("fileData")
            .or_else(|| block.get("file_data"))
            .and_then(Value::as_object)
            && file
                .get("mimeType")
                .or_else(|| file.get("mime_type"))
                .and_then(Value::as_str)
                .is_some_and(|m| m.to_ascii_lowercase().starts_with("image/"))
        {
            return true;
        }
    }
    false
}

#[inline(never)]
fn extract_pure_text(content: Option<&Value>) -> Option<String> {
    match content {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::new();
            for block in blocks {
                let ty = block.get("type").and_then(Value::as_str);
                if matches!(ty, Some("text" | "input_text"))
                    && let Some(t) = block
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    parts.push(t);
                }
            }
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n"))
            }
        }
        _ => None,
    }
}

#[inline(never)]
fn detect_compact(system_segments: &[&str], last_user_text: &str) -> bool {
    for seg in system_segments {
        let lower = seg.to_ascii_lowercase();
        if COMPACT_SYSTEM_PHRASES.iter().any(|p| lower.contains(p)) {
            return true;
        }
    }
    let trimmed = last_user_text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let head: String = trimmed.chars().take(128).collect();
    let head_lower = head.to_ascii_lowercase();
    if head_lower.contains("create a detailed summary of the conversation so far") {
        return true;
    }
    if head_lower.starts_with("<compact_instructions>")
        || head_lower.starts_with("<context-compaction>")
        || head_lower.starts_with("[compact]")
    {
        return true;
    }
    let trimmed_lower = trimmed.to_ascii_lowercase();
    trimmed_lower == "/compact" || trimmed_lower.starts_with("/compact ")
}

/// 提取入站请求的结构化路由特征（`raw_session_id`、`first_user_hash`、`has_images`、`is_compact`）。
#[inline(never)]
pub fn extract_routing_features(
    protocol: ProtocolKind,
    req_headers: &Value,
    request: &Value,
) -> Value {
    let system_segments = collect_system_segments(request, protocol);
    let system_first_segment = system_segments
        .iter()
        .map(|seg| crate::codecs::anthropic::strip_billing_header(seg))
        .find(|seg| !seg.trim().is_empty())
        .unwrap_or("");

    let mut has_images = false;
    let mut first_user_text: Option<String> = None;
    let mut last_user_text: Option<String> = None;

    match protocol {
        ProtocolKind::Gemini => {
            if let Some(contents) = request.get("contents").and_then(Value::as_array) {
                for item in contents {
                    if let Some(parts) = item.get("parts").and_then(Value::as_array) {
                        if !has_images && array_has_images(parts) {
                            has_images = true;
                        }
                        if item.get("role").and_then(Value::as_str).unwrap_or("user") == "user" {
                            let texts: Vec<&str> = parts
                                .iter()
                                .filter_map(|p| {
                                    p.get("text")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.is_empty())
                                })
                                .collect();
                            if !texts.is_empty() {
                                let joined = texts.join("\n");
                                if first_user_text.is_none() {
                                    first_user_text = Some(joined.clone());
                                }
                                last_user_text = Some(joined);
                            }
                        }
                    }
                }
            }
        }
        ProtocolKind::OpenAiResponses if request.get("messages").is_none() => {
            match request.get("input") {
                Some(Value::String(s)) if !s.is_empty() => {
                    first_user_text = Some(s.clone());
                    last_user_text = Some(s.clone());
                }
                Some(Value::Array(items)) => {
                    for item in items {
                        if !has_images
                            && (item.get("content").is_some_and(value_has_images)
                                || item.get("output").is_some_and(value_has_images))
                        {
                            has_images = true;
                        }
                        let role = item.get("role").and_then(Value::as_str);
                        if role == Some("user")
                            && let Some(text) = extract_pure_text(item.get("content"))
                        {
                            if first_user_text.is_none() {
                                first_user_text = Some(text.clone());
                            }
                            last_user_text = Some(text);
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {
            if let Some(messages) = request.get("messages").and_then(Value::as_array) {
                for msg in messages {
                    if !has_images
                        && let Some(blocks) = msg.get("content").and_then(Value::as_array)
                        && array_has_images(blocks)
                    {
                        has_images = true;
                    }
                    if msg.get("role").and_then(Value::as_str) == Some("user")
                        && let Some(text) = extract_pure_text(msg.get("content"))
                    {
                        if first_user_text.is_none() {
                            first_user_text = Some(text.clone());
                        }
                        last_user_text = Some(text);
                    }
                }
            }
        }
    }

    let first_user_ref = first_user_text.as_deref().unwrap_or("");
    let last_user_ref = last_user_text.as_deref().unwrap_or("");

    let first_user_hash = if first_user_ref.is_empty() {
        String::new()
    } else {
        let digest = sha256_digest(first_user_ref.as_bytes());
        hex_lower(&digest[..8])
    };

    let is_compact = detect_compact(&system_segments, last_user_ref);

    let explicit_body = request
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            request
                .pointer("/metadata/session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            request
                .pointer("/metadata/user_id")
                .and_then(Value::as_str)
                .and_then(extract_session_from_user_id)
        });

    let explicit_header = || {
        SESSION_HEADERS.iter().find_map(|name| {
            header_value(req_headers, name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
    };

    let raw_session_id = explicit_body.or_else(explicit_header).unwrap_or_else(|| {
        let mut buf = Vec::with_capacity(system_first_segment.len() + 1 + first_user_ref.len());
        buf.extend_from_slice(system_first_segment.as_bytes());
        buf.push(0u8);
        buf.extend_from_slice(first_user_ref.as_bytes());
        let digest = sha256_digest(&buf);
        format!("pfx_{}", hex_lower(&digest[..8]))
    });

    json!({
        "raw_session_id": raw_session_id,
        "first_user_hash": first_user_hash,
        "has_images": has_images,
        "is_compact": is_compact,
    })
}

/// 从任意四种入站协议请求体中提取首/末用户文本、总字符数与是否剥离了非文本块（供 `ctx.op == "extract-prompt-texts"` 消费）。
#[inline(never)]
pub fn extract_prompt_texts(protocol: ProtocolKind, request: &Value) -> Value {
    let mut first_user = String::new();
    let mut last_user = String::new();
    let mut input_chars = 0usize;
    let mut stripped_non_text = false;

    for seg in collect_system_segments(request, protocol) {
        input_chars += seg.chars().count();
    }

    let mut record_user = |txt: String| {
        if txt.is_empty() {
            return;
        }
        if first_user.is_empty() {
            first_user = txt.clone();
        }
        last_user = txt;
    };

    let scan_blocks =
        |blocks: &[Value], stripped: &mut bool, chars: &mut usize| -> Option<String> {
            let mut parts = Vec::new();
            for b in blocks {
                let ty = b.get("type").and_then(Value::as_str);
                if matches!(ty, Some("text" | "input_text" | "output_text"))
                    && let Some(t) = b
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    *chars += t.chars().count();
                    parts.push(t);
                } else if ty.is_none()
                    && let Some(t) = b
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                {
                    *chars += t.chars().count();
                    parts.push(t);
                } else {
                    *stripped = true;
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        };

    match protocol {
        ProtocolKind::Gemini => {
            if let Some(contents) = request.get("contents").and_then(Value::as_array) {
                for item in contents {
                    if let Some(parts) = item.get("parts").and_then(Value::as_array) {
                        let txt = scan_blocks(parts, &mut stripped_non_text, &mut input_chars);
                        if item.get("role").and_then(Value::as_str).unwrap_or("user") == "user"
                            && let Some(t) = txt
                        {
                            record_user(t);
                        }
                    }
                }
            }
        }
        ProtocolKind::OpenAiResponses if request.get("messages").is_none() => {
            match request.get("input") {
                Some(Value::String(s)) if !s.is_empty() => {
                    input_chars += s.chars().count();
                    record_user(s.clone());
                }
                Some(Value::Array(items)) => {
                    for item in items {
                        let role = item.get("role").and_then(Value::as_str);
                        let ty = item.get("type").and_then(Value::as_str);
                        if matches!(
                            ty,
                            Some("function_call" | "function_call_output" | "custom_tool_call")
                        ) {
                            stripped_non_text = true;
                            continue;
                        }
                        let txt = match item.get("content") {
                            Some(Value::String(s)) if !s.is_empty() => {
                                input_chars += s.chars().count();
                                Some(s.clone())
                            }
                            Some(Value::Array(blocks)) => {
                                scan_blocks(blocks, &mut stripped_non_text, &mut input_chars)
                            }
                            _ => None,
                        };
                        if role == Some("user")
                            && let Some(t) = txt
                        {
                            record_user(t);
                        }
                    }
                }
                _ => {}
            }
        }
        _ => {
            if let Some(messages) = request.get("messages").and_then(Value::as_array) {
                for msg in messages {
                    let role = msg.get("role").and_then(Value::as_str);
                    if role == Some("tool") || msg.get("tool_calls").is_some() {
                        stripped_non_text = true;
                    }
                    let txt = match msg.get("content") {
                        Some(Value::String(s)) if !s.is_empty() => {
                            input_chars += s.chars().count();
                            Some(s.clone())
                        }
                        Some(Value::Array(blocks)) => {
                            scan_blocks(blocks, &mut stripped_non_text, &mut input_chars)
                        }
                        _ => None,
                    };
                    if role == Some("user")
                        && let Some(t) = txt
                    {
                        record_user(t);
                    }
                }
            }
        }
    }

    json!({
        "first_user": first_user,
        "last_user": last_user,
        "input_chars": input_chars,
        "stripped_non_text": stripped_non_text,
    })
}
