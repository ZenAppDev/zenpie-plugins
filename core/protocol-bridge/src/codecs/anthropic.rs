//! Anthropic Messages (`POST /v1/messages`) 编解码器与增量 SSE 状态机。

mod request_decode;
mod request_encode;
mod response;
mod stream_decode;
mod stream_encode;
#[cfg(test)]
mod tests;
mod thinking_cache;

pub use request_decode::decode_request;
pub use request_encode::encode_request;
pub use response::{decode_error, decode_response, encode_error, encode_response};
pub use stream_decode::StreamDecoder;
pub use stream_encode::StreamEncoder;

use crate::ir::CanonicalTool;
use serde_json::{Map, Value, json};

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

/// 识别官方 Claude 模型家族（仅官方 Claude 强校验 `thinking.signature` 加密签名）。
pub(crate) fn is_claude_family_model(lower_model: &str) -> bool {
    if parse_claude_family_and_version(lower_model).is_some() {
        return true;
    }
    let bare = lower_model.rsplit('/').next().unwrap_or(lower_model);
    bare.starts_with("claude-") || bare == "claude"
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

/// 识别基础版 `MiniMax-M3`（可开关思考、无强度档位，开启时仅接受 `thinking: {type: "adaptive"}`）。
pub(crate) fn is_minimax_m3_base_model(lower_model: &str) -> bool {
    let bare = lower_model.rsplit('/').next().unwrap_or(lower_model);
    bare == "minimax-m3" || (bare.starts_with("minimax-m3-") && !bare.starts_with("minimax-m3-1"))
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

pub(crate) fn strip_billing_header(mut s: &str) -> &str {
    while let Some(rest) = s.strip_prefix("x-anthropic-billing-header:") {
        let mut cur = rest;
        let mut pairs = 0usize;
        loop {
            let trimmed = cur.trim_start_matches([' ', '\t']);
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
            if let Some(after_semi) = after_val.strip_prefix(';') {
                cur = after_semi;
                pairs += 1;
            } else {
                let tail = after_val.trim_start_matches([' ', '\t']);
                if tail.is_empty() || tail.starts_with('\n') || tail.starts_with("\r\n") {
                    cur = tail;
                    pairs += 1;
                }
                break;
            }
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

/// 返回 `(supports_max, supports_xhigh)` 供 OpenAI Chat / Responses 编解码器复用 Claude 家族档位能力。
pub(crate) fn claude_effort_caps(bare: &str) -> (bool, bool) {
    if bare.contains("fable") || bare.contains("mythos") {
        return (true, true);
    }
    let Some((family, maj, min)) = parse_claude_family_and_version(bare) else {
        return (false, false);
    };
    if family == "fable" || family == "mythos" || maj >= 5 || (maj == 4 && min >= 7) {
        (true, true)
    } else if (maj == 4 && min == 6)
        || ((maj == 4 && min <= 5) || (maj == 3 && min >= 7))
            && !(family == "opus" && maj == 4 && min == 5)
    {
        (true, false)
    } else {
        (false, false)
    }
}

pub(crate) fn parse_claude_family_and_version(lower: &str) -> Option<(&'static str, u32, u32)> {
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
