//! 多模型供应商共用的模型目录解析、推理档位推断、联网搜索能力声明与媒体模型分类纯函数。

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::{
    extract_model_protocols_and_apis, infer_passthrough_protocol_from_id, is_passthrough_protocol,
    provider::normalize_efforts,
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

/// 根据已知模型家族命名规则推断是否支持推理及其 `reasoning_efforts` 档位列表。
pub fn infer_known_reasoning(model_id: &str) -> Option<(bool, &'static [&'static str])> {
    let lower = model_id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    if bare.contains("non-reasoning")
        || bare.ends_with("-chat")
        || bare.contains("-chat-latest")
        || bare.starts_with("gpt-4")
        || bare.starts_with("gpt-3.5")
        || bare.starts_with("chatgpt-4o")
    {
        return Some((false, &[]));
    }
    if let Some((family, maj, min)) = parse_claude_version(bare) {
        if maj >= 5 || (maj == 4 && min >= 7) {
            return Some((true, &["low", "medium", "high", "xhigh", "max"]));
        }
        if maj == 4 && min == 6 {
            return Some((true, &["low", "medium", "high", "max"]));
        }
        if maj == 4 && min == 5 && family == "opus" {
            return Some((true, &["low", "medium", "high"]));
        }
        if (maj == 4 && min <= 5) || (maj == 3 && min >= 7) {
            return Some((true, &["low", "medium", "high", "max"]));
        }
        return Some((false, &[]));
    }
    if bare == "gpt-5-pro" || bare.starts_with("gpt-5-pro-") {
        return Some((true, &["high"]));
    }
    if bare.starts_with("gpt-5.") && bare.contains("-pro") {
        return Some((true, &["medium", "high", "xhigh"]));
    }
    if bare.starts_with("gpt-6") || bare.starts_with("gpt-5.6") || bare.starts_with("gpt-daybreak")
    {
        if bare.contains("astra") || bare.starts_with("gpt-6.1-sol") || bare.starts_with("gpt-6.2")
        {
            return Some((true, &["low", "medium", "high", "xhigh", "max"]));
        }
        return Some((true, &["none", "low", "medium", "high", "xhigh", "max"]));
    }
    if bare.starts_with("gpt-5.2")
        || bare.starts_with("gpt-5.3")
        || bare.starts_with("gpt-5.4")
        || bare.starts_with("gpt-5.5")
    {
        if bare.starts_with("gpt-5.2-codex") {
            return Some((true, &["low", "medium", "high", "xhigh"]));
        }
        return Some((true, &["none", "low", "medium", "high", "xhigh"]));
    }
    if bare.starts_with("gpt-5.1") {
        if bare.contains("-codex-max") {
            return Some((true, &["low", "medium", "high", "xhigh"]));
        }
        if bare.contains("-codex") {
            return Some((true, &["low", "medium", "high"]));
        }
        return Some((true, &["none", "low", "medium", "high"]));
    }
    if bare == "gpt-5"
        || bare.starts_with("gpt-5-mini")
        || bare.starts_with("gpt-5-nano")
        || bare.starts_with("gpt-5-2025")
    {
        return Some((true, &["minimal", "low", "medium", "high"]));
    }
    if bare.starts_with("gpt-5-codex") {
        return Some((true, &["low", "medium", "high"]));
    }
    if bare.starts_with("o1") || bare.starts_with("o3") || bare.starts_with("o4") {
        let next = bare.as_bytes().get(2).copied();
        if matches!(next, None | Some(b'-' | b'.' | b'_')) {
            return Some((true, &["low", "medium", "high"]));
        }
    }
    if bare.starts_with("gemini-4-neon") || bare.starts_with("gemini-4-hydrogen") {
        return Some((true, &["low", "medium", "high", "xhigh"]));
    }
    if bare.starts_with("gemini-4-") {
        return Some((true, &["low", "medium", "high"]));
    }
    if bare.starts_with("gemini-3") {
        if bare.contains("-image") {
            if bare.contains("flash") {
                return Some((true, &["minimal", "high"]));
            }
            return Some((true, &["low", "high"]));
        }
        if bare.contains("flash")
            && !bare.starts_with("gemini-3.7")
            && !bare.starts_with("gemini-3.8")
        {
            return Some((true, &["minimal", "low", "medium", "high"]));
        }
        return Some((true, &["low", "medium", "high"]));
    }
    if bare.starts_with("gemini-2.5-pro") {
        return Some((true, &["low", "medium", "high", "max"]));
    }
    if bare.starts_with("gemini-2.5-flash") && !bare.contains("-image") && !bare.contains("-tts") {
        return Some((true, &["none", "low", "medium", "high", "max"]));
    }
    None
}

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

