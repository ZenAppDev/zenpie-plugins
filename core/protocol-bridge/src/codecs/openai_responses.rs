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
        || (tier == ResponsesReasoningTier::Adaptive && !bare.starts_with("gpt-5.1"));
    let rejects_minimal = tier == ResponsesReasoningTier::Fixed
        || tier == ResponsesReasoningTier::Compatible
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
