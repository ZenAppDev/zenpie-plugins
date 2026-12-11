//! Volcengine Ark 规范媒体路由与生图（Seedream）/ 视频（Seedance）请求响应转换（纯函数，原生可单测）。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::ProviderSpec;

/// 已解析的规范媒体路由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaRoute {
    /// `POST /v1/images/generations`
    ImageGenerations,
    /// `POST /v1/images/edits`
    ImageEdits,
    /// `POST /v1/videos`
    VideoCreate,
    /// `GET /v1/videos/{id}`
    VideoStatus(String),
    /// `GET /v1/videos/{id}/content`
    VideoContent(String),
}

fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains("..")
        && !id.contains('#')
        && !id.contains('?')
        && !id.bytes().any(|b| b <= 0x20 || b == 0x7f)
}

/// 解析规范媒体方法与路径；非媒体路径返回 `None`。
pub fn parse_media_route(method: &str, gateway_path: &str) -> Option<MediaRoute> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    if method.eq_ignore_ascii_case("POST") {
        return match gateway_path {
            "/v1/images/generations" => Some(MediaRoute::ImageGenerations),
            "/v1/images/edits" => Some(MediaRoute::ImageEdits),
            "/v1/videos" => Some(MediaRoute::VideoCreate),
            _ => None,
        };
    }
    if method.eq_ignore_ascii_case("GET")
        && let Some(rest) = gateway_path.strip_prefix("/v1/videos/")
    {
        if let Some(id) = rest.strip_suffix("/content") {
            return valid_task_id(id).then(|| MediaRoute::VideoContent(id.to_string()));
        }
        return valid_task_id(rest).then(|| MediaRoute::VideoStatus(rest.to_string()));
    }
    None
}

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

fn collect_image_urls(req: &Value) -> Vec<String> {
    let mut urls = Vec::new();
    for key in ["images", "reference_images"] {
        if let Some(arr) = req.get(key).and_then(Value::as_array) {
            for item in arr {
                let u = item
                    .as_str()
                    .or_else(|| item.get("image_url").and_then(Value::as_str))
                    .or_else(|| item.pointer("/image_url/url").and_then(Value::as_str))
                    .or_else(|| item.get("url").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(u) = u
                    && !urls.iter().any(|x| x == u)
                {
                    urls.push(u.to_string());
                }
            }
        }
    }
    if let Some(u) = req
        .pointer("/input_reference/image_url")
        .and_then(Value::as_str)
        .or_else(|| req.get("image").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !urls.iter().any(|x| x == u)
    {
        urls.insert(0, u.to_string());
    }
    urls
}

fn infer_mime_type(b64: Option<&str>, url: Option<&str>) -> &'static str {
    if let Some(b) = b64 {
        if b.starts_with("iVBOR") {
            return "image/png";
        }
        if b.starts_with("UklGR") {
            return "image/webp";
        }
        if b.starts_with("/9j/") {
            return "image/jpeg";
        }
    }
    if let Some(u) = url {
        let path = u.split('?').next().unwrap_or(u).to_ascii_lowercase();
        if path.ends_with(".jpg") || path.ends_with(".jpeg") {
            return "image/jpeg";
        }
        if path.ends_with(".webp") {
            return "image/webp";
        }
    }
    "image/png"
}

fn size_to_ratio(size: &str) -> Option<&'static str> {
    let s = size.trim().to_ascii_lowercase();
    match s.as_str() {
        "1:1" => return Some("1:1"),
        "16:9" => return Some("16:9"),
        "9:16" => return Some("9:16"),
        "4:3" => return Some("4:3"),
        "3:4" => return Some("3:4"),
        "21:9" => return Some("21:9"),
        _ => {}
    }
    let (w_s, h_s) = s.split_once('x').or_else(|| s.split_once('*'))?;
    let w: u64 = w_s.trim().parse().ok()?;
    let h: u64 = h_s.trim().parse().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    if w == h {
        return Some("1:1");
    }
    let r = w as f64 / h as f64;
    if r >= 2.0 {
        Some("21:9")
    } else if r >= 1.5 {
        Some("16:9")
    } else if r > 1.0 {
        Some("4:3")
    } else if r <= 0.65 {
        Some("9:16")
    } else {
        Some("3:4")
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
            let mut out_item = Map::new();
            if let Some(b) = b64 {
                out_item.insert("b64_json".into(), json!(b));
            }
            if let Some(u) = url {
                out_item.insert("url".into(), json!(u));
            }
            let mime = item
                .get("mime_type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| infer_mime_type(b64, url));
            out_item.insert("mime_type".into(), json!(mime));
            if let Some(rp) = item
                .get("revised_prompt")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                out_item.insert("revised_prompt".into(), json!(rp));
            }
            data.push(Value::Object(out_item));
        }
    }
    json!({
        "model": model,
        "data": data,
    })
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
        .and_then(size_to_ratio)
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
