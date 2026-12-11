//! OpenAI Responses API (`POST /v1/responses`) 编解码器与增量 SSE 状态机。

mod request_decode;
mod request_encode;
mod response;
mod stream_decode;
mod stream_encode;

pub use request_decode::decode_request;
pub use request_encode::encode_request;
pub use response::{decode_response, encode_response};
pub use stream_decode::StreamDecoder;
pub use stream_encode::StreamEncoder;

use crate::codecs::openai_chat::is_known_effort_family;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponsesReasoningTier {
    /// 非推理模型（gpt-4o / gpt-4.1 / gpt-4 / gpt-3.5 / gpt-5*-chat*）：不支持 `reasoning` 参数。
    None,
    /// 固定推理模型（o1 / o3 / o4 / codex-mini / 初代 gpt-5 / gpt-5*-codex* / gpt-5*-pro*）：
    /// 不支持 `effort: "none"` / `temperature` / `top_p`。
    Fixed,
    /// OpenAI 自适应推理模型（gpt-5.1 / gpt-5.2 / gpt-5.3 / gpt-6+）：
    /// 支持 `effort: "none"`，开启推理时不支持 `temperature` / `top_p`。
    Adaptive,
    /// 其他第三方 Responses 兼容模型（DeepSeek / Grok / Qwen / Mistral 等）：
    /// 开启推理时仅发送标准 `low | medium | high`，关闭推理时省略 `reasoning`（避免不支持 `"none"` 报 400）。
    Compatible,
}

/// 解析 `gpt-<major>[.<minor>]` 版本号（兼容 `provider/gpt-6.2-codex` 前缀）。
fn parse_gpt_version(model: &str) -> Option<(u32, u32)> {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    let rest = bare.strip_prefix("gpt-")?;
    let end_major = rest.bytes().take_while(u8::is_ascii_digit).count();
    if end_major == 0 {
        return None;
    }
    let major: u32 = rest[..end_major].parse().ok()?;
    let after_major = &rest[end_major..];
    if after_major.is_empty() || after_major.starts_with('-') {
        return Some((major, 0));
    }
    if let Some(after_dot) = after_major.strip_prefix('.') {
        let end_minor = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if end_minor == 0 {
            return None;
        }
        let minor: u32 = after_dot[..end_minor].parse().ok()?;
        let tail = &after_dot[end_minor..];
        if tail.is_empty() || tail.starts_with('-') || tail.starts_with('.') {
            return Some((major, minor));
        }
    }
    None
}

/// 自 GPT-6.2 起，OpenAI 将顶层 `instructions` 拼接在 `input` 之后并按未缓存输入计费；
/// 需改将系统指令作为首条 `role: "developer"` 消息放入 `input[0]` 以保护前缀 Prompt Cache。
fn instructions_after_input(model: &str) -> bool {
    parse_gpt_version(model).is_some_and(|(major, minor)| major > 6 || (major == 6 && minor >= 2))
}

fn responses_reasoning_tier(model: &str) -> ResponsesReasoningTier {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    if bare.starts_with("gpt-4")
        || bare.starts_with("gpt-3.5")
        || bare.starts_with("chatgpt-4o")
        || (bare.starts_with("gpt-5") && (bare.contains("-chat-latest") || bare.ends_with("-chat")))
    {
        return ResponsesReasoningTier::None;
    }
    if bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("codex-mini")
        || bare == "gpt-5"
        || bare.starts_with("gpt-5-mini")
        || bare.starts_with("gpt-5-nano")
        || bare.starts_with("gpt-5-2025")
        || (bare.starts_with("gpt-5") && (bare.contains("-codex") || bare.contains("-pro")))
    {
        return ResponsesReasoningTier::Fixed;
    }
    if bare.starts_with("gpt-5")
        || bare.starts_with("gpt-6")
        || parse_gpt_version(bare).is_some_and(|(major, _)| major >= 5)
    {
        return ResponsesReasoningTier::Adaptive;
    }
    ResponsesReasoningTier::Compatible
}

fn clamp_responses_effort(model: &str, effort: &str) -> &'static str {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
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
    // gpt-5-pro（初代）仅支持 high；gpt-5.2-pro 等后续 pro 支持 medium / high / xhigh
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
    let tier = responses_reasoning_tier(model);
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
        || (tier == ResponsesReasoningTier::Adaptive && !bare.starts_with("gpt-5.1"));
    let rejects_minimal = tier == ResponsesReasoningTier::Fixed
        || (tier == ResponsesReasoningTier::Compatible && !allows_muse_minimal)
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

