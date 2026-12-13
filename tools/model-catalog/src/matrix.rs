//! 离线厂商推理强度矩阵、协议推导与模型能力标签分类器。

use std::collections::BTreeSet;

use serde_json::Value;

use crate::keys::{bare_model_id, is_openai_o_series};

/// 规范推理强度阶梯顺序（由低到高）。
pub const EFFORT_ORDER: &[&str] = &[
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

/// 判断字符串是否为合法规范推理强度级别（大小写不敏感）。
pub fn is_canonical_effort(raw: &str) -> bool {
    let norm = raw.trim().to_ascii_lowercase();
    EFFORT_ORDER.contains(&norm.as_str())
}

/// 返回规范推理强度在 [`EFFORT_ORDER`] 中的排序权重。
pub fn effort_rank(level: &str) -> Option<usize> {
    EFFORT_ORDER.iter().position(|&e| e == level)
}

/// 归一化、去重并按 [`EFFORT_ORDER`] 排序推理强度列表（剔除空值与 `"default"`）。
pub fn normalize_effort_list(raw: &[String]) -> Vec<String> {
    let mut canonical: Vec<(usize, String)> = Vec::new();
    let mut seen = BTreeSet::new();
    for item in raw {
        let norm = item.trim().to_ascii_lowercase();
        if norm.is_empty() || norm == "default" {
            continue;
        }
        if let Some(rank) = effort_rank(&norm)
            && seen.insert(norm.clone())
        {
            canonical.push((rank, norm));
        }
    }
    canonical.sort_by_key(|(rank, _)| *rank);
    canonical.into_iter().map(|(_, s)| s).collect()
}

/// 将静态字符串切片转为 `Vec<String>`。
pub fn efforts_vec(levels: &[&str]) -> Vec<String> {
    levels.iter().map(|s| (*s).to_string()).collect()
}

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

fn parse_two_part_version(rest: &str) -> Option<(u32, u32)> {
    let mut parts = rest.split(['.', '-', '_', '@', ':']);
    let maj = parts.next()?.parse::<u32>().ok()?;
    let min = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    Some((maj, min))
}

fn is_gemini_4_xhigh_model(bare: &str) -> bool {
    bare.starts_with("gemini-4-neon") || bare.starts_with("gemini-4-hydrogen")
}

/// 离线模型家族推理画像。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineReasoningProfile {
    /// 已知推理模型及其离散档位阶梯（空向量表示固定无档位推理）。
    Reasoning(Vec<String>),
    /// 已知非推理模型。
    NonReasoning,
}

