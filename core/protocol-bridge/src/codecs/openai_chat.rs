//! OpenAI Chat Completions (`POST /v1/chat/completions`) 编解码器与增量 SSE 状态机。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalCitation, CanonicalError, CanonicalMessage, CanonicalPart, CanonicalRequest,
    CanonicalResponse, CanonicalResponseFormat, CanonicalSearchHit, CanonicalStreamEvent,
    CanonicalThinking, CanonicalTool, CanonicalToolChoice, CanonicalUsage, CanonicalUserLocation,
    CanonicalWebSearch, FileSource, FinishReason, GEMINI_SKIP_THOUGHT_SIGNATURE,
    INTERRUPTED_TOOL_NOTE, ImageSource, JsonWholeTracker, LineCiter, PromptUsageTracker,
    RequestMeta, Role, WarningSink, WebSearchQuirks, arguments_to_string, bound_call_id_max,
    ensure_id_prefix, ensure_object_root_schema, get_non_empty_str_val, get_u64_any,
    merge_consecutive_turns, parse_arguments_object, parse_data_url, resolve_local_ref,
};
use crate::web_search::match_text_citations;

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

fn bare_model_lower(model: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    lower.rsplit('/').next().unwrap_or(&lower).to_string()
}

fn is_deepseek_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare.contains("deepseek") || lower.starts_with("deepseek/") || lower.starts_with("deepseek-ai/")
}

fn is_deepseek_reasoner_model(model: &str) -> bool {
    bare_model_lower(model).contains("deepseek-reasoner")
}

fn is_deepseek_always_thinking_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    bare.contains("deepseek-reasoner") || bare.starts_with("deepseek-r1")
}

fn is_glm_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    bare == "glm"
        || bare.starts_with("glm-")
        || bare.starts_with("chatglm")
        || bare.starts_with("zai-glm-")
}

/// `glm-5.3*` / `glm-5.4*` 始终开启思考，传 `thinking.type = "disabled"` 会触发智谱 HTTP 400（code `1210`）。
fn is_glm_always_thinking_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    let stripped = bare.strip_prefix("zai-").unwrap_or(&bare);
    stripped.starts_with("glm-5.3")
        || stripped.starts_with("glm-5-3")
        || stripped.starts_with("glm-5.4")
        || stripped.starts_with("glm-5-4")
}

/// `glm-5.2+`（含 `glm-5.3*` / `glm-5.4*` / `glm-6*`）支持显式 `reasoning_effort` 档位。
fn is_glm_effort_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    let stripped = bare.strip_prefix("zai-").unwrap_or(&bare);
    let Some(rest) = stripped.strip_prefix("glm-") else {
        return false;
    };
    let mut parts = rest.split(['.', '-']);
    let Some(maj) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return false;
    };
    if maj >= 6 {
        return true;
    }
    if maj == 5
        && let Some(min) = parts.next().and_then(|s| s.parse::<u32>().ok())
    {
        return min >= 2;
    }
    false
}

fn is_minimax_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare.starts_with("minimax") || lower.starts_with("minimax/")
}

fn is_kimi_or_moonshot_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare == "kimi"
        || bare.starts_with("kimi-")
        || bare.starts_with("moonshot-")
        || lower.starts_with("moonshotai/")
        || lower.starts_with("kimi/")
}

/// 判断是否为 `kimi-k2.5+` / `kimi-k2.6+` / `kimi-k3+` / `kimi-for-coding*` 系列模型。
fn is_kimi_modern_k_series(bare: &str) -> bool {
    if bare.starts_with("kimi-for-coding") {
        return true;
    }
    if let Some(rest) = bare.strip_prefix("kimi-k") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(major) = digits.parse::<u32>() {
            if major >= 3 {
                return true;
            }
            if major == 2 {
                let after_major = &rest[digits.len()..];
                if let Some(minor_rest) = after_major
                    .strip_prefix('.')
                    .or_else(|| after_major.strip_prefix('d'))
                {
                    let m_digits: String = minor_rest
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(minor) = m_digits.parse::<u32>() {
                        return minor >= 5;
                    }
                }
            }
        }
    }
    false
}

/// Moonshot 对 `kimi-k2.5+`、`kimi-k2-thinking*`、`kimi-k3*`、`kimi-for-coding*` 锁死采样参数，传 `temperature`/`top_p` 会触发 400。
fn is_kimi_locked_sampling_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    bare.starts_with("kimi-k2-thinking") || is_kimi_modern_k_series(&bare)
}

/// Kimi K2.5 / K2.6 / For Coding 仅支持开关式 `"thinking": {"type": "enabled" | "disabled"}`；
/// Kimi K3+（`kimi-k3*`）支持显式 `reasoning_effort`（`low`/`high`/`max`，K3.1 还支持 `medium`）。
fn is_kimi_k3_or_newer(model: &str) -> bool {
    let bare = bare_model_lower(model);
    if let Some(rest) = bare.strip_prefix("kimi-k") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(major) = digits.parse::<u32>() {
            return major >= 3;
        }
    }
    false
}

fn is_kimi_thinking_switch_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    is_kimi_modern_k_series(&bare) && !is_kimi_k3_or_newer(&bare)
}

fn is_qwen_model(model: &str) -> bool {
    if is_deepseek_model(model) {
        return false;
    }
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    bare.starts_with("qwen")
        || bare.starts_with("qwq")
        || bare.starts_with("qvq")
        || lower.starts_with("qwen/")
}

/// 判断在多轮工具循环中历史 `assistant` 缺失思考内容时，是否必须注入 `"reasoning_content": " "` 兜底（对齐 magpie `chatWantsReasoning`）。
fn wants_tool_reasoning_fallback(model: &str, thinking: Option<&CanonicalThinking>) -> bool {
    let bare = bare_model_lower(model);
    if is_deepseek_always_thinking_model(model) || bare.starts_with("kimi-k2-thinking") {
        return true;
    }
    let is_ds = is_deepseek_model(model);
    let is_kimi_thinking = is_kimi_modern_k_series(&bare);
    if !is_ds && !is_kimi_thinking {
        return false;
    }
    match thinking {
        Some(th) => th.enabled,
        None => {
            is_kimi_thinking
                || bare.starts_with("deepseek-v4")
                || bare.starts_with("deepseek-flash")
        }
    }
}

fn gemini_generation_and_minor(model: &str) -> (u32, u32) {
    let bare = bare_model_lower(model);
    let Some(pos) = bare.find("gemini-") else {
        return (0, 0);
    };
    let rest = &bare[pos + "gemini-".len()..];
    let major_str: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let major = major_str.parse().unwrap_or(0);
    let after_major = &rest[major_str.len()..];
    let minor = after_major
        .strip_prefix('.')
        .map(|s| {
            s.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
        })
        .and_then(|d| d.parse().ok())
        .unwrap_or(0);
    (major, minor)
}

