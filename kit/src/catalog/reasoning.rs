//! 离线模型家族推理档位画像与历史日期快照识别。

use super::{bare_model_id, is_openai_o_series, parse_claude_version, parse_two_part_version};

/// 判断模型 ID 是否为带日期的历史快照版本（通用识别 `-20YYMMDD`、`-20YY-MM-DD` 与 `-MMDD` 且支持 Bedrock `-v1:0` 后缀）。
pub fn is_dated_snapshot(model_id: &str) -> bool {
    let bare = bare_model_id(model_id);
    // Strip trailing Bedrock version suffix like `-v1:0` before inspecting date segments.
    let cleaned = if let Some((head, tail)) = bare.rsplit_once("-v")
        && !head.is_empty()
        && tail.split_once(':').is_some_and(|(a, b)| {
            !a.is_empty()
                && !b.is_empty()
                && a.bytes().all(|c| c.is_ascii_digit())
                && b.bytes().all(|c| c.is_ascii_digit())
        }) {
        head
    } else {
        bare.as_str()
    };
    let bytes = cleaned.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] != b'-' {
            continue;
        }
        // `-20YYMMDD`
        if i + 9 <= bytes.len()
            && &bytes[i + 1..i + 3] == b"20"
            && bytes[i + 3..i + 9].iter().all(u8::is_ascii_digit)
            && (i + 9 == bytes.len() || matches!(bytes[i + 9], b'-' | b'_' | b':' | b'@'))
        {
            return true;
        }
        // `-20YY-MM-DD`
        if i + 11 <= bytes.len()
            && &bytes[i + 1..i + 3] == b"20"
            && bytes[i + 3..i + 5].iter().all(u8::is_ascii_digit)
            && bytes[i + 5] == b'-'
            && bytes[i + 6..i + 8].iter().all(u8::is_ascii_digit)
            && bytes[i + 8] == b'-'
            && bytes[i + 9..i + 11].iter().all(u8::is_ascii_digit)
            && (i + 11 == bytes.len() || matches!(bytes[i + 11], b'-' | b'_' | b':' | b'@'))
        {
            return true;
        }
        // `-20YY` year tag
        if i + 5 <= bytes.len()
            && &bytes[i + 1..i + 3] == b"20"
            && bytes[i + 3..i + 5].iter().all(u8::is_ascii_digit)
            && (i + 5 == bytes.len() || matches!(bytes[i + 5], b'-' | b'_' | b':' | b'@'))
        {
            return true;
        }
        // `-YYMMDD` (e.g. `-250528`, `-260128`)
        if i + 7 <= bytes.len()
            && bytes[i + 1..i + 7].iter().all(u8::is_ascii_digit)
            && (i + 7 == bytes.len() || matches!(bytes[i + 7], b'-' | b'_' | b':' | b'@'))
            && let (Ok(yy), Ok(mm), Ok(dd)) = (
                cleaned[i + 1..i + 3].parse::<u8>(),
                cleaned[i + 3..i + 5].parse::<u8>(),
                cleaned[i + 5..i + 7].parse::<u8>(),
            )
            && (23..=29).contains(&yy)
            && (1..=12).contains(&mm)
            && (1..=31).contains(&dd)
        {
            return true;
        }
        // `-MM-DD` (e.g. `-preview-04-17`, `-exp-03-25`, `-05-06`)
        if i + 6 <= bytes.len()
            && bytes[i + 1..i + 3].iter().all(u8::is_ascii_digit)
            && bytes[i + 3] == b'-'
            && bytes[i + 4..i + 6].iter().all(u8::is_ascii_digit)
            && (i + 6 == bytes.len() || matches!(bytes[i + 6], b'-' | b'_' | b':' | b'@'))
            && let (Ok(mm), Ok(dd)) = (
                cleaned[i + 1..i + 3].parse::<u8>(),
                cleaned[i + 4..i + 6].parse::<u8>(),
            )
            && (1..=12).contains(&mm)
            && (1..=31).contains(&dd)
        {
            return true;
        }
        // `-MMDD` (e.g. `-0314`, `-0613`, `-0324`, `-0905`, `-1120`)
        if i + 5 <= bytes.len()
            && bytes[i + 1..i + 5].iter().all(u8::is_ascii_digit)
            && (i + 5 == bytes.len() || matches!(bytes[i + 5], b'-' | b'_' | b':' | b'@'))
            && let (Ok(mm), Ok(dd)) = (
                cleaned[i + 1..i + 3].parse::<u8>(),
                cleaned[i + 3..i + 5].parse::<u8>(),
            )
            && (1..=12).contains(&mm)
            && (1..=31).contains(&dd)
        {
            return true;
        }
    }
    false
}

