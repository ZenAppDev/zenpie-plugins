//! 多模型供应商共用的模型目录解析、推理档位推断、联网搜索能力声明与媒体模型分类纯函数。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::{
    extract_model_protocols_and_apis, infer_passthrough_protocol_from_id, is_passthrough_protocol,
    provider::{is_valid_model_id, normalize_efforts},
};

/// 专用媒体模型类别（图像生成或视频生成）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    /// 专用图像生成模型（如 DALL-E、GPT Image、Imagen）。
    Image,
    /// 专用视频生成模型（如 Sora、Veo）。
    Video,
}

/// 解析 Claude 模型名称中的家族与 `(major, minor)` 版本号。
pub fn parse_claude_version(bare: &str) -> Option<(&'static str, u32, u32)> {
    let lower = bare.trim().to_ascii_lowercase();
    if !lower.contains("claude") {
        return None;
    }
    let family = if lower.contains("opus") {
        "opus"
    } else if lower.contains("sonnet") {
        "sonnet"
    } else if lower.contains("haiku") {
        "haiku"
    } else if lower.contains("fable") {
        "fable"
    } else if lower.contains("mythos") {
        "mythos"
    } else {
        ""
    };
    let tokens: Vec<&str> = lower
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
                return Some((family, maj, min));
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
                return Some((family, maj, min));
            }
            return Some((family, maj, 0));
        }
    }
    None
}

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

/// 判断模型标识是否属于 OpenAI `o` 系列推理模型（`o1`、`o3`、`o4-mini` 等）。
pub fn is_openai_o_series(bare: &str) -> bool {
    let bytes = bare.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'o' || !bytes[1].is_ascii_digit() {
        return false;
    }
    bytes.len() == 2 || matches!(bytes[2], b'-' | b'.' | b'_')
}

/// 剥离中转渠道方括号前缀（`[vip]`）、路径前缀（`vendor/`）与 Bedrock 区域前缀。
pub fn bare_model_id(model_id: &str) -> String {
    let mut s = model_id.trim().to_ascii_lowercase();
    if s.starts_with('[')
        && let Some(end) = s.find(']')
    {
        let tail = s[end + 1..].trim();
        if !tail.is_empty() {
            s = tail.to_string();
        }
    }
    let tail = s.rsplit_once('/').map_or(s.as_str(), |(_, t)| t).trim();
    for bedrock_prefix in [
        "us.anthropic.",
        "eu.anthropic.",
        "apac.anthropic.",
        "global.anthropic.",
        "anthropic.",
    ] {
        if let Some(rest) = tail.strip_prefix(bedrock_prefix)
            && !rest.is_empty()
        {
            return rest.to_string();
        }
    }
    tail.to_string()
}

/// 解析两段式版本号（`major[.|-|_|@|:]minor`）。
pub fn parse_two_part_version(rest: &str) -> Option<(u32, u32)> {
    let mut parts = rest.split(['.', '-', '_', '@', ':']);
    let maj = parts.next()?.parse::<u32>().ok()?;
    let min = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    Some((maj, min))
}

mod reasoning;

pub use reasoning::{
    OfflineReasoningProfile, infer_known_reasoning, is_dated_snapshot, offline_reasoning_profile,
};