fn is_gemini_2_5_pro(model: &str) -> bool {
    bare_model_lower(model).contains("gemini-2.5-pro")
}

fn is_gemini_4_xhigh_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    bare.starts_with("gemini-4-neon") || bare.starts_with("gemini-4-hydrogen")
}

/// 为 AI Studio `/v1beta/openai` 生成 `extra_body.google.thinking_config`（对齐 V6 规范与 `gemini.rs` 代际预算钳制）。
fn build_gemini_openai_thinking_config(model: &str, th: &CanonicalThinking) -> Value {
    let (generation, minor) = gemini_generation_and_minor(model);
    let bare = bare_model_lower(model);
    let is_flash = bare.contains("flash");
    let supports_medium = is_flash || generation >= 4 || (generation == 3 && minor >= 1);
    let supports_xhigh = is_gemini_4_xhigh_model(model);
    if th.enabled {
        if generation >= 3 {
            let eff = th.effective_effort().trim().to_ascii_lowercase();
            let level = match eff.as_str() {
                "minimal" => {
                    if is_flash {
                        "minimal"
                    } else {
                        "low"
                    }
                }
                "low" => "low",
                "medium" if supports_medium => "medium",
                "xhigh" | "max" | "ultra" if supports_xhigh => "xhigh",
                _ => "high",
            };
            json!({
                "include_thoughts": true,
                "thinking_level": level,
            })
        } else {
            let raw_budget = th.effective_budget();
            let budget = if is_gemini_2_5_pro(model) {
                raw_budget.clamp(128, 32_768)
            } else if bare.contains("flash-lite") {
                raw_budget.clamp(512, 24_576)
            } else {
                raw_budget.clamp(1, 24_576)
            };
            json!({
                "include_thoughts": true,
                "thinking_budget": budget,
            })
        }
    } else if generation >= 3 {
        let level = if is_flash { "minimal" } else { "low" };
        json!({
            "include_thoughts": false,
            "thinking_level": level,
        })
    } else if is_gemini_2_5_pro(model) {
        json!({
            "include_thoughts": false,
            "thinking_budget": 128,
        })
    } else {
        json!({
            "include_thoughts": false,
            "thinking_budget": 0,
        })
    }
}

/// 将正则 `pattern` 中未转义的 `\0`（奇数个反斜杠后紧跟非八进制数字的 `0`）归一化为 `\u0000`，
/// 避免 DeepSeek 语法编译器拒绝 ECMAScript `\0` 转义（对齐 magpie `unicodeNullEscape`）。
fn escape_deepseek_null_in_pattern(pattern: &str) -> String {
    if !pattern.contains("\\0") {
        return pattern.to_string();
    }
    let bytes = pattern.as_bytes();
    let mut out = String::with_capacity(pattern.len() + 4);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'0' && (i + 2 >= bytes.len() || !bytes[i + 2].is_ascii_digit()) {
                out.push_str("\\u0000");
                i += 2;
                continue;
            }
            out.push('\\');
            if let Some(ch) = pattern[i + 1..].chars().next() {
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
        }
        if let Some(ch) = pattern[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "patternProperties",
];

const SCHEMA_CHILD_KEYWORDS: &[&str] = &[
    "items",
    "additionalProperties",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "allOf",
    "anyOf",
    "oneOf",
    "prefixItems",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentSchema",
];

fn sanitize_deepseek_schema(schema: &Value) -> Value {
    let mut cloned = schema.clone();
    sanitize_deepseek_schema_in_place(&mut cloned);
    cloned
}

fn sanitize_deepseek_schema_in_place(node: &mut Value) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                sanitize_deepseek_schema_in_place(item);
            }
        }
        Value::Object(obj) => {
            if let Some(Value::String(pat)) = obj.get_mut("pattern") {
                let fixed = escape_deepseek_null_in_pattern(pat);
                if fixed != *pat {
                    *pat = fixed;
                }
            }
            for &k in SCHEMA_MAP_KEYWORDS {
                if let Some(Value::Object(map)) = obj.get_mut(k) {
                    for sub in map.values_mut() {
                        sanitize_deepseek_schema_in_place(sub);
                    }
                }
            }
            for &k in SCHEMA_CHILD_KEYWORDS {
                if let Some(sub) = obj.get_mut(k) {
                    sanitize_deepseek_schema_in_place(sub);
                }
            }
        }
        _ => {}
    }
}

fn infer_kimi_literal_type(vals: &[Value]) -> Option<&'static str> {
    if vals.is_empty() {
        return None;
    }
    let mut inferred: Option<&'static str> = None;
    let mut saw_null = false;
    for v in vals {
        let vt = match v {
            Value::Null => {
                saw_null = true;
                continue;
            }
            Value::String(_) => "string",
            Value::Bool(_) => "boolean",
            Value::Number(n) => {
                if n.is_i64() || n.is_u64() {
                    "integer"
                } else {
                    "number"
                }
            }
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        match inferred {
            None => inferred = Some(vt),
            Some(prev) if prev == vt => {}
            Some("integer") if vt == "number" => inferred = Some("number"),
            Some("number") if vt == "integer" => inferred = Some("number"),
            Some(_) => return None,
        }
    }
    if inferred.is_none() && saw_null {
        return Some("null");
    }
    inferred
}

/// 清洗 Kimi / Moonshot 自研 JSON Schema 校验器的三大拒绝形态（参考 magpie `kimi_schema.go`）：
/// 1. `enum` / `const` 缺少 `"type"` 时按字面量自动推断（忽略与单一非空类型混排的 `null`）；
/// 2. 本地 `$ref` 指向缺少直接 `"type"` 的定义（如 `anyOf` 联合）时安全内联展开（带环检测与深度上限）；
/// 3. 同级并存 `"type"` 与 `"anyOf"`（或 `"type"` 与 `"$ref"`）时移除并列 `"type"`。
fn sanitize_kimi_schema(schema: &Value) -> Value {
    let mut normalized = schema.clone();
    normalize_kimi_types_in_place(&mut normalized);
    let snapshot = normalized.clone();
    let mut visited = BTreeSet::new();
    inline_kimi_untyped_refs(&mut normalized, &snapshot, &mut visited, 0);
    normalized
}

fn has_direct_kimi_type(obj: &Map<String, Value>) -> bool {
    match obj.get("type") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => !arr.is_empty(),
        _ => false,
    }
}

