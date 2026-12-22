use serde_json::{Map, Value, json};
use zenpie_plugins_kit::catalog::bare_model_id;

use super::{
    anthropic_has_forced_tool_choice, anthropic_max_budget_for_tokens,
    anthropic_tail_tool_loop_missing_thinking, bare_model_lower_for_inject, caps_declare_none,
    ensure_include_encrypted_reasoning, ensure_nested_object, is_anthropic_adaptive_model,
    is_claude_4_6_model, is_claude_always_thinking_model, is_claude_sonnet_5_5_model,
    is_minimax_fixed_thinking_model, legacy_budget_for_effort, snap_effort_to_model_caps,
};
use crate::codecs::anthropic::is_minimax_m3_base_model;
use crate::codecs::openai_chat::models::{
    clamp_chat_effort, gemini_generation_and_minor, is_adaptive_openai_reasoning_model,
    is_deepseek_model, is_fixed_reasoning_model, is_gemini_4_xhigh_model,
    is_glm_always_thinking_model, is_glm_effort_model, is_kimi_effort_model,
    is_kimi_locked_sampling_model, is_non_reasoning_openai_model,
};
use crate::ir::ProtocolKind;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct InjectOutcome {
    pub(crate) applied: bool,
    pub(crate) mutated: bool,
}

fn strip_restricted_sampling_for_reasoning(obj: &mut Map<String, Value>, model_id: &str) {
    if is_fixed_reasoning_model(model_id)
        || is_adaptive_openai_reasoning_model(model_id)
        || is_deepseek_model(model_id)
        || is_kimi_locked_sampling_model(model_id)
    {
        obj.remove("temperature");
        obj.remove("top_p");
    }
}

fn build_gemini_thinking_config(
    bare: &str,
    model_id: &str,
    eff: &str,
    is_off: bool,
    snake_case: bool,
) -> Value {
    let (generation, minor) = gemini_generation_and_minor(model_id);
    let is_flash = bare.contains("flash");
    let supports_medium = is_flash || generation >= 4 || (generation == 3 && minor >= 1);
    let (k_thoughts, k_level, k_budget) = if snake_case {
        ("include_thoughts", "thinking_level", "thinking_budget")
    } else {
        ("includeThoughts", "thinkingLevel", "thinkingBudget")
    };
    if is_off {
        if generation >= 3 {
            let lvl = if is_flash { "minimal" } else { "low" };
            json!({ k_thoughts: false, k_level: lvl })
        } else {
            let budget = if bare.contains("gemini-2.5-pro") {
                128
            } else {
                0
            };
            json!({ k_thoughts: false, k_budget: budget })
        }
    } else if generation >= 3 {
        let lvl = match eff {
            "minimal" => {
                if is_flash {
                    "minimal"
                } else {
                    "low"
                }
            }
            "low" => "low",
            "medium" if supports_medium => "medium",
            "xhigh" | "max" if is_gemini_4_xhigh_model(model_id) => "xhigh",
            _ => "high",
        };
        json!({ k_thoughts: true, k_level: lvl })
    } else {
        let budget: i64 = match eff {
            "minimal" => 1024,
            "low" => 4096,
            "medium" => 8192,
            "high" => 16384,
            _ => 24576,
        };
        json!({ k_thoughts: true, k_budget: budget })
    }
}

pub fn drop_unlisted_kimi_k2_effort(
    body: &mut Value,
    target_protocol: ProtocolKind,
    model_id: &str,
    model_capabilities: Option<&Value>,
) {
    if target_protocol != ProtocolKind::OpenAiChat {
        return;
    }
    let bare = bare_model_lower_for_inject(model_id);
    if !bare.starts_with("kimi-k2") || !is_kimi_effort_model(&bare) {
        return;
    }
    let Some(caps) = model_capabilities.filter(|c| c.is_object()) else {
        return;
    };
    let listed = caps
        .get("reasoning_efforts")
        .and_then(Value::as_array)
        .is_some_and(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .any(|s| !matches!(s, "off" | "none"))
        });
    if !listed && let Some(obj) = body.as_object_mut() {
        obj.remove("reasoning_effort");
    }
}

#[inline(never)]
pub fn inject_reasoning_effort(
    body: &mut Value,
    target_protocol: ProtocolKind,
    model_id: &str,
    max_output: Option<u64>,
    effort: &str,
) -> bool {
    inject_reasoning_effort_with_caps(body, target_protocol, model_id, max_output, effort, None)
}

#[inline(never)]
pub fn inject_reasoning_effort_with_caps(
    body: &mut Value,
    target_protocol: ProtocolKind,
    model_id: &str,
    max_output: Option<u64>,
    effort: &str,
    model_capabilities: Option<&Value>,
) -> bool {
    inject_reasoning_effort_detailed(
        body,
        target_protocol,
        model_id,
        max_output,
        effort,
        model_capabilities,
        false,
    )
    .applied
}