/// 将上游显式声明或已知模型推导的推理元数据（`capabilities.reasoning`、`reasoning_efforts`、`default_reasoning_effort`）写入目录项。
pub fn attach_reasoning_metadata(
    model_id: &str,
    src: &Map<String, Value>,
    entry: &mut Map<String, Value>,
) {
    let efforts = normalize_efforts(
        src.get("reasoning_efforts")
            .or_else(|| src.get("supported_reasoning_efforts"))
            .or_else(|| {
                src.get("capabilities")
                    .and_then(|c| c.get("reasoning_efforts"))
            }),
    );
    let explicit_disabled = src
        .get("capabilities")
        .and_then(|c| c.get("reasoning"))
        .and_then(Value::as_bool)
        == Some(false);
    if !efforts.is_empty() && !explicit_disabled {
        entry.insert("reasoning_efforts".into(), json!(efforts));
        if let Some(caps) = entry.get_mut("capabilities").and_then(Value::as_object_mut) {
            caps.entry("reasoning").or_insert_with(|| json!(true));
        } else {
            entry.insert("capabilities".into(), json!({"reasoning": true}));
        }
    } else if !explicit_disabled && src.get("thinking").and_then(Value::as_bool) == Some(true) {
        if let Some(inferred) = infer_known_reasoning(model_id)
            .filter(|(r, _)| *r)
            .map(|(_, e)| e)
            .filter(|e| !e.is_empty())
        {
            entry.insert("reasoning_efforts".into(), json!(inferred));
        }
        if let Some(caps) = entry.get_mut("capabilities").and_then(Value::as_object_mut) {
            caps.entry("reasoning").or_insert_with(|| json!(true));
        } else {
            entry.insert("capabilities".into(), json!({"reasoning": true}));
        }
    } else if !explicit_disabled
        && let Some((reasoning, inferred)) = infer_known_reasoning(model_id)
    {
        if !entry.contains_key("capabilities") {
            entry.insert("capabilities".into(), json!({"reasoning": reasoning}));
        } else if let Some(caps) = entry.get_mut("capabilities").and_then(Value::as_object_mut) {
            caps.entry("reasoning").or_insert_with(|| json!(reasoning));
        }
        if reasoning && !inferred.is_empty() {
            entry.insert("reasoning_efforts".into(), json!(inferred));
        }
    }
    if let Some(default_effort) = src
        .get("default_reasoning_effort")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        entry.insert("default_reasoning_effort".into(), json!(default_effort));
    }
}

/// 从 URL 中提取小写主机名（支持带端口、用户信息、路径、查询串与 IPv6 方括号字面量）。
pub fn url_host_lower(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    let rest = trimmed
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed[8..])
        .or_else(|| {
            trimmed
                .get(..7)
                .filter(|s| s.eq_ignore_ascii_case("http://"))
                .map(|_| &trimmed[7..])
        })
        .unwrap_or(trimmed);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed
            .split(']')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    } else {
        host_port
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    }
}

/// 按上游主机名与模型 ID 推断结构化 `web_search` 联网搜索能力声明。
pub fn infer_web_search_capability_for_host(host: &str, model_id: &str) -> Option<Value> {
    let host = host.trim().to_ascii_lowercase();
    let lower = model_id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    let is_media = bare.contains("-image")
        || bare.contains("imagen")
        || bare.contains("dall-e")
        || bare.contains("veo")
        || bare.contains("sora")
        || bare.contains("-tts");

    match host.as_str() {
        "api.anthropic.com" => Some(json!({
            "protocols": ["anthropic"],
            "with_function_tools": true,
            "quirks": [],
        })),
        "api.openai.com" => {
            let mut protos = vec!["openai_responses"];
            if bare.contains("search-preview") || bare.contains("-search") {
                protos.push("openai_chat");
            }
            Some(json!({
                "protocols": protos,
                "with_function_tools": true,
                "quirks": [],
            }))
        }
        "generativelanguage.googleapis.com" => {
            if bare.contains("gemini") && !is_media {
                Some(json!({
                    "protocols": ["gemini"],
                    "with_function_tools": false,
                    "quirks": [],
                }))
            } else {
                Some(json!({
                    "protocols": [],
                    "with_function_tools": false,
                    "quirks": [],
                }))
            }
        }
        "api.deepseek.com" => Some(json!({
            "protocols": ["anthropic", "openai_responses"],
            "with_function_tools": true,
            "quirks": ["deepseek_native_web_tools"],
        })),
        "api.x.ai" => Some(json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": ["omit_include_sources"],
        })),
        h if h == "ark.cn-beijing.volces.com"
            || (h.starts_with("ark.") && h.ends_with(".volces.com")) =>
        {
            Some(json!({
                "protocols": ["openai_responses"],
                "with_function_tools": true,
                "quirks": ["ark_minimal_tool"],
            }))
        }
        "open.bigmodel.cn" | "api.z.ai" => Some(json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": [],
        })),
        "openrouter.ai" => Some(json!({
            "protocols": ["openai_chat"],
            "with_function_tools": true,
            "quirks": ["openrouter_web_plugin"],
        })),
        "api.minimax.io" | "api.minimaxi.com" | "api.minimax.cn" => Some(json!({
            "protocols": [],
            "with_function_tools": false,
            "quirks": [],
        })),
        _ => None,
    }
}

