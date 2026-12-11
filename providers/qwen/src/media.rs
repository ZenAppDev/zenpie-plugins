//! Alibaba Qwen / DashScope 规范媒体路由与 Wanx / Wan / Qwen-Image 请求响应转换（纯函数，原生可单测）。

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

/// DashScope 异步任务轮询地址（`GET /api/v1/tasks/{id}`）。
pub fn dashscope_task_url(spec: &ProviderSpec, task_id: &str) -> String {
    format!("https://{}/api/v1/tasks/{task_id}", spec.host)
}

/// 将 `1024x1024` 转为 DashScope 所需的 `1024*1024` 尺寸格式。
pub fn dashscope_size(size: &str) -> Option<String> {
    let trimmed = size.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((w, h)) = trimmed
        .split_once('x')
        .or_else(|| trimmed.split_once('X'))
        .or_else(|| trimmed.split_once('*'))
        && w.trim().parse::<u64>().is_ok()
        && h.trim().parse::<u64>().is_ok()
    {
        return Some(format!("{}*{}", w.trim(), h.trim()));
    }
    None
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

fn infer_mime_from_url(url: &str) -> &'static str {
    let path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".webp") {
        "image/webp"
    } else {
        "image/png"
    }
}

/// 构造 DashScope 生图 / 图像编辑上游请求。
///
/// 返回 `(upstream_url, request_body, is_async)`：
/// - `qwen-image*` 走同步 `multimodal-generation/generation`；
/// - `wanx*` / `wan*` 走异步 `text2image/image-synthesis`（编辑带图时走 `image2image/image-synthesis`）并携带 `X-DashScope-Async: enable`。
pub fn build_dashscope_image_request(
    spec: &ProviderSpec,
    req: &Value,
    is_edit: bool,
) -> Result<(String, Value, bool), PluginError> {
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("wanx2.1-t2i-turbo");
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("生图请求缺少非空 prompt"))?;
    let images = collect_image_urls(req);

    if model.to_ascii_lowercase().starts_with("qwen-image") {
        let mut content = Vec::new();
        for img in &images {
            content.push(json!({"image": img}));
        }
        content.push(json!({"text": prompt}));
        let mut params = Map::new();
        if let Some(sz) = req
            .get("size")
            .and_then(Value::as_str)
            .and_then(dashscope_size)
        {
            params.insert("size".into(), json!(sz));
        }
        if let Some(n) = req.get("n").and_then(Value::as_u64) {
            params.insert("n".into(), json!(n.clamp(1, 4)));
        }
        params.insert("watermark".into(), json!(false));
        let url = format!(
            "https://{}/api/v1/services/aigc/multimodal-generation/generation",
            spec.host
        );
        let body = json!({
            "model": model,
            "input": {"messages": [{"role": "user", "content": content}]},
            "parameters": Value::Object(params),
        });
        return Ok((url, body, false));
    }

    let mut input = Map::new();
    input.insert("prompt".into(), json!(prompt));
    let endpoint = if is_edit || !images.is_empty() {
        if let Some(first) = images.first() {
            input.insert("base_image_url".into(), json!(first));
            input.insert("images".into(), json!(images));
        }
        "/api/v1/services/aigc/image2image/image-synthesis"
    } else {
        "/api/v1/services/aigc/text2image/image-synthesis"
    };

    let mut params = Map::new();
    if let Some(sz) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(dashscope_size)
    {
        params.insert("size".into(), json!(sz));
    }
    if let Some(n) = req.get("n").and_then(Value::as_u64) {
        params.insert("n".into(), json!(n.clamp(1, 4)));
    }
    let url = format!("https://{}{endpoint}", spec.host);
    let body = json!({
        "model": model,
        "input": Value::Object(input),
        "parameters": Value::Object(params),
    });
    Ok((url, body, true))
}

