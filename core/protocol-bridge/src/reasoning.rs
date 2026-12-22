//! 四协议推理强度（Reasoning Effort）入站解析、跨协议安全注入、Token 上限钳制与 400 拒收自适应解析。

mod inject;

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::catalog::{bare_model_id, effort_rank, parse_two_part_version};

use crate::ir::ProtocolKind;

pub(crate) use inject::inject_reasoning_effort_detailed;
pub use inject::{
    drop_unlisted_kimi_k2_effort, inject_reasoning_effort, inject_reasoning_effort_with_caps,
};
pub use zenpie_plugins_kit::catalog::{EFFORT_ORDER, normalize_effort_list};

fn parse_claude_version(bare: &str) -> Option<(u32, u32)> {
    if !bare.contains("claude") {
        return None;
    }
    let tokens: Vec<&str> = bare
        .split(['-', '_', '@', ':'])
        .filter(|t| !t.is_empty())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if let Some((maj_s, min_s)) = tok.split_once('.') {
            let min_head = min_s.split('.').next().unwrap_or(min_s);
            if let (Ok(maj), Ok(min)) = (maj_s.parse::<u32>(), min_head.parse::<u32>())
                && (3..=9).contains(&maj)
                && min <= 99
            {
                return Some((maj, min));
            }
        }
        if tok.len() == 1
            && let Ok(maj) = tok.parse::<u32>()
            && (3..=9).contains(&maj)
        {
            if let Some(next) = tokens.get(idx + 1)
                && next.len() <= 2
                && let Ok(min) = next.parse::<u32>()
            {
                return Some((maj, min));
            }
            return Some((maj, 0));
        }
    }
    None
}

fn is_claude_4_6_model(model_id: &str) -> bool {
    let bare = bare_model_id(model_id);
    parse_claude_version(&bare) == Some((4, 6))
}

fn is_claude_sonnet_5_5_model(model_id: &str) -> bool {
    let bare = bare_model_id(model_id);
    bare.contains("sonnet") && parse_claude_version(&bare) == Some((5, 5))
}

fn is_claude_always_thinking_model(model_id: &str) -> bool {
    let bare = bare_model_id(model_id);
    (bare.contains("opus") && parse_claude_version(&bare) == Some((5, 5)))
        || bare.starts_with("fable-5")
        || bare.starts_with("mythos-5")
}

fn is_minimax_fixed_thinking_model(model_id: &str) -> bool {
    let bare = bare_model_id(model_id);
    bare.starts_with("minimax-m2")
        || bare.starts_with("minimax-m3.1")
        || bare.starts_with("minimax-m3-1")
        || bare.starts_with("minimax-m4")
}

fn is_anthropic_adaptive_model(model_id: &str) -> bool {
    let bare = bare_model_id(model_id);
    if bare.starts_with("fable-5") || bare.starts_with("mythos-5") {
        return true;
    }
    if let Some((maj, min)) = parse_claude_version(&bare) {
        return maj >= 5 || (maj == 4 && min >= 6);
    }
    bare.strip_prefix("minimax-m")
        .and_then(parse_two_part_version)
        .is_some_and(|(maj, min)| maj >= 4 || (maj == 3 && min >= 1))
}

fn anthropic_max_budget_for_tokens(max_tokens: u64) -> u64 {
    if max_tokens >= 2048 {
        max_tokens - 1024
    } else {
        1024
    }
}

fn bare_model_lower_for_inject(model_id: &str) -> String {
    let mut s = model_id.trim().to_ascii_lowercase();
    if s.starts_with('[')
        && let Some(end) = s.find(']')
    {
        let tail = s[end + 1..].trim();
        if !tail.is_empty() {
            s = tail.to_string();
        }
    }
    s.rsplit_once('/')
        .map_or(s.as_str(), |(_, t)| t)
        .to_string()
}

fn legacy_budget_for_effort(eff: &str) -> u64 {
    match eff {
        "minimal" => 1_024,
        "low" => 4_096,
        "medium" => 10_000,
        "high" => 24_000,
        "xhigh" => 28_000,
        "max" => 32_000,
        _ => 10_000,
    }
}