pub fn attach_provider_pricing(entry: &mut Map<String, Value>, mut pricing: Value) {
    if let Some(p_obj) = pricing.as_object_mut() {
        p_obj
            .entry("source".to_string())
            .or_insert_with(|| json!("provider"));
    }
    let caps = entry
        .entry("capabilities".to_string())
        .or_insert_with(|| json!({}));
    if let Some(c_obj) = caps.as_object_mut() {
        c_obj.insert("pricing".into(), pricing);
    }
}

pub fn classify_media_model(id: &str, obj: &Map<String, Value>) -> Option<MediaKind> {
    let bare = bare_model_id(id);
    if bare.starts_with("dall-e-")
        || bare.starts_with("gpt-image-")
        || bare.starts_with("imagen-")
        || bare == "imagen"
        || bare == "flux"
        || bare.starts_with("flux.")
        || bare.starts_with("flux-")
        || bare.starts_with("flux1")
        || bare.starts_with("flux2")
        || bare.starts_with("flux_")
        || bare == "kolors"
        || bare.starts_with("kolors-")
        || bare.starts_with("stable-diffusion")
        || bare.starts_with("sdxl")
        || bare.starts_with("sd3")
        || bare.starts_with("cogview-")
        || bare.starts_with("qwen-image")
        || bare.starts_with("seedream")
        || bare.starts_with("grok-2-image")
        || bare.starts_with("grok-imagine-image")
    {
        return Some(MediaKind::Image);
    }
    if bare.starts_with("sora-")
        || bare == "sora"
        || bare.starts_with("veo-")
        || bare == "veo"
        || bare.starts_with("wan-")
        || bare.starts_with("wan2")
        || bare.starts_with("wanx")
        || bare.starts_with("seedance")
        || bare.starts_with("kling-")
        || bare.starts_with("grok-imagine-video")
    {
        return Some(MediaKind::Video);
    }
    for key in ["type", "sub_type", "task"] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            match raw.trim().to_ascii_lowercase().as_str() {
                "image" | "images" | "text-to-image" | "image-to-image" | "image-generation" => {
                    return Some(MediaKind::Image);
                }
                "video" | "videos" | "text-to-video" | "image-to-video" | "video-generation" => {
                    return Some(MediaKind::Video);
                }
                _ => {}
            }
        }
    }
    if let Some(apis) = obj.get("supported_apis").and_then(Value::as_array)
        && !apis.is_empty()
    {
        let all_img = apis
            .iter()
            .filter_map(Value::as_str)
            .all(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "images" | "image"));
        if all_img {
            return Some(MediaKind::Image);
        }
        let all_vid = apis
            .iter()
            .filter_map(Value::as_str)
            .all(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "videos" | "video"));
        if all_vid {
            return Some(MediaKind::Video);
        }
    }
    if let Some(mods) = obj
        .get("output_modalities")
        .or_else(|| {
            obj.get("architecture")
                .and_then(|a| a.get("output_modalities"))
        })
        .and_then(Value::as_array)
        && !mods.is_empty()
        && !mods
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("text"))
    {
        if mods
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("video"))
        {
            return Some(MediaKind::Video);
        }
        if mods
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("image"))
        {
            return Some(MediaKind::Image);
        }
    }
    None
}

/// 判断对话模型是否同时具备多模态生图能力（如 Nano Banana、`gemini-*-image` 或声明了 `image` 输出模态）。
pub fn is_multimodal_image_model(id: &str, obj: &Map<String, Value>) -> bool {
    let lower = id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    if bare.contains("nano-banana")
        || bare.contains("banana")
        || (bare.starts_with("gemini-") && (bare.contains("-image") || bare.contains("image-")))
    {
        return true;
    }
    obj.get("output_modalities")
        .or_else(|| {
            obj.get("architecture")
                .and_then(|a| a.get("output_modalities"))
        })
        .and_then(Value::as_array)
        .is_some_and(|mods| {
            mods.iter()
                .filter_map(Value::as_str)
                .any(|m| m.eq_ignore_ascii_case("image"))
        })
}