fn apply_kimi_local_type_rules(obj: &mut Map<String, Value>) {
    if obj.contains_key("anyOf") || obj.contains_key("$ref") {
        obj.remove("type");
        return;
    }
    if !has_direct_kimi_type(obj) {
        obj.remove("type");
        let inferred = if obj.contains_key("properties") {
            if obj.contains_key("enum") || obj.contains_key("const") {
                Some("object")
            } else {
                None
            }
        } else if obj.contains_key("items") {
            if obj.contains_key("enum") || obj.contains_key("const") {
                Some("array")
            } else {
                None
            }
        } else if let Some(arr) = obj.get("enum").and_then(Value::as_array) {
            infer_kimi_literal_type(arr)
        } else if let Some(c) = obj.get("const") {
            infer_kimi_literal_type(std::slice::from_ref(c))
        } else {
            None
        };
        if let Some(ty) = inferred {
            obj.insert("type".into(), json!(ty));
        }
    }
}

fn normalize_kimi_types_in_place(node: &mut Value) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                normalize_kimi_types_in_place(item);
            }
        }
        Value::Object(obj) => {
            apply_kimi_local_type_rules(obj);
            for &k in SCHEMA_MAP_KEYWORDS {
                if let Some(Value::Object(map)) = obj.get_mut(k) {
                    for sub in map.values_mut() {
                        normalize_kimi_types_in_place(sub);
                    }
                }
            }
            for &k in SCHEMA_CHILD_KEYWORDS {
                if let Some(sub) = obj.get_mut(k) {
                    normalize_kimi_types_in_place(sub);
                }
            }
        }
        _ => {}
    }
}

fn inline_kimi_untyped_refs(
    node: &mut Value,
    root: &Value,
    visited: &mut BTreeSet<String>,
    depth: usize,
) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                inline_kimi_untyped_refs(item, root, visited, depth);
            }
        }
        Value::Object(obj) => {
            if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str).map(str::to_string)
                && (ref_str == "#" || ref_str.starts_with("#/"))
                && let Some(Value::Object(target_obj)) = resolve_local_ref(&ref_str, root, None)
                && !has_direct_kimi_type(target_obj)
            {
                if visited.contains(&ref_str) || depth > 12 {
                    obj.remove("$ref");
                    obj.insert(
                        "type".into(),
                        json!([
                            "string", "number", "integer", "boolean", "object", "array", "null"
                        ]),
                    );
                } else {
                    let mut merged = target_obj.clone();
                    for (k, v) in obj.iter() {
                        if k != "$ref" && k != "type" && !merged.contains_key(k) {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                    *obj = merged;
                    visited.insert(ref_str.clone());
                    inline_kimi_untyped_refs(node, root, visited, depth + 1);
                    visited.remove(&ref_str);
                    return;
                }
            }

            apply_kimi_local_type_rules(obj);
            for &k in SCHEMA_MAP_KEYWORDS {
                if let Some(Value::Object(map)) = obj.get_mut(k) {
                    for sub in map.values_mut() {
                        inline_kimi_untyped_refs(sub, root, visited, depth);
                    }
                }
            }
            for &k in SCHEMA_CHILD_KEYWORDS {
                if let Some(sub) = obj.get_mut(k) {
                    inline_kimi_untyped_refs(sub, root, visited, depth);
                }
            }
        }
        _ => {}
    }
}