/// 从 DashScope 生图或任务查询响应提取 OpenAI 兼容生图 JSON。
pub fn translate_dashscope_image_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, PluginError> {
    let mut data = Vec::new();
    if let Some(results) = upstream
        .pointer("/output/results")
        .and_then(Value::as_array)
    {
        for item in results {
            if let Some(url) = item
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut entry = json!({
                    "url": url,
                    "mime_type": infer_mime_from_url(url),
                });
                if let Some(rp) = item
                    .get("actual_prompt")
                    .or_else(|| item.get("revised_prompt"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    entry["revised_prompt"] = json!(rp);
                }
                data.push(entry);
            }
        }
    }
    if data.is_empty()
        && let Some(choices) = upstream
            .pointer("/output/choices")
            .and_then(Value::as_array)
    {
        for choice in choices {
            let Some(parts) = choice.pointer("/message/content").and_then(Value::as_array) else {
                continue;
            };
            for part in parts {
                if let Some(url) = part
                    .get("image")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    data.push(json!({
                        "url": url,
                        "mime_type": infer_mime_from_url(url),
                    }));
                }
            }
        }
    }
    if data.is_empty() {
        let msg = upstream
            .pointer("/output/message")
            .or_else(|| upstream.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("DashScope 生图响应未返回图像结果");
        return Err(PluginError::internal(msg));
    }
    Ok(json!({
        "model": model,
        "data": data,
    }))
}

/// 构造 DashScope 视频生成提交请求（`POST /api/v1/services/aigc/video-generation/video-synthesis`）。
pub fn build_dashscope_video_request(
    spec: &ProviderSpec,
    req: &Value,
) -> Result<(String, Value), PluginError> {
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("wan2.1-t2v-turbo");
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("视频生成请求缺少非空 prompt"))?;

    let mut input = Map::new();
    input.insert("prompt".into(), json!(prompt));
    if let Some(first_img) = collect_image_urls(req).into_iter().next() {
        input.insert("img_url".into(), json!(first_img));
    }

    let mut params = Map::new();
    if let Some(sz) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(dashscope_size)
    {
        params.insert("size".into(), json!(sz));
    }
    if let Some(secs) = req.get("seconds").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    }) {
        params.insert("duration".into(), json!(secs));
    }

    let url = format!(
        "https://{}/api/v1/services/aigc/video-generation/video-synthesis",
        spec.host
    );
    let body = json!({
        "model": model,
        "input": Value::Object(input),
        "parameters": Value::Object(params),
    });
    Ok((url, body))
}

/// 将 DashScope `task_status` 归一化为 OpenAI Videos 规范状态。
pub fn normalize_dashscope_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_uppercase().as_str() {
        "PENDING" => "queued",
        "RUNNING" => "in_progress",
        "SUCCEEDED" => "completed",
        "FAILED" | "CANCELED" | "CANCELLED" | "UNKNOWN" => "failed",
        _ => "queued",
    }
}

/// 规范化 DashScope 视频创建响应为 OpenAI Videos 兼容 JSON。
pub fn translate_dashscope_video_create_response(
    fallback_model: &str,
    upstream: &Value,
) -> Result<Value, PluginError> {
    let id = upstream
        .pointer("/output/task_id")
        .or_else(|| upstream.get("task_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::internal("DashScope 视频创建响应缺少 output.task_id"))?;
    let status = upstream
        .pointer("/output/task_status")
        .and_then(Value::as_str)
        .map(normalize_dashscope_status)
        .unwrap_or("queued");
    Ok(json!({
        "id": id,
        "status": status,
        "model": fallback_model,
    }))
}

/// 规范化 DashScope 任务查询响应（`GET /api/v1/tasks/{id}`）为 OpenAI Videos 兼容 JSON。
pub fn translate_dashscope_task_status_response(fallback_id: &str, upstream: &Value) -> Value {
    let id = upstream
        .pointer("/output/task_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id);
    let status = upstream
        .pointer("/output/task_status")
        .and_then(Value::as_str)
        .map(normalize_dashscope_status)
        .unwrap_or("queued");

    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("status".into(), json!(status));
    if let Some(dur) = upstream
        .pointer("/usage/video_duration")
        .and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(|s| s.trim().to_string()))
        })
        .filter(|s| !s.is_empty())
    {
        out.insert("seconds".into(), json!(dur));
    }
    let video_url = upstream
        .pointer("/output/video_url")
        .or_else(|| upstream.pointer("/output/results/0/url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(u) = video_url {
        out.insert("video_url".into(), json!(u));
    }
    if status == "failed" {
        let msg = upstream
            .pointer("/output/message")
            .or_else(|| upstream.get("message"))
            .or_else(|| upstream.pointer("/output/code"))
            .and_then(Value::as_str)
            .unwrap_or("DashScope 视频生成失败");
        out.insert("error".into(), json!({"message": msg}));
    }
    Value::Object(out)
}