/// 离线对齐各主流模型厂商的推理能力与档位矩阵；未知模型返回 `None`。
pub fn offline_reasoning_profile(model_id: &str) -> Option<OfflineReasoningProfile> {
    let bare = bare_model_id(model_id);
    if bare.is_empty() {
        return None;
    }
    if bare.contains("non-reasoning")
        || bare.ends_with("-chat")
        || bare.ends_with("-chat-latest")
        || bare.contains("embedding")
        || bare.contains("tts")
        || bare.contains("whisper")
        || bare.contains("dall-e")
        || bare.contains("moderation")
        || bare.contains("rerank")
    {
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    // Anthropic / Claude / Fable / Mythos
    if bare.starts_with("fable-5") || bare.starts_with("mythos-5") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "low", "medium", "high", "xhigh", "max",
        ])));
    }
    if let Some((maj, min)) = parse_claude_version(&bare) {
        if maj >= 5 || (maj == 4 && min >= 7) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "xhigh", "max",
            ])));
        }
        if maj == 4 && min == 6 {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "max",
            ])));
        }
        if maj == 4 && min == 5 && bare.contains("opus") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high",
            ])));
        }
        if (maj == 3 && min >= 7) || (maj == 4 && min <= 5) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "max",
            ])));
        }
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    // OpenAI GPT & o-series
    if bare.starts_with("gpt-4") || bare.starts_with("gpt-3.5") {
        return Some(OfflineReasoningProfile::NonReasoning);
    }
    if bare.starts_with("gpt-daybreak") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "none", "low", "medium", "high", "xhigh", "max",
        ])));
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
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "low", "medium", "high", "xhigh", "max",
                ])));
            }
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "low", "medium", "high", "xhigh", "max",
            ])));
        }
        if maj == 5 {
            let is_pro = bare.split(['-', '_']).any(|s| s == "pro");
            let is_codex = bare.split(['-', '_']).any(|s| s == "codex");
            if is_pro {
                if min == 0 {
                    return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&["high"])));
                }
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "medium", "high", "xhigh",
                ])));
            }
            if min >= 2 {
                if min == 2 && is_codex {
                    return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                        "low", "medium", "high", "xhigh",
                    ])));
                }
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "none", "low", "medium", "high", "xhigh",
                ])));
            }
            if min == 1 {
                if is_codex {
                    if bare.contains("max") {
                        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                            "low", "medium", "high", "xhigh",
                        ])));
                    }
                    return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                        "low", "medium", "high",
                    ])));
                }
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "none", "low", "medium", "high",
                ])));
            }
            if is_codex {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "low", "medium", "high",
                ])));
            }
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "minimal", "low", "medium", "high",
            ])));
        }
    }
    if is_openai_o_series(&bare) {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "low", "medium", "high",
        ])));
    }

    // Google Gemini
    if bare.starts_with("gemini-") {
        if is_gemini_4_xhigh_model(&bare) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "xhigh",
            ])));
        }
        if bare.starts_with("gemini-4") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high",
            ])));
        }
        if bare.starts_with("gemini-3") {
            let is_pro = bare.contains("pro");
            let is_late_flash = bare.starts_with("gemini-3.7") || bare.starts_with("gemini-3.8");
            if is_pro || is_late_flash {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "low", "medium", "high",
                ])));
            }
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "minimal", "low", "medium", "high",
            ])));
        }
        if bare.starts_with("gemini-2.5-pro") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "max",
            ])));
        }
        if bare.starts_with("gemini-2.5-flash") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "low", "medium", "high", "max",
            ])));
        }
        if bare.contains("thinking") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "max",
            ])));
        }
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    // DeepSeek
    if bare.starts_with("deepseek-") {
        if bare.starts_with("deepseek-v4") || bare.starts_with("deepseek-flash") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "low", "high", "max",
            ])));
        }
        if bare.starts_with("deepseek-v3.2") || bare.starts_with("deepseek-v3-2") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "high",
            ])));
        }
        if bare.starts_with("deepseek-r1") || bare.starts_with("deepseek-reasoner") {
            return Some(OfflineReasoningProfile::Reasoning(Vec::new()));
        }
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    // Z.ai / GLM
    if let Some(rest) = bare.strip_prefix("glm-")
        && let Some((maj, min)) = parse_two_part_version(rest)
    {
        if maj > 5 || (maj == 5 && min >= 3) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "high", "max",
            ])));
        }
        if maj == 5 && min == 2 {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "high", "max",
            ])));
        }
        if (maj == 5 && min <= 1) || (maj == 4 && min >= 5) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "high",
            ])));
        }
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    // MiniMax
    if let Some(rest) = bare.strip_prefix("minimax-m")
        && let Some((maj, min)) = parse_two_part_version(rest)
    {
        if maj >= 4 || (maj == 3 && min >= 1) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "xhigh", "max",
            ])));
        }
        if maj == 3 {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "high",
            ])));
        }
        if maj == 2 {
            return Some(OfflineReasoningProfile::Reasoning(Vec::new()));
        }
    }

    // Moonshot / Kimi
    if bare.starts_with("kimi-for-coding") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "none", "high",
        ])));
    }
    if let Some(rest) = bare.strip_prefix("kimi-k")
        && let Some((maj, min)) = parse_two_part_version(rest)
    {
        if maj > 3 || (maj == 3 && min >= 1) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "max",
            ])));
        }
        if maj == 3 {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "high", "max",
            ])));
        }
        if maj == 2 && (min == 5 || min == 6) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "high",
            ])));
        }
        if maj == 2 && (min >= 7 || bare.contains("thinking")) {
            return Some(OfflineReasoningProfile::Reasoning(Vec::new()));
        }
    }

    // Alibaba / Qwen
    if bare.starts_with("qwen4") || bare.starts_with("qwen-4") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "none", "low", "high", "xhigh",
        ])));
    }
    if bare.starts_with("qwen3.8") || bare.starts_with("qwen3-8") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "low", "medium", "xhigh",
        ])));
    }
    if bare.starts_with("qwen3") || bare.starts_with("qwq") || bare.starts_with("qvq") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "none", "low", "medium", "high",
        ])));
    }

    // xAI / Grok
    if let Some(rest) = bare.strip_prefix("grok-") {
        if rest.starts_with("4.20") || rest.starts_with("4-20") {
            return Some(OfflineReasoningProfile::Reasoning(Vec::new()));
        }
        if let Some((maj, min)) = parse_two_part_version(rest) {
            if maj >= 5 || (maj == 4 && min >= 5) {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "low", "medium", "high", "xhigh",
                ])));
            }
            if maj == 4 && min == 3 {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "none", "low", "medium", "high", "xhigh",
                ])));
            }
            if maj == 3 && bare.contains("mini") {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "low", "high",
                ])));
            }
        }
    }

    // ByteDance / Doubao Seed
    if bare.starts_with("doubao-seed-1.8")
        || bare.starts_with("doubao-seed-1-8")
        || bare.starts_with("doubao-seed-2")
        || bare.starts_with("doubao-seed-code")
    {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "minimal", "low", "medium", "high",
        ])));
    }

    // StepFun
    if bare.starts_with("step-3.7") || bare.starts_with("step-3-7") || bare.starts_with("step-5") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "low", "medium", "high",
        ])));
    }
    if bare.starts_with("step-3.5") || bare.starts_with("step-3-5") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "low", "high",
        ])));
    }

    // Xiaomi / MiMo (levelless reasoning)
    if bare.starts_with("mimo-") {
        return Some(OfflineReasoningProfile::Reasoning(Vec::new()));
    }

    // Meta Muse family
    if bare.starts_with("muse-ember")
        || bare.starts_with("muse-wonder")
        || ((bare.starts_with("muse-spark-1.3") || bare.starts_with("muse-spark-1-3"))
            && !bare.contains("-contributor"))
    {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "minimal", "low", "medium", "high", "xhigh", "max",
        ])));
    }
    if bare.starts_with("muse-spark-1.1")
        || bare.starts_with("muse-spark-1-1")
        || bare.starts_with("muse-spark-1.2")
        || bare.starts_with("muse-spark-1-2")
        || ((bare.starts_with("muse-spark-1.3") || bare.starts_with("muse-spark-1-3"))
            && bare.contains("-contributor"))
    {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "minimal", "low", "medium", "high", "xhigh",
        ])));
    }
    if bare.starts_with("muse-spark-open") || bare.starts_with("muse-glimmer") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "low", "medium", "high", "xhigh",
        ])));
    }

    None
}