/// 为具备多模态生图能力的对话模型写入 `output_modalities` 与 `capabilities.output` 字段。
pub fn attach_multimodal_image_capability(entry: &mut Map<String, Value>) {
    entry.insert("output_modalities".into(), json!(["text", "image"]));
    let caps = entry
        .entry("capabilities".to_string())
        .or_insert_with(|| json!({}));
    if let Some(c) = caps.as_object_mut() {
        c.insert("output_modalities".into(), json!(["text", "image"]));
        c.insert(
            "output".into(),
            json!({"text": true, "image": true, "video": false}),
        );
    }
}

/// 为专用图像/视频模型填充规范的媒体协议与能力元数据，并剥离对话/推理字段。
pub fn apply_media_metadata(entry: &mut Map<String, Value>, kind: MediaKind) {
    let (proto, modality, is_image, is_video) = match kind {
        MediaKind::Image => ("images", "image", true, false),
        MediaKind::Video => ("videos", "video", false, true),
    };
    entry.insert(
        "capabilities".into(),
        json!({
            "reasoning": false,
            "tool_call": false,
            "output_modalities": [modality],
            "output": { "text": false, "image": is_image, "video": is_video },
        }),
    );
    entry.insert("supported_apis".into(), json!([proto]));
    entry.insert("protocols".into(), json!([proto]));
    entry.insert("preferred_api".into(), json!(proto));
    entry.insert("preferred_protocol".into(), json!(proto));
    entry.insert(
        "web_search".into(),
        json!({
            "protocols": [],
            "with_function_tools": false,
            "quirks": [],
        }),
    );
    entry.remove("reasoning_efforts");
    entry.remove("default_reasoning_effort");
}

pub fn is_unsupported_media_model(id: &str) -> bool {
    let bare = bare_model_id(id);
    for prefix in [
        "whisper-",
        "whisper",
        "tts-",
        "omni-moderation-",
        "text-moderation-",
        "babbage-",
        "davinci-",
        "aqa",
        "cosyvoice",
        "sensevoice",
        "fish-speech",
        "kokoro-",
        "playai-tts",
        "bark-",
    ] {
        if bare == prefix || bare.starts_with(prefix) {
            return true;
        }
    }
    bare.contains("-transcribe")
        || bare.contains("-tts")
        || bare.contains("moderation")
        || bare.contains("llama-guard")
        || bare.contains("shieldgemma")
        || bare.contains("prompt-guard")
        || bare.contains("qwen3guard")
        || bare.contains("qwen-guard")
        || bare.contains("-guard-")
        || bare.contains("safeguard")
        || bare.ends_with("-guard")
}

pub fn is_unsupported_catalog_model(id: &str, obj: &Map<String, Value>) -> bool {
    if is_unsupported_media_model(id) {
        return true;
    }
    for key in ["type", "sub_type", "task"] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str)
            && matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "audio"
                    | "speech"
                    | "tts"
                    | "stt"
                    | "asr"
                    | "transcription"
                    | "text-to-speech"
                    | "speech-to-text"
                    | "moderation"
                    | "guard"
                    | "voice"
            )
        {
            return true;
        }
    }
    false
}

fn matches_allowlist(id: &str, strip_models_prefix: bool, allowlist: Option<&[String]>) -> bool {
    let Some(allow) = allowlist else {
        return true;
    };
    allow.iter().any(|entry| {
        let trimmed = entry.trim();
        trimmed == id || (strip_models_prefix && trimmed.strip_prefix("models/") == Some(id))
    })
}

/// 上游模型条目的展示名：`display_name`、`displayName`、`name` 中第一个非空且不等于 ID 的值，都没有时用 ID。
/// 顺序与 magpie 一致：有的供应商把 `name` 写成 ID 或 slug、把可读名放在 `display_name`（Kimi 的 `k3` / `K3`）。
pub fn upstream_model_name<'a>(obj: &'a Map<String, Value>, id: &'a str) -> &'a str {
    ["display_name", "displayName", "name"]
        .into_iter()
        .filter_map(|key| obj.get(key)?.as_str().map(str::trim))
        .find(|name| !name.is_empty() && *name != id)
        .unwrap_or(id)
}

