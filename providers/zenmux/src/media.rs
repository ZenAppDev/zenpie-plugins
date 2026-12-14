//! ZenMux 图像/视频模型分类、路径解析与 Gemini 多模态生图转换（纯函数，原生可单测）。
//!
//! 规范媒体路径：
//! - `POST /v1/images/generations`
//! - `POST /v1/images/edits`
//! - `POST /v1/videos`
//! - `GET /v1/videos/{id}`
//! - `GET /v1/videos/{id}/content`
//!
//! 对 Gemini 多模态图像模型（如 `google/gemini-nano-banana-3`、`google/gemini-3-pro-image`、
//! `google/gemini-2.5-flash-image`），在 `POST /v1/images/generations` 与 `/v1/images/edits`
//! 上自动转换为 ZenMux Vertex AI `:generateContent`（`responseModalities: ["TEXT", "IMAGE"]`）
//! 并把返回的内联图像翻译回 OpenAI 兼容 JSON；其余图像与视频模型直通 `https://zenmux.ai/api/v1/*`。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
pub use zenpie_plugins_kit::media::{
    IMAGES_EDITS_PATH, IMAGES_GENERATIONS_PATH, MediaRoute, VIDEOS_PATH,
    is_gemini_multimodal_image_model,
};
use zenpie_plugins_kit::media::{
    build_gemini_generate_content_image_body, collect_image_urls,
    extract_gemini_generate_content_images, parse_media_route_with_operation_id,
};

use crate::{PRIMARY_DOMAIN, api_base_for, gemini_base_for};

/// 媒体生成类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

impl MediaKind {
    /// ZenPie 目录协议与 `supported_apis` 标识。
    pub const fn protocol(self) -> &'static str {
        match self {
            Self::Image => "images",
            Self::Video => "videos",
        }
    }

    /// 规范输出模态名。
    pub const fn modality(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
        }
    }
}

/// 解析媒体网关方法与路径；非媒体路径返回 `None`。
pub fn parse_media_route(method: &str, gateway_path: &str) -> Option<MediaRoute> {
    parse_media_route_with_operation_id(method, gateway_path, false)
}

/// 非 Gemini 媒体路由对应的指定域名 ZenMux 上游 URL。
pub fn direct_media_upstream_url_for(host: &str, route: &MediaRoute) -> String {
    let api_base = api_base_for(host);
    match route {
        MediaRoute::ImageGenerations => format!("{api_base}/images/generations"),
        MediaRoute::ImageEdits => format!("{api_base}/images/edits"),
        MediaRoute::VideoCreate => format!("{api_base}/videos"),
        MediaRoute::VideoStatus(id) => format!("{api_base}/videos/{id}"),
        MediaRoute::VideoContent(id) => format!("{api_base}/videos/{id}/content"),
    }
}

/// 非 Gemini 媒体路由对应的默认主域名（`zenmux.ai`）ZenMux 上游 URL。
pub fn direct_media_upstream_url(route: &MediaRoute) -> String {
    direct_media_upstream_url_for(PRIMARY_DOMAIN, route)
}

/// 剥离 `vendor/` 后返回小写裸模型名。
fn bare_model_lower(model_id: &str) -> String {
    let lower = model_id.trim().to_ascii_lowercase();
    lower
        .rsplit_once('/')
        .map_or(lower.as_str(), |(_, b)| b)
        .to_string()
}

fn token_matches_video(tok: &str) -> bool {
    matches!(
        tok.trim().to_ascii_lowercase().as_str(),
        "video" | "videos" | "video-generation" | "text-to-video" | "image-to-video" | "/v1/videos"
    )
}

fn token_matches_image(tok: &str) -> bool {
    matches!(
        tok.trim().to_ascii_lowercase().as_str(),
        "image"
            | "images"
            | "imagen"
            | "image-generation"
            | "text-to-image"
            | "image-to-image"
            | "images/generations"
            | "/v1/images/generations"
    )
}