fn is_single_passthrough_tag(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    let stripped = lower
        .strip_prefix("/v1beta/")
        .or_else(|| lower.strip_prefix("v1beta/"))
        .or_else(|| lower.strip_prefix("/v1/"))
        .or_else(|| lower.strip_prefix("v1/"))
        .unwrap_or(lower.as_str())
        .trim_matches('/');
    matches!(
        stripped,
        "embeddings"
            | "embedding"
            | "openai_embeddings"
            | "openai-embeddings"
            | "rerank"
            | "reranking"
            | "openai_rerank"
            | "openai-rerank"
            | "cohere_rerank"
            | "cohere-rerank"
            | "systemone"
            | "system_one"
            | "system-one"
            | "decisions"
            | "decision"
            | "jev"
            | "images"
            | "image"
            | "images/generations"
            | "images/edits"
            | "videos"
            | "video"
            | "videos/generations"
    )
}

/// 判断协议列表是否全部属于非对话透传协议（`embeddings` / `rerank` / `systemone` / `images` / `videos`）。
pub fn is_pure_passthrough_protocols(protocols: &[String]) -> bool {
    let mut has_any = false;
    for p in protocols {
        if p.trim().is_empty() {
            continue;
        }
        if !is_single_passthrough_tag(p) {
            return false;
        }
        has_any = true;
    }
    has_any
}