fn clamp_chat_effort(model: &str, effort: &str) -> &'static str {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    let stripped_glm = bare.strip_prefix("zai-").unwrap_or(bare);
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
    if stripped_glm.starts_with("glm-5.2") || stripped_glm.starts_with("glm-5-2") {
        return match norm.as_str() {
            "max" | "ultra" => "max",
            _ => "high",
        };
    }
    if stripped_glm.starts_with("glm-5.3")
        || stripped_glm.starts_with("glm-5-3")
        || stripped_glm.starts_with("glm-5.4")
        || stripped_glm.starts_with("glm-5-4")
        || stripped_glm.starts_with("glm-6")
        || bare.starts_with("deepseek-v4")
        || bare.starts_with("deepseek-flash")
        || bare == "kimi-k3"
        || (bare.starts_with("kimi-k3-") && !bare.starts_with("kimi-k3-1"))
    {
        return match norm.as_str() {
            "minimal" | "low" => "low",
            "max" | "ultra" => "max",
            _ => "high",
        };
    }
    if bare.starts_with("kimi-k3.1") || bare.starts_with("kimi-k3-1") {
        return match norm.as_str() {
            "minimal" | "low" => "low",
            "medium" => "medium",
            "max" | "ultra" => "max",
            _ => "high",
        };
    }
    let fixed = is_fixed_reasoning_model(model);
    let adaptive_openai = is_adaptive_openai_reasoning_model(model);
    let supports_max = bare.starts_with("gpt-5.6")
        || bare.starts_with("gpt-6")
        || bare.starts_with("gpt-daybreak")
        || bare.starts_with("minimax-m3.1")
        || bare.starts_with("minimax-m3-1")
        || bare.starts_with("minimax-m4");
    let supports_xhigh = supports_max
        || bare.contains("codex-max")
        || bare.starts_with("gpt-5.2")
        || bare.starts_with("gpt-5.3")
        || bare.starts_with("gpt-5.4")
        || bare.starts_with("gpt-5.5")
        || bare.starts_with("grok-4.3")
        || bare.starts_with("grok-4.5")
        || bare.starts_with("grok-4.6")
        || bare.starts_with("grok-4.7")
        || bare.starts_with("grok-5")
        || bare.starts_with("qwen3.8")
        || bare.starts_with("qwen4")
        || (adaptive_openai && !bare.starts_with("gpt-5.1"));
    let rejects_minimal = fixed
        || !is_openai_family_model(model)
        || bare.starts_with("gpt-5.1")
        || bare.starts_with("gpt-5.2")
        || bare.starts_with("gpt-5.3")
        || bare.starts_with("gpt-5.4")
        || bare.starts_with("gpt-5.5")
        || bare.starts_with("gpt-5.6")
        || bare.starts_with("gpt-6");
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
        "xhigh" => {
            if supports_xhigh {
                "xhigh"
            } else {
                "high"
            }
        }
        "max" | "ultra" => {
            if supports_max {
                "max"
            } else if supports_xhigh {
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
                    let eff = clamp_chat_effort(&req.model, th.effective_effort());
                    body.insert("reasoning_effort".into(), json!(eff));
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
    } else if is_kimi_k3_or_newer(&req.model) {
        if let Some(th) = &req.thinking {
            if th.enabled {
                let eff = clamp_chat_effort(&req.model, th.effective_effort());
                body.insert("reasoning_effort".into(), json!(eff));
            } else {
                body.insert("thinking".into(), json!({"type": "disabled"}));
            }
        }
    } else if is_deepseek {
        if let Some(th) = &req.thinking {
            if th.enabled {
                body.insert("thinking".into(), json!({"type": "enabled"}));
                let eff = clamp_chat_effort(&req.model, th.effective_effort());
                body.insert("reasoning_effort".into(), json!(eff));
            } else if !is_deepseek_always_thinking_model(&req.model) {
                body.insert("thinking".into(), json!({"type": "disabled"}));
            }
        }
    } else if let Some(th) = &req.thinking
        && !non_reasoning_openai
        && !bare_model_lower(&req.model).starts_with("kimi-k2-thinking")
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

    if let Some(anns) = msg.get("annotations").and_then(Value::as_array) {
        for ann in anns {
            if let Some(cit) = parse_chat_annotation(ann) {
                parts.push(CanonicalPart::Citation(cit));
            }
        }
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
    let mut all_hits: Vec<CanonicalSearchHit> = Vec::new();
    let mut explicit_citations: Vec<CanonicalCitation> = Vec::new();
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
            CanonicalPart::WebSearch { hits, .. } => {
                all_hits.extend(hits.iter().cloned());
            }
            CanonicalPart::Citation(c) => {
                explicit_citations.push(c.clone());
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
    let joined_text = texts.join("");
    let final_cits = if !explicit_citations.is_empty() {
        explicit_citations
    } else if !all_hits.is_empty() && !joined_text.is_empty() {
        match_text_citations(&joined_text, &all_hits)
    } else {
        Vec::new()
    };
    let mut msg = Map::new();
    msg.insert("role".into(), json!("assistant"));
    if !texts.is_empty() {
        msg.insert("content".into(), json!(joined_text));
    } else if tool_calls.is_empty() {
        msg.insert("content".into(), json!(""));
    } else {
        msg.insert("content".into(), Value::Null);
    }
    if !thinking.is_empty() {
        msg.insert("reasoning_content".into(), json!(thinking.join("")));
    }
    if !final_cits.is_empty() {
        msg.insert(
            "annotations".into(),
            Value::Array(final_cits.iter().map(encode_chat_annotation).collect()),
        );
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

fn parse_chat_annotation(ann: &Value) -> Option<CanonicalCitation> {
    if ann.get("type").and_then(Value::as_str) != Some("url_citation") {
        return None;
    }
    let inner = ann.get("url_citation").unwrap_or(ann);
    let url = inner
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let title = inner
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let start_index = inner
        .get("start_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let end_index = inner
        .get("end_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    Some(CanonicalCitation {
        url,
        title,
        cited_text: String::new(),
        start_index,
        end_index,
    })
}

fn encode_chat_annotation(c: &CanonicalCitation) -> Value {
    json!({
        "type": "url_citation",
        "url_citation": {
            "url": c.url,
            "title": c.title.as_deref().unwrap_or(""),
            "start_index": c.start_index.unwrap_or(0),
            "end_index": c.end_index.unwrap_or(0),
        }
    })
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
            web_search_requests: None,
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
                if let Some(anns) = delta.get("annotations").and_then(Value::as_array) {
                    for ann in anns {
                        if let Some(cit) = parse_chat_annotation(ann) {
                            events.push(CanonicalStreamEvent::Citation(cit));
                        }
                    }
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
    citer: LineCiter,
    annotations: Vec<Value>,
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
            citer: LineCiter::default(),
            annotations: Vec::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn flush_citer(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some((chunk, cits)) = self.citer.flush() {
            if !chunk.is_empty() {
                self.ensure_role(out);
                out.push(self.chunk_json(json!({"content": chunk}), None));
            }
            for c in &cits {
                self.annotations.push(encode_chat_annotation(c));
            }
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
                    for (chunk, cits) in self.citer.feed(&t) {
                        if !chunk.is_empty() {
                            self.ensure_role(&mut out);
                            out.push(self.chunk_json(json!({"content": chunk}), None));
                        }
                        for c in &cits {
                            self.annotations.push(encode_chat_annotation(c));
                        }
                    }
                }
            }
            CanonicalStreamEvent::WebSearch { hits, .. } => {
                self.flush_citer(&mut out);
                self.citer.arm(&hits);
            }
            CanonicalStreamEvent::Citation(cit) => {
                self.annotations.push(encode_chat_annotation(&cit));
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
                self.flush_citer(&mut out);
                self.finished = true;
                self.ensure_role(&mut out);
                self.flush_argless_tools(&mut out);
                let final_reason = if self.had_tool && reason == FinishReason::Stop {
                    FinishReason::ToolCalls
                } else {
                    reason
                };
                let final_delta = if self.annotations.is_empty() {
                    json!({})
                } else {
                    json!({"annotations": std::mem::take(&mut self.annotations)})
                };
                out.push(self.chunk_json(final_delta, Some(encode_finish_reason(final_reason))));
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

/// 在最终配对后的消息序列上为 DeepSeek / Kimi 工具循环注入单空格 `"reasoning_content": " "` 兜底：
/// 仅命中携带 `tool_calls` 或紧跟 `role: "tool"` 之后且尚无 `reasoning_content` 的 `assistant` 消息，
/// 普通无工具问答回合保持原貌（对齐 magpie `chatWantsReasoning` / `withReasoningOnToolTurns`）。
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::LossyMode;

    fn encode_strict(req: &CanonicalRequest) -> Value {
        let mut w = WarningSink::new(LossyMode::Strict);
        encode_request(req, &mut w).expect("encode_request should succeed in strict mode")
    }

    fn decode_strict(
        body: &Value,
        fallback_model: &str,
        fallback_stream: bool,
    ) -> CanonicalRequest {
        let mut w = WarningSink::new(LossyMode::Strict);
        decode_request(body, fallback_model, fallback_stream, &mut w)
            .expect("decode_request should succeed in strict mode")
    }

    fn sample_tool_loop_messages() -> Vec<CanonicalMessage> {
        vec![
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("Read config".into())],
            },
            // Turn 1 assistant: tool_calls without thinking
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![CanonicalPart::ToolCall {
                    id: "call_1".into(),
                    name: "read_file".into(),
                    arguments: json!({"path": "Cargo.toml"}),
                    thought_signature: None,
                }],
            },
            // Turn 2 tool result (no user message after)
            CanonicalMessage {
                role: Role::Tool,
                parts: vec![CanonicalPart::ToolResult {
                    call_id: "call_1".into(),
                    name: Some("read_file".into()),
                    content: "[package]\nname = \"demo\"".into(),
                    images: Vec::new(),
                    is_error: false,
                }],
            },
            // Turn 3 assistant: reply immediately after tool result, without thinking
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![CanonicalPart::Text("Package is demo.".into())],
            },
            // Turn 4 plain user question
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("What is 2+2?".into())],
            },
            // Turn 5 plain assistant reply (neither tool_calls nor after_tool)
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![CanonicalPart::Text("4".into())],
            },
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("Thanks".into())],
            },
        ]
    }

    #[test]
    fn v7_v11_deepseek_and_kimi_tool_loop_reasoning_content_fallback() {
        // 1. Always-thinking models (deepseek-reasoner, kimi-k2-thinking) and default-thinking Kimi models
        for model in [
            "deepseek-reasoner",
            "deepseek-ai/deepseek-r1",
            "kimi-k2-thinking",
            "kimi-k2.5",
            "kimi-k2.6",
            "kimi-k3",
            "kimi-for-coding",
        ] {
            let req = CanonicalRequest {
                model: model.into(),
                messages: sample_tool_loop_messages(),
                ..Default::default()
            };
            let out = encode_strict(&req);
            let msgs = out["messages"].as_array().unwrap();
            // msgs[1]: assistant with tool_calls -> " "
            assert_eq!(msgs[1]["reasoning_content"], " ", "model={model}");
            // msgs[3]: assistant immediately after tool -> " "
            assert_eq!(msgs[3]["reasoning_content"], " ", "model={model}");
            // msgs[5]: plain assistant reply after user -> no fake reasoning_content
            assert!(
                msgs[5].get("reasoning_content").is_none(),
                "plain non-tool assistant turn must not get fake reasoning_content on {model}: {msgs:#?}"
            );
        }

        // 2. deepseek-chat: injects fallback when thinking is enabled, omits when disabled or unset,
        //    and preserves real non-empty thinking verbatim.
        let mut ds_enabled = CanonicalRequest {
            model: "deepseek-chat".into(),
            messages: sample_tool_loop_messages(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("high".into()),
            }),
            ..Default::default()
        };
        // Give the first tool turn an explicit thought to verify it is preserved
        ds_enabled.messages[1].parts.insert(
            0,
            CanonicalPart::Thinking {
                text: "let me inspect Cargo.toml".into(),
                signature: None,
                signature_protocol: None,
                sealed: None,
            },
        );
        let out_ds_on = encode_strict(&ds_enabled);
        assert_eq!(
            out_ds_on["messages"][1]["reasoning_content"],
            "let me inspect Cargo.toml"
        );
        assert_eq!(out_ds_on["messages"][3]["reasoning_content"], " ");
        assert!(out_ds_on["messages"][5].get("reasoning_content").is_none());

        let ds_disabled = CanonicalRequest {
            model: "deepseek-chat".into(),
            messages: sample_tool_loop_messages(),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        };
        let out_ds_off = encode_strict(&ds_disabled);
        assert!(out_ds_off["messages"][1].get("reasoning_content").is_none());
        assert!(out_ds_off["messages"][3].get("reasoning_content").is_none());

        // 3. Anthropic/Gemini-style Role::User wrapping ToolResult (with no user text) triggers after_tool
        let anth_style_req = CanonicalRequest {
            model: "kimi-k2.5".into(),
            messages: vec![
                CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text("Run ls".into())],
                },
                CanonicalMessage {
                    role: Role::Assistant,
                    parts: vec![CanonicalPart::ToolCall {
                        id: "t1".into(),
                        name: "bash".into(),
                        arguments: json!({"cmd": "ls"}),
                        thought_signature: None,
                    }],
                },
                CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::ToolResult {
                        call_id: "t1".into(),
                        name: Some("bash".into()),
                        content: "README.md".into(),
                        images: Vec::new(),
                        is_error: false,
                    }],
                },
                CanonicalMessage {
                    role: Role::Assistant,
                    parts: vec![CanonicalPart::Text("Found README.md".into())],
                },
                CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text("Great".into())],
                },
            ],
            ..Default::default()
        };
        let out_anth = encode_strict(&anth_style_req);
        assert_eq!(out_anth["messages"][1]["reasoning_content"], " ");
        assert_eq!(out_anth["messages"][3]["reasoning_content"], " ");
    }

    #[test]
    fn v8_deepseek_sampling_max_tokens_pattern_escape_and_decode_thinking() {
        // 1. deepseek-reasoner omits temperature/top_p and defaults max_tokens to 32768
        let reasoner_req = CanonicalRequest {
            model: "deepseek-reasoner".into(),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("Solve this".into())],
            }],
            temperature: Some(0.2),
            top_p: Some(0.9),
            ..Default::default()
        };
        let out_r = encode_strict(&reasoner_req);
        assert_eq!(out_r["max_tokens"], 32_768);
        assert!(out_r.get("temperature").is_none());
        assert!(out_r.get("top_p").is_none());

        // Explicit max_tokens on deepseek-reasoner is respected
        let mut reasoner_explicit = reasoner_req.clone();
        reasoner_explicit.max_tokens = Some(8_000);
        assert_eq!(encode_strict(&reasoner_explicit)["max_tokens"], 8_000);

        // Plain non-thinking deepseek-chat keeps temperature/top_p and does NOT force 32768 max_tokens
        let plain_chat = CanonicalRequest {
            model: "deepseek-chat".into(),
            messages: reasoner_req.messages.clone(),
            temperature: Some(0.3),
            top_p: Some(0.8),
            ..Default::default()
        };
        let out_plain = encode_strict(&plain_chat);
        assert!(out_plain.get("max_tokens").is_none());
        assert_eq!(out_plain["temperature"], 0.3);
        assert_eq!(out_plain["top_p"], 0.8);

        // deepseek-chat with thinking enabled omits temperature/top_p and emits thinking + reasoning_effort
        let mut thinking_chat = plain_chat.clone();
        thinking_chat.thinking = Some(CanonicalThinking {
            enabled: true,
            budget_tokens: None,
            effort: Some("max".into()),
        });
        let out_th = encode_strict(&thinking_chat);
        assert!(out_th.get("temperature").is_none());
        assert!(out_th.get("top_p").is_none());
        assert_eq!(out_th["thinking"], json!({"type": "enabled"}));
        assert_eq!(out_th["reasoning_effort"], "high");

        // 2. Schema pattern \0 escape on deepseek* (handles odd/even backslashes, octal \07, and property named "pattern")
        let schema_req = CanonicalRequest {
            model: "deepseek-chat".into(),
            messages: reasoner_req.messages.clone(),
            tools: vec![CanonicalTool {
                name: "grep".into(),
                description: None,
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "pattern": r"^[^\0]+$"},
                        "escaped_backslash": {"type": "string", "pattern": r"^\\0+$"},
                        "odd_backslash": {"type": "string", "pattern": r"^\\\0+$"},
                        "octal": {"type": "string", "pattern": r"^\07+$"},
                        "pattern": {
                            "type": "string",
                            "pattern": r"^\0$",
                            "default": {"pattern": r"^\0$"}
                        }
                    }
                }),
                strict: None,
                responses_shape: None,
            }],
            ..Default::default()
        };
        let out_schema = encode_strict(&schema_req);
        let props = &out_schema["tools"][0]["function"]["parameters"]["properties"];
        assert_eq!(props["path"]["pattern"], r"^[^\u0000]+$");
        assert_eq!(props["escaped_backslash"]["pattern"], r"^\\0+$");
        assert_eq!(props["odd_backslash"]["pattern"], r"^\\\u0000+$");
        assert_eq!(props["octal"]["pattern"], r"^\07+$");
        assert_eq!(props["pattern"]["pattern"], r"^\u0000$");
        // Non-schema literal inside `default` must remain untouched
        assert_eq!(props["pattern"]["default"]["pattern"], r"^\0$");

        // 3. decode_chat_thinking supports Qwen enable_thinking + thinking_budget and extra_body.google.thinking_config
        let qwen_in = json!({
            "model": "qwen3-coder-plus",
            "stream": true,
            "enable_thinking": true,
            "thinking_budget": 16000,
            "messages": [{"role": "user", "content": "hi"}]
        });
        let ir_qwen = decode_strict(&qwen_in, "qwen3-coder-plus", true);
        assert_eq!(
            ir_qwen.thinking,
            Some(CanonicalThinking {
                enabled: true,
                budget_tokens: Some(16_000),
                effort: Some("high".into()),
            })
        );

        let qwen_off_in = json!({
            "model": "qwen3-coder-plus",
            "enable_thinking": false,
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert_eq!(
            decode_strict(&qwen_off_in, "qwen3-coder-plus", false).thinking,
            Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            })
        );

        let google_eb_in = json!({
            "model": "gemini-3-pro",
            "extra_body": {
                "google": {
                    "thinking_config": {
                        "include_thoughts": true,
                        "thinking_level": "high"
                    }
                }
            },
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert_eq!(
            decode_strict(&google_eb_in, "gemini-3-pro", false).thinking,
            Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("high".into()),
            })
        );

        let google_eb_off = json!({
            "model": "gemini-2.5-pro",
            "extra_body": {
                "google": {
                    "thinking_config": {
                        "include_thoughts": false,
                        "thinking_budget": 128
                    }
                }
            },
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert_eq!(
            decode_strict(&google_eb_off, "gemini-2.5-pro", false).thinking,
            Some(CanonicalThinking {
                enabled: false,
                budget_tokens: Some(128),
                effort: None,
            })
        );
    }

    #[test]
    fn v9_glm_thinking_switch_and_glm_5_3_always_thinks() {
        let user_msgs = vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("hi".into())],
        }];

        // Toggle-only GLM / ChatGLM models emit thinking: {type: enabled | disabled}, never reasoning_effort
        for model in ["glm-4.7", "glm-5", "chatglm-4"] {
            let on = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: user_msgs.clone(),
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some("high".into()),
                }),
                ..Default::default()
            });
            assert_eq!(on["thinking"], json!({"type": "enabled"}), "model={model}");
            assert!(on.get("reasoning_effort").is_none(), "model={model}");

            let off = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: user_msgs.clone(),
                thinking: Some(CanonicalThinking {
                    enabled: false,
                    budget_tokens: None,
                    effort: None,
                }),
                ..Default::default()
            });
            assert_eq!(
                off["thinking"],
                json!({"type": "disabled"}),
                "model={model}"
            );
            assert!(off.get("reasoning_effort").is_none(), "model={model}");
        }

        // glm-5.2 supports toggle + reasoning_effort (high | max)
        let glm52_max = encode_strict(&CanonicalRequest {
            model: "glm-5.2".into(),
            messages: user_msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("max".into()),
            }),
            ..Default::default()
        });
        assert_eq!(
            glm52_max["thinking"],
            json!({"type": "enabled", "clear_thinking": false})
        );
        assert_eq!(glm52_max["reasoning_effort"], "max");
        let glm52_off = encode_strict(&CanonicalRequest {
            model: "glm-5.2".into(),
            messages: user_msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        assert_eq!(glm52_off["thinking"], json!({"type": "disabled"}));

        // glm-5.3* / glm-5.4* always think and take reasoning_effort (low | high | max)
        for model in [
            "glm-5.3",
            "glm-5.3-flash",
            "zai-org/glm-5.3",
            "zai-glm-5-3-flash",
            "z-ai/glm-5.4",
        ] {
            let on = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: user_msgs.clone(),
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some("max".into()),
                }),
                ..Default::default()
            });
            assert_eq!(
                on["thinking"],
                json!({"type": "enabled", "clear_thinking": false}),
                "model={model}"
            );
            assert_eq!(on["reasoning_effort"], "max", "model={model}");

            let off = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: user_msgs.clone(),
                thinking: Some(CanonicalThinking {
                    enabled: false,
                    budget_tokens: None,
                    effort: None,
                }),
                ..Default::default()
            });
            assert!(
                off.get("thinking").is_none(),
                "glm-5.3+ family must never receive thinking.type=disabled: {off}"
            );
            assert!(off.get("reasoning_effort").is_none(), "model={model}");
        }
    }

    #[test]
    fn v10_minimax_temperature_clamp_inline_think_and_m2_7_no_disabled() {
        let base_msgs = vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("hi".into())],
        }];

        // 1. Temperature clamped strictly into (0.0, 1.0]
        for (raw_temp, expected) in [(0.0, 0.01), (-0.2, 0.01), (1.5, 1.0), (0.6, 0.6)] {
            let out = encode_strict(&CanonicalRequest {
                model: "MiniMax-M2.7".into(),
                messages: base_msgs.clone(),
                temperature: Some(raw_temp),
                ..Default::default()
            });
            assert_eq!(out["temperature"], json!(expected), "raw_temp={raw_temp}");
        }

        // 2. Interleaved <think> history prepended to assistant.content (both text+think and tool_call+think)
        let hist_req = CanonicalRequest {
            model: "minimax/MiniMax-M2.7".into(),
            messages: vec![
                CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text("Check file".into())],
                },
                // Assistant turn with thinking + tool_calls and empty text -> content becomes "<think>...</think>\n\n"
                CanonicalMessage {
                    role: Role::Assistant,
                    parts: vec![
                        CanonicalPart::Thinking {
                            text: "need to read file".into(),
                            signature: None,
                            signature_protocol: None,
                            sealed: None,
                        },
                        CanonicalPart::ToolCall {
                            id: "c1".into(),
                            name: "read".into(),
                            arguments: json!({}),
                            thought_signature: None,
                        },
                    ],
                },
                CanonicalMessage {
                    role: Role::Tool,
                    parts: vec![CanonicalPart::ToolResult {
                        call_id: "c1".into(),
                        name: Some("read".into()),
                        content: "ok".into(),
                        images: Vec::new(),
                        is_error: false,
                    }],
                },
                // Assistant turn with thinking + text -> prepended inline
                CanonicalMessage {
                    role: Role::Assistant,
                    parts: vec![
                        CanonicalPart::Thinking {
                            text: "all clear".into(),
                            signature: None,
                            signature_protocol: None,
                            sealed: None,
                        },
                        CanonicalPart::Text("Done!".into()),
                    ],
                },
                CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text("Next".into())],
                },
            ],
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        };
        let out_hist = encode_strict(&hist_req);
        assert_eq!(
            out_hist["messages"][1]["content"],
            "<think>need to read file</think>\n\n"
        );
        assert!(out_hist["messages"][1].get("reasoning_content").is_none());
        assert_eq!(
            out_hist["messages"][3]["content"],
            "<think>all clear</think>\n\nDone!"
        );
        assert!(out_hist["messages"][3].get("reasoning_content").is_none());
        // MiniMax-M2.7 / M3 never receives disabled thinking or reasoning_effort="none"
        assert!(out_hist.get("thinking").is_none());
        assert!(out_hist.get("reasoning_effort").is_none());
    }

    #[test]
    fn v11_kimi_locked_sampling_thinking_switch_and_moonshot_schema_sanitizer() {
        let msgs = vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("hi".into())],
        }];

        // 1a. Locked sampling & thinking switch on Kimi K2.5 / K2.6 / For-Coding
        for model in ["kimi-k2.5", "kimi-k2.6", "kimi-for-coding"] {
            let out_on = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                temperature: Some(0.0),
                top_p: Some(0.9),
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some("high".into()),
                }),
                ..Default::default()
            });
            assert!(out_on.get("temperature").is_none(), "model={model}");
            assert!(out_on.get("top_p").is_none(), "model={model}");
            assert_eq!(
                out_on["thinking"],
                json!({"type": "enabled"}),
                "model={model}"
            );
            assert!(out_on.get("reasoning_effort").is_none(), "model={model}");

            let out_off = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                temperature: Some(0.6),
                thinking: Some(CanonicalThinking {
                    enabled: false,
                    budget_tokens: None,
                    effort: None,
                }),
                ..Default::default()
            });
            assert!(out_off.get("temperature").is_none(), "model={model}");
            assert_eq!(
                out_off["thinking"],
                json!({"type": "disabled"}),
                "model={model}"
            );
            assert!(out_off.get("reasoning_effort").is_none(), "model={model}");
        }

        // 1b. Kimi K3 / K3.1-pro emit reasoning_effort (preserving max) and locked sampling
        for (model, effort, expected) in [
            ("kimi-k3", "max", "max"),
            ("kimi-k3", "medium", "high"),
            ("moonshotai/kimi-k3.1-pro", "medium", "medium"),
            ("moonshotai/kimi-k3.1-pro", "max", "max"),
        ] {
            let out_on = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                temperature: Some(0.0),
                top_p: Some(0.9),
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some(effort.into()),
                }),
                ..Default::default()
            });
            assert!(out_on.get("temperature").is_none(), "model={model}");
            assert!(out_on.get("top_p").is_none(), "model={model}");
            assert_eq!(out_on["reasoning_effort"], expected, "model={model}");

            let out_off = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                temperature: Some(0.6),
                thinking: Some(CanonicalThinking {
                    enabled: false,
                    budget_tokens: None,
                    effort: None,
                }),
                ..Default::default()
            });
            assert_eq!(
                out_off["thinking"],
                json!({"type": "disabled"}),
                "model={model}"
            );
            assert!(out_off.get("reasoning_effort").is_none(), "model={model}");
        }

        // kimi-k2-thinking also omits locked sampling; moonshot-v1-8k keeps sampling
        let out_k2_th = encode_strict(&CanonicalRequest {
            model: "kimi-k2-thinking".into(),
            messages: msgs.clone(),
            temperature: Some(0.2),
            top_p: Some(0.8),
            ..Default::default()
        });
        assert!(out_k2_th.get("temperature").is_none());
        assert!(out_k2_th.get("top_p").is_none());

        let out_v1 = encode_strict(&CanonicalRequest {
            model: "moonshot-v1-8k".into(),
            messages: msgs.clone(),
            temperature: Some(0.3),
            top_p: Some(0.8),
            ..Default::default()
        });
        assert_eq!(out_v1["temperature"], 0.3);
        assert_eq!(out_v1["top_p"], 0.8);

        // 2. Moonshot JSON Schema 3-rule sanitizer (enum/const type, untyped $ref inline + cycle guard, strip sibling type)
        let kimi_schema_req = CanonicalRequest {
            model: "kimi-k2.5".into(),
            messages: msgs,
            tools: vec![CanonicalTool {
                name: "complex_tool".into(),
                description: None,
                parameters: json!({
                    "type": "object",
                    "$defs": {
                        "TypedRecord": {
                            "type": "object",
                            "properties": {"id": {"const": 7}}
                        },
                        "UntypedUnion": {
                            "type": "object",
                            "anyOf": [
                                {"enum": ["fast", "deep"]},
                                {"type": "null"}
                            ]
                        },
                        "ChainedUnion": {
                            "$ref": "#/$defs/UntypedUnion"
                        },
                        "CyclicExpr": {
                            "anyOf": [
                                {"type": "string"},
                                {"type": "array", "items": {"$ref": "#/$defs/CyclicExpr"}}
                            ]
                        }
                    },
                    "properties": {
                        "str_enum": {"enum": [null, "a", "b"]},
                        "bool_const": {"const": true},
                        "int_enum": {"enum": [1, 2]},
                        "num_enum": {"enum": [1, 2.5]},
                        "arr_const": {"const": [1, 2]},
                        "obj_const": {"const": {"k": "v"}},
                        "typed_ref": {
                            "type": "object",
                            "$ref": "#/$defs/TypedRecord"
                        },
                        "union_ref": {
                            "type": "string",
                            "$ref": "#/$defs/ChainedUnion",
                            "description": "mode union"
                        },
                        " inline_anyof": {
                            "type": "string",
                            "anyOf": [{"type": "string"}, {"type": "integer"}]
                        },
                        "expr": {
                            "$ref": "#/$defs/CyclicExpr"
                        }
                    }
                }),
                strict: None,
                responses_shape: None,
            }],
            ..Default::default()
        };
        let out_ks = encode_strict(&kimi_schema_req);
        let params = &out_ks["tools"][0]["function"]["parameters"];
        let props = &params["properties"];
        // Rule 1: enum / const type inference (skipping null when mixed with single non-null type)
        assert_eq!(props["str_enum"]["type"], "string");
        assert_eq!(props["bool_const"]["type"], "boolean");
        assert_eq!(props["int_enum"]["type"], "integer");
        assert_eq!(props["num_enum"]["type"], "number");
        assert_eq!(props["arr_const"]["type"], "array");
        assert_eq!(props["obj_const"]["type"], "object");
        assert_eq!(
            params["$defs"]["TypedRecord"]["properties"]["id"]["type"],
            "integer"
        );
        // Rule 3: sibling `type` removed beside `$ref` and `anyOf`
        assert!(props["typed_ref"].get("type").is_none());
        assert_eq!(props["typed_ref"]["$ref"], "#/$defs/TypedRecord");
        assert!(props[" inline_anyof"].get("type").is_none());
        // Rule 2: `$ref` to untyped `ChainedUnion -> UntypedUnion` inlined cleanly, keeping description & stripping sibling type
        assert!(props["union_ref"].get("$ref").is_none());
        assert!(props["union_ref"].get("type").is_none());
        assert_eq!(props["union_ref"]["description"], "mode union");
        assert_eq!(props["union_ref"]["anyOf"][0]["type"], "string");
        // Cyclic untyped `$ref` terminates cleanly with cycle guard and no remaining untyped `$ref`
        assert!(props["expr"].get("$ref").is_none());
        assert!(
            props["expr"]["anyOf"][1]["items"].get("$ref").is_none(),
            "cyclic untyped $ref must be broken cleanly: {}",
            props["expr"]
        );
    }

    #[test]
    fn v12_qwen_enable_thinking_strictly_follows_decision_2() {
        let msgs = vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("hi".into())],
        }];

        for model in ["qwen3-coder-plus", "qwq-32b", "qvq-max", "qwen/qwen3.8-max"] {
            // 1. stream == false: ALWAYS force enable_thinking = false and NEVER upgrade stream to true
            for th in [
                None,
                Some(CanonicalThinking {
                    enabled: false,
                    budget_tokens: None,
                    effort: None,
                }),
                Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: Some(16_000),
                    effort: Some("high".into()),
                }),
            ] {
                let out = encode_strict(&CanonicalRequest {
                    model: model.into(),
                    messages: msgs.clone(),
                    stream: false,
                    thinking: th,
                    ..Default::default()
                });
                assert_eq!(out["stream"], false, "must never upgrade stream on {model}");
                assert_eq!(out["enable_thinking"], false, "model={model}");
                assert!(out.get("thinking_budget").is_none(), "model={model}");
                assert!(out.get("reasoning_effort").is_none(), "model={model}");
            }

            // 2. stream == true + thinking enabled: enable_thinking = true + thinking_budget
            let stream_on = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                stream: true,
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: Some(12_345),
                    effort: Some("high".into()),
                }),
                ..Default::default()
            });
            assert_eq!(stream_on["stream"], true);
            assert_eq!(stream_on["enable_thinking"], true);
            assert_eq!(stream_on["thinking_budget"], 12_345);
            assert!(stream_on.get("reasoning_effort").is_none());

            // 3. stream == true + thinking disabled: enable_thinking = false
            let stream_off = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                stream: true,
                thinking: Some(CanonicalThinking {
                    enabled: false,
                    budget_tokens: None,
                    effort: None,
                }),
                ..Default::default()
            });
            assert_eq!(stream_off["stream"], true);
            assert_eq!(stream_off["enable_thinking"], false);
            assert!(stream_off.get("thinking_budget").is_none());
            assert!(stream_off.get("reasoning_effort").is_none());
        }
    }

    #[test]
    fn v6_gemini_openai_compat_extra_body_thinking_config() {
        let msgs = vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("hi".into())],
        }];

        // Gemini 3.0 Pro: minimal -> low, medium -> high, xhigh -> high; disabled -> include_thoughts=false, level=low
        for (eff, expected_level) in [("minimal", "low"), ("medium", "high"), ("xhigh", "high")] {
            let out = encode_strict(&CanonicalRequest {
                model: "gemini-3-pro".into(),
                messages: msgs.clone(),
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some(eff.into()),
                }),
                ..Default::default()
            });
            assert!(out.get("reasoning_effort").is_none());
            assert_eq!(
                out["extra_body"]["google"]["thinking_config"],
                json!({"include_thoughts": true, "thinking_level": expected_level})
            );
        }
        let g3_off = encode_strict(&CanonicalRequest {
            model: "gemini-3-pro".into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        assert!(g3_off.get("reasoning_effort").is_none());
        assert_eq!(
            g3_off["extra_body"]["google"]["thinking_config"],
            json!({"include_thoughts": false, "thinking_level": "low"})
        );

        // Gemini 3 Flash: supports minimal and medium; disabled -> level=minimal
        let g3_flash = encode_strict(&CanonicalRequest {
            model: "gemini-3-flash".into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("minimal".into()),
            }),
            ..Default::default()
        });
        assert_eq!(
            g3_flash["extra_body"]["google"]["thinking_config"],
            json!({"include_thoughts": true, "thinking_level": "minimal"})
        );

        // Gemini 3.1 Pro & Gemini 4 Pro: support medium, clamp xhigh/max -> high (never xhigh)
        for model in ["gemini-3.1-pro", "gemini-4-pro"] {
            let med = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some("medium".into()),
                }),
                ..Default::default()
            });
            assert_eq!(
                med["extra_body"]["google"]["thinking_config"]["thinking_level"],
                "medium"
            );

            let xh = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                thinking: Some(CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some("xhigh".into()),
                }),
                ..Default::default()
            });
            assert_eq!(
                xh["extra_body"]["google"]["thinking_config"]["thinking_level"],
                "high"
            );
        }

        // Gemini 2.5 budget clamping: 2.5-pro [128, 32768] (disabled=128), flash-lite [512, 24576] (disabled=0), flash [1, 24576]
        let g25_pro_low = encode_strict(&CanonicalRequest {
            model: "gemini-2.5-pro".into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: Some(64),
                effort: None,
            }),
            ..Default::default()
        });
        assert_eq!(
            g25_pro_low["extra_body"]["google"]["thinking_config"],
            json!({"include_thoughts": true, "thinking_budget": 128})
        );
        let g25_pro_off = encode_strict(&CanonicalRequest {
            model: "gemini-2.5-pro".into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        assert_eq!(
            g25_pro_off["extra_body"]["google"]["thinking_config"],
            json!({"include_thoughts": false, "thinking_budget": 128})
        );

        let g25_lite = encode_strict(&CanonicalRequest {
            model: "gemini-2.5-flash-lite".into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: Some(100),
                effort: None,
            }),
            ..Default::default()
        });
        assert_eq!(
            g25_lite["extra_body"]["google"]["thinking_config"],
            json!({"include_thoughts": true, "thinking_budget": 512})
        );
        let g25_lite_high = encode_strict(&CanonicalRequest {
            model: "gemini-2.5-flash-lite".into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: Some(50_000),
                effort: None,
            }),
            ..Default::default()
        });
        assert_eq!(
            g25_lite_high["extra_body"]["google"]["thinking_config"],
            json!({"include_thoughts": true, "thinking_budget": 24_576})
        );
        let g25_flash_off = encode_strict(&CanonicalRequest {
            model: "gemini-2.5-flash".into(),
            messages: msgs,
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        assert_eq!(
            g25_flash_off["extra_body"]["google"]["thinking_config"],
            json!({"include_thoughts": false, "thinking_budget": 0})
        );
    }
}
