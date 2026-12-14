//! Volcengine Ark 规范媒体路由与生图（Seedream）/ 视频（Seedance）请求响应转换（纯函数，原生可单测）。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
pub use zenpie_plugins_kit::media::{MediaRoute, parse_media_route};
use zenpie_plugins_kit::media::{
    collect_image_urls, size_to_aspect_ratio, translate_openai_image_response,
};

use crate::ProviderSpec;

/// 媒体路由对应的 Volcengine Ark 上游地址。
pub fn media_upstream_url(spec: &ProviderSpec, route: &MediaRoute) -> String {
    match route {
        MediaRoute::ImageGenerations | MediaRoute::ImageEdits => {
            format!("{}/images/generations", spec.openai_base)
        }
        MediaRoute::VideoCreate => format!("{}/contents/generations/tasks", spec.openai_base),
        MediaRoute::VideoStatus(id) | MediaRoute::VideoContent(id) => {
            format!("{}/contents/generations/tasks/{id}", spec.openai_base)
        }
    }
}

/// 构造 Volcengine Ark 生图 / 图生图（`/images/generations`）请求体。
pub fn build_ark_image_request(req: &Value, is_edit: bool) -> Result<Value, PluginError> {
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("doubao-seedream-5-0-260128");
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("生图请求缺少非空 prompt"))?;

    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("prompt".into(), json!(prompt));
    if let Some(size) = req
        .get("size")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert("size".into(), json!(size));
    } else if let Some(res) = req
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
    {
        out.insert("size".into(), json!(res));
    }
    let rf = req
        .get("response_format")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("b64_json");
    out.insert("response_format".into(), json!(rf));
    out.insert("watermark".into(), json!(false));

    if let Some(n) = req.get("n").and_then(Value::as_u64)
        && n > 1
    {
        out.insert("sequential_image_generation".into(), json!("auto"));
        out.insert(
            "sequential_image_generation_options".into(),
            json!({"max_images": n.clamp(1, 4)}),
        );
    }

    let images = collect_image_urls(req);
    if is_edit || !images.is_empty() {
        if images.is_empty() {
            return Err(PluginError::invalid_input(
                "图像编辑请求缺少 images 参考图列表",
            ));
        }
        out.insert("image".into(), json!(images));
    }

    Ok(Value::Object(out))
}

/// 规范化 Ark `/images/generations` 响应为 OpenAI 兼容生图 JSON。
pub fn translate_ark_image_response(fallback_model: &str, upstream: &Value) -> Value {
    let model = upstream
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_model);
    translate_openai_image_response(model, upstream, "")
        .unwrap_or_else(|_| json!({ "model": model, "data": [] }))
}

/// 构造 Volcengine Ark Seedance 视频任务创建请求体（`POST /contents/generations/tasks`）。
pub fn build_ark_video_request(req: &Value) -> Result<Value, PluginError> {
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("doubao-seedance-1-0-pro-250528");
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("视频生成请求缺少非空 prompt"))?;

    let mut content = vec![json!({"type": "text", "text": prompt})];
    for url in collect_image_urls(req) {
        content.push(json!({
            "type": "image_url",
            "image_url": {"url": url},
        }));
    }

    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("content".into(), Value::Array(content));
    if let Some(secs) = req.get("seconds").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    }) {
        out.insert("duration".into(), json!(secs));
    }
    if let Some(ratio) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(size_to_aspect_ratio)
    {
        out.insert("ratio".into(), json!(ratio));
    }
    Ok(Value::Object(out))
}

/// 将 Ark 任务状态归一化为规范视频状态（`queued`/`running` → `in_progress`，`succeeded` → `completed`，`failed` → `failed`）。
pub fn normalize_ark_video_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "queued" | "running" | "in_progress" | "processing" => "in_progress",
        "succeeded" | "completed" | "success" => "completed",
        "failed" | "cancelled" | "canceled" | "expired" => "failed",
        _ => "queued",
    }
}

/// 规范化 Ark 视频任务创建响应为 OpenAI Videos 兼容 JSON。
pub fn translate_ark_video_create_response(
    fallback_model: &str,
    upstream: &Value,
) -> Result<Value, PluginError> {
    let id = upstream
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::internal("Volcengine Ark 视频创建响应缺少任务 id"))?;
    let status = upstream
        .get("status")
        .and_then(Value::as_str)
        .map(normalize_ark_video_status)
        .unwrap_or("queued");
    let model = upstream
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_model);
    Ok(json!({
        "id": id,
        "status": status,
        "model": model,
    }))
}

/// 规范化 Ark 视频任务轮询响应（`GET /contents/generations/tasks/{id}`）。
pub fn translate_ark_video_status_response(fallback_id: &str, upstream: &Value) -> Value {
    let id = upstream
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id);
    let status = upstream
        .get("status")
        .and_then(Value::as_str)
        .map(normalize_ark_video_status)
        .unwrap_or("in_progress");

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
    if let Some(dur) = upstream.get("duration").and_then(|v| {
        v.as_u64()
            .map(|n| n.to_string())
            .or_else(|| v.as_str().map(|s| s.trim().to_string()))
    }) && !dur.is_empty()
    {
        out.insert("seconds".into(), json!(dur));
    }
    let video_url = upstream
        .pointer("/content/video_url")
        .or_else(|| upstream.pointer("/content/0/video_url"))
        .or_else(|| upstream.get("video_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(u) = video_url {
        out.insert("video_url".into(), json!(u));
    }
    if let Some(err) = upstream.get("error").filter(|v| !v.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .unwrap_or("Volcengine Ark 视频生成失败");
        out.insert("error".into(), json!({"message": msg}));
    }
    Value::Object(out)
}
