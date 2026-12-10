//! Anthropic Messages (`POST /v1/messages`) 编解码器与增量 SSE 状态机。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalCitation, CanonicalError, CanonicalMessage, CanonicalPart, CanonicalRequest,
    CanonicalResponse, CanonicalResponseFormat, CanonicalSearchHit, CanonicalStreamEvent,
    CanonicalThinking, CanonicalTool, CanonicalToolChoice, CanonicalUsage, CanonicalUserLocation,
    CanonicalWebSearch, FileSource, FinishReason, INTERRUPTED_TOOL_NOTE, ImageSource, LineCiter,
    ProtocolKind, RequestMeta, Role, SealedThinking, WarningSink, WebSearchQuirks,
    arguments_to_string, decode_safe_anthropic_id, encode_safe_anthropic_id, ensure_id_prefix,
    ensure_object_root_schema, get_non_empty_str_val, parse_arguments_object,
};
use crate::web_search::{
    MAX_CITED_TEXT_CHARS, clip_chars, is_anthropic_web_search_type, is_deepseek_flash_model,
    match_text_citations, parse_string_list,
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

/// Claude 模型在显式关闭思考（`!th.enabled`）时的官方协议分流规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeThinkingOffRule {
    /// 常规支持 `{"type": "disabled"}`。
    Disabled,
    /// `claude-sonnet-5-5` 拒收 `disabled`，要求发送 `{"type": "between_tools"}`。
    BetweenTools,
    /// `claude-opus-5-5` 及 `fable` / `mythos` 5+ 不可关闭思考：省略 `thinking` 并默认设 `effort: "low"`。
    CannotDisable,
}

fn claude_thinking_off_rule(lower_model: &str) -> ClaudeThinkingOffRule {
    let Some((family, major, minor)) = parse_claude_family_and_version(lower_model) else {
        return ClaudeThinkingOffRule::Disabled;
    };
    match (family, major, minor) {
        ("sonnet", 5, 5) => ClaudeThinkingOffRule::BetweenTools,
        ("opus", 5, 5) => ClaudeThinkingOffRule::CannotDisable,
        ("fable" | "mythos", maj, _) if maj >= 5 => ClaudeThinkingOffRule::CannotDisable,
        _ => ClaudeThinkingOffRule::Disabled,
    }
}

/// 识别在 Anthropic 兼容端点上始终开启思考、传 `thinking.type = "disabled"` 会触发 HTTP 400（`1210` / `2013`）的非 Claude 模型。
/// 注意：基础版 `MiniMax-M3` 支持 `["none", "high"]` 开关，不能列入此表；`M2*`、`M3.1*`、`M4*` 与 `GLM 5.3+/6*` 不可传 `disabled`。
fn is_always_thinking_non_claude(lower_model: &str) -> bool {
    let bare = lower_model.rsplit('/').next().unwrap_or(lower_model);
    let stripped = bare.strip_prefix("zai-").unwrap_or(bare);
    stripped.starts_with("glm-5.3")
        || stripped.starts_with("glm-5-3")
        || stripped.starts_with("glm-5.4")
        || stripped.starts_with("glm-5-4")
        || stripped.starts_with("glm-6")
        || bare.starts_with("minimax-m2")
        || bare.starts_with("minimax-m3.1")
        || bare.starts_with("minimax-m3-1")
        || bare.starts_with("minimax-m4")
}

/// 识别在 Anthropic Messages 端点上使用 `thinking: {type: "enabled"}` + `output_config.effort` 的 GLM 5.2+ 模型。
fn is_glm_effort_messages_model(lower_model: &str) -> bool {
    let bare = lower_model.rsplit('/').next().unwrap_or(lower_model);
    let stripped = bare.strip_prefix("zai-").unwrap_or(bare);
    stripped.starts_with("glm-5.2")
        || stripped.starts_with("glm-5-2")
        || stripped.starts_with("glm-5.3")
        || stripped.starts_with("glm-5-3")
        || stripped.starts_with("glm-5.4")
        || stripped.starts_with("glm-5-4")
        || stripped.starts_with("glm-6")
}

/// 识别在 Anthropic Messages 端点上支持自适应思考 + `output_config.effort` 的 MiniMax M3.1+ / M4+ 模型。
fn is_adaptive_minimax_model(lower_model: &str) -> bool {
    let bare = lower_model.rsplit('/').next().unwrap_or(lower_model);
    bare.starts_with("minimax-m3.1")
        || bare.starts_with("minimax-m3-1")
        || bare.starts_with("minimax-m4")
        || bare.starts_with("minimax-m5")
}

/// 识别 Moonshot / Kimi 锁死采样参数的模型家族（传非官方固定 `temperature` / `top_p` 会直接返回 HTTP 400）。
fn is_kimi_locked_sampling_model(lower_model: &str) -> bool {
    lower_model.contains("kimi-k2.5")
        || lower_model.contains("kimi-k2-5")
        || lower_model.contains("kimi-k2.6")
        || lower_model.contains("kimi-k2-6")
        || lower_model.contains("kimi-k2-thinking")
        || lower_model.contains("kimi-k3")
        || lower_model.contains("kimi-for-coding")
}

/// 剥离 Claude Code 在 `system` 首块或首行注入的每轮动态计费头
/// （匹配 `^x-anthropic-billing-header:(\s*[A-Za-z_]+=[^;\s]*;)*\s*`），防止动态 `cch` 击穿跨厂商前缀缓存。
fn strip_billing_header(mut s: &str) -> &str {
    while let Some(rest) = s.strip_prefix("x-anthropic-billing-header:") {
        let mut cur = rest;
        let mut pairs = 0usize;
        loop {
            let trimmed = cur.trim_start_matches(|c: char| c.is_ascii_whitespace());
            let key_len = trimmed
                .bytes()
                .take_while(|b| b.is_ascii_alphabetic() || *b == b'_')
                .count();
            if key_len == 0 {
                break;
            }
            let after_key = &trimmed[key_len..];
            let Some(after_eq) = after_key.strip_prefix('=') else {
                break;
            };
            let val_len = after_eq
                .bytes()
                .take_while(|b| *b != b';' && !b.is_ascii_whitespace())
                .count();
            let after_val = &after_eq[val_len..];
            let Some(after_semi) = after_val.strip_prefix(';') else {
                break;
            };
            cur = after_semi;
            pairs += 1;
        }
        let after_ws = cur.trim_start_matches([' ', '\t']);
        let line_end_only =
            after_ws.is_empty() || after_ws.starts_with('\n') || after_ws.starts_with("\r\n");
        if pairs == 0 && !line_end_only {
            break;
        }
        let next = after_ws.trim_start_matches(['\r', '\n']);
        if next.trim().is_empty() {
            return "";
        }
        s = next;
    }
    s
}

