use crate::ir::CanonicalThinking;
pub(super) use crate::ir::bound_chat_call_id;
use serde_json::{Value, json};
use zenpie_plugins_kit::catalog::bare_model_id;

fn model_lower(model: &str) -> String {
    model.trim().to_ascii_lowercase()
}

fn bare_of_lower(lower: &str) -> &str {
    lower.rsplit('/').next().unwrap_or(lower)
}

fn parse_gpt_major_minor(bare: &str) -> Option<(u32, u32)> {
    let rest = bare.strip_prefix("gpt-")?;
    let ver_token = rest.split(['-', '_']).next().unwrap_or_default();
    if let Some((maj_s, min_s)) = ver_token.split_once('.') {
        let min_head = min_s.split('.').next().unwrap_or(min_s);
        Some((maj_s.parse::<u32>().ok()?, min_head.parse::<u32>().ok()?))
    } else {
        Some((ver_token.parse::<u32>().ok()?, 0))
    }
}

pub(super) fn uses_max_completion_tokens(model: &str) -> bool {
    let bare = bare_model_id(model);
    bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("gpt-5")
        || bare.starts_with("gpt-6")
}

pub(crate) fn is_non_reasoning_openai_model(model: &str) -> bool {
    let bare = bare_model_id(model);
    bare.starts_with("gpt-4")
        || bare.starts_with("gpt-3.5")
        || bare.starts_with("chatgpt-4o")
        || ((bare.starts_with("gpt-5") || bare.starts_with("gpt-6"))
            && (bare.contains("-chat-latest") || bare.ends_with("-chat")))
}

pub(crate) fn is_fixed_reasoning_model(model: &str) -> bool {
    let bare = bare_model_id(model);
    if bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("codex-mini")
        || bare == "gpt-5"
        || bare.starts_with("gpt-5-mini")
        || bare.starts_with("gpt-5-nano")
        || bare.starts_with("gpt-5-2025")
    {
        return true;
    }
    if bare.starts_with("gpt-") {
        if bare
            .split(['-', '_'])
            .any(|seg| matches!(seg, "pro" | "astra"))
            || bare.starts_with("gpt-6.1-sol")
            || bare.starts_with("gpt-6.2")
        {
            return true;
        }
        if bare.split(['-', '_']).any(|seg| seg == "codex")
            && let Some((maj, min)) = parse_gpt_major_minor(&bare)
            && maj == 5
            && min <= 2
        {
            return true;
        }
    }
    false
}

pub(crate) fn is_adaptive_openai_reasoning_model(model: &str) -> bool {
    let bare = bare_model_id(model);
    if bare.starts_with("gpt-daybreak") {
        return true;
    }
    let gpt_major_ge_5 = parse_gpt_major_minor(&bare).is_some_and(|(maj, _)| maj >= 5);
    (bare.starts_with("gpt-5") || bare.starts_with("gpt-6") || gpt_major_ge_5)
        && !is_non_reasoning_openai_model(model)
        && !is_fixed_reasoning_model(model)
}

fn is_openai_family_model(model: &str) -> bool {
    let lower = model_lower(model);
    let bare = bare_of_lower(&lower);
    bare.starts_with("gpt-")
        || bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("chatgpt-")
        || bare.starts_with("codex-")
}

pub(super) fn is_gemini_family_model(model: &str) -> bool {
    let lower = model_lower(model);
    let bare = bare_of_lower(&lower);
    bare.starts_with("gemini") || lower.starts_with("google/")
}

pub(super) fn bare_model_lower(model: &str) -> String {
    bare_of_lower(&model_lower(model)).to_string()
}

pub(crate) fn is_deepseek_model(model: &str) -> bool {
    let lower = model_lower(model);
    let bare = bare_of_lower(&lower);
    bare.contains("deepseek") || lower.starts_with("deepseek/") || lower.starts_with("deepseek-ai/")
}

pub(super) fn is_deepseek_reasoner_model(model: &str) -> bool {
    bare_model_lower(model).contains("deepseek-reasoner")
}

pub(super) fn is_deepseek_always_thinking_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    bare.contains("deepseek-reasoner") || bare.starts_with("deepseek-r1")
}

pub(super) fn is_glm_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    bare == "glm"
        || bare.starts_with("glm-")
        || bare.starts_with("chatglm")
        || bare.starts_with("zai-glm-")
}