#[inline(never)]
pub(crate) fn inject_reasoning_effort_detailed(
    body: &mut Value,
    target_protocol: ProtocolKind,
    model_id: &str,
    max_output: Option<u64>,
    effort: &str,
    model_capabilities: Option<&Value>,
    caller_omitted_max_tokens: bool,
) -> InjectOutcome {
    let Some(obj) = body.as_object_mut() else {
        return InjectOutcome::default();
    };
    let eff_raw = effort.trim().to_ascii_lowercase();
    if eff_raw.is_empty() || eff_raw == "default" {
        return InjectOutcome::default();
    }
    let is_off = eff_raw == "off" || eff_raw == "none";
    let snapped = (!is_off)
        .then(|| snap_effort_to_model_caps(&eff_raw, model_capabilities))
        .flatten();
    let has_caps_efforts = snapped.is_some();
    let eff = snapped.unwrap_or(eff_raw);
    let bare = bare_model_lower_for_inject(model_id);
    let caps_none = caps_declare_none(model_capabilities);
    match target_protocol {
        ProtocolKind::OpenAiChat => {
            let outcome = inject_openai_chat(
                obj,
                &bare,
                model_id,
                &eff,
                is_off,
                caps_none,
                has_caps_efforts,
            );
            drop_unlisted_kimi_k2_effort(body, target_protocol, model_id, model_capabilities);
            outcome
        }
        ProtocolKind::OpenAiResponses => {
            inject_openai_responses(obj, model_id, &eff, is_off, caps_none, has_caps_efforts)
        }
        ProtocolKind::Anthropic => {
            let applied = inject_anthropic(
                obj,
                model_id,
                max_output,
                &eff,
                is_off,
                caller_omitted_max_tokens,
            );
            InjectOutcome {
                applied,
                mutated: applied,
            }
        }
        ProtocolKind::Gemini => {
            let (generation, _) = gemini_generation_and_minor(model_id);
            let tc_val = build_gemini_thinking_config(&bare, model_id, &eff, is_off, false);
            let gc_obj = ensure_nested_object(obj, "generationConfig");
            let tc_obj = ensure_nested_object(gc_obj, "thinkingConfig");
            if generation >= 3 {
                tc_obj.remove("thinkingBudget");
            } else {
                tc_obj.remove("thinkingLevel");
            }
            if let Some(m) = tc_val.as_object() {
                for (k, v) in m {
                    tc_obj.insert(k.clone(), v.clone());
                }
            }
            InjectOutcome {
                applied: true,
                mutated: true,
            }
        }
    }
}