/// 从上游字段（`output_modalities` / `architecture.output_modalities` / `modalities` / `suitable_api` / 类别）
/// 与模型 ID 命名规律识别生图或生视频模型。
pub fn classify_media_model(
    model_id: &str,
    obj: &Map<String, Value>,
    explicit_apis: Option<&[String]>,
) -> Option<MediaKind> {
    let mut has_video = false;
    let mut has_image = false;

    for arr in [
        obj.get("output_modalities").and_then(Value::as_array),
        obj.get("architecture")
            .and_then(|a| a.get("output_modalities"))
            .and_then(Value::as_array),
        obj.get("modalities")
            .and_then(|m| m.get("output"))
            .and_then(Value::as_array),
        obj.get("capabilities")
            .and_then(|c| c.get("output_modalities"))
            .and_then(Value::as_array),
    ]
    .into_iter()
    .flatten()
    {
        for s in arr.iter().filter_map(Value::as_str) {
            if token_matches_video(s) {
                has_video = true;
            } else if token_matches_image(s) {
                has_image = true;
            }
        }
    }

    for key in ["category", "type", "task"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            if token_matches_video(s) {
                has_video = true;
            } else if token_matches_image(s) {
                has_image = true;
            }
        }
    }

    if let Some(apis) = explicit_apis {
        for api in apis {
            if token_matches_video(api) {
                has_video = true;
            } else if token_matches_image(api) {
                has_image = true;
            }
        }
    }

    if has_video {
        return Some(MediaKind::Video);
    }
    if has_image {
        return Some(MediaKind::Image);
    }

    let bare = bare_model_lower(model_id);
    if bare.starts_with("veo")
        || bare.starts_with("sora")
        || bare.starts_with("wan-")
        || bare.starts_with("wan2")
        || bare.contains("happywan")
        || bare.starts_with("kling")
        || bare.contains("seedance")
        || bare.starts_with("vidu")
        || bare.starts_with("hailuo")
        || bare.starts_with("minimax-video")
        || bare.starts_with("magi-")
        || bare.starts_with("runway")
        || bare.starts_with("luma-")
        || bare.starts_with("cogvideo")
    {
        return Some(MediaKind::Video);
    }

    if bare.contains("nano-banana")
        || bare.contains("banana")
        || (bare.starts_with("gemini-") && (bare.contains("-image") || bare.contains("image-")))
        || bare.starts_with("imagen")
        || bare.starts_with("gpt-image")
        || bare.starts_with("dall-e")
        || bare.starts_with("flux")
        || bare.contains("seedream")
        || bare.starts_with("ideogram")
        || bare.starts_with("recraft")
        || bare.starts_with("jimeng")
        || bare.starts_with("kolors")
        || bare.starts_with("qwen-image")
        || bare.starts_with("hidream")
        || bare.starts_with("cogview")
        || bare.starts_with("grok-2-image")
        || bare.starts_with("grok-imagine")
    {
        return Some(MediaKind::Image);
    }

    None
}

/// 抽取模型上游声明的原始 `output_modalities` 数组（兼容顶层、`architecture.output_modalities` 与 `modalities.output`）。
pub fn raw_output_modalities(obj: &Map<String, Value>) -> Option<&Vec<Value>> {
    obj.get("output_modalities")
        .and_then(Value::as_array)
        .or_else(|| {
            obj.get("architecture")
                .and_then(|a| a.get("output_modalities"))
                .and_then(Value::as_array)
        })
        .or_else(|| {
            obj.get("modalities")
                .and_then(|m| m.get("output"))
                .and_then(Value::as_array)
        })
}

/// 判断是否属于已知纯图像/纯视频模型名（无对话文本能力）。
fn is_pure_media_id(model_id: &str) -> bool {
    let bare = bare_model_lower(model_id);
    bare.starts_with("imagen")
        || bare.starts_with("gpt-image")
        || bare.starts_with("dall-e")
        || bare.starts_with("flux")
        || bare.contains("seedream")
        || bare.starts_with("ideogram")
        || bare.starts_with("recraft")
        || bare.starts_with("jimeng")
        || bare.starts_with("kolors")
        || bare.starts_with("qwen-image")
        || bare.starts_with("hidream")
        || bare.starts_with("cogview")
        || bare.starts_with("grok-2-image")
        || bare.starts_with("grok-imagine")
        || bare.starts_with("veo")
        || bare.starts_with("sora")
        || bare.starts_with("wan-")
        || bare.starts_with("wan2")
        || bare.contains("happywan")
        || bare.starts_with("kling")
        || bare.contains("seedance")
        || bare.starts_with("vidu")
        || bare.starts_with("hailuo")
        || bare.starts_with("minimax-video")
        || bare.starts_with("magi-")
        || bare.starts_with("runway")
        || bare.starts_with("luma-")
        || bare.starts_with("cogvideo")
}

/// 判断媒体模型是否同时支持文本对话输出（如 `google/gemini-nano-banana-3`、`google/gemini-3-pro-image`）。
pub fn resolve_output_modalities(
    model_id: &str,
    obj: &Map<String, Value>,
    explicit_apis: Option<&[String]>,
    media_kind: Option<MediaKind>,
    has_passthrough: bool,
) -> (bool, bool, bool) {
    let raw_mods = raw_output_modalities(obj);
    let mut text = raw_mods.is_some_and(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("text"))
    });
    let mut image = raw_mods.is_some_and(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("image"))
    });
    let mut video = raw_mods.is_some_and(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("video"))
    });

    if let Some(kind) = media_kind {
        match kind {
            MediaKind::Image => {
                image = true;
                // 若上游未给 output_modalities，Gemini 多模态生图模型（含 nano-banana）按 ["text", "image"] 处理
                if raw_mods.is_none_or(Vec::is_empty) && !is_pure_media_id(model_id) {
                    let has_only_media_api = explicit_apis.is_some_and(|apis| {
                        !apis.is_empty()
                            && apis
                                .iter()
                                .all(|a| token_matches_image(a) || token_matches_video(a))
                    });
                    if !has_only_media_api {
                        text = true;
                    }
                }
            }
            MediaKind::Video => {
                video = true;
            }
        }
    } else if raw_mods.is_none_or(Vec::is_empty) && !has_passthrough {
        text = true;
    }

    (text, image, video)
}

