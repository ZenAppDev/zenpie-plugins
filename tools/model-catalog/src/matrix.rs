//! 离线厂商推理强度矩阵代理、协议推导、能力标签分类器与严格最新代推荐筛选。

use serde_json::{Map, Value};
use zenpie_plugins_kit::catalog::{
    OfflineReasoningProfile as KitOfflineReasoningProfile, bare_model_id, is_openai_o_series,
    parse_claude_version, parse_two_part_version,
};

pub use zenpie_plugins_kit::catalog::{
    EFFORT_ORDER, effort_rank, is_canonical_effort, is_dated_snapshot, normalize_effort_list,
};

use crate::keys::{infer_maker_from_bare, strip_trailing_model_tags, versionless_kin_and_version};

/// 将静态字符串切片转为 `Vec<String>`。
pub fn efforts_vec(levels: &[&str]) -> Vec<String> {
    levels.iter().map(|s| (*s).to_string()).collect()
}

/// 离线模型家族推理画像。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineReasoningProfile {
    /// 已知推理模型及其离散档位阶梯（空向量表示固定无档位推理）。
    Reasoning(Vec<String>),
    /// 已知非推理模型。
    NonReasoning,
}

/// 判断裸模型 ID 是否属于非对话实用工具或纯媒体生成模型（向量、重排、语音、OCR、审核、纯生图/生视频）。
///
/// 短词（如 `ocr`、`tts`、`stt`、`asr`、`audio`、`guard`、`video`、`music`）严格按分隔符词边界匹配，
/// 避免误伤含子串的普通对话模型；同时保留支持多模态对话的 `gemini-3-*-image` 系列。
pub fn is_non_chat_utility_id(bare: &str) -> bool {
    if bare.is_empty() {
        return true;
    }
    if bare.contains("dall-e")
        || bare.contains("gpt-image")
        || bare.contains("image-gen")
        || bare.contains("video-gen")
        || bare.contains("audio-preview")
        || bare.starts_with("imagen")
        || bare.starts_with("sora-")
        || bare == "sora"
        || bare.starts_with("veo-")
        || bare == "veo"
    {
        return true;
    }
    for tok in bare.split(['-', '_', '.', ':', '@']) {
        if matches!(
            tok,
            "embed"
                | "embedding"
                | "embeddings"
                | "rerank"
                | "reranker"
                | "reranking"
                | "whisper"
                | "tts"
                | "stt"
                | "asr"
                | "audio"
                | "speech"
                | "transcribe"
                | "transcription"
                | "realtime"
                | "moderation"
                | "guard"
                | "shield"
                | "ocr"
                | "imagen"
                | "flux"
                | "midjourney"
                | "ideogram"
                | "kling"
                | "vidu"
                | "wanx"
                | "cogview"
                | "cogvideo"
                | "seedance"
                | "seedream"
                | "jimeng"
                | "recraft"
                | "video"
                | "videos"
                | "music"
                | "lyria"
                | "chirp"
        ) {
            return true;
        }
    }
    false
}

/// 判断裸模型 ID 是否为微调模型（`ft:...` 或 `:ft-...`）。
pub fn is_finetuned_id(bare: &str) -> bool {
    bare.starts_with("ft:") || bare.contains(":ft-")
}

