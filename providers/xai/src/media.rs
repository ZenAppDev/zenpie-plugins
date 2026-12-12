//! xAI Grok Imagine 规范媒体路由与生图 / 视频请求响应转换（纯函数，原生可单测）。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
pub use zenpie_plugins_kit::media::{MediaRoute, parse_media_route};
use zenpie_plugins_kit::media::{
    collect_image_urls, infer_image_mime as infer_mime, size_to_aspect_ratio,
};

/// Grok Imagine 生图上游地址。
pub const IMAGES_URL: &str = "https://api.x.ai/v1/images/generations";
/// Grok Imagine 图像编辑上游地址。
pub const IMAGE_EDITS_URL: &str = "https://api.x.ai/v1/images/edits";
/// Grok Imagine 视频创建上游地址。
pub const VIDEO_GENERATIONS_URL: &str = "https://api.x.ai/v1/videos/generations";

/// 视频轮询上游地址（`GET https://api.x.ai/v1/videos/{id}`）。
pub fn video_status_url(id: &str) -> String {
    format!("https://api.x.ai/v1/videos/{id}")
}

/// 构造 xAI Grok Imagine 生图 / 编辑请求体。
pub fn build_xai_image_request(req: &Value, is_edit: bool) -> Result<Value, PluginError> {
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("grok-imagine-image");
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("生图请求缺少非空 prompt"))?;

    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("prompt".into(), json!(prompt));
    if let Some(n) = req.get("n").and_then(Value::as_u64) {
        out.insert("n".into(), json!(n.clamp(1, 10)));
    }
    let rf = req
        .get("response_format")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("b64_json");
    out.insert("response_format".into(), json!(rf));
    if let Some(ar) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(size_to_aspect_ratio)
    {
        out.insert("aspect_ratio".into(), json!(ar));
    }
    if let Some(res) = req
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
    {
        out.insert("resolution".into(), json!(res));
    }
    let imgs = collect_image_urls(req);
    if is_edit || !imgs.is_empty() {
        if let Some(first) = imgs.first() {
            out.insert("image".into(), json!({"url": first}));
        }
        if imgs.len() > 1 {
            out.insert("image_urls".into(), json!(imgs));
        }
    }
    Ok(Value::Object(out))
}

/// 规范化 xAI 生图响应为 OpenAI 兼容 JSON。
pub fn translate_xai_image_response(fallback_model: &str, upstream: &Value) -> Value {
    let model = upstream
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_model);
    let mut data = Vec::new();
    if let Some(items) = upstream.get("data").and_then(Value::as_array) {
        for item in items {
            let b64 = item
                .get("b64_json")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let url = item
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            if b64.is_none() && url.is_none() {
                continue;
            }
            let mut entry = Map::new();
            if let Some(b) = b64 {
                entry.insert("b64_json".into(), json!(b));
            }
            if let Some(u) = url {
                entry.insert("url".into(), json!(u));
            }
            let mime = item
                .get("mime_type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| infer_mime(b64, url));
            entry.insert("mime_type".into(), json!(mime));
            if let Some(rp) = item
                .get("revised_prompt")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                entry.insert("revised_prompt".into(), json!(rp));
            }
            data.push(Value::Object(entry));
        }
    }
    json!({
        "model": model,
        "data": data,
    })
}

/// 构造 xAI Grok Imagine 视频生成请求体（`POST /v1/videos/generations`）。
pub fn build_xai_video_request(req: &Value) -> Result<Value, PluginError> {
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("grok-imagine-video");
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("视频生成请求缺少非空 prompt"))?;

    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("prompt".into(), json!(prompt));
    if let Some(secs) = req.get("seconds").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    }) {
        out.insert("duration".into(), json!(secs));
    }
    if let Some(ar) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(size_to_aspect_ratio)
    {
        out.insert("aspect_ratio".into(), json!(ar));
    }
    if let Some(first_img) = collect_image_urls(req).into_iter().next() {
        out.insert("image".into(), json!({"url": first_img}));
    }
    Ok(Value::Object(out))
}

/// 将 xAI 视频任务状态归一化为规范状态。
pub fn normalize_xai_video_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pending" | "queued" => "queued",
        "in_progress" | "processing" | "running" => "in_progress",
        "done" | "completed" | "succeeded" | "success" => "completed",
        "failed" | "expired" | "error" | "cancelled" | "canceled" => "failed",
        _ => "in_progress",
    }
}

/// 规范化 xAI `/v1/videos/generations` 创建响应。
pub fn translate_xai_video_create_response(
    fallback_model: &str,
    upstream: &Value,
) -> Result<Value, PluginError> {
    let id = upstream
        .get("request_id")
        .or_else(|| upstream.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::internal("xAI 视频创建响应缺少 request_id"))?;
    let status = upstream
        .get("status")
        .and_then(Value::as_str)
        .map(normalize_xai_video_status)
        .unwrap_or("queued");
    Ok(json!({
        "id": id,
        "status": status,
        "model": fallback_model,
    }))
}

/// 规范化 xAI `GET /v1/videos/{id}` 轮询响应。
pub fn translate_xai_video_status_response(fallback_id: &str, upstream: &Value) -> Value {
    let id = upstream
        .get("request_id")
        .or_else(|| upstream.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id);
    let video_url = upstream
        .pointer("/video/url")
        .or_else(|| upstream.get("video_url"))
        .or_else(|| upstream.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let status = upstream
        .get("status")
        .and_then(Value::as_str)
        .map(normalize_xai_video_status)
        .unwrap_or_else(|| {
            if video_url.is_some() {
                "completed"
            } else {
                "in_progress"
            }
        });

    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("status".into(), json!(status));
    if let Some(model) = upstream
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.insert("model".into(), json!(model));
    }
    if let Some(dur) = upstream
        .pointer("/video/duration")
        .or_else(|| upstream.get("duration"))
        .and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(|s| s.trim().to_string()))
        })
        .filter(|s| !s.is_empty())
    {
        out.insert("seconds".into(), json!(dur));
    }
    if let Some(u) = video_url {
        out.insert("video_url".into(), json!(u));
    }
    if let Some(err) = upstream.get("error").filter(|v| !v.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .unwrap_or("xAI 视频生成失败");
        out.insert("error".into(), json!({"message": msg}));
    } else if status == "failed" {
        out.insert("error".into(), json!({"message": "xAI 视频生成失败"}));
    }
    Value::Object(out)
}