/// 解析 OpenAI / Anthropic 兼容模型目录（`{"data": [...]}` 或顶层数组）并归一化元数据。
pub fn parse_openai_compatible_models(
    body: &Value,
    default_protocols: &[&str],
    host: &str,
    strip_models_prefix: bool,
    allowlist: Option<&[String]>,
) -> Result<Vec<Value>, PluginError> {
    let Some(items) = body
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| body.as_array())
    else {
        return Err(PluginError::internal("上游模型列表缺少 data 数组"));
    };

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(raw_id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = if strip_models_prefix {
            raw_id.strip_prefix("models/").unwrap_or(raw_id)
        } else {
            raw_id
        };
        if id.is_empty()
            || is_unsupported_catalog_model(id, obj)
            || !seen.insert(id.to_string())
            || !matches_allowlist(id, strip_models_prefix, allowlist)
        {
            continue;
        }
        let mut entry = obj.clone();
        entry.insert("id".into(), json!(id));
        entry.insert("name".into(), json!(upstream_model_name(obj, id)));
        entry.entry("object").or_insert_with(|| json!("model"));
        let (extracted_protos, extracted_apis) = extract_model_protocols_and_apis(id, obj);
        let pure_passthrough = !extracted_protos.is_empty()
            && extracted_protos.iter().all(|p| is_passthrough_protocol(p));
        if let Some(media_kind) = classify_media_model(id, obj) {
            apply_media_metadata(&mut entry, media_kind);
        } else if pure_passthrough {
            crate::provider::apply_pure_passthrough_metadata(
                &mut entry,
                &extracted_protos,
                &extracted_apis,
            );
        } else {
            let merged_protos: Vec<String> = if obj
                .get("protocols")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
                && !extracted_protos.is_empty()
            {
                extracted_protos
            } else {
                let mut base: Vec<String> =
                    default_protocols.iter().map(|s| (*s).to_string()).collect();
                for p in extracted_protos {
                    if !base.iter().any(|x| x == &p) {
                        base.push(p);
                    }
                }
                base
            };
            entry.insert("protocols".into(), json!(merged_protos));
            attach_reasoning_metadata(id, obj, &mut entry);
            if is_multimodal_image_model(id, obj) {
                attach_multimodal_image_capability(&mut entry);
            }
            if !entry.contains_key("web_search")
                && let Some(ws) = infer_web_search_capability_for_host(host, id)
            {
                entry.insert("web_search".into(), ws);
            }
        }
        out.push(Value::Object(entry));
    }
    Ok(out)
}

/// 解析 Google Gemini 原生模型目录（`{"models": [...]}`）并归一化元数据。
pub fn parse_gemini_native_models(
    body: &Value,
    default_protocols: &[&str],
    host: &str,
    allowlist: Option<&[String]>,
) -> Result<Vec<Value>, PluginError> {
    let Some(items) = body.get("models").and_then(Value::as_array) else {
        return Err(PluginError::internal("上游模型列表缺少 models 数组"));
    };

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let protocols = json!(default_protocols);
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(raw_id) = obj
            .get("name")
            .or_else(|| obj.get("baseModelId"))
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = raw_id.strip_prefix("models/").unwrap_or(raw_id);
        let media_kind = classify_media_model(id, obj);
        let mut has_chat = false;
        let mut has_embed = false;
        if let Some(methods) = obj
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
        {
            has_chat = methods.iter().any(|m| {
                matches!(
                    m.as_str(),
                    Some("generateContent" | "streamGenerateContent")
                )
            });
            has_embed = methods
                .iter()
                .any(|m| matches!(m.as_str(), Some("embedContent" | "batchEmbedContents")));
            let has_media = media_kind.is_some()
                && methods.iter().any(|m| {
                    matches!(
                        m.as_str(),
                        Some("predict" | "generateImages" | "predictLongRunning")
                    )
                });
            if !has_chat && !has_media && !has_embed {
                continue;
            }
        }
        let passthrough = infer_passthrough_protocol_from_id(id);
        let pure_embed =
            (has_embed && !has_chat && media_kind.is_none()) || passthrough == Some("embeddings");
        if id.is_empty()
            || is_unsupported_catalog_model(id, obj)
            || (passthrough.is_some() && !pure_embed)
            || !seen.insert(id.to_string())
            || !matches_allowlist(id, true, allowlist)
        {
            continue;
        }
        let name = obj
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        let mut entry = Map::new();
        entry.insert("id".into(), json!(id));
        entry.insert("name".into(), json!(name));
        entry.insert("object".into(), json!("model"));
        entry.insert("owned_by".into(), json!("google"));
        if let Some(kind) = media_kind {
            apply_media_metadata(&mut entry, kind);
        } else if pure_embed {
            let protos = vec!["embeddings".to_string()];
            crate::provider::apply_pure_passthrough_metadata(&mut entry, &protos, &protos);
            if let Some(ctx) = obj
                .get("inputTokenLimit")
                .and_then(Value::as_u64)
                .filter(|&n| n > 0)
            {
                entry.insert("limit".into(), json!({"context": ctx}));
            }
        } else {
            entry.insert("protocols".into(), protocols.clone());
            let mut limit = Map::new();
            if let Some(ctx) = obj.get("inputTokenLimit").and_then(Value::as_u64) {
                limit.insert("context".into(), json!(ctx));
            }
            if let Some(max_out) = obj.get("outputTokenLimit").and_then(Value::as_u64) {
                limit.insert("output".into(), json!(max_out));
            }
            if !limit.is_empty() {
                entry.insert("limit".into(), Value::Object(limit));
            }
            attach_reasoning_metadata(id, obj, &mut entry);
            if is_multimodal_image_model(id, obj) {
                attach_multimodal_image_capability(&mut entry);
            }
            if let Some(ws) = infer_web_search_capability_for_host(host, id) {
                entry.insert("web_search".into(), ws);
            }
        }
        out.push(Value::Object(entry));
    }
    Ok(out)
}