/// 解析两段式版本号（忽略末尾 `v` 等单字母模态后缀，且屏蔽 4 位以上日期段误解析为次版本）。
fn parse_version_major_minor(rest: &str) -> Option<(u32, u32)> {
    let mut parts = rest.split(['.', '-', '_', '@', ':']);
    let maj_raw = parts.next()?;
    let maj_digits = maj_raw.trim_end_matches(|c: char| !c.is_ascii_digit());
    if maj_digits.is_empty() || maj_digits.len() > 3 {
        return None;
    }
    let maj = maj_digits.parse::<u32>().ok()?;
    let min = parts
        .next()
        .and_then(|s| {
            let trimmed = s.strip_suffix('v').unwrap_or(s);
            if !trimmed.is_empty()
                && trimmed.len() <= 2
                && trimmed.bytes().all(|b| b.is_ascii_digit())
            {
                trimmed.parse::<u32>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    Some((maj, min))
}

fn has_token(bare: &str, needle: &str) -> bool {
    bare.split(['-', '_', ':', '@']).any(|t| t == needle)
}

/// 离线对齐各主流模型厂商的推理能力与档位矩阵。
///
/// 在复用 `kit::catalog` 单一真相源的基础上：
/// 1. 优先拦截非对话工具/纯媒体/显式非推理/历史非推理老代模型，杜绝假阳性；
/// 2. 对 DeepSeek、Claude/Fable/Mythos、OpenAI、Gemini、GLM、Qwen、Kimi、MiniMax、
///    Doubao Seed、Grok、StepFun、Muse 等主流家族采用前向兼容版本号规则，避免小版本迭代漏匹配。
pub fn offline_reasoning_profile(model_id: &str) -> Option<OfflineReasoningProfile> {
    let bare = bare_model_id(model_id);
    if bare.is_empty() {
        return None;
    }

    // 1. 严守非对话工具、显式非推理与旧代非推理模型护栏（零假阳性）
    if is_non_chat_utility_id(&bare)
        || bare.contains("non-reasoning")
        || bare.ends_with("-chat")
        || bare.ends_with("-chat-latest")
        || has_token(&bare, "instruct")
        || has_token(&bare, "base")
        || bare.starts_with("chatgpt-4o")
        || bare.starts_with("gpt-3")
        || bare.starts_with("gpt-4")
        || bare.starts_with("claude-2")
        || bare.starts_with("claude-instant")
        || bare.starts_with("deepseek-v2")
        || bare.starts_with("deepseek-coder")
        || bare.starts_with("deepseek-llm")
        || bare.starts_with("deepseek-math")
        || bare.starts_with("deepseek-vl")
        || bare.starts_with("qwen1")
        || bare.starts_with("qwen-1")
        || bare.starts_with("qwen2")
        || bare.starts_with("qwen-2")
        || bare.starts_with("grok-1")
        || bare.starts_with("grok-2")
        || bare.starts_with("moonshot-v1")
        || bare.starts_with("abab")
    {
        return Some(OfflineReasoningProfile::NonReasoning);
    }

    let cleaned = strip_trailing_model_tags(&bare);

    // 2. DeepSeek（前向兼容 v3.1+、v4.x/v5+ 与 r1/r2+，不再将新版本硬判为 NonReasoning）
    if cleaned.starts_with("deepseek-") {
        if let Some(rest) = cleaned.strip_prefix("deepseek-v")
            && let Some((maj, min)) = parse_version_major_minor(rest)
        {
            if maj >= 4 {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "none", "low", "high", "max",
                ])));
            }
            if maj == 3 && min >= 1 {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "none", "high",
                ])));
            }
            return Some(OfflineReasoningProfile::NonReasoning);
        }
        if cleaned.starts_with("deepseek-flash") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "low", "high", "max",
            ])));
        }
        if cleaned.starts_with("deepseek-r1") || cleaned.starts_with("deepseek-reasoner") {
            return Some(OfflineReasoningProfile::Reasoning(Vec::new()));
        }
        if let Some(rest) = cleaned.strip_prefix("deepseek-r")
            && let Some((maj, _)) = parse_version_major_minor(rest)
            && maj >= 2
        {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "low", "high", "max",
            ])));
        }
        return None;
    }

    // 3. Anthropic Fable / Mythos（泛化至 5+ 代）
    if let Some(rest) = cleaned
        .strip_prefix("fable-")
        .or_else(|| cleaned.strip_prefix("mythos-"))
        && let Some((maj, _)) = parse_version_major_minor(rest)
        && maj >= 5
    {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "low", "medium", "high", "xhigh", "max",
        ])));
    }

    // 4. OpenAI Codex（codex-mini* 属于推理系列）
    if cleaned.starts_with("codex-mini") {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "low", "medium", "high",
        ])));
    }

    // 5. Google Gemini（补齐 5+ 代与 2.5+ 非图像变体，避免落入 kit 的 NonReasoning 兜底）
    if let Some(rest) = cleaned.strip_prefix("gemini-")
        && let Some((maj, min)) = parse_version_major_minor(rest)
    {
        if maj >= 5 {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high", "xhigh",
            ])));
        }
        if maj == 2
            && min >= 5
            && !cleaned.starts_with("gemini-2.5-pro")
            && !cleaned.starts_with("gemini-2.5-flash")
            && !cleaned.contains("-image")
        {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "none", "low", "medium", "high", "max",
            ])));
        }
    }

    // 6. Z.ai GLM（支持 `glm-4.5v` / `glm-4.6v` 等带视觉后缀的小版本号）
    if let Some(rest) = cleaned.strip_prefix("glm-")
        && let Some((maj, min)) = parse_version_major_minor(rest)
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

    // 7. Alibaba Qwen（泛化 4+ 代，兼顾 qwen3 / qwq / qvq）
    if let Some(rest) = cleaned
        .strip_prefix("qwen-")
        .or_else(|| cleaned.strip_prefix("qwen"))
        && let Some((maj, _)) = parse_version_major_minor(rest)
        && maj >= 4
    {
        return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
            "none", "low", "high", "xhigh",
        ])));
    }

    // 8. xAI Grok（剥离日期后缀避免误解析 minor，并覆盖 grok-4.x 新小版本）
    if let Some(rest) = cleaned.strip_prefix("grok-") {
        if rest.starts_with("4.20") || rest.starts_with("4-20") {
            return Some(OfflineReasoningProfile::Reasoning(Vec::new()));
        }
        if let Some((maj, min)) = parse_version_major_minor(rest) {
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
            if maj == 4 && min >= 1 {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "low", "medium", "high",
                ])));
            }
            if maj == 3 && cleaned.contains("mini") {
                return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                    "low", "high",
                ])));
            }
        }
        return None;
    }

    // 9. ByteDance Doubao Seed（泛化 1.6+ 与 2+ 代）
    if let Some(rest) = cleaned.strip_prefix("doubao-seed-") {
        if rest.starts_with("code") {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "minimal", "low", "medium", "high",
            ])));
        }
        if let Some((maj, min)) = parse_version_major_minor(rest)
            && (maj >= 2 || (maj == 1 && min >= 6))
        {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "minimal", "low", "medium", "high",
            ])));
        }
    }

    // 10. StepFun（泛化 3.6+ 与 4+ 代）
    if let Some(rest) = cleaned.strip_prefix("step-")
        && let Some((maj, min)) = parse_version_major_minor(rest)
    {
        if maj >= 4 || (maj == 3 && min >= 6) {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "medium", "high",
            ])));
        }
        if maj == 3 && min == 5 {
            return Some(OfflineReasoningProfile::Reasoning(efforts_vec(&[
                "low", "high",
            ])));
        }
    }

    // 11. Meta Muse Spark（泛化 1.3+ 与 2+ 代）
    if let Some(rest) = cleaned.strip_prefix("muse-spark-")
        && let Some((maj, min)) = parse_version_major_minor(rest)
        && (maj >= 2 || (maj == 1 && min >= 3))
    {
        return Some(OfflineReasoningProfile::Reasoning(
            if cleaned.contains("-contributor") {
                efforts_vec(&["minimal", "low", "medium", "high", "xhigh"])
            } else {
                efforts_vec(&["minimal", "low", "medium", "high", "xhigh", "max"])
            },
        ));
    }

    match zenpie_plugins_kit::catalog::offline_reasoning_profile(&bare)? {
        KitOfflineReasoningProfile::Reasoning(levels) => {
            Some(OfflineReasoningProfile::Reasoning(efforts_vec(levels)))
        }
        KitOfflineReasoningProfile::NonReasoning => Some(OfflineReasoningProfile::NonReasoning),
    }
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
    let bare = bare_model_id(model_id);
    if is_non_chat_utility_id(&bare) {
        return true;
    }
    let lower = model_id.trim().to_ascii_lowercase();
    lower.contains("embed")
        || lower.contains("rerank")
        || lower.contains("whisper")
        || lower.contains("tts")
        || lower.contains("moderation")
        || lower.contains("dall-e")
        || lower.contains("audio-preview")
        || lower.contains("realtime")
        || lower.contains("transcribe")
}