/// 把归一化的输出模态同时写入顶层 `output_modalities` 与 `capabilities.{output_modalities, output}`。
pub fn write_output_modalities(
    merged: &mut Map<String, Value>,
    caps: &mut Map<String, Value>,
    text_output: bool,
    image_output: bool,
    video_output: bool,
) {
    let mut mods: Vec<String> = Vec::new();
    if let Some(arr) = raw_output_modalities(merged) {
        for item in arr.iter().filter_map(Value::as_str) {
            let norm = item.trim().to_ascii_lowercase();
            if !norm.is_empty() && !mods.contains(&norm) {
                mods.push(norm);
            }
        }
    }
    if text_output && !mods.iter().any(|m| m == "text") {
        mods.push("text".to_string());
    }
    if image_output && !mods.iter().any(|m| m == "image") {
        mods.push("image".to_string());
    }
    if video_output && !mods.iter().any(|m| m == "video") {
        mods.push("video".to_string());
    }
    if !mods.is_empty() {
        merged.insert("output_modalities".into(), json!(mods));
        caps.insert("output_modalities".into(), json!(mods));
    }
    caps.insert(
        "output".into(),
        json!({"text": text_output, "image": image_output, "video": video_output}),
    );
}

/// 提取 Vertex `(publisher, name)`；如传入裸模型名则默认归到 `google`。
fn vertex_publisher_and_model(model: &str) -> Result<(String, String), PluginError> {
    let trimmed = model.trim().trim_start_matches("models/");
    if trimmed.is_empty() {
        return Err(PluginError::invalid_input("生图请求缺少 model 参数"));
    }
    let (publisher, name) = match trimmed.split_once('/') {
        Some((p, n)) => (p.trim(), n.trim()),
        None => ("google", trimmed),
    };
    let valid = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid(publisher) || !valid(name) {
        return Err(PluginError::invalid_input(format!(
            "ZenMux Vertex 生图模型名不合法：`{model}`"
        )));
    }
    Ok((publisher.to_string(), name.to_string()))
}

/// 将 OpenAI `/v1/images/generations` 或 `/v1/images/edits` 请求转换为指定域名 ZenMux Vertex `:generateContent`。
pub fn build_vertex_gemini_image_request_for(
    host: &str,
    req: &Value,
    _is_edit: bool,
) -> Result<(String, Value), PluginError> {
    let raw_model = req.get("model").and_then(Value::as_str).unwrap_or_default();
    let (publisher, name) = vertex_publisher_and_model(raw_model)?;
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("生图请求缺少非空 prompt"))?;

    let refs = collect_image_urls(req);
    let size = req
        .get("aspect_ratio")
        .or_else(|| req.get("size"))
        .and_then(Value::as_str);
    let resolution = req
        .get("image_size")
        .or_else(|| req.get("resolution"))
        .and_then(Value::as_str);
    let body = build_gemini_generate_content_image_body(
        prompt,
        &refs,
        size,
        resolution,
        ["TEXT", "IMAGE"],
        Some("ZenMux Gemini 参考图仅支持 data:image/...;base64,... 或公网 https:// 图片地址"),
        false,
    )?;
    let gemini_base = gemini_base_for(host);
    let url = format!("{gemini_base}/publishers/{publisher}/models/{name}:generateContent");
    Ok((url, body))
}

/// 将 OpenAI `/v1/images/generations` 或 `/v1/images/edits` 请求转换为默认主域名 ZenMux Vertex `:generateContent`。
pub fn build_vertex_gemini_image_request(
    req: &Value,
    is_edit: bool,
) -> Result<(String, Value), PluginError> {
    build_vertex_gemini_image_request_for(PRIMARY_DOMAIN, req, is_edit)
}

/// 将 ZenMux Vertex `:generateContent` 响应转换为 OpenAI `/v1/images/generations` JSON。
pub fn translate_vertex_gemini_image_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, PluginError> {
    let data = extract_gemini_generate_content_images(upstream);
    if data.is_empty() {
        return Err(PluginError::internal(
            "ZenMux Gemini 生图响应未返回图像数据",
        ));
    }
    Ok(json!({
        "model": model.trim(),
        "data": data,
    }))
}