fn snap_effort_to_model_caps(eff: &str, model_caps: Option<&Value>) -> Option<String> {
    let raw_arr = model_caps
        .and_then(|c| c.get("reasoning_efforts"))
        .and_then(Value::as_array)?;
    let raw_list: Vec<String> = raw_arr
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let allowed = normalize_effort_list(&raw_list);
    let enabled_levels: Vec<&str> = allowed
        .iter()
        .map(String::as_str)
        .filter(|s| !matches!(*s, "off" | "none"))
        .collect();
    if enabled_levels.is_empty() {
        return None;
    }
    if enabled_levels.contains(&eff) {
        return Some(eff.to_string());
    }
    let target_rank = effort_rank(eff)?;
    enabled_levels
        .iter()
        .filter_map(|&lvl| effort_rank(lvl).map(|r| (r, lvl)))
        .min_by_key(|&(r, _)| (r.abs_diff(target_rank), std::cmp::Reverse(r)))
        .map(|(_, lvl)| lvl.to_string())
}

fn caps_declare_none(model_caps: Option<&Value>) -> bool {
    model_caps
        .and_then(|c| c.get("reasoning_efforts"))
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|s| s.trim().eq_ignore_ascii_case("none"))
        })
}

fn ensure_include_encrypted_reasoning(obj: &mut Map<String, Value>) {
    let entry = obj
        .entry("include".to_string())
        .or_insert_with(|| json!([]));
    if !entry.is_array() {
        *entry = json!([]);
    }
    if let Some(arr) = entry.as_array_mut()
        && !arr
            .iter()
            .any(|v| v.as_str() == Some("reasoning.encrypted_content"))
    {
        arr.push(json!("reasoning.encrypted_content"));
    }
}

fn ensure_nested_object<'a>(
    map: &'a mut Map<String, Value>,
    key: &str,
) -> &'a mut Map<String, Value> {
    let entry = map.entry(key.to_string()).or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = json!({});
    }
    entry.as_object_mut().expect("object guaranteed")
}