/// `glm-5.3+`（含 `glm-5.3*` / `glm-5.4*` / `glm-6*`）始终开启思考，传 `thinking.type = "disabled"` 会触发智谱 HTTP 400（code `1210`）。
pub(crate) fn is_glm_always_thinking_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    let stripped = bare.strip_prefix("zai-").unwrap_or(&bare);
    parse_glm_version(stripped).is_some_and(|(maj, min)| maj > 5 || (maj == 5 && min >= 3))
}

fn parse_glm_version(stripped: &str) -> Option<(u32, u32)> {
    let rest = stripped.strip_prefix("glm-")?;
    let mut parts = rest.split(['.', '-']);
    let maj = parts.next()?.parse::<u32>().ok()?;
    let min = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    Some((maj, min))
}

/// `glm-5.2+`（含 `glm-5.3*` / `glm-5.4*` / `glm-6*`）支持显式 `reasoning_effort` 档位。
pub(crate) fn is_glm_effort_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    let stripped = bare.strip_prefix("zai-").unwrap_or(&bare);
    parse_glm_version(stripped).is_some_and(|(maj, min)| maj > 5 || (maj == 5 && min >= 2))
}

pub(super) fn is_minimax_model(model: &str) -> bool {
    let lower = model_lower(model);
    let bare = bare_of_lower(&lower);
    bare.starts_with("minimax") || lower.starts_with("minimax/")
}

pub(super) fn is_kimi_or_moonshot_model(model: &str) -> bool {
    let lower = model_lower(model);
    let bare = bare_of_lower(&lower);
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
                    .or_else(|| after_major.strip_prefix('-'))
                {
                    let m_digits: String = minor_rest
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if (1..=2).contains(&m_digits.len())
                        && let Ok(minor) = m_digits.parse::<u32>()
                    {
                        return minor >= 5;
                    }
                }
            }
        }
    }
    false
}

/// Moonshot 对 `kimi-k2.5+`、`kimi-k2-thinking*`、`kimi-k3*`、`kimi-for-coding*` 锁死采样参数，传 `temperature`/`top_p` 会触发 400。
pub(crate) fn is_kimi_locked_sampling_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    bare.starts_with("kimi-k2-thinking") || is_kimi_modern_k_series(&bare)
}

/// Kimi K2.5 / K2.6 / For Coding 仅支持开关式 `"thinking": {"type": "enabled" | "disabled"}`；
/// Kimi K2.7+ 与 K3+ 支持显式 `reasoning_effort`（`low`/`high`/`max`，K3.1 还支持 `medium`）。
pub(crate) fn is_kimi_effort_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    let Some(rest) = bare.strip_prefix("kimi-k") else {
        return false;
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let Ok(major) = digits.parse::<u32>() else {
        return false;
    };
    if major >= 3 {
        return true;
    }
    // 次版本号限 1~2 位，避免把 `kimi-k2-0905` 这类日期后缀误判为 K2.905
    major == 2
        && rest[digits.len()..]
            .strip_prefix(['.', '-', 'p'])
            .map(|r| {
                r.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
            })
            .filter(|m| (1..=2).contains(&m.len()))
            .and_then(|m| m.parse::<u32>().ok())
            .is_some_and(|minor| minor >= 7)
}

pub(super) fn is_kimi_thinking_switch_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    is_kimi_modern_k_series(&bare) && !is_kimi_effort_model(&bare)
}

pub(super) fn is_qwen_model(model: &str) -> bool {
    if is_deepseek_model(model) {
        return false;
    }
    let lower = model_lower(model);
    let bare = bare_of_lower(&lower);
    bare.starts_with("qwen")
        || bare.starts_with("qwq")
        || bare.starts_with("qvq")
        || lower.starts_with("qwen/")
}