#[inline(never)]
fn inject_openai_chat(
    obj: &mut Map<String, Value>,
    bare: &str,
    model_id: &str,
    eff: &str,
    is_off: bool,
    caps_none: bool,
    has_caps_efforts: bool,
) -> InjectOutcome {
    if is_non_reasoning_openai_model(model_id) {
        return InjectOutcome::default();
    }
    let effective_eff = if is_off || has_caps_efforts {
        eff
    } else {
        clamp_chat_effort(model_id, eff)
    };
    if bare.starts_with("glm-") {
        if is_off {
            obj.remove("reasoning_effort");
            if is_glm_always_thinking_model(model_id) {
                obj.remove("thinking");
            } else {
                obj.insert("thinking".into(), json!({"type": "disabled"}));
            }
        } else if is_glm_effort_model(model_id) {
            obj.insert(
                "thinking".into(),
                json!({"type": "enabled", "clear_thinking": false}),
            );
            obj.insert("reasoning_effort".into(), json!(effective_eff));
        } else {
            obj.remove("reasoning_effort");
            obj.insert("thinking".into(), json!({"type": "enabled"}));
        }
        InjectOutcome {
            applied: true,
            mutated: true,
        }
    } else if bare.starts_with("deepseek-") {
        let is_always = bare.starts_with("deepseek-r1") || bare.starts_with("deepseek-reasoner");
        let is_effort = bare.starts_with("deepseek-v4") || bare.starts_with("deepseek-flash");
        if is_off {
            obj.remove("reasoning_effort");
            if is_always || bare.ends_with("-chat") {
                obj.remove("thinking");
            } else {
                obj.insert("thinking".into(), json!({"type": "disabled"}));
            }
        } else {
            strip_restricted_sampling_for_reasoning(obj, model_id);
            obj.insert("thinking".into(), json!({"type": "enabled"}));
            if is_effort {
                obj.insert("reasoning_effort".into(), json!(effective_eff));
            } else {
                obj.remove("reasoning_effort");
            }
        }
        InjectOutcome {
            applied: true,
            mutated: true,
        }
    } else if bare.starts_with("qwen") || bare.starts_with("qwq") || bare.starts_with("qvq") {
        obj.remove("reasoning_effort");
        let stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);
        if is_off {
            obj.insert("enable_thinking".into(), json!(false));
            obj.remove("thinking_budget");
            InjectOutcome {
                applied: true,
                mutated: true,
            }
        } else if !stream {
            obj.insert("enable_thinking".into(), json!(false));
            obj.remove("thinking_budget");
            InjectOutcome {
                applied: false,
                mutated: true,
            }
        } else {
            obj.insert("enable_thinking".into(), json!(true));
            obj.insert(
                "thinking_budget".into(),
                json!(legacy_budget_for_effort(effective_eff)),
            );
            InjectOutcome {
                applied: true,
                mutated: true,
            }
        }
    } else if bare.starts_with("gemini-") {
        obj.remove("reasoning_effort");
        let tc = build_gemini_thinking_config(bare, model_id, effective_eff, is_off, true);
        let eb_obj = ensure_nested_object(obj, "extra_body");
        let g_obj = ensure_nested_object(eb_obj, "google");
        g_obj.insert("thinking_config".into(), tc);
        InjectOutcome {
            applied: true,
            mutated: true,
        }
    } else if bare.starts_with("kimi-") {
        let is_toggle = bare.starts_with("kimi-k2.5")
            || bare.starts_with("kimi-k2-5")
            || bare.starts_with("kimi-k2.6")
            || bare.starts_with("kimi-k2-6")
            || bare.starts_with("kimi-for-coding");
        if is_toggle {
            obj.remove("reasoning_effort");
            if !is_off {
                strip_restricted_sampling_for_reasoning(obj, model_id);
            }
            obj.insert(
                "thinking".into(),
                json!({"type": if is_off { "disabled" } else { "enabled" }}),
            );
        } else if is_kimi_effort_model(bare) {
            if is_off {
                obj.remove("reasoning_effort");
                if !bare.starts_with("kimi-k2") {
                    obj.insert("thinking".into(), json!({"type": "disabled"}));
                }
            } else {
                strip_restricted_sampling_for_reasoning(obj, model_id);
                obj.remove("thinking");
                obj.insert("reasoning_effort".into(), json!(effective_eff));
            }
        } else {
            obj.remove("reasoning_effort");
        }
        InjectOutcome {
            applied: true,
            mutated: true,
        }
    } else if is_off {
        if caps_none || is_adaptive_openai_reasoning_model(model_id) {
            obj.insert("reasoning_effort".into(), json!("none"));
        } else {
            obj.remove("reasoning_effort");
        }
        InjectOutcome {
            applied: true,
            mutated: true,
        }
    } else {
        strip_restricted_sampling_for_reasoning(obj, model_id);
        obj.insert("reasoning_effort".into(), json!(effective_eff));
        InjectOutcome {
            applied: true,
            mutated: true,
        }
    }
}

#[inline(never)]
fn inject_openai_responses(
    obj: &mut Map<String, Value>,
    model_id: &str,
    eff: &str,
    is_off: bool,
    caps_none: bool,
    has_caps_efforts: bool,
) -> InjectOutcome {
    if is_non_reasoning_openai_model(model_id) {
        return InjectOutcome::default();
    }
    if is_off {
        if caps_none || is_adaptive_openai_reasoning_model(model_id) {
            let r_obj = ensure_nested_object(obj, "reasoning");
            r_obj.insert("effort".into(), json!("none"));
        } else {
            obj.remove("reasoning");
        }
    } else {
        let effective_eff = if has_caps_efforts {
            eff
        } else {
            clamp_chat_effort(model_id, eff)
        };
        strip_restricted_sampling_for_reasoning(obj, model_id);
        let r_obj = ensure_nested_object(obj, "reasoning");
        r_obj.insert("effort".into(), json!(effective_eff));
        if !r_obj.contains_key("summary") {
            r_obj.insert("summary".into(), json!("auto"));
        }
        ensure_include_encrypted_reasoning(obj);
    }
    InjectOutcome {
        applied: true,
        mutated: true,
    }
}