/// 从任意四种入站协议请求体中提取规范化的 `reasoning_effort` 字符串。
#[inline(never)]
pub fn extract_inbound_reasoning_effort(protocol: ProtocolKind, req: &Value) -> Option<String> {
    let clean = |v: Option<&Value>| -> Option<String> {
        v.and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "default")
    };
    let format_budget = |budget: i64| -> Option<String> {
        if budget == 0 {
            Some("off".to_string())
        } else if budget < 0 {
            Some("auto".to_string())
        } else if budget >= 1000 {
            Some(format!("budget:{}k", budget / 1000))
        } else {
            Some(format!("budget:{budget}"))
        }
    };
    let extract_thinking_obj = |thinking: &Value| -> Option<String> {
        let obj = thinking.as_object()?;
        match obj.get("type").and_then(Value::as_str).map(str::trim) {
            // `between_tools` 为 Sonnet 5.5 的关思考写法，与 `disabled` 等价
            Some(ty)
                if ty.eq_ignore_ascii_case("disabled")
                    || ty.eq_ignore_ascii_case("between_tools") =>
            {
                Some("off".to_string())
            }
            Some(ty) if ty.eq_ignore_ascii_case("adaptive") => {
                clean(obj.get("effort")).or_else(|| Some("auto".to_string()))
            }
            Some(ty) if ty.eq_ignore_ascii_case("enabled") => clean(obj.get("effort"))
                .or_else(|| {
                    obj.get("budget_tokens")
                        .and_then(Value::as_i64)
                        .and_then(format_budget)
                })
                .or_else(|| Some("auto".to_string())),
            None => clean(obj.get("effort")).or_else(|| {
                obj.get("budget_tokens")
                    .and_then(Value::as_i64)
                    .and_then(format_budget)
            }),
            _ => None,
        }
    };
    let extract_thinking_config = |tc: &Value| -> Option<String> {
        let obj = tc.as_object()?;
        let include = obj
            .get("includeThoughts")
            .or_else(|| obj.get("include_thoughts"))
            .and_then(Value::as_bool);
        if include == Some(false) {
            return Some("off".to_string());
        }
        if let Some(lvl) = clean(
            obj.get("thinkingLevel")
                .or_else(|| obj.get("thinking_level")),
        ) {
            return Some(lvl);
        }
        if let Some(budget) = obj
            .get("thinkingBudget")
            .or_else(|| obj.get("thinking_budget"))
            .and_then(Value::as_i64)
            .and_then(format_budget)
        {
            return Some(budget);
        }
        (include == Some(true)).then(|| "auto".to_string())
    };
    match protocol {
        ProtocolKind::OpenAiChat => {
            if let Some(effort) = clean(req.get("reasoning_effort"))
                .or_else(|| clean(req.pointer("/reasoning/effort")))
                .or_else(|| clean(req.pointer("/output_config/effort")))
                .or_else(|| clean(req.pointer("/extra_body/reasoning_effort")))
                .or_else(|| clean(req.pointer("/extra_body/reasoning/effort")))
                .or_else(|| clean(req.pointer("/extra_body/output_config/effort")))
            {
                return Some(effort);
            }
            if let Some(effort) = req
                .get("thinking")
                .and_then(extract_thinking_obj)
                .or_else(|| {
                    req.pointer("/extra_body/thinking")
                        .and_then(extract_thinking_obj)
                })
            {
                return Some(effort);
            }
            let enable_thinking = req
                .get("enable_thinking")
                .and_then(Value::as_bool)
                .or_else(|| {
                    req.pointer("/extra_body/enable_thinking")
                        .and_then(Value::as_bool)
                })
                .or_else(|| {
                    req.pointer("/chat_template_kwargs/enable_thinking")
                        .and_then(Value::as_bool)
                })
                .or_else(|| {
                    req.pointer("/extra_body/chat_template_kwargs/enable_thinking")
                        .and_then(Value::as_bool)
                });
            let thinking_budget = req
                .get("thinking_budget")
                .and_then(Value::as_i64)
                .or_else(|| {
                    req.pointer("/extra_body/thinking_budget")
                        .and_then(Value::as_i64)
                })
                .or_else(|| {
                    req.pointer("/chat_template_kwargs/thinking_budget")
                        .and_then(Value::as_i64)
                })
                .or_else(|| {
                    req.pointer("/extra_body/chat_template_kwargs/thinking_budget")
                        .and_then(Value::as_i64)
                });
            if let Some(enabled) = enable_thinking {
                return if enabled {
                    thinking_budget
                        .filter(|&b| b > 0)
                        .and_then(format_budget)
                        .or_else(|| Some("auto".to_string()))
                } else {
                    Some("off".to_string())
                };
            }
            if let Some(budget) = thinking_budget.and_then(format_budget) {
                return Some(budget);
            }
            req.pointer("/extra_body/google/thinking_config")
                .or_else(|| req.pointer("/extra_body/google/thinkingConfig"))
                .or_else(|| req.pointer("/google/thinking_config"))
                .or_else(|| req.pointer("/google/thinkingConfig"))
                .and_then(extract_thinking_config)
        }
        ProtocolKind::OpenAiResponses => {
            clean(req.pointer("/reasoning/effort")).or_else(|| clean(req.get("reasoning_effort")))
        }
        ProtocolKind::Anthropic => {
            // `output_config.effort` 仅在显式开启思考（enabled / adaptive）时代表思考强度：
            // Claude Code 标题/旁路请求只带 effort 不带 thinking，不得视为推理强度
            let thinking = req.get("thinking")?;
            let thinking_on = thinking
                .get("type")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(|ty| {
                    ty.eq_ignore_ascii_case("enabled") || ty.eq_ignore_ascii_case("adaptive")
                });
            if !thinking_on {
                return extract_thinking_obj(thinking);
            }
            // 顶层缺省时回退到最后一条消息自带的 `output_config.effort`（Claude Code 按轮次切换强度）
            clean(req.pointer("/output_config/effort"))
                .or_else(|| {
                    req.get("messages")
                        .and_then(Value::as_array)?
                        .iter()
                        .rev()
                        .find_map(|m| clean(m.pointer("/output_config/effort")))
                })
                .or_else(|| extract_thinking_obj(thinking))
        }
        ProtocolKind::Gemini => req
            .pointer("/generationConfig/thinkingConfig")
            .or_else(|| req.pointer("/generationConfig/thinking_config"))
            .or_else(|| req.pointer("/generation_config/thinking_config"))
            .or_else(|| req.pointer("/generation_config/thinkingConfig"))
            .and_then(extract_thinking_config),
    }
}

const PROTOCOL_THINKING_SAFETY_DISABLE_WARNINGS: &[&str] = &[
    "disabled:thinking_with_forced_tool_choice",
    "disabled:thinking_missing_history_signature",
    "disabled:thinking_max_tokens_too_small",
];