/// 从 `supported_apis` 推导已知协议列表（兼容 `chat.completions` / `responses` / `messages` / `gemini` / 透传协议）。
pub fn derive_protocols_from_supported_apis(supported_apis: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in supported_apis {
        let lower = raw.trim().to_ascii_lowercase();
        let stripped = lower
            .strip_prefix("/v1beta/")
            .or_else(|| lower.strip_prefix("v1beta/"))
            .or_else(|| lower.strip_prefix("/v1/"))
            .or_else(|| lower.strip_prefix("v1/"))
            .unwrap_or(lower.as_str())
            .trim_matches('/');
        let mapped = match stripped {
            "chat.completions" | "chat_completions" | "chat" | "openai" | "openai_chat"
            | "openai-chat" => Some("openai_chat"),
            "responses" | "openai_responses" | "openai-responses" => Some("openai_responses"),
            "messages" | "anthropic" | "claude" => Some("anthropic"),
            "generatecontent"
            | "streamgeneratecontent"
            | ":generatecontent"
            | ":streamgeneratecontent"
            | "gemini" => Some("gemini"),
            "embeddings" | "embedding" | "openai_embeddings" | "openai-embeddings" => {
                Some("embeddings")
            }
            "rerank" | "reranking" | "openai_rerank" | "openai-rerank" | "cohere_rerank"
            | "cohere-rerank" => Some("rerank"),
            "systemone" | "system_one" | "system-one" | "decisions" | "decision" | "jev" => {
                Some("systemone")
            }
            "images" | "image" | "images/generations" | "images/edits" => Some("images"),
            "videos" | "video" | "videos/generations" => Some("videos"),
            _ => None,
        };
        if let Some(p) = mapped
            && !out.iter().any(|existing| existing == p)
        {
            out.push(p.to_string());
        }
    }
    out
}

/// 判断模型 ID 是否为带日期的历史快照版本（如 `-20240229`、`-2025-04-14`、`-0314` 等）。
pub fn is_dated_snapshot(model_id: &str) -> bool {
    let lower = model_id.trim().to_ascii_lowercase();
    if [
        "-2023", "-2024", "-2025", "-2026", "-0314", "-0613", "-1106", "-0125", "-0409", "-0806",
        "-1120",
    ]
    .iter()
    .any(|pat| lower.contains(pat))
    {
        return true;
    }
    // 识别尾部 `-YYYYMMDD` 或 `-YYYY-MM-DD`
    let bare = bare_model_id(&lower);
    let bytes = bare.as_bytes();
    if bytes.len() > 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    bytes.len() > 11
        && bytes[bytes.len() - 11] == b'-'
        && bytes[bytes.len() - 10..bytes.len() - 6]
            .iter()
            .all(u8::is_ascii_digit)
        && bytes[bytes.len() - 6] == b'-'
        && bytes[bytes.len() - 5..bytes.len() - 3]
            .iter()
            .all(u8::is_ascii_digit)
        && bytes[bytes.len() - 3] == b'-'
        && bytes[bytes.len() - 2..].iter().all(u8::is_ascii_digit)
}

/// 判断模型是否为纯媒体输出（有 `image`/`video` 输出但不含 `text` 输出）。
pub fn is_media_only_model(
    protocols: &[String],
    supported_apis: &[String],
    output_modalities: &[String],
) -> bool {
    let has_media = output_modalities
        .iter()
        .any(|m| m == "image" || m == "video");
    let has_text = output_modalities.iter().any(|m| m == "text");
    if has_media && !has_text {
        return true;
    }
    let is_media_tag = |s: &str| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "images" | "image" | "videos" | "video"
        )
    };
    if !protocols.is_empty() && protocols.iter().all(|p| is_media_tag(p)) {
        return true;
    }
    !supported_apis.is_empty() && supported_apis.iter().all(|a| is_media_tag(a))
}

/// 判断模型是否属于非对话实用工具或纯媒体模型（不建议默认作为对话路由推荐）。
pub fn is_non_chat_model(
    model_id: &str,
    protocols: &[String],
    supported_apis: &[String],
    output_modalities: &[String],
) -> bool {
    if is_media_only_model(protocols, supported_apis, output_modalities)
        || is_pure_passthrough_protocols(protocols)
    {
        return true;
    }
    let lower = model_id.trim().to_ascii_lowercase();
    lower.contains("embed")
        || lower.contains("rerank")
        || lower.contains("whisper")
        || lower.contains("tts")
        || lower.contains("moderation")
        || lower.contains("dall-e")
}

pub fn cap_bool(caps: Option<&Value>, keys: &[&str]) -> Option<bool> {
    let obj = caps?.as_object()?;
    for &k in keys {
        if let Some(v) = obj.get(k).and_then(Value::as_bool) {
            return Some(v);
        }
    }
    None
}

/// 判定模型是否支持图像生成输出。
pub fn classify_supports_image_gen(
    caps: Option<&Value>,
    protocols: &[String],
    supported_apis: &[String],
    output_modalities: &[String],
) -> bool {
    if let Some(v) = cap_bool(caps, &["image_generation", "image_gen"]) {
        return v;
    }
    output_modalities.iter().any(|m| m == "image")
        || protocols
            .iter()
            .chain(supported_apis.iter())
            .any(|s| s.to_ascii_lowercase().contains("image"))
}