/// 判断在多轮工具循环中历史 `assistant` 缺失思考内容时，是否必须注入 `"reasoning_content": " "` 兜底。
pub(super) fn wants_tool_reasoning_fallback(
    model: &str,
    thinking: Option<&CanonicalThinking>,
) -> bool {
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

pub(crate) fn gemini_generation_and_minor(model: &str) -> (u32, u32) {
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

pub(crate) fn is_gemini_4_xhigh_model(model: &str) -> bool {
    let bare = bare_model_lower(model);
    bare.starts_with("gemini-4-neon") || bare.starts_with("gemini-4-hydrogen")
}

/// 为 AI Studio `/v1beta/openai` 生成 `extra_body.google.thinking_config`（对齐 V6 规范与 `gemini.rs` 代际预算钳制）。
pub(super) fn build_gemini_openai_thinking_config(model: &str, th: &CanonicalThinking) -> Value {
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

/// 判断是否为已知受限思考档位家族；未落入已知家族的第三方/未来模型默认透传合法档位，避免静默截断。
pub(crate) fn is_known_effort_family(bare: &str) -> bool {
    let is_openai_o_series = matches!(bare.as_bytes().first(), Some(b'o'))
        && matches!(bare.as_bytes().get(1), Some(b'1'..=b'9'))
        && matches!(bare.as_bytes().get(2), None | Some(b'-' | b'.' | b'_'));
    // 仅将已知受限的 Muse 旧型号纳入钳制名单，避免未来 muse-spark-1.4 / muse-nova-* 被误截断
    let is_restricted_muse = bare.starts_with("muse-spark-1.1")
        || bare.starts_with("muse-spark-1.2")
        || (bare.starts_with("muse-spark-1.3") && bare.contains("-contributor"))
        || bare.starts_with("muse-spark-open")
        || bare.starts_with("muse-glimmer");
    bare.starts_with("gpt-")
        || bare.starts_with("chatgpt-")
        || bare.starts_with("codex-")
        || is_openai_o_series
        || bare.starts_with("claude-")
        || bare.starts_with("fable-")
        || bare.starts_with("mythos-")
        || bare.starts_with("gemini")
        || bare.contains("deepseek")
        || bare == "glm"
        || bare.starts_with("glm-")
        || bare.starts_with("chatglm")
        || bare.starts_with("zai-glm-")
        || bare.starts_with("minimax")
        || bare == "kimi"
        || bare.starts_with("kimi-")
        || bare.starts_with("moonshot-")
        || bare.starts_with("qwen")
        || bare.starts_with("qwq")
        || bare.starts_with("qvq")
        || bare.starts_with("grok-")
        || bare.starts_with("doubao-")
        || bare.starts_with("step-")
        || bare.starts_with("mimo-")
        || is_restricted_muse
        || bare.starts_with("mistral-")
        || bare.starts_with("ministral-")
        || bare.starts_with("codestral-")
        || bare.starts_with("pixtral-")
        || bare.starts_with("magistral-")
}

pub(crate) fn clamp_chat_effort(model: &str, effort: &str) -> &'static str {
    let lower = model_lower(model);
    let bare = bare_of_lower(&lower);
    let stripped_glm = bare.strip_prefix("zai-").unwrap_or(bare);
    let norm = effort.trim().to_ascii_lowercase();
    if !is_known_effort_family(bare) {
        return match norm.as_str() {
            "minimal" => "minimal",
            "low" => "low",
            "medium" => "medium",
            "high" => "high",
            "xhigh" => "xhigh",
            "max" | "ultra" => "max",
            _ => "medium",
        };
    }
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
        || (bare.starts_with("kimi-k2") && is_kimi_effort_model(bare))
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
    // Meta Muse 受限旧型号档位规范（muse-ember* / muse-wonder* / muse-spark-1.3 非 contributor / 未来型号走上方默认透传）：
    // - muse-spark-1.1 / muse-spark-1.2* / muse-spark-1.3-contributor：minimal..=xhigh
    // - muse-spark-open* / muse-glimmer*：low..=xhigh
    let is_muse_xhigh_with_minimal = bare.starts_with("muse-spark-1.1")
        || bare.starts_with("muse-spark-1.2")
        || (bare.starts_with("muse-spark-1.3") && bare.contains("-contributor"));
    let is_muse_xhigh_no_minimal =
        bare.starts_with("muse-spark-open") || bare.starts_with("muse-glimmer");
    let allows_muse_minimal = is_muse_xhigh_with_minimal;
    let (claude_max, claude_xhigh) = crate::codecs::anthropic::claude_effort_caps(bare);
    let supports_max = bare.starts_with("gpt-5.6")
        || bare.starts_with("gpt-6")
        || bare.starts_with("gpt-daybreak")
        || bare.starts_with("minimax-m3.1")
        || bare.starts_with("minimax-m3-1")
        || bare.starts_with("minimax-m4")
        || claude_max;
    let supports_xhigh = (supports_max && !claude_max)
        || claude_xhigh
        || is_muse_xhigh_with_minimal
        || is_muse_xhigh_no_minimal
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
        || (!is_openai_family_model(model) && !allows_muse_minimal)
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
pub(crate) fn rejects_request_reasoning_content(model: &str) -> bool {
    let lower = model_lower(model);
    let bare = bare_of_lower(&lower);
    is_openai_family_model(model)
        || is_gemini_family_model(model)
        || bare.starts_with("claude-")
        || bare.starts_with("mistral-")
        || bare.starts_with("ministral-")
        || bare.starts_with("codestral-")
        || bare.starts_with("pixtral-")
        || bare.starts_with("grok-")
}