fn is_enabling_reasoning_effort(effort: &str) -> bool {
    let eff = effort.trim().to_ascii_lowercase();
    !eff.is_empty() && !matches!(eff.as_str(), "default" | "off" | "none")
}

/// 当协议翻译阶段因目标协议安全约束（强迫选工具、缺失历史思考签名、`max_tokens <= 1024`）
/// 主动关闭思考时，禁止路由/默认值在译后再次强行开启思考。
#[inline(never)]
pub fn should_skip_post_translation_effort(warnings: &[String], effort: &str) -> bool {
    let has_safety = warnings.iter().any(|w| {
        let trimmed = w.trim();
        PROTOCOL_THINKING_SAFETY_DISABLE_WARNINGS
            .iter()
            .any(|code| {
                trimmed == *code
                    || trimmed
                        .strip_prefix(code)
                        .is_some_and(|rest| rest.starts_with(':') || rest.starts_with(' '))
            })
    });
    has_safety && is_enabling_reasoning_effort(effort)
}

fn anthropic_has_forced_tool_choice(obj: &Map<String, Value>) -> bool {
    let Some(tc) = obj.get("tool_choice") else {
        return false;
    };
    let raw_type = tc
        .as_object()
        .and_then(|m| m.get("type").and_then(Value::as_str))
        .or_else(|| tc.as_str());
    raw_type.is_some_and(|ty| {
        matches!(
            ty.trim().to_ascii_lowercase().as_str(),
            "any" | "tool" | "required"
        )
    })
}

fn anthropic_tail_tool_loop_missing_thinking(obj: &Map<String, Value>) -> bool {
    let Some(messages) = obj.get("messages").and_then(Value::as_array) else {
        return false;
    };
    let mut idx = messages.len();
    while idx > 0 {
        let role = messages[idx - 1]
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if role == "user" {
            let end = idx;
            while idx > 0 && messages[idx - 1].get("role").and_then(Value::as_str) == Some("user") {
                idx -= 1;
            }
            let has_tool_result = messages[idx..end].iter().any(|m| {
                m.get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|blocks| {
                        blocks
                            .iter()
                            .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                    })
            });
            if !has_tool_result {
                break;
            }
        } else if role == "assistant" {
            idx -= 1;
            let Some(blocks) = messages[idx].get("content").and_then(Value::as_array) else {
                break;
            };
            let has_tool_use = blocks.iter().any(|b| {
                matches!(
                    b.get("type").and_then(Value::as_str),
                    Some("tool_use" | "server_tool_use" | "mcp_tool_use")
                )
            });
            if !has_tool_use {
                break;
            }
            let starts_with_thinking = blocks.first().is_some_and(|first| {
                matches!(
                    first.get("type").and_then(Value::as_str),
                    Some("thinking" | "redacted_thinking")
                )
            });
            if !starts_with_thinking {
                return true;
            }
        } else {
            break;
        }
    }
    false
}