/// 合并上游 `/models` 响应：按 `id` 去重保序、套用可选白名单，再逐条交给 `enrich` 补全元数据。
pub fn merge_models_catalog(
    models_body: &Value,
    allowlist: Option<&[String]>,
    mut enrich: impl FnMut(Map<String, Value>) -> Value,
) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    let Some(items) = models_body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut order = Vec::new();
    let mut by_id: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !is_valid_model_id(id) {
            continue;
        }
        if !by_id.contains_key(id) {
            order.push(id.to_string());
        }
        by_id.insert(id.to_string(), obj.clone());
    }

    let mut out = Vec::with_capacity(order.len());
    for id in order {
        if let Some(set) = &allowed
            && !set.contains(id.as_str())
        {
            continue;
        }
        if let Some(obj) = by_id.remove(&id) {
            out.push(enrich(obj));
        }
    }
    out
}

/// 用种子模型 ID 列表构造回退目录，按白名单过滤后逐条交给 `enrich` 补全元数据。
pub fn seed_catalog_models(
    ids: impl IntoIterator<Item = &'static str>,
    owned_by: &str,
    allowlist: Option<&[String]>,
    enrich: impl Fn(Map<String, Value>) -> Value,
) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    ids.into_iter()
        .filter(|id| allowed.as_ref().is_none_or(|s| s.contains(id)))
        .map(|id| {
            let mut obj = Map::new();
            obj.insert("id".into(), json!(id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!(owned_by));
            enrich(obj)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_models_catalog_dedupes_filters_and_enriches_in_order() {
        let body = json!({"data": [
            {"id": "b", "n": 1},
            {"id": "a"},
            {"id": "b", "n": 2},
            {"id": ""},
            {"x": 1}
        ]});
        let enrich = |mut obj: Map<String, Value>| {
            obj.insert("seen".into(), json!(true));
            Value::Object(obj)
        };
        let out = merge_models_catalog(&body, None, enrich);
        let ids: Vec<&str> = out.iter().filter_map(|v| v["id"].as_str()).collect();
        assert_eq!(ids, ["b", "a"]);
        assert_eq!(
            out[0]["n"], 2,
            "duplicate id keeps first position but last payload"
        );
        assert_eq!(out[0]["seen"], json!(true));
        let only_a = vec!["a".to_string()];
        let out = merge_models_catalog(&body, Some(&only_a), enrich);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], "a");
        assert!(merge_models_catalog(&body, Some(&[]), enrich).is_empty());
        assert!(merge_models_catalog(&json!({}), None, enrich).is_empty());
    }
}