/// 识别纯图像/视频专用媒体模型（非多模态对话模型）。
pub fn classify_media_model(id: &str, obj: &Map<String, Value>) -> Option<MediaKind> {
    let lower = id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    if bare.starts_with("dall-e-")
        || bare.starts_with("gpt-image-")
        || bare.starts_with("imagen-")
        || bare == "imagen"
    {
        return Some(MediaKind::Image);
    }
    if bare.starts_with("sora-") || bare == "sora" || bare.starts_with("veo-") || bare == "veo" {
        return Some(MediaKind::Video);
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

/// 过滤网关不支持的语音 / 审核 / 旧补全基座模型，保留对话、生图、视频与透传模型（向量 / 重排 / 判定）。
pub fn is_unsupported_media_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    for prefix in [
        "whisper-",
        "tts-",
        "omni-moderation-",
        "text-moderation-",
        "babbage-",
        "davinci-",
        "aqa",
    ] {
        if lower == prefix || lower.starts_with(prefix) {
            return true;
        }
    }
    lower.contains("-transcribe") || lower.contains("-tts")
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
            || is_unsupported_media_model(id)
            || !seen.insert(id.to_string())
            || !matches_allowlist(id, strip_models_prefix, allowlist)
        {
            continue;
        }
        let mut entry = obj.clone();
        entry.insert("id".into(), json!(id));
        if !entry.get("name").is_some_and(Value::is_string) {
            let name = obj
                .get("display_name")
                .or_else(|| obj.get("displayName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            entry.insert("name".into(), json!(name));
        }
        entry.entry("object").or_insert_with(|| json!("model"));
        let (extracted_protos, extracted_apis) = extract_model_protocols_and_apis(id, obj);
        let pure_passthrough = !extracted_protos.is_empty()
            && extracted_protos.iter().all(|p| is_passthrough_protocol(p));
        if let Some(media_kind) = classify_media_model(id, obj) {
            apply_media_metadata(&mut entry, media_kind);
        } else if pure_passthrough {
            entry.insert("protocols".into(), json!(extracted_protos));
            if !entry.get("supported_apis").is_some_and(Value::is_array)
                && !extracted_apis.is_empty()
            {
                entry.insert("supported_apis".into(), json!(extracted_apis));
            }
            entry.remove("reasoning_efforts");
            entry.remove("default_reasoning_effort");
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
            .get("baseModelId")
            .or_else(|| obj.get("name"))
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = raw_id.strip_prefix("models/").unwrap_or(raw_id);
        let media_kind = classify_media_model(id, obj);
        if let Some(methods) = obj
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
        {
            let has_chat = methods.iter().any(|m| {
                matches!(
                    m.as_str(),
                    Some("generateContent" | "streamGenerateContent")
                )
            });
            let has_media = media_kind.is_some()
                && methods.iter().any(|m| {
                    matches!(
                        m.as_str(),
                        Some("predict" | "generateImages" | "predictLongRunning")
                    )
                });
            if !has_chat && !has_media {
                continue;
            }
        }
        if id.is_empty()
            || is_unsupported_media_model(id)
            || infer_passthrough_protocol_from_id(id).is_some()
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