/// 判断模型是否属于明确已过时的老一代模型（即便列表里没有更新代也绝不标为 `recommended`）。
pub fn is_legacy_generation(model_id: &str) -> bool {
    let bare = bare_model_id(model_id);
    if bare.is_empty() {
        return true;
    }
    // OpenAI legacy generations
    if bare.starts_with("gpt-3")
        || bare == "gpt-4"
        || bare.starts_with("gpt-4-")
        || bare.starts_with("gpt-4o")
        || bare.starts_with("chatgpt-4o")
        || bare.starts_with("gpt-4.5")
        || bare.starts_with("o1")
        || bare.starts_with("davinci")
        || bare.starts_with("babbage")
        || bare.starts_with("curie")
        || bare.starts_with("ada")
        || bare.starts_with("text-davinci")
    {
        return true;
    }
    // Anthropic legacy generations (Claude 2 / Instant / 3.x)
    if bare.starts_with("claude-2")
        || bare.starts_with("claude-instant")
        || bare.starts_with("claude-3-")
        || bare.starts_with("claude-3.")
    {
        return true;
    }
    // Google Gemini legacy generations (1.x / 2.0 / unversioned gemini-pro)
    if bare == "gemini-pro"
        || bare == "gemini-pro-vision"
        || bare.starts_with("gemini-1.")
        || bare.starts_with("gemini-1-")
        || bare.starts_with("gemini-2.0")
        || bare.starts_with("gemini-2-0")
    {
        return true;
    }
    // DeepSeek / GLM / Moonshot / MiniMax / Qwen / xAI / Llama legacy generations
    if bare.starts_with("deepseek-v2")
        || bare.starts_with("deepseek-coder")
        || bare.starts_with("glm-3")
        || bare == "glm-4"
        || bare.starts_with("glm-4-")
        || bare.starts_with("glm-4v")
        || bare.starts_with("abab")
        || bare.starts_with("moonshot-v1")
        || bare.starts_with("qwen1")
        || bare.starts_with("qwen-1")
        || bare.starts_with("qwen2")
        || bare.starts_with("qwen-2")
        || bare.starts_with("grok-1")
        || bare.starts_with("grok-2")
        || bare.starts_with("llama-2")
        || bare.starts_with("llama-3-")
        || bare.starts_with("llama-3.1")
        || bare.starts_with("llama-3.2")
        || bare.starts_with("mistral-7b")
        || bare.starts_with("mixtral-8x7b")
    {
        return true;
    }
    false
}