#[inline(never)]
fn inject_anthropic(
    obj: &mut Map<String, Value>,
    model_id: &str,
    max_output: Option<u64>,
    eff: &str,
    is_off: bool,
    caller_omitted_max_tokens: bool,
) -> bool {
    if is_off {
        if is_claude_sonnet_5_5_model(model_id) {
            obj.insert("thinking".into(), json!({"type": "between_tools"}));
            if let Some(oc) = obj.get_mut("output_config").and_then(Value::as_object_mut) {
                oc.remove("effort");
            }
        } else if is_claude_always_thinking_model(model_id) {
            obj.remove("thinking");
            let oc_obj = ensure_nested_object(obj, "output_config");
            oc_obj.insert("effort".into(), json!("low"));
        } else if is_glm_always_thinking_model(model_id)
            || is_minimax_fixed_thinking_model(model_id)
        {
            obj.remove("thinking");
            if let Some(oc) = obj.get_mut("output_config").and_then(Value::as_object_mut) {
                oc.remove("effort");
            }
        } else {
            obj.insert("thinking".into(), json!({"type": "disabled"}));
            if let Some(oc) = obj.get_mut("output_config").and_then(Value::as_object_mut) {
                oc.remove("effort");
            }
        }
        return true;
    }

    let adaptive = is_anthropic_adaptive_model(model_id);
    let glm_effort = is_glm_effort_model(model_id);
    let minimax_m3_base = is_minimax_m3_base_model(&bare_model_id(model_id));
    let max_tokens_too_small = !adaptive
        && !glm_effort
        && !minimax_m3_base
        && (max_output.is_some_and(|m| m <= 1024)
            || (!caller_omitted_max_tokens
                && obj
                    .get("max_tokens")
                    .filter(|v| !v.is_null())
                    .is_some_and(|v| {
                        v.as_u64()
                            .map_or_else(|| v.as_i64().is_some_and(|n| n <= 1024), |n| n <= 1024)
                    })));
    if anthropic_has_forced_tool_choice(obj)
        || anthropic_tail_tool_loop_missing_thinking(obj)
        || max_tokens_too_small
    {
        return false;
    }
    obj.remove("temperature");
    obj.remove("top_p");
    obj.remove("top_k");
    if adaptive {
        let display = obj
            .get("thinking")
            .and_then(|t| t.get("display"))
            .filter(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
            .cloned()
            .unwrap_or_else(|| json!("summarized"));
        obj.insert(
            "thinking".into(),
            json!({"type": "adaptive", "display": display}),
        );
        let effective_eff = match eff {
            "minimal" => "low",
            "xhigh" if is_claude_4_6_model(model_id) => "max",
            other => other,
        };
        if caller_omitted_max_tokens {
            let cur_mt = obj.get("max_tokens").and_then(Value::as_u64).unwrap_or(0);
            let mut desired = legacy_budget_for_effort(effective_eff)
                .saturating_add(8192)
                .max(16_384);
            if let Some(mo) = max_output {
                desired = desired.min(mo);
            }
            if cur_mt < desired {
                obj.insert("max_tokens".into(), json!(desired));
            }
        }
        let oc_obj = ensure_nested_object(obj, "output_config");
        oc_obj.insert("effort".into(), json!(effective_eff));
    } else if minimax_m3_base {
        obj.insert("thinking".into(), json!({"type": "adaptive"}));
        if let Some(oc) = obj.get_mut("output_config").and_then(Value::as_object_mut) {
            oc.remove("effort");
        }
    } else if glm_effort {
        obj.insert("thinking".into(), json!({"type": "enabled"}));
        let lower_id = model_id.to_ascii_lowercase();
        let is_glm_5_2 = lower_id.contains("glm-5.2") || lower_id.contains("glm-5-2");
        let glm_eff = match eff {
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
        let oc_obj = ensure_nested_object(obj, "output_config");
        oc_obj.insert("effort".into(), json!(glm_eff));
    } else {
        let body_max = obj.get("max_tokens").and_then(Value::as_u64);
        let budget = if caller_omitted_max_tokens {
            let ceiling = max_output
                .map(anthropic_max_budget_for_tokens)
                .unwrap_or(31_999)
                .clamp(1024, 31_999);
            let b = legacy_budget_for_effort(eff).clamp(1024, ceiling);
            let cur_mt = body_max.unwrap_or(0);
            let mut target_mt = b.saturating_add(4096);
            if let Some(mo) = max_output {
                target_mt = target_mt.min(mo);
            }
            if cur_mt < target_mt {
                obj.insert("max_tokens".into(), json!(target_mt));
            }
            b
        } else {
            let ceiling = max_output
                .or(body_max)
                .map(anthropic_max_budget_for_tokens)
                .unwrap_or(31_999)
                .clamp(1024, 31_999);
            let mut b = legacy_budget_for_effort(eff).clamp(1024, ceiling);
            if let Some(mt) = body_max
                && mt > 1024
            {
                b = b.min(anthropic_max_budget_for_tokens(mt)).max(1024);
            }
            b
        };
        obj.insert(
            "thinking".into(),
            json!({"type": "enabled", "budget_tokens": budget}),
        );
    }
    true
}