/// 离线模型家族推理画像（单一真相源，供 `tools-model-catalog`、`protocol-bridge` 与供应商插件共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineReasoningProfile {
    /// 已知推理模型及其离散档位阶梯（空切片表示固定无档位推理）。
    Reasoning(&'static [&'static str]),
    /// 已知非推理模型。
    NonReasoning,
}

/// 离线对齐全主流模型厂商（13 大厂商家族）的推理能力与档位矩阵；未知模型返回 `None`。
pub fn offline_reasoning_profile(model_id: &str) -> Option<OfflineReasoningProfile> {
    let bare = bare_model_id(model_id);
    if bare.is_empty() {
        return None;
    }
    if bare.contains("non-reasoning")
        || (bare.ends_with("-chat") && bare != "deepseek-chat")
        || bare.ends_with("-chat-latest")
        || bare.contains("embedding")
        || bare.contains("tts")
        || bare.contains("whisper")
        || bare.contains("dall-e")
        || bare.contains("moderation")
        || bare.contains("rerank")
        || bare.starts_with("chatgpt-4o")
    {
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    // Anthropic / Claude / Fable / Mythos
    if bare.starts_with("fable-5") || bare.starts_with("mythos-5") {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "low", "medium", "high", "xhigh", "max",
        ]));
    }
    if let Some((family, maj, min)) = parse_claude_version(&bare) {
        if maj >= 5 || (maj == 4 && min >= 7) {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high", "xhigh", "max",
            ]));
        }
        if maj == 4 && min == 6 {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high", "max",
            ]));
        }
        if maj == 4 && min == 5 && family == "opus" {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high",
            ]));
        }
        if (maj == 3 && min >= 7) || (maj == 4 && min <= 5) {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high", "max",
            ]));
        }
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    // OpenAI GPT & o-series
    if bare.starts_with("gpt-4") || bare.starts_with("gpt-3.5") {
        return Some(OfflineReasoningProfile::NonReasoning);
    }
    if bare.starts_with("gpt-daybreak") {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "none", "low", "medium", "high", "xhigh", "max",
        ]));
    }
    if let Some(rest) = bare.strip_prefix("gpt-") {
        let ver_token = rest.split(['-', '_']).next().unwrap_or_default();
        let (maj, min) = if let Some((maj_s, min_s)) = ver_token.split_once('.') {
            (
                maj_s.parse::<u32>().ok().unwrap_or(0),
                min_s
                    .split('.')
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(0),
            )
        } else {
            (ver_token.parse::<u32>().ok().unwrap_or(0), 0)
        };
        if maj >= 6 || (maj == 5 && min >= 6) {
            if bare.contains("astra")
                || bare.starts_with("gpt-6.1-sol")
                || bare.starts_with("gpt-6.2")
            {
                return Some(OfflineReasoningProfile::Reasoning(&[
                    "low", "medium", "high", "xhigh", "max",
                ]));
            }
            return Some(OfflineReasoningProfile::Reasoning(&[
                "none", "low", "medium", "high", "xhigh", "max",
            ]));
        }
        if maj == 5 {
            let is_pro = bare.split(['-', '_']).any(|s| s == "pro");
            let is_codex = bare.split(['-', '_']).any(|s| s == "codex");
            if is_pro {
                return Some(OfflineReasoningProfile::Reasoning(if min == 0 {
                    &["high"]
                } else {
                    &["medium", "high", "xhigh"]
                }));
            }
            if min >= 2 {
                return Some(OfflineReasoningProfile::Reasoning(
                    if min == 2 && is_codex {
                        &["low", "medium", "high", "xhigh"]
                    } else {
                        &["none", "low", "medium", "high", "xhigh"]
                    },
                ));
            }
            if min == 1 {
                if is_codex {
                    return Some(OfflineReasoningProfile::Reasoning(
                        if bare.contains("max") {
                            &["low", "medium", "high", "xhigh"]
                        } else {
                            &["low", "medium", "high"]
                        },
                    ));
                }
                return Some(OfflineReasoningProfile::Reasoning(&[
                    "none", "low", "medium", "high",
                ]));
            }
            return Some(OfflineReasoningProfile::Reasoning(if is_codex {
                &["low", "medium", "high"]
            } else {
                &["minimal", "low", "medium", "high"]
            }));
        }
    }
    if is_openai_o_series(&bare) {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "low", "medium", "high",
        ]));
    }

    // Google Gemini
    if bare.starts_with("gemini-") {
        if bare.starts_with("gemini-4-neon") || bare.starts_with("gemini-4-hydrogen") {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high", "xhigh",
            ]));
        }
        if bare.starts_with("gemini-4") {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high",
            ]));
        }
        if bare.starts_with("gemini-3") {
            if bare.contains("-image") {
                return Some(OfflineReasoningProfile::Reasoning(
                    if bare.contains("flash") {
                        &["minimal", "high"]
                    } else {
                        &["low", "high"]
                    },
                ));
            }
            let is_pro = bare.contains("pro");
            let is_minor_ge_1 = bare
                .strip_prefix("gemini-3.")
                .and_then(|r| {
                    r.chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect::<String>()
                        .parse::<u32>()
                        .ok()
                })
                .is_some_and(|m| m >= 1);
            let is_late_flash = bare.starts_with("gemini-3.7") || bare.starts_with("gemini-3.8");
            return Some(OfflineReasoningProfile::Reasoning(
                if is_pro && !is_minor_ge_1 {
                    &["low", "high"]
                } else if is_pro || is_late_flash {
                    &["low", "medium", "high"]
                } else {
                    &["minimal", "low", "medium", "high"]
                },
            ));
        }
        if bare.starts_with("gemini-2.5-pro") {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high", "max",
            ]));
        }
        if bare.starts_with("gemini-2.5-flash") {
            if bare.contains("-image") {
                return None;
            }
            return Some(OfflineReasoningProfile::Reasoning(&[
                "none", "low", "medium", "high", "max",
            ]));
        }
        if bare.contains("thinking") {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high", "max",
            ]));
        }
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    if bare.starts_with("deepseek-") {
        if bare.starts_with("deepseek-v4") || bare.starts_with("deepseek-flash") {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "none", "low", "high", "max",
            ]));
        }
        if bare == "deepseek-chat"
            || bare.starts_with("deepseek-v3.2")
            || bare.starts_with("deepseek-v3-2")
        {
            return Some(OfflineReasoningProfile::Reasoning(&["none", "high"]));
        }
        if bare.starts_with("deepseek-r1") || bare.starts_with("deepseek-reasoner") {
            return Some(OfflineReasoningProfile::Reasoning(&[]));
        }
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    if let Some(rest) = bare.strip_prefix("glm-")
        && let Some((maj, min)) = parse_two_part_version(rest)
    {
        if maj > 5 || (maj == 5 && min >= 3) {
            return Some(OfflineReasoningProfile::Reasoning(&["low", "high", "max"]));
        }
        if maj == 5 && (min == 1 || min == 2) {
            return Some(OfflineReasoningProfile::Reasoning(&["none", "high", "max"]));
        }
        if (maj == 5 && min == 0) || (maj == 4 && min >= 5) {
            return Some(OfflineReasoningProfile::Reasoning(&["none", "high"]));
        }
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    // MiniMax
    if let Some(rest) = bare.strip_prefix("minimax-m")
        && let Some((maj, min)) = parse_two_part_version(rest)
    {
        if maj >= 4 || (maj == 3 && min >= 1) {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high", "xhigh", "max",
            ]));
        }
        if maj == 3 {
            return Some(OfflineReasoningProfile::Reasoning(&["none", "high"]));
        }
        if maj == 2 {
            return Some(OfflineReasoningProfile::Reasoning(&[]));
        }
    }

    // Moonshot / Kimi
    if bare.starts_with("kimi-for-coding") {
        return Some(OfflineReasoningProfile::Reasoning(&["none", "high"]));
    }
    if let Some(rest) = bare.strip_prefix("kimi-k")
        && let Some((maj, min)) = parse_two_part_version(rest)
    {
        if maj > 3 || (maj == 3 && min >= 1) {
            return Some(OfflineReasoningProfile::Reasoning(&[
                "low", "medium", "high", "max",
            ]));
        }
        if maj == 3 {
            return Some(OfflineReasoningProfile::Reasoning(&["low", "high", "max"]));
        }
        if maj == 2 && (min == 5 || min == 6) {
            return Some(OfflineReasoningProfile::Reasoning(&["none", "high"]));
        }
        if maj == 2 && (min >= 7 || bare.contains("thinking")) {
            return Some(OfflineReasoningProfile::Reasoning(&[]));
        }
    }

    // Alibaba / Qwen
    if bare.starts_with("qwen4") || bare.starts_with("qwen-4") {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "none", "low", "high", "xhigh",
        ]));
    }
    if bare.starts_with("qwen3.8") || bare.starts_with("qwen3-8") {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "low", "medium", "xhigh",
        ]));
    }
    if bare.starts_with("qwen3") || bare.starts_with("qwq") || bare.starts_with("qvq") {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "none", "low", "medium", "high",
        ]));
    }

    // xAI / Grok
    if let Some(rest) = bare.strip_prefix("grok-") {
        if rest.starts_with("4.20") || rest.starts_with("4-20") {
            return Some(OfflineReasoningProfile::Reasoning(&[]));
        }
        if let Some((maj, min)) = parse_two_part_version(rest) {
            if maj >= 5 || (maj == 4 && min >= 5) {
                return Some(OfflineReasoningProfile::Reasoning(&[
                    "low", "medium", "high", "xhigh",
                ]));
            }
            if maj == 4 && min == 3 {
                return Some(OfflineReasoningProfile::Reasoning(&[
                    "none", "low", "medium", "high", "xhigh",
                ]));
            }
            if maj == 3 && bare.contains("mini") {
                return Some(OfflineReasoningProfile::Reasoning(&["low", "high"]));
            }
        }
    }

    // ByteDance / Doubao Seed
    if bare.starts_with("doubao-seed-1.8")
        || bare.starts_with("doubao-seed-1-8")
        || bare.starts_with("doubao-seed-2")
        || bare.starts_with("doubao-seed-code")
    {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "minimal", "low", "medium", "high",
        ]));
    }

    // StepFun
    if bare.starts_with("step-3.7") || bare.starts_with("step-3-7") || bare.starts_with("step-5") {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "low", "medium", "high",
        ]));
    }
    if bare.starts_with("step-3.5") || bare.starts_with("step-3-5") {
        return Some(OfflineReasoningProfile::Reasoning(&["low", "high"]));
    }

    // Xiaomi / MiMo (levelless reasoning)
    if bare.starts_with("mimo-") {
        return Some(OfflineReasoningProfile::Reasoning(&[]));
    }

    // Meta Muse family
    if bare.starts_with("muse-ember")
        || bare.starts_with("muse-wonder")
        || ((bare.starts_with("muse-spark-1.3") || bare.starts_with("muse-spark-1-3"))
            && !bare.contains("-contributor"))
    {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "minimal", "low", "medium", "high", "xhigh", "max",
        ]));
    }
    if bare.starts_with("muse-spark-1.1")
        || bare.starts_with("muse-spark-1-1")
        || bare.starts_with("muse-spark-1.2")
        || bare.starts_with("muse-spark-1-2")
        || ((bare.starts_with("muse-spark-1.3") || bare.starts_with("muse-spark-1-3"))
            && bare.contains("-contributor"))
    {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "minimal", "low", "medium", "high", "xhigh",
        ]));
    }
    if bare.starts_with("muse-spark-open") || bare.starts_with("muse-glimmer") {
        return Some(OfflineReasoningProfile::Reasoning(&[
            "low", "medium", "high", "xhigh",
        ]));
    }

    None
}

/// 根据已知模型家族命名规则推断是否支持推理及其 `reasoning_efforts` 档位列表。
pub fn infer_known_reasoning(model_id: &str) -> Option<(bool, &'static [&'static str])> {
    match offline_reasoning_profile(model_id)? {
        OfflineReasoningProfile::Reasoning(levels) => Some((true, levels)),
        OfflineReasoningProfile::NonReasoning => Some((false, &[])),
    }
}