/// 判定模型是否支持视频生成输出。
pub fn classify_supports_video_gen(
    caps: Option<&Value>,
    protocols: &[String],
    supported_apis: &[String],
    output_modalities: &[String],
) -> bool {
    if let Some(v) = cap_bool(caps, &["video_generation", "video_gen"]) {
        return v;
    }
    output_modalities.iter().any(|m| m == "video")
        || protocols
            .iter()
            .chain(supported_apis.iter())
            .any(|s| s.to_ascii_lowercase().contains("video"))
}

/// 判定模型是否支持视觉理解（图像输入）。
pub fn classify_supports_vision(
    model_id: &str,
    caps: Option<&Value>,
    input_modalities: &[String],
    is_media_only: bool,
) -> bool {
    if let Some(v) = cap_bool(caps, &["vision"]) {
        return v;
    }
    if input_modalities.iter().any(|m| m == "image") {
        return true;
    }
    if is_media_only {
        return false;
    }
    if let Some(v) = cap_bool(caps, &["images", "image", "multimodal", "supports_images"]) {
        return v;
    }
    if let Some(arr) = caps
        .and_then(|c| c.get("modalities"))
        .and_then(Value::as_array)
        && arr.iter().any(|v| {
            v.as_str()
                .is_some_and(|s| s.to_ascii_lowercase().contains("image"))
        })
    {
        return true;
    }
    if let Some(input) = caps.and_then(|c| c.get("input")) {
        match input {
            Value::Array(arr)
                if arr.iter().any(|v| {
                    v.as_str()
                        .is_some_and(|s| s.to_ascii_lowercase().contains("image"))
                }) =>
            {
                return true;
            }
            Value::Object(map) if map.get("image").and_then(Value::as_bool) == Some(true) => {
                return true;
            }
            _ => {}
        }
    }
    let bare = bare_model_id(model_id);
    if bare.contains("embedding")
        || bare.contains("rerank")
        || bare.contains("tts")
        || bare.contains("whisper")
        || bare.contains("moderation")
        || bare.contains("dall-e")
    {
        return false;
    }
    bare.contains("vision")
        || bare.contains("-vl")
        || bare.contains("4v")
        || bare.contains("5v")
        || bare.starts_with("gpt-4o")
        || bare.starts_with("gpt-4.1")
        || bare.starts_with("gpt-5")
        || bare.starts_with("gpt-6")
        || bare.starts_with("claude-3")
        || bare.starts_with("claude-4")
        || bare.starts_with("claude-5")
        || bare.starts_with("claude-sonnet-4")
        || bare.starts_with("claude-opus-4")
        || bare.starts_with("claude-haiku-4")
        || bare.starts_with("gemini-")
        || bare.contains("pixtral")
        || bare.starts_with("qvq")
}

/// 判定模型是否支持原生联网搜索。
pub fn classify_supports_web_search(
    model_id: &str,
    caps: Option<&Value>,
    web_search: Option<&Value>,
) -> bool {
    if let Some(ws_obj) = web_search.and_then(Value::as_object)
        && let Some(protos) = ws_obj.get("protocols").and_then(Value::as_array)
        && !protos.is_empty()
    {
        return true;
    }
    if let Some(v) = cap_bool(caps, &["web_search", "search", "grounding"]) {
        return v;
    }
    let lower = model_id.trim().to_ascii_lowercase();
    lower.contains("search") || lower.contains("sonar") || lower.contains("perplexity")
}

/// 判定模型是否支持推理/深度思考（包含无离散档位但固定开启推理的模型，如 `deepseek-r1` / `mimo-*`）。
pub fn classify_supports_reasoning_flag(
    model_id: &str,
    pure_passthrough: bool,
    reasoning_efforts: &[String],
    caps: Option<&Value>,
) -> bool {
    if pure_passthrough {
        return false;
    }
    if !reasoning_efforts.is_empty() {
        return true;
    }
    if let Some(v) = cap_bool(caps, &["reasoning", "thinking"]) {
        return v;
    }
    matches!(
        offline_reasoning_profile(model_id),
        Some(OfflineReasoningProfile::Reasoning(_))
    )
}