/// 判断模型是否为实验/测试/弃用/微调等非正式主线变体（永不标为 `recommended`）。
pub fn is_hard_non_canonical_variant(model_id: &str) -> bool {
    let bare = bare_model_id(model_id);
    if bare.starts_with("ft:") || bare.contains(":ft-") {
        return true;
    }
    for tok in bare.split(['-', '_', ':', '@']) {
        if matches!(
            tok,
            "exp"
                | "experimental"
                | "alpha"
                | "beta"
                | "nightly"
                | "legacy"
                | "deprecated"
                | "instruct"
        ) {
            return true;
        }
    }
    false
}

fn strip_secondary_tags(bare: &str) -> (String, bool) {
    let mut s = bare.to_string();
    let mut secondary = false;
    for suffix in [":free", ":exacto", ":nitro", ":floor", ":extended", "-v1:0"] {
        if let Some(head) = s.strip_suffix(suffix)
            && !head.is_empty()
        {
            s = head.to_string();
            if suffix != "-v1:0" {
                secondary = true;
            }
        }
    }
    for suffix in ["-preview", "-latest"] {
        if let Some(head) = s.strip_suffix(suffix)
            && !head.is_empty()
        {
            s = head.to_string();
            if suffix == "-preview" {
                secondary = true;
            }
        }
    }
    (s, secondary)
}

