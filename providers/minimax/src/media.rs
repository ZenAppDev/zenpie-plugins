//! MiniMax 规范媒体路由与生图（`image-01`）/ 海螺视频（`MiniMax-Hailuo-02` / `T2V-01` / `I2V-01`）请求响应转换（纯函数，原生可单测）。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::percent_encode;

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

/// MiniMax 生图上游地址。
pub fn image_generation_url(host: &str) -> String {
    format!("https://{host}/v1/image_generation")
}

/// MiniMax 视频任务提交上游地址。
pub fn video_generation_url(host: &str) -> String {
    format!("https://{host}/v1/video_generation")
}

/// MiniMax 视频任务轮询上游地址。
pub fn video_query_url(host: &str, task_id: &str) -> String {
    format!(
        "https://{host}/v1/query/video_generation?task_id={}",
        percent_encode(task_id)
    )
}

/// MiniMax 文件下载地址检索上游地址。
pub fn file_retrieve_url(host: &str, file_id: &str) -> String {
    format!(
        "https://{host}/v1/files/retrieve?file_id={}",
        percent_encode(file_id)
    )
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

fn size_to_aspect_ratio(size: &str) -> Option<&'static str> {
    let s = size.trim().to_ascii_lowercase();
    match s.as_str() {
        "1:1" => return Some("1:1"),
        "16:9" => return Some("16:9"),
        "9:16" => return Some("9:16"),
        "4:3" => return Some("4:3"),
        "3:4" => return Some("3:4"),
        "3:2" => return Some("3:2"),
        "2:3" => return Some("2:3"),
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
    } else if r >= 1.65 {
        Some("16:9")
    } else if r >= 1.42 {
        Some("3:2")
    } else if r > 1.0 {
        Some("4:3")
    } else if r <= 0.62 {
        Some("9:16")
    } else if r <= 0.70 {
        Some("2:3")
    } else {
        Some("3:4")
    }
}

fn infer_mime(b64: Option<&str>, url: Option<&str>) -> &'static str {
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
        let p = u.split('?').next().unwrap_or(u).to_ascii_lowercase();
        if p.ends_with(".png") {
            return "image/png";
        }
        if p.ends_with(".webp") {
            return "image/webp";
        }
    }
    "image/jpeg"
}

/// 构造 MiniMax `/v1/image_generation` 请求体。
pub fn build_minimax_image_request(req: &Value, is_edit: bool) -> Result<Value, PluginError> {
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("image-01");
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("生图请求缺少非空 prompt"))?;

    let rf = match req
        .get("response_format")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("url") => "url",
        _ => "base64",
    };

    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("prompt".into(), json!(prompt));
    out.insert("response_format".into(), json!(rf));
    if let Some(n) = req.get("n").and_then(Value::as_u64) {
        out.insert("n".into(), json!(n.clamp(1, 9)));
    }
    if let Some(ar) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(size_to_aspect_ratio)
    {
        out.insert("aspect_ratio".into(), json!(ar));
    }

    let refs = collect_image_urls(req);
    if (is_edit || !refs.is_empty()) && !refs.is_empty() {
        let subj: Vec<Value> = refs
            .into_iter()
            .map(|u| json!({"type": "character", "image_file": u}))
            .collect();
        out.insert("subject_reference".into(), Value::Array(subj));
    }

    Ok(Value::Object(out))
}

/// 规范化 MiniMax `/v1/image_generation` 响应为 OpenAI 兼容生图 JSON。
pub fn translate_minimax_image_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, PluginError> {
    if let Some(code) = upstream
        .pointer("/base_resp/status_code")
        .and_then(Value::as_i64)
        && code != 0
    {
        let msg = upstream
            .pointer("/base_resp/status_msg")
            .and_then(Value::as_str)
            .unwrap_or("MiniMax 生图失败");
        return Err(PluginError::internal(format!("MiniMax 错误 {code}：{msg}")));
    }

    let mut data = Vec::new();
    if let Some(b64_arr) = upstream
        .pointer("/data/image_base64")
        .and_then(Value::as_array)
    {
        for item in b64_arr {
            if let Some(b64) = item.as_str().filter(|s| !s.is_empty()) {
                data.push(json!({
                    "b64_json": b64,
                    "mime_type": infer_mime(Some(b64), None),
                }));
            }
        }
    }
    if let Some(url_arr) = upstream
        .pointer("/data/image_urls")
        .and_then(Value::as_array)
    {
        for item in url_arr {
            if let Some(url) = item.as_str().filter(|s| !s.is_empty()) {
                data.push(json!({
                    "url": url,
                    "mime_type": infer_mime(None, Some(url)),
                }));
            }
        }
    }
    if data.is_empty() {
        return Err(PluginError::internal("MiniMax 生图响应未返回图像数据"));
    }
    Ok(json!({
        "model": model,
        "data": data,
    }))
}