/// 识别 Claude Code 延迟加载占位工具名（不应透传给下游模型）。
fn is_deferred_placeholder_tool(name: &str) -> bool {
    matches!(
        name,
        "__deferred_tools_placeholder__" | "DeferredToolPlaceholder"
    )
}

fn tool_loaded_text(name: &str) -> String {
    format!("Tool {name} is loaded and can be called now.")
}

/// 从 `tool_definition` 或 `tool_addition` 内容块中提取内联工具定义。
fn extract_inline_tool_def(block: &Value) -> Option<CanonicalTool> {
    let ty = block.get("type").and_then(Value::as_str)?;
    let def = match ty {
        "tool_definition" => block
            .get("definition")
            .filter(|v| v.is_object())
            .unwrap_or(block),
        "tool_addition" => {
            let tool_obj = block.get("tool").filter(|v| v.is_object())?;
            let tool_ty = tool_obj.get("type").and_then(Value::as_str).unwrap_or("");
            if tool_ty == "tool_definition" {
                tool_obj
                    .get("definition")
                    .filter(|v| v.is_object())
                    .unwrap_or(tool_obj)
            } else if tool_obj.get("input_schema").is_some() {
                tool_obj
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let name = def
        .get("name")
        .or_else(|| def.get("tool_name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !is_deferred_placeholder_tool(s))?;
    let description = def
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_string);
    let parameters = def
        .get("input_schema")
        .cloned()
        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
    Some(CanonicalTool {
        name: name.to_string(),
        description,
        parameters,
        strict: None,
        responses_shape: None,
    })
}

/// 将 Base64（兼容 URL-safe 与缺省 `=` 填充）解码为合法 UTF-8 文本，供 `text/plain` 文档块原生转换。
fn decode_utf8_base64(data: &str) -> Option<String> {
    let mut std_b64: String = data
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .map(|b| match b {
            b'-' => '+',
            b'_' => '/',
            other => other as char,
        })
        .collect();
    if std_b64.is_empty() {
        return None;
    }
    while !std_b64.len().is_multiple_of(4) {
        std_b64.push('=');
    }
    let raw = zenpie_plugins_kit::b64_decode(&std_b64)?;
    String::from_utf8(raw).ok()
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

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let lower_model = req.model.trim().to_ascii_lowercase();
    let is_deepseek = lower_model.contains("deepseek");
    let is_minimax = lower_model.contains("minimax");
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
                    FileSource::Base64 {
                        media_type, data, ..
                    } if media_type
                        .split(';')
                        .next()
                        .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/plain"))
                        && !data.is_empty() =>
                    {
                        if let Some(text) = decode_utf8_base64(data) {
                            rest.push(json!({
                                "type": "document",
                                "source": {
                                    "type": "text",
                                    "media_type": "text/plain",
                                    "data": text,
                                }
                            }));
                        } else {
                            warnings.warn_or_reject(
                                "degraded:file_attachment",
                                "anthropic natively supports PDF and plain-text document attachments only",
                            )?;
                            rest.push(json!({"type": "text", "text": src.attachment_text()}));
                        }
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
                        warnings.warn_or_reject(
                            "degraded:file_attachment",
                            "anthropic natively supports PDF and plain-text document attachments only",
                        )?;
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
                        // DeepSeek `/anthropic` 拒收 `redacted_thinking`（HTTP 422）
                        if is_deepseek {
                            warnings.note("dropped:redacted_thinking");
                        } else {
                            rest.push(s.raw.clone());
                        }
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
                CanonicalPart::WebSearch { .. } | CanonicalPart::Citation(_) => {}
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
    let glm_effort_messages = is_glm_effort_messages_model(&lower_model);
    let adaptive_minimax = is_adaptive_minimax_model(&lower_model);
    let uses_effort_mode = adaptive_claude || glm_effort_messages || adaptive_minimax;
    let history_missing_thinking_sig = history_has_unsigned_tool_turn(&out_msgs);
    let want_thinking = req.thinking.as_ref().is_some_and(|th| th.enabled);
    let explicit_cap_too_small_for_budget =
        !uses_effort_mode && req.max_tokens.is_some_and(|m| m <= 1024);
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
            if adaptive_claude || adaptive_minimax {
                if req.max_tokens.is_none() {
                    let min_adaptive_cap = th.effective_budget().saturating_add(8192).max(16_384);
                    if max_tokens < min_adaptive_cap {
                        max_tokens = min_adaptive_cap;
                    }
                }
                body.insert(
                    "thinking".into(),
                    json!({"type": "adaptive", "display": "summarized"}),
                );
                let effort = match th.effective_effort() {
                    "minimal" => "low",
                    "xhigh" if is_claude_4_6(&req.model) => "high",
                    other => other,
                };
                output_config.insert("effort".into(), json!(effort));
            } else if glm_effort_messages {
                body.insert("thinking".into(), json!({"type": "enabled"}));
                let is_glm_5_2 = lower_model.contains("glm-5.2") || lower_model.contains("glm-5-2");
                let effort = match th.effective_effort() {
                    "minimal" | "low" => {
                        if is_glm_5_2 {
                            "high"
                        } else {
                            "low"
                        }
                    }
                    "max" | "ultra" => "max",
                    _ => "high",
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
        } else if !th.enabled && !is_always_thinking_non_claude(&lower_model) {
            match claude_thinking_off_rule(&lower_model) {
                ClaudeThinkingOffRule::BetweenTools => {
                    body.insert("thinking".into(), json!({"type": "between_tools"}));
                }
                ClaudeThinkingOffRule::CannotDisable => {
                    let eff = match th.effort.as_deref() {
                        Some("minimal") | Some("") | None => "low",
                        Some(other) => other,
                    };
                    output_config.entry("effort").or_insert_with(|| json!(eff));
                }
                ClaudeThinkingOffRule::Disabled => {
                    body.insert("thinking".into(), json!({"type": "disabled"}));
                }
            }
        }
    }
    // DeepSeek `/anthropic` 在未传 `thinking` 时默认开启思考，若目标请求未开启思考（含被安全熔断关闭）必须显式传 `disabled`
    if is_deepseek && !thinking_enabled {
        body.insert("thinking".into(), json!({"type": "disabled"}));
    }

    body.insert("max_tokens".into(), json!(max_tokens));

    // Anthropic 启用 thinking 时禁止传 temperature / top_p / top_k；
    // Opus 4.7+ 与 Claude 5+ 已彻底废弃采样参数，Kimi K2.5+/Coding 锁死采样参数，传任意值均返回 400；
    // MiniMax 要求 temperature 落在左开右闭 `(0.0, 1.0]`，传入 0.0 会返回 400；
    // 其余未开 thinking 的 Claude 4.1+ 禁止同时传 temperature 和 top_p，且 temperature 上限为 1.0。
    if !thinking_enabled {
        if claude_refuses_sampling(&req.model) {
            if req.temperature.is_some() || req.top_p.is_some() || req.top_k.is_some() {
                warnings.note("omitted:sampling_deprecated_for_model");
            }
        } else if is_kimi_locked_sampling_model(&lower_model) {
            if req.temperature.is_some() || req.top_p.is_some() {
                warnings.note("omitted:sampling_locked_for_model");
            }
            if let Some(k) = req.top_k {
                body.insert("top_k".into(), json!(k));
            }
        } else {
            if let Some(t) = req.temperature {
                let clamped = if is_minimax {
                    if t <= 0.0 { 0.01 } else { t.min(1.0) }
                } else {
                    t.clamp(0.0, 1.0)
                };
                body.insert("temperature".into(), json!(clamped));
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

    let use_deepseek_flash_web_tools = req.web_search.as_ref().is_some_and(|ws| {
        req.web_search_quirks.deepseek_native_web_tools
            && is_deepseek_flash_model(&req.model)
            && ws.allowed_domains.is_empty()
            && ws.blocked_domains.is_empty()
            && matches!(req.tool_choice, None | Some(CanonicalToolChoice::Auto))
    });
    if use_deepseek_flash_web_tools {
        // DeepSeek flash 切换原生 deepseek_web_search 时需剥离 output_config.effort，避免搜索触发率骤降
        output_config.remove("effort");
    }

    if !output_config.is_empty() {
        body.insert("output_config".into(), Value::Object(output_config));
    }

    if !req.stop.is_empty() {
        body.insert("stop_sequences".into(), json!(req.stop));
    }

    let mut out_tools: Vec<Value> = effective_tools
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
    if let Some(ws) = &req.web_search {
        if use_deepseek_flash_web_tools {
            out_tools.push(json!({
                "type": "deepseek_web_search",
                "name": "web_search",
            }));
            out_tools.push(json!({
                "type": "deepseek_read_url",
                "name": "read_url",
            }));
        } else {
            let ws_type = ws
                .raw_version
                .as_deref()
                .filter(|v| {
                    matches!(
                        *v,
                        "web_search_20250305" | "web_search_20260209" | "web_search_20260318"
                    )
                })
                .unwrap_or("web_search_20250305");
            let mut ws_obj = json!({
                "type": ws_type,
                "name": "web_search",
            });
            if let Some(m) = ws.max_uses {
                ws_obj["max_uses"] = json!(m);
            }
            if !ws.allowed_domains.is_empty() {
                ws_obj["allowed_domains"] = json!(ws.allowed_domains);
            } else if !ws.blocked_domains.is_empty() {
                ws_obj["blocked_domains"] = json!(ws.blocked_domains);
            }
            if let Some(loc) = &ws.user_location
                && !loc.is_empty()
            {
                ws_obj["user_location"] = loc.to_flat_json(true);
            }
            out_tools.push(ws_obj);
        }
    }

    if !out_tools.is_empty() {
        body.insert("tools".into(), Value::Array(out_tools));

        let mut tc_obj = if stubbed && req.web_search.is_none() {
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
    let mut search_queries: BTreeMap<String, String> = BTreeMap::new();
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
                    if let Some(cits) = b.get("citations").and_then(Value::as_array) {
                        for c in cits {
                            if let Some(cit) = parse_anthropic_citation(c) {
                                parts.push(CanonicalPart::Citation(cit));
                            }
                        }
                    }
                }
                "server_tool_use" => {
                    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                    if matches!(name, "web_search" | "deepseek_web_search") {
                        let id = b
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("srvtoolu_0")
                            .to_string();
                        let query = b
                            .pointer("/input/query")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        search_queries.insert(id, query);
                    }
                }
                "web_search_tool_result" => {
                    let tid = b
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or("srvtoolu_0")
                        .to_string();
                    let query = search_queries.remove(&tid).unwrap_or_default();
                    let (hits, error_code) = parse_web_search_result_content(b.get("content"));
                    parts.push(CanonicalPart::WebSearch {
                        id: tid,
                        query,
                        hits,
                        error_code,
                    });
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
    let mut all_hits: Vec<CanonicalSearchHit> = Vec::new();
    let mut explicit_citations: Vec<CanonicalCitation> = Vec::new();
    let mut search_count = 0u64;
    for p in &resp.parts {
        match p {
            CanonicalPart::WebSearch { hits, .. } => {
                search_count += 1;
                all_hits.extend(hits.iter().cloned());
            }
            CanonicalPart::Citation(c) => explicit_citations.push(c.clone()),
            _ => {}
        }
    }
    let mut citations_attached = false;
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
            CanonicalPart::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                let sid = ensure_id_prefix(id, "srvtoolu_", "srvtoolu_zp_0");
                content.push(json!({
                    "type": "server_tool_use",
                    "id": sid,
                    "name": "web_search",
                    "input": {"query": query},
                }));
                content.push(json!({
                    "type": "web_search_tool_result",
                    "tool_use_id": sid,
                    "content": encode_web_search_result_content(hits, error_code.as_deref()),
                }));
            }
            CanonicalPart::Text(t) => {
                if !t.is_empty() {
                    let mut blk = json!({"type": "text", "text": t});
                    let cits = if !explicit_citations.is_empty() && !citations_attached {
                        citations_attached = true;
                        explicit_citations.clone()
                    } else if explicit_citations.is_empty() && !all_hits.is_empty() {
                        match_text_citations(t, &all_hits)
                    } else {
                        Vec::new()
                    };
                    if !cits.is_empty() {
                        blk["citations"] =
                            Value::Array(cits.iter().map(encode_anthropic_citation).collect());
                    }
                    content.push(blk);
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
    let mut final_usage = resp.usage;
    if search_count > 0 {
        final_usage.web_search_requests = Some(
            final_usage
                .web_search_requests
                .map_or(search_count, |prev| prev.max(search_count)),
        );
    }
    json!({
        "id": ensure_id_prefix(&resp.id, "msg_", &meta.response_id),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": encode_stop_reason(resp.finish_reason),
        "stop_sequence": Value::Null,
        "usage": encode_usage(final_usage),
    })
}

fn parse_anthropic_citation(c: &Value) -> Option<CanonicalCitation> {
    if c.get("type").and_then(Value::as_str) != Some("web_search_result_location") {
        return None;
    }
    let url = c
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let title = c
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cited_text = c
        .get("cited_text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Some(CanonicalCitation {
        url,
        title,
        cited_text,
        start_index: None,
        end_index: None,
    })
}

fn encode_anthropic_citation(c: &CanonicalCitation) -> Value {
    json!({
        "type": "web_search_result_location",
        "url": c.url,
        "title": c.title.as_deref(),
        "encrypted_index": "",
        "cited_text": clip_chars(&c.cited_text, MAX_CITED_TEXT_CHARS),
    })
}

fn parse_web_search_result_content(
    val: Option<&Value>,
) -> (Vec<CanonicalSearchHit>, Option<String>) {
    let Some(v) = val else {
        return (Vec::new(), None);
    };
    if let Some(obj) = v.as_object()
        && obj.get("type").and_then(Value::as_str) == Some("web_search_tool_result_error")
    {
        let code = obj
            .get("error_code")
            .and_then(Value::as_str)
            .unwrap_or("unavailable")
            .to_string();
        return (Vec::new(), Some(code));
    }
    let mut hits = Vec::new();
    if let Some(arr) = v.as_array() {
        for item in arr {
            if item.get("type").and_then(Value::as_str) == Some("web_search_tool_result_error") {
                let code = item
                    .get("error_code")
                    .and_then(Value::as_str)
                    .unwrap_or("unavailable")
                    .to_string();
                return (Vec::new(), Some(code));
            }
            let url = item
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if url.is_empty() {
                continue;
            }
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let page_age = item
                .get("page_age")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            hits.push(CanonicalSearchHit {
                title,
                url,
                snippet: String::new(),
                page_age,
            });
        }
    }
    (hits, None)
}

fn encode_web_search_result_content(
    hits: &[CanonicalSearchHit],
    error_code: Option<&str>,
) -> Value {
    if let Some(code) = error_code {
        return json!({
            "type": "web_search_tool_result_error",
            "error_code": code,
        });
    }
    Value::Array(
        hits.iter()
            .map(|h| {
                json!({
                    "type": "web_search_result",
                    "url": h.url,
                    "title": h.title,
                    "encrypted_content": "",
                    "page_age": h.page_age.as_deref(),
                })
            })
            .collect(),
    )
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
    let web_search_requests = u
        .get("server_tool_use")
        .and_then(|s| s.get("web_search_requests"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0);
    CanonicalUsage {
        input_tokens,
        output_tokens,
        total_tokens: None,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
        web_search_requests,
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
    if let Some(ws) = u.web_search_requests
        && ws > 0
    {
        obj["server_tool_use"] = json!({"web_search_requests": ws});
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
    /// 正在流式接收 query JSON 的 `server_tool_use`（`web_search` / `deepseek_web_search`）块。
    server_search_blocks: BTreeMap<usize, (String, String)>,
    /// 已闭合 `server_tool_use` 的 `id -> query` 映射，等待紧随其后的 `web_search_tool_result`。
    search_queries: BTreeMap<String, String>,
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
                    "server_tool_use" => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                        if matches!(name, "web_search" | "deepseek_web_search") {
                            let id = block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("srvtoolu_0")
                                .to_string();
                            let initial_json = block
                                .get("input")
                                .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
                                .map(Value::to_string)
                                .unwrap_or_default();
                            self.server_search_blocks
                                .insert(block_idx, (id, initial_json));
                        } else {
                            self.server_blocks.insert(block_idx);
                        }
                    }
                    "web_search_tool_result" => {
                        let tid = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("srvtoolu_0")
                            .to_string();
                        let query = self.search_queries.remove(&tid).unwrap_or_default();
                        let (hits, error_code) =
                            parse_web_search_result_content(block.get("content"));
                        events.push(CanonicalStreamEvent::WebSearch {
                            id: tid,
                            query,
                            hits,
                            error_code,
                        });
                        self.server_blocks.insert(block_idx);
                    }
                    other => {
                        // 其余服务端内置块（mcp_tool_use / code_execution_tool_use 等）统一隔离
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
                if let Some((_, buf)) = self.server_search_blocks.get_mut(&block_idx) {
                    if dty == "input_json_delta"
                        && let Some(pj) = delta.get("partial_json").and_then(Value::as_str)
                    {
                        buf.push_str(pj);
                    }
                    return events;
                }
                match dty {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    "citations_delta" => {
                        if let Some(cit) = delta.get("citation").and_then(parse_anthropic_citation)
                        {
                            events.push(CanonicalStreamEvent::Citation(cit));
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
                if let Some((id, raw_json)) = self.server_search_blocks.remove(&block_idx) {
                    let query = serde_json::from_str::<Value>(&raw_json)
                        .ok()
                        .and_then(|v| v.get("query").and_then(Value::as_str).map(str::to_string))
                        .unwrap_or_default();
                    self.search_queries.insert(id, query);
                    return events;
                }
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
    citer: LineCiter,
    pending_citations: Vec<CanonicalCitation>,
    search_count: u64,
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
            citer: LineCiter::default(),
            pending_citations: Vec::new(),
            search_count: 0,
            usage: CanonicalUsage::default(),
        }
    }

    fn emit_text_chunk_with_citations(
        &mut self,
        chunk: String,
        cits: Vec<CanonicalCitation>,
        out: &mut Vec<Vec<u8>>,
    ) {
        if chunk.is_empty() {
            return;
        }
        self.ensure_started(out);
        let mut all_cits = std::mem::take(&mut self.pending_citations);
        all_cits.extend(cits);
        if !all_cits.is_empty() && !chunk.trim().is_empty() {
            self.close_active_block(out);
            self.flush_queued_tools(out);
            let i = self.next_block_idx;
            self.next_block_idx += 1;
            let start = json!({
                "type": "content_block_start",
                "index": i,
                "content_block": {"type": "text", "text": ""},
            });
            out.push(format_sse(Some("content_block_start"), &start.to_string()));
            for cit in &all_cits {
                let cdelta = json!({
                    "type": "content_block_delta",
                    "index": i,
                    "delta": {
                        "type": "citations_delta",
                        "citation": encode_anthropic_citation(cit),
                    },
                });
                out.push(format_sse(Some("content_block_delta"), &cdelta.to_string()));
            }
            let tdelta = json!({
                "type": "content_block_delta",
                "index": i,
                "delta": {"type": "text_delta", "text": chunk},
            });
            out.push(format_sse(Some("content_block_delta"), &tdelta.to_string()));
            let stop = json!({"type": "content_block_stop", "index": i});
            out.push(format_sse(Some("content_block_stop"), &stop.to_string()));
            return;
        }
        let idx = match self.active_block {
            Some(ActiveBlock::Text(i)) => i,
            _ => {
                self.close_active_block(out);
                self.flush_queued_tools(out);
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
            "delta": {"type": "text_delta", "text": chunk},
        });
        out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
    }

    fn flush_citer(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some((chunk, cits)) = self.citer.flush() {
            self.emit_text_chunk_with_citations(chunk, cits, out);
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
                for (chunk, cits) in self.citer.feed(&t) {
                    self.emit_text_chunk_with_citations(chunk, cits, &mut out);
                }
            }
            CanonicalStreamEvent::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                self.flush_citer(&mut out);
                self.ensure_started(&mut out);
                self.close_active_block(&mut out);
                self.flush_queued_tools(&mut out);
                self.search_count += 1;
                self.citer.arm(&hits);
                let sid = ensure_id_prefix(&id, "srvtoolu_", "srvtoolu_zp_0");
                let use_idx = self.next_block_idx;
                self.next_block_idx += 1;
                let use_start = json!({
                    "type": "content_block_start",
                    "index": use_idx,
                    "content_block": {
                        "type": "server_tool_use",
                        "id": sid,
                        "name": "web_search",
                        "input": {},
                    },
                });
                out.push(format_sse(
                    Some("content_block_start"),
                    &use_start.to_string(),
                ));
                let use_delta = json!({
                    "type": "content_block_delta",
                    "index": use_idx,
                    "delta": {
                        "type": "input_json_delta",
                        "partial_json": json!({"query": query}).to_string(),
                    },
                });
                out.push(format_sse(
                    Some("content_block_delta"),
                    &use_delta.to_string(),
                ));
                let use_stop = json!({"type": "content_block_stop", "index": use_idx});
                out.push(format_sse(
                    Some("content_block_stop"),
                    &use_stop.to_string(),
                ));

                let res_idx = self.next_block_idx;
                self.next_block_idx += 1;
                let res_start = json!({
                    "type": "content_block_start",
                    "index": res_idx,
                    "content_block": {
                        "type": "web_search_tool_result",
                        "tool_use_id": sid,
                        "content": encode_web_search_result_content(&hits, error_code.as_deref()),
                    },
                });
                out.push(format_sse(
                    Some("content_block_start"),
                    &res_start.to_string(),
                ));
                let res_stop = json!({"type": "content_block_stop", "index": res_idx});
                out.push(format_sse(
                    Some("content_block_stop"),
                    &res_stop.to_string(),
                ));
            }
            CanonicalStreamEvent::Citation(cit) => {
                self.pending_citations.push(cit);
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
                if self.search_count > 0 {
                    self.usage.web_search_requests = Some(
                        self.usage
                            .web_search_requests
                            .map_or(self.search_count, |prev| prev.max(self.search_count)),
                    );
                }
                self.flush_citer(&mut out);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::LossyMode;

    #[test]
    fn v1_strips_claude_code_billing_header_across_system_shapes() {
        let make_turn = |cch: &str| {
            json!({
                "model": "claude-opus-4-6",
                "max_tokens": 1024,
                "system": [
                    {
                        "type": "text",
                        "text": format!("x-anthropic-billing-header: cc_version=2.1.114.aff; cc_entrypoint=sdk-cli; cch={cch};")
                    },
                    {
                        "type": "text",
                        "text": "You are a Claude agent, built on Anthropic's Claude Agent SDK."
                    },
                    {
                        "type": "text",
                        "text": "Follow workspace rules."
                    }
                ],
                "messages": [{"role": "user", "content": "hi"}]
            })
        };
        let mut w1 = WarningSink::new(LossyMode::Strict);
        let mut w2 = WarningSink::new(LossyMode::Strict);
        let r1 = decode_request(&make_turn("9ebf3"), "m", false, &mut w1).unwrap();
        let r2 = decode_request(&make_turn("0218c"), "m", false, &mut w2).unwrap();
        assert_eq!(r1.system, r2.system);
        assert_eq!(
            r1.system,
            vec![
                "You are a Claude agent, built on Anthropic's Claude Agent SDK.",
                "Follow workspace rules.",
            ]
        );

        // String system with inline billing header (no newline)
        let mut w = WarningSink::new(LossyMode::Strict);
        let inline_req = json!({
            "model": "m",
            "system": "x-anthropic-billing-header: cc_version=2.1.114.aff; cch=0218c;You are <it>.",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let r_inline = decode_request(&inline_req, "m", false, &mut w).unwrap();
        assert_eq!(r_inline.system, vec!["You are <it>."]);

        // Block with leading billing line + newline(s)
        let multiline_req = json!({
            "model": "m",
            "system": [{"type": "text", "text": "x-anthropic-billing-header: cch=0218c;\n\nYou are it."}],
            "messages": [{"role": "user", "content": "hi"}]
        });
        let r_multi = decode_request(&multiline_req, "m", false, &mut w).unwrap();
        assert_eq!(r_multi.system, vec!["You are it."]);

        // System consisting solely of the billing line -> empty system
        let only_billing_req = json!({
            "model": "m",
            "system": [{"type": "text", "text": "x-anthropic-billing-header: cc_version=2.1.114.aff; cch=0218c;"}],
            "messages": [{"role": "user", "content": "hi"}]
        });
        let r_empty = decode_request(&only_billing_req, "m", false, &mut w).unwrap();
        assert!(r_empty.system.is_empty());

        // Mid-sentence mention, non-key=value prose, and user message content must remain untouched
        let keep_req = json!({
            "model": "m",
            "system": [
                {"type": "text", "text": "Rules mention x-anthropic-billing-header: cch=1; here"},
                {"type": "text", "text": "x-anthropic-billing-header: is documented above"}
            ],
            "messages": [{"role": "user", "content": "x-anthropic-billing-header: cch=1;"}]
        });
        let r_keep = decode_request(&keep_req, "m", false, &mut w).unwrap();
        assert_eq!(
            r_keep.system,
            vec![
                "Rules mention x-anthropic-billing-header: cch=1; here",
                "x-anthropic-billing-header: is documented above",
            ]
        );
        assert_eq!(
            r_keep.messages[0].parts,
            vec![CanonicalPart::Text(
                "x-anthropic-billing-header: cch=1;".into()
            )]
        );
    }

    #[test]
    fn v2_deferred_tools_tool_search_references_and_inline_definitions() {
        let req_json = json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 1024,
            "tools": [
                {
                    "name": "__deferred_tools_placeholder__",
                    "description": "Reserved placeholder",
                    "input_schema": {"type": "object", "properties": {}}
                },
                {
                    "name": "DeferredToolPlaceholder",
                    "description": "Legacy placeholder",
                    "input_schema": {"type": "object", "properties": {}}
                },
                {
                    "name": "mcp__gh__get_pr",
                    "description": "Explicit top-level schema wins",
                    "input_schema": {
                        "type": "object",
                        "properties": {"number": {"type": "integer"}},
                        "required": ["number"]
                    }
                }
            ],
            "messages": [
                {
                    "role": "system",
                    "content": [
                        {
                            "type": "tool_addition",
                            "tool": {
                                "type": "tool_definition",
                                "definition": {
                                    "name": "mcp__gh__get_pr",
                                    "description": "Inline duplicate should not clobber explicit",
                                    "input_schema": {"type": "object", "properties": {}}
                                }
                            }
                        },
                        {
                            "type": "tool_addition",
                            "tool": {
                                "name": "mcp__slack__post",
                                "description": "Post to channel",
                                "input_schema": {
                                    "type": "object",
                                    "properties": {"channel": {"type": "string"}}
                                }
                            }
                        }
                    ]
                },
                {"role": "user", "content": [
                    {"type": "text", "text": "Find and call GitHub and DB tools"},
                    {"type": "tool_removal", "tool_name": "old_tool"},
                    {"type": "tool_reference", "tool_name": "bare_msg_ref"}
                ]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "ToolSearch", "input": {"query": "github"}},
                    {"type": "tool_use", "id": "toolu_2", "name": "ToolSearch", "input": {"query": "db"}}
                ]},
                {"role": "user", "content": [
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_1",
                        "content": [
                            {"type": "tool_reference", "tool_name": "mcp__gh__get_pr"},
                            {"type": "tool_reference", "name": "mcp__slack__post"}
                        ]
                    },
                    {
                        "type": "tool_result",
                        "tool_use_id": "toolu_2",
                        "content": [
                            {
                                "type": "tool_definition",
                                "definition": {
                                    "name": "mcp__db__query",
                                    "description": "Run SQL query",
                                    "input_schema": {
                                        "type": "object",
                                        "properties": {"sql": {"type": "string"}}
                                    }
                                }
                            },
                            {
                                "type": "tool_definition",
                                "name": "mcp__db__ping",
                                "description": "Ping DB",
                                "input_schema": {"type": "object", "properties": {}}
                            }
                        ]
                    }
                ]},
                {
                    "role": "user",
                    "content": [
                        {"type": "tool_removal", "tool_name": "mcp__db__ping"}
                    ]
                }
            ]
        });

        let mut w = WarningSink::new(LossyMode::Strict);
        let req = decode_request(&req_json, "claude-sonnet-4-6", false, &mut w).unwrap();

        let tool_names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            tool_names,
            vec![
                "mcp__gh__get_pr",
                "mcp__slack__post",
                "mcp__db__query",
                "mcp__db__ping",
            ]
        );
        assert_eq!(
            req.tools[0].description.as_deref(),
            Some("Explicit top-level schema wins")
        );
        assert_eq!(req.tools[0].parameters["required"], json!(["number"]));

        // Metadata-only messages (system tool_addition & trailing tool_removal) produce no turns
        assert_eq!(req.messages.len(), 3);
        assert_eq!(
            req.messages[0].parts,
            vec![CanonicalPart::Text(
                "Find and call GitHub and DB tools".into()
            )]
        );
        match &req.messages[2].parts[0] {
            CanonicalPart::ToolResult { content, .. } => {
                assert_eq!(
                    content,
                    "Tool mcp__gh__get_pr is loaded and can be called now.\nTool mcp__slack__post is loaded and can be called now."
                );
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        match &req.messages[2].parts[1] {
            CanonicalPart::ToolResult { content, .. } => {
                assert_eq!(
                    content,
                    "Tool mcp__db__query is loaded and can be called now.\nTool mcp__db__ping is loaded and can be called now."
                );
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[test]
    fn v2_system_role_in_messages_hoisting_reminders_and_turn_effort() {
        let req_json = json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 4096,
            "system": "Top system.",
            "thinking": {"type": "enabled", "budget_tokens": 31999},
            "messages": [
                {
                    "role": "system",
                    "content": "x-anthropic-billing-header: cch=abc12;\nHoisted early system."
                },
                {
                    "role": "system",
                    "content": [],
                    "output_config": {"effort": "low"}
                },
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi there"},
                {
                    "role": "system",
                    "content": [{"type": "text", "text": "Mid-turn reminder."}],
                    "output_config": {"effort": "high"}
                },
                {"role": "user", "content": "Continue"}
            ]
        });

        let mut w = WarningSink::new(LossyMode::Strict);
        let req = decode_request(&req_json, "claude-sonnet-4-6", false, &mut w).unwrap();
        assert_eq!(req.system, vec!["Top system.", "Hoisted early system."]);
        assert_eq!(req.messages.len(), 4);
        assert_eq!(req.messages[0].role, Role::User);
        assert_eq!(req.messages[1].role, Role::Assistant);
        assert_eq!(
            req.messages[2],
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text(
                    "<system-reminder>\nMid-turn reminder.\n</system-reminder>".into()
                )],
            }
        );
        assert_eq!(req.messages[3].role, Role::User);
        // Latest per-turn output_config.effort ("high") wins over budget_tokens (31999 -> "xhigh")
        let th = req.thinking.expect("thinking must be present");
        assert!(th.enabled);
        assert_eq!(th.effort.as_deref(), Some("high"));

        // Without top-level `thinking`, per-turn output_config.effort alone must NOT enable thinking
        let no_think_json = json!({
            "model": "claude-sonnet-4-6",
            "messages": [
                {"role": "system", "content": "", "output_config": {"effort": "high"}},
                {"role": "user", "content": "Title"}
            ]
        });
        let no_think = decode_request(&no_think_json, "claude-sonnet-4-6", false, &mut w).unwrap();
        assert!(no_think.thinking.is_none());
        assert_eq!(no_think.messages.len(), 1);
    }

    #[test]
    fn d3_v10_video_decoding_plain_text_document_and_strict_file_contract() {
        // 1. Decode `video` blocks (base64 default video/mp4, explicit media_type, and url)
        let video_req = json!({
            "model": "MiniMax-M2.7",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "video", "source": {"type": "base64", "data": "AAAA"}},
                    {"type": "video", "source": {"type": "url", "media_type": "video/webm", "url": "https://example.com/v.webm"}}
                ]
            }]
        });
        let mut w = WarningSink::new(LossyMode::Strict);
        let decoded = decode_request(&video_req, "MiniMax-M2.7", false, &mut w).unwrap();
        assert_eq!(
            decoded.messages[0].parts,
            vec![
                CanonicalPart::File(FileSource::Base64 {
                    media_type: "video/mp4".into(),
                    data: "AAAA".into(),
                    filename: None,
                }),
                CanonicalPart::File(FileSource::Url {
                    media_type: Some("video/webm".into()),
                    url: "https://example.com/v.webm".into(),
                    filename: None,
                }),
            ]
        );

        // 2. Encode valid UTF-8 base64 `text/plain` natively as Anthropic text document in strict mode
        let plain_b64 = zenpie_plugins_kit::b64_encode(b"Hello, Anthropic plain text!\n");
        let txt_ir = CanonicalRequest {
            model: "claude-sonnet-4-6".into(),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::File(FileSource::Base64 {
                    media_type: "text/plain; charset=utf-8".into(),
                    data: plain_b64.trim_end_matches('=').to_string(),
                    filename: Some("notes.txt".into()),
                })],
            }],
            ..Default::default()
        };
        let mut strict_w = WarningSink::new(LossyMode::Strict);
        let encoded_txt = encode_request(&txt_ir, &mut strict_w).unwrap();
        assert_eq!(
            encoded_txt["messages"][0]["content"][0],
            json!({
                "type": "document",
                "source": {
                    "type": "text",
                    "media_type": "text/plain",
                    "data": "Hello, Anthropic plain text!\n"
                }
            })
        );
        assert!(strict_w.into_vec().is_empty());

        // 3. Unsupported binary attachment (`audio/wav` or foreign `file_id`) rejected in strict, degraded in best_effort
        for bad_src in [
            FileSource::Base64 {
                media_type: "audio/wav".into(),
                data: "UklGRg==".into(),
                filename: None,
            },
            FileSource::Url {
                media_type: Some("application/pdf".into()),
                url: "file-openai123".into(),
                filename: None,
            },
        ] {
            let bad_ir = CanonicalRequest {
                model: "claude-sonnet-4-6".into(),
                messages: vec![CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::File(bad_src)],
                }],
                ..Default::default()
            };
            let mut sw = WarningSink::new(LossyMode::Strict);
            let err = encode_request(&bad_ir, &mut sw)
                .expect_err("strict mode must reject unsupported binary/foreign file");
            assert!(err.to_string().contains("degraded:file_attachment"));

            let mut bw = WarningSink::new(LossyMode::BestEffort);
            let ok = encode_request(&bad_ir, &mut bw).unwrap();
            assert_eq!(ok["messages"][0]["content"][0]["type"], "text");
            assert!(
                bw.into_vec()
                    .iter()
                    .any(|code| code == "degraded:file_attachment")
            );
        }
    }

    #[test]
    fn d5_adaptive_claude_default_max_tokens_raised_while_explicit_preserved() {
        for (effort, expected_cap) in [
            ("low", 16_384u64),
            ("medium", 18_192),
            ("high", 32_192),
            ("xhigh", 36_192),
            ("max", 40_192),
        ] {
            let ir = CanonicalRequest {
                model: "claude-opus-4-7".into(),
                max_tokens: None,
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some(effort.into()),
                }),
                messages: vec![CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text("solve".into())],
                }],
                ..Default::default()
            };
            let mut w = WarningSink::new(LossyMode::Strict);
            let out = encode_request(&ir, &mut w).unwrap();
            assert_eq!(out["max_tokens"], json!(expected_cap), "effort={effort}");
            assert_eq!(out["thinking"]["type"], "adaptive");
        }

        // Explicit max_tokens must never be overridden
        let explicit_ir = CanonicalRequest {
            model: "claude-sonnet-4-6".into(),
            max_tokens: Some(2048),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("high".into()),
            }),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("solve".into())],
            }],
            ..Default::default()
        };
        let mut w = WarningSink::new(LossyMode::Strict);
        let out = encode_request(&explicit_ir, &mut w).unwrap();
        assert_eq!(out["max_tokens"], json!(2048));
    }

    #[test]
    fn v3_thinking_off_rules_sonnet_5_5_opus_5_5_fable_and_always_thinking_models() {
        // 1. decode_request treats `between_tools` as enabled: false
        let mut w = WarningSink::new(LossyMode::Strict);
        let bt_req = json!({
            "model": "claude-sonnet-5-5",
            "thinking": {"type": "between_tools"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        let decoded = decode_request(&bt_req, "claude-sonnet-5-5", false, &mut w).unwrap();
        assert_eq!(
            decoded.thinking,
            Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            })
        );

        let make_off_ir = |model: &str| CanonicalRequest {
            model: model.into(),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("hi".into())],
            }],
            ..Default::default()
        };

        // 2. claude-sonnet-5-5 -> thinking: {"type": "between_tools"}
        for m in ["claude-sonnet-5-5", "claude-5.5-sonnet"] {
            let out = encode_request(&make_off_ir(m), &mut w).unwrap();
            assert_eq!(out["thinking"], json!({"type": "between_tools"}), "{m}");
        }

        // 3. claude-opus-5-5 / fable 5+ / mythos 5+ -> omit thinking, set output_config.effort = "low"
        for m in ["claude-opus-5-5", "claude-fable-5", "claude-mythos-5-1"] {
            let out = encode_request(&make_off_ir(m), &mut w).unwrap();
            assert!(out.get("thinking").is_none(), "{m}: {out}");
            assert_eq!(out["output_config"]["effort"], "low", "{m}");
        }

        // 4. Always-thinking non-Claude models -> omit thinking (no `disabled` 1210/2013 400)
        for m in [
            "glm-5.3",
            "z-ai/glm-5.3-flash",
            "z-ai/glm-6",
            "MiniMax-M2.5",
            "MiniMax-M2.7",
            "minimax/MiniMax-M3.1-Flash",
            "MiniMax-M4",
        ] {
            let out = encode_request(&make_off_ir(m), &mut w).unwrap();
            assert!(out.get("thinking").is_none(), "{m}: {out}");
        }
        // Base MiniMax-M3 supports toggle ["none", "high"] -> emits `thinking: {"type": "disabled"}`
        let out_m3 = encode_request(&make_off_ir("MiniMax-M3"), &mut w).unwrap();
        assert_eq!(out_m3["thinking"], json!({"type": "disabled"}));

        // 5. Standard Claude models -> thinking: {"type": "disabled"}
        let out_46 = encode_request(&make_off_ir("claude-sonnet-4-6"), &mut w).unwrap();
        assert_eq!(out_46["thinking"], json!({"type": "disabled"}));
    }

    #[test]
    fn v7_v10_v11_v12_non_claude_anthropic_upstreams() {
        let mut w = WarningSink::new(LossyMode::BestEffort);

        // 1. DeepSeek `/anthropic`: defaults to thinking ON if omitted -> must emit `disabled` when !thinking_enabled,
        //    and must drop `redacted_thinking` (`SealedThinking`) to avoid HTTP 422.
        let ds_default_off = CanonicalRequest {
            model: "deepseek-chat".into(),
            thinking: None,
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("title".into())],
            }],
            ..Default::default()
        };
        let ds_out1 = encode_request(&ds_default_off, &mut w).unwrap();
        assert_eq!(ds_out1["thinking"], json!({"type": "disabled"}));

        // DeepSeek with `redacted_thinking` + unsigned tool turn -> drops `redacted_thinking` and disables thinking
        let ds_sealed_tool = CanonicalRequest {
            model: "deepseek/deepseek-reasoner".into(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: Some(8192),
                effort: Some("medium".into()),
            }),
            tools: vec![CanonicalTool {
                name: "ls".into(),
                description: None,
                parameters: json!({"type": "object", "properties": {}}),
                strict: None,
                responses_shape: None,
            }],
            messages: vec![
                CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text("run".into())],
                },
                CanonicalMessage {
                    role: Role::Assistant,
                    parts: vec![
                        CanonicalPart::Thinking {
                            text: String::new(),
                            signature: None,
                            signature_protocol: Some(ProtocolKind::Anthropic),
                            sealed: Some(SealedThinking {
                                protocol: ProtocolKind::Anthropic,
                                raw: json!({"type": "redacted_thinking", "data": "enc_blob"}),
                            }),
                        },
                        CanonicalPart::ToolCall {
                            id: "call_1".into(),
                            name: "ls".into(),
                            arguments: json!({}),
                            thought_signature: None,
                        },
                    ],
                },
                CanonicalMessage {
                    role: Role::Tool,
                    parts: vec![CanonicalPart::ToolResult {
                        call_id: "call_1".into(),
                        name: Some("ls".into()),
                        content: "ok".into(),
                        images: Vec::new(),
                        is_error: false,
                    }],
                },
            ],
            ..Default::default()
        };
        let ds_out2 = encode_request(&ds_sealed_tool, &mut w).unwrap();
        assert_eq!(ds_out2["thinking"], json!({"type": "disabled"}));
        assert!(
            !ds_out2["messages"]
                .to_string()
                .contains("redacted_thinking"),
            "deepseek must never receive redacted_thinking: {ds_out2}"
        );

        // 2. MiniMax `/anthropic`: temperature clamped to (0.0, 1.0]
        for (in_temp, expected) in [(0.0, 0.01), (-0.3, 0.01), (0.4, 0.4), (1.5, 1.0)] {
            let mm_ir = CanonicalRequest {
                model: "MiniMax-M2.7".into(),
                temperature: Some(in_temp),
                messages: vec![CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text("hi".into())],
                }],
                ..Default::default()
            };
            let mm_out = encode_request(&mm_ir, &mut w).unwrap();
            assert_eq!(mm_out["temperature"], json!(expected), "in_temp={in_temp}");
        }

        // 3. Kimi `/anthropic`: locked sampling models omit temperature and top_p
        for m in [
            "kimi-k2.5",
            "kimi-k2.6",
            "kimi-k2-thinking",
            "kimi-k3",
            "kimi-for-coding",
            "moonshotai/kimi-k2.5",
        ] {
            let kimi_ir = CanonicalRequest {
                model: m.into(),
                temperature: Some(0.0),
                top_p: Some(0.9),
                messages: vec![CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text("hi".into())],
                }],
                ..Default::default()
            };
            let kimi_out = encode_request(&kimi_ir, &mut w).unwrap();
            assert!(kimi_out.get("temperature").is_none(), "{m}: {kimi_out}");
            assert!(kimi_out.get("top_p").is_none(), "{m}: {kimi_out}");
        }

        // 4. Qwen `/apps/anthropic`: never emits `thinking.display`
        let qwen_ir = CanonicalRequest {
            model: "qwen3-coder-plus".into(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: Some(4096),
                effort: Some("low".into()),
            }),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("code".into())],
            }],
            ..Default::default()
        };
        let qwen_out = encode_request(&qwen_ir, &mut w).unwrap();
        assert_eq!(qwen_out["thinking"]["type"], "enabled");
        assert!(qwen_out["thinking"].get("display").is_none());
    }
}