fn qualify_tool_name(item: &Value) -> String {
    let raw_name = item.get("name").and_then(Value::as_str).unwrap_or_default();
    match item
        .get("namespace")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(ns) => format!("{ns}__{raw_name}"),
        None => raw_name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{clamp_responses_effort, encode_request};
    use crate::ir::{
        CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalThinking, LossyMode, Role,
        WarningSink,
    };

    fn encode_effort(model: &str, effort: &str) -> String {
        let req = CanonicalRequest {
            model: model.into(),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("hi".into())],
            }],
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some(effort.into()),
            }),
            ..Default::default()
        };
        let mut w = WarningSink::new(LossyMode::Strict);
        let out = encode_request(&req, &mut w).expect("encode_request should succeed");
        out["reasoning"]["effort"]
            .as_str()
            .expect("reasoning.effort")
            .to_string()
    }

    #[test]
    fn meta_muse_reasoning_effort_levels() {
        // minimal..=max
        for model in [
            "meta/muse-ember-1.1",
            "muse-ember-1.1",
            "muse-ember-1.0",
            "muse-ember",
            "muse-wonder-1.0",
            "meta/muse-wonder-1.0",
            "muse-spark-1.3",
            "meta/muse-spark-1.3",
        ] {
            for level in ["minimal", "low", "medium", "high", "xhigh", "max"] {
                assert_eq!(
                    clamp_responses_effort(model, level),
                    level,
                    "model={model}, level={level}"
                );
                assert_eq!(
                    encode_effort(model, level),
                    level,
                    "encode model={model}, level={level}"
                );
            }
        }

        // minimal..=xhigh (max -> xhigh)
        for model in [
            "muse-spark-1.1",
            "muse-spark-1.2",
            "meta/muse-spark-1.2-preview",
            "muse-spark-1.3-contributor",
            "meta/muse-spark-1.3-contributor",
        ] {
            for level in ["minimal", "low", "medium", "high", "xhigh"] {
                assert_eq!(
                    clamp_responses_effort(model, level),
                    level,
                    "model={model}, level={level}"
                );
            }
            assert_eq!(
                clamp_responses_effort(model, "max"),
                "xhigh",
                "model={model}"
            );
            assert_eq!(encode_effort(model, "max"), "xhigh", "encode model={model}");
            assert_eq!(
                encode_effort(model, "minimal"),
                "minimal",
                "encode model={model}"
            );
        }

        // low..=xhigh (minimal -> low, max -> xhigh)
        for model in [
            "muse-spark-open",
            "meta/muse-spark-open-1.0",
            "muse-glimmer-1.0",
        ] {
            assert_eq!(
                clamp_responses_effort(model, "minimal"),
                "low",
                "model={model}"
            );
            assert_eq!(
                encode_effort(model, "minimal"),
                "low",
                "encode model={model}"
            );
            for level in ["low", "medium", "high", "xhigh"] {
                assert_eq!(
                    clamp_responses_effort(model, level),
                    level,
                    "model={model}, level={level}"
                );
            }
            assert_eq!(
                clamp_responses_effort(model, "max"),
                "xhigh",
                "model={model}"
            );
            assert_eq!(encode_effort(model, "max"), "xhigh", "encode model={model}");
        }
    }

    #[test]
    fn unknown_models_passthrough_effort_while_known_restricted_models_clamp() {
        for model in [
            "upstage/solar-pro4",
            "acme/future-think-1.0",
            "allenai/olmo-think-3",
            "o100-think",
            "o365-reasoning",
            "meta/muse-spark-1.4",
            "muse-nova-1.0",
        ] {
            for level in ["minimal", "low", "medium", "high", "xhigh", "max"] {
                assert_eq!(
                    clamp_responses_effort(model, level),
                    level,
                    "model={model}, level={level}"
                );
                assert_eq!(
                    encode_effort(model, level),
                    level,
                    "encode model={model}, level={level}"
                );
            }
            assert_eq!(clamp_responses_effort(model, "ultra"), "max");
        }

        // Known restricted models still clamp strictly
        assert_eq!(clamp_responses_effort("o3", "minimal"), "low");
        assert_eq!(clamp_responses_effort("o3", "xhigh"), "high");
        assert_eq!(clamp_responses_effort("o3", "max"), "high");
        assert_eq!(clamp_responses_effort("gpt-5.1", "minimal"), "low");
        assert_eq!(clamp_responses_effort("gpt-5.1", "xhigh"), "high");
        assert_eq!(clamp_responses_effort("gpt-5.4", "minimal"), "low");
        assert_eq!(clamp_responses_effort("gpt-5.4", "xhigh"), "xhigh");
        assert_eq!(clamp_responses_effort("gpt-5.4", "max"), "xhigh");

        // Claude / Fable / Mythos over OpenAI Responses
        for model in [
            "claude-opus-4-7",
            "anthropic/claude-opus-4.7",
            "claude-sonnet-5-0",
            "claude-mythos-preview",
            "fable-1.0",
        ] {
            assert_eq!(clamp_responses_effort(model, "minimal"), "low", "{model}");
            assert_eq!(clamp_responses_effort(model, "xhigh"), "xhigh", "{model}");
            assert_eq!(clamp_responses_effort(model, "max"), "max", "{model}");
        }
        for model in ["claude-opus-4-6", "claude-sonnet-4-6", "claude-sonnet-4-5"] {
            assert_eq!(clamp_responses_effort(model, "minimal"), "low", "{model}");
            assert_eq!(clamp_responses_effort(model, "xhigh"), "high", "{model}");
            assert_eq!(clamp_responses_effort(model, "max"), "max", "{model}");
        }
        assert_eq!(clamp_responses_effort("claude-opus-4-5", "max"), "high");
        assert_eq!(clamp_responses_effort("claude-opus-4-5", "xhigh"), "high");
    }

    #[test]
    fn responses_parse_usage_supports_cache_aliases() {
        use super::response::parse_usage;
        use serde_json::json;

        let u1 = parse_usage(Some(&json!({
            "input_tokens": 1000,
            "output_tokens": 120,
            "input_tokens_details": {
                "cache_read_tokens": 600,
                "cache_creation_tokens": 150
            }
        })));
        assert_eq!(u1.input_tokens, 250);
        assert_eq!(u1.cached_tokens, Some(600));
        assert_eq!(u1.cache_write_tokens, Some(150));

        let u2 = parse_usage(Some(&json!({
            "prompt_tokens": 200,
            "completion_tokens": 40,
            "prompt_tokens_details": {
                "cached_tokens": 0
            },
            "cache_read_input_tokens": 500,
            "cache_creation_input_tokens": 100
        })));
        assert_eq!(u2.input_tokens, 200);
        assert_eq!(u2.cached_tokens, Some(500));
        assert_eq!(u2.cache_write_tokens, Some(100));
    }
}