fn size_to_minimax_resolution(size: &str) -> Option<&'static str> {
    let s = size.trim().to_ascii_uppercase();
    if matches!(s.as_str(), "720P" | "768P" | "1080P") {
        return match s.as_str() {
            "1080P" => Some("1080P"),
            "768P" => Some("768P"),
            _ => Some("720P"),
        };
    }
    let (w_s, h_s) = s.split_once('X').or_else(|| s.split_once('*'))?;
    let w: u64 = w_s.trim().parse().ok()?;
    let h: u64 = h_s.trim().parse().ok()?;
    let max_dim = w.max(h);
    if max_dim >= 1920 {
        Some("1080P")
    } else if max_dim >= 1024 {
        Some("768P")
    } else {
        Some("720P")
    }
}

/// 构造 MiniMax `/v1/video_generation` 请求体。
pub fn build_minimax_video_request(req: &Value) -> Result<Value, PluginError> {
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MiniMax-Hailuo-02");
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
    if let Some(res) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(size_to_minimax_resolution)
    {
        out.insert("resolution".into(), json!(res));
    }
    if let Some(first_img) = collect_image_urls(req).into_iter().next() {
        out.insert("first_frame_image".into(), json!(first_img));
    }
    Ok(Value::Object(out))
}

/// 将 MiniMax 视频任务状态归一化为规范状态（`Queueing` → `queued`，`Preparing`/`Processing` → `in_progress`，`Success` → `completed`，`Fail` → `failed`）。
pub fn normalize_minimax_video_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "queueing" | "queued" | "pending" => "queued",
        "preparing" | "processing" | "running" | "in_progress" => "in_progress",
        "success" | "succeeded" | "completed" => "completed",
        "fail" | "failed" | "cancelled" | "canceled" => "failed",
        _ => "queued",
    }
}

/// 规范化 MiniMax `/v1/video_generation` 创建响应。
pub fn translate_minimax_video_create_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, PluginError> {
    if let Some(code) = upstream
        .pointer("/base_resp/status_code")
        .and_then(Value::as_i64)
        && code != 0
    {
        let msg = upstream
            .pointer("/base_resp/status_msg")
            .and_then(Value::as_str)
            .unwrap_or("MiniMax 视频创建失败");
        return Err(PluginError::internal(format!("MiniMax 错误 {code}：{msg}")));
    }
    let task_id = upstream
        .get("task_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::internal("MiniMax 视频创建响应缺少 task_id"))?;
    Ok(json!({
        "id": task_id,
        "status": "queued",
        "model": model,
    }))
}

/// 从 MiniMax `/v1/files/retrieve` 响应提取 `file.download_url`。
pub fn extract_minimax_download_url(file_resp: &Value) -> Option<String> {
    file_resp
        .pointer("/file/download_url")
        .or_else(|| file_resp.get("download_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 规范化 MiniMax `/v1/query/video_generation` 轮询响应（可合并 `files/retrieve` 拿到的 `download_url`）。
pub fn translate_minimax_video_status_response(
    fallback_id: &str,
    upstream: &Value,
    resolved_download_url: Option<&str>,
) -> Value {
    let id = upstream
        .get("task_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id);
    let status = upstream
        .get("status")
        .and_then(Value::as_str)
        .map(normalize_minimax_video_status)
        .unwrap_or("queued");

    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("status".into(), json!(status));
    if let Some(fid) = upstream
        .get("file_id")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .filter(|s| !s.trim().is_empty())
    {
        out.insert("file_id".into(), json!(fid));
    }
    if let Some(url) = resolved_download_url.filter(|s| !s.trim().is_empty()) {
        out.insert("video_url".into(), json!(url));
    }
    if status == "failed" {
        let msg = upstream
            .pointer("/base_resp/status_msg")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("MiniMax 视频生成失败");
        out.insert("error".into(), json!({"message": msg}));
    }
    Value::Object(out)
}