fn first_version_and_tail(rest: &str) -> Option<(Vec<u32>, String)> {
    let mut parts = rest.split(['-', '_']).filter(|t| !t.is_empty());
    let first = parts.next()?;
    let (maj, min) = if let Some((maj_s, min_s)) = first.split_once('.') {
        (
            maj_s.parse::<u32>().ok()?,
            min_s
                .trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse::<u32>()
                .ok()
                .unwrap_or(0),
        )
    } else {
        let stripped = first.trim_end_matches(|c: char| !c.is_ascii_digit());
        let maj = stripped.parse::<u32>().ok()?;
        let mut tail_parts: Vec<&str> = parts.collect();
        let min = if tail_parts
            .first()
            .is_some_and(|t| t.len() <= 2 && t.bytes().all(|b| b.is_ascii_digit()))
        {
            tail_parts.remove(0).parse::<u32>().unwrap_or(0)
        } else {
            0
        };
        return Some((vec![maj, min], tail_parts.join("-")));
    };
    let tail = parts.collect::<Vec<_>>().join("-");
    Some((vec![maj, min], tail))
}

/// 提取用于"同家族仅推荐最新代"对比的归一化 `(family_key, version, is_secondary_variant)`。
///
/// 同家族的不同代（例如 `claude-3-5-sonnet`、`claude-sonnet-4-5`、`claude-sonnet-4-6`）会落到
/// 相同的 `family_key`（`"anthropic:claude-sonnet"`）并按 `version` 比较，确保仅最新代胜出。
pub fn model_generation_key(model_id: &str) -> Option<(String, Vec<u32>, bool)> {
    let bare = bare_model_id(model_id);
    if bare.is_empty() {
        return None;
    }
    let (cleaned, is_secondary) = strip_secondary_tags(&bare);
    let vendor_prefix = model_id
        .trim()
        .to_ascii_lowercase()
        .split_once('/')
        .map(|(v, _)| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| infer_maker_from_bare(&cleaned).map(str::to_string))
        .unwrap_or_default();

    let scope = |fam: String| -> String {
        if vendor_prefix.is_empty() {
            fam
        } else {
            format!("{vendor_prefix}:{fam}")
        }
    };

    // Anthropic Claude: unify `claude-3-5-sonnet` & `claude-sonnet-4-6` -> `claude-sonnet`
    if let Some((tier, maj, min)) = parse_claude_version(&cleaned) {
        let fam = if tier.is_empty() {
            "claude".to_string()
        } else {
            format!("claude-{tier}")
        };
        return Some((scope(fam), vec![maj, min], is_secondary));
    }

    // OpenAI GPT: unify `gpt-4.1`, `gpt-5`, `gpt-5.4` -> `gpt`; `gpt-5.4-mini` -> `gpt-mini`; etc.
    if let Some(rest) = cleaned.strip_prefix("gpt-")
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() || tail == "turbo" || tail == "chat" {
            "gpt".to_string()
        } else {
            format!("gpt-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }

    // OpenAI o-series (`o1`, `o3`, `o4-mini`, `o3-pro`)
    if is_openai_o_series(&cleaned) {
        let rest = &cleaned[1..];
        if let Some((ver, tail)) = first_version_and_tail(rest) {
            let fam = if tail.is_empty() {
                "openai-o".to_string()
            } else {
                format!("openai-o-{tail}")
            };
            return Some((scope(fam), ver, is_secondary));
        }
    }

    // Google Gemini (`gemini-2.5-pro`, `gemini-3-pro`, `gemini-2.5-flash-lite`)
    if let Some(rest) = cleaned.strip_prefix("gemini-")
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() {
            "gemini".to_string()
        } else {
            format!("gemini-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }

    // DeepSeek (`deepseek-v3.2`, `deepseek-v4`, `deepseek-r1`)
    if let Some(rest) = cleaned.strip_prefix("deepseek-v")
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() {
            "deepseek-v".to_string()
        } else {
            format!("deepseek-v-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }
    if let Some(rest) = cleaned.strip_prefix("deepseek-r")
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() {
            "deepseek-r".to_string()
        } else {
            format!("deepseek-r-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }

    // Z.ai / GLM (`glm-4.5`, `glm-5`, `glm-5.3`, `glm-4.5-air`)
    if let Some(rest) = cleaned.strip_prefix("glm-")
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() {
            "glm".to_string()
        } else {
            format!("glm-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }

    // Moonshot / Kimi (`kimi-k2.5`, `kimi-k3.1`)
    if let Some(rest) = cleaned.strip_prefix("kimi-k")
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() {
            "kimi-k".to_string()
        } else {
            format!("kimi-k-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }

    // MiniMax (`minimax-m2`, `minimax-m2.5`, `minimax-m3`, `minimax-m4`)
    if let Some(rest) = cleaned.strip_prefix("minimax-m")
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() {
            "minimax-m".to_string()
        } else {
            format!("minimax-m-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }

    // Alibaba / Qwen (`qwen3-plus`, `qwen3.5-plus`, `qwen4-plus`, `qwen3-coder`)
    if let Some(rest) = cleaned
        .strip_prefix("qwen-")
        .or_else(|| cleaned.strip_prefix("qwen"))
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() {
            "qwen".to_string()
        } else {
            format!("qwen-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }

    // xAI Grok (`grok-3`, `grok-4`, `grok-4.5`, `grok-3-mini`)
    if let Some(rest) = cleaned.strip_prefix("grok-")
        && let Some((ver, tail)) = first_version_and_tail(rest)
    {
        let fam = if tail.is_empty() {
            "grok".to_string()
        } else {
            format!("grok-{tail}")
        };
        return Some((scope(fam), ver, is_secondary));
    }

    // ByteDance Doubao Seed (`doubao-seed-1.8`, `doubao-seed-2.0`)
    if let Some(rest) = cleaned.strip_prefix("doubao-seed-")
        && let Some((maj, min)) = parse_two_part_version(rest)
    {
        let tail = rest
            .split(['-', '_'])
            .skip_while(|t| t.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
            .collect::<Vec<_>>()
            .join("-");
        let fam = if tail.is_empty() {
            "doubao-seed".to_string()
        } else {
            format!("doubao-seed-{tail}")
        };
        return Some((scope(fam), vec![maj, min], is_secondary));
    }

    // Generic fallback for any other versioned vendor/family
    let (kin, ver) = versionless_kin_and_version(&cleaned)?;
    Some((scope(kin), ver, is_secondary))
}

/// 读取能力对象 Map 中的首个布尔键（零克隆热路径助手）。
pub fn cap_map_bool(obj: &Map<String, Value>, keys: &[&str]) -> Option<bool> {
    for &k in keys {
        if let Some(v) = obj.get(k).and_then(Value::as_bool) {
            return Some(v);
        }
    }
    None
}

pub fn cap_bool(caps: Option<&Value>, keys: &[&str]) -> Option<bool> {
    let obj = caps?.as_object()?;
    cap_map_bool(obj, keys)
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