/// 按模型输出上限及思考预算约束，就地钳制各协议请求体的 token 上限字段（返回是否修改过）。
#[inline(never)]
pub fn clamp_request_token_limits(
    target_protocol: ProtocolKind,
    body: &mut Value,
    model_max_output: Option<u64>,
    effective_context_cap: Option<u64>,
) -> bool {
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let effective_output_cap = match (model_max_output, effective_context_cap) {
        (Some(o), Some(c)) if o > 0 && c > 0 => Some(o.min(c)),
        (Some(o), _) if o > 0 => Some(o),
        (_, Some(c)) if c > 0 => Some(c),
        _ => None,
    };
    let mut changed = false;
    let clamp_u64 = |map: &mut Map<String, Value>, key: &str, cap: u64, changed: &mut bool| {
        if let Some(cur) = map.get(key).and_then(Value::as_u64)
            && cur > cap
        {
            map.insert(key.to_string(), json!(cap));
            *changed = true;
        }
    };
    match target_protocol {
        ProtocolKind::OpenAiChat => {
            if let Some(cap) = effective_output_cap {
                clamp_u64(obj, "max_tokens", cap, &mut changed);
                clamp_u64(obj, "max_completion_tokens", cap, &mut changed);
            }
            let body_max = obj
                .get("max_completion_tokens")
                .or_else(|| obj.get("max_tokens"))
                .and_then(Value::as_u64);
            if let Some(mt) = body_max
                && let Some(tb) = obj.get("thinking_budget").and_then(Value::as_u64)
                && tb > 0
                && tb >= mt
            {
                obj.insert("thinking_budget".into(), json!(mt.saturating_sub(1).max(1)));
                changed = true;
            }
        }
        ProtocolKind::OpenAiResponses => {
            if let Some(cap) = effective_output_cap {
                clamp_u64(obj, "max_output_tokens", cap, &mut changed);
            }
        }
        ProtocolKind::Anthropic => {
            if let Some(cap) = effective_output_cap {
                clamp_u64(obj, "max_tokens", cap, &mut changed);
            }
            if let Some(mt) = obj.get("max_tokens").and_then(Value::as_u64)
                && let Some(thinking) = obj.get("thinking").and_then(Value::as_object)
                && thinking.get("type").and_then(Value::as_str) == Some("enabled")
                && let Some(budget) = thinking.get("budget_tokens").and_then(Value::as_u64)
            {
                if mt <= 1024 {
                    obj.remove("thinking");
                    changed = true;
                } else {
                    let max_budget = anthropic_max_budget_for_tokens(mt);
                    if budget > max_budget
                        && let Some(t_obj) = obj.get_mut("thinking").and_then(Value::as_object_mut)
                    {
                        t_obj.insert("budget_tokens".into(), json!(max_budget));
                        changed = true;
                    }
                }
            }
        }
        ProtocolKind::Gemini => {
            let gc_key = if obj.contains_key("generationConfig") {
                Some("generationConfig")
            } else if obj.contains_key("generation_config") {
                Some("generation_config")
            } else {
                None
            };
            if let Some(gk) = gc_key
                && let Some(gc) = obj.get_mut(gk).and_then(Value::as_object_mut)
            {
                if let Some(cap) = effective_output_cap {
                    clamp_u64(gc, "maxOutputTokens", cap, &mut changed);
                    clamp_u64(gc, "max_output_tokens", cap, &mut changed);
                }
                let body_max = gc
                    .get("maxOutputTokens")
                    .or_else(|| gc.get("max_output_tokens"))
                    .and_then(Value::as_u64);
                let tc_key = if gc.contains_key("thinkingConfig") {
                    Some("thinkingConfig")
                } else if gc.contains_key("thinking_config") {
                    Some("thinking_config")
                } else {
                    None
                };
                if let Some(mt) = body_max
                    && let Some(tk) = tc_key
                    && let Some(tc) = gc.get_mut(tk).and_then(Value::as_object_mut)
                {
                    for key in ["thinkingBudget", "thinking_budget"] {
                        if let Some(b) = tc.get(key).and_then(Value::as_i64)
                            && b > 0
                            && (b as u64) >= mt
                        {
                            let clamped = if mt <= 128 { 0 } else { (mt - 1) as i64 };
                            tc.insert(key.to_string(), json!(clamped));
                            changed = true;
                        }
                    }
                }
            }
        }
    }
    changed
}

/// 解析上游 HTTP 400 错误体中的推理强度拒收提示，返回服务端声明支持的合法强度列表。
#[inline(never)]
pub fn parse_effort_refusal_accepted(body: &[u8], sent_effort: &str) -> Option<Vec<String>> {
    let text = std::str::from_utf8(body).ok()?;
    let lower = text.to_ascii_lowercase();
    let mentions_effort = lower.contains("effort")
        || lower.contains("reasoning")
        || lower.contains("thinking_level")
        || lower.contains("thinkinglevel")
        || lower.contains("thinking");
    if !mentions_effort {
        return None;
    }
    let sent = sent_effort.trim().to_ascii_lowercase();
    let search_slice = [
        "must be one of",
        "one of",
        "supported values",
        "allowed values",
        "valid values",
        "supported",
        "allowed",
        "expected",
    ]
    .iter()
    .find_map(|marker| lower.find(marker).map(|idx| &lower[idx + marker.len()..]))
    .unwrap_or(&lower);

    let mut found = Vec::new();
    for token in search_slice.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token.is_empty() || token == sent {
            continue;
        }
        if EFFORT_ORDER.contains(&token) {
            found.push(token.to_string());
        }
    }
    let normalized = normalize_effort_list(&found);
    (!normalized.is_empty()).then_some(normalized)
}

#[cfg(test)]
mod tests;
