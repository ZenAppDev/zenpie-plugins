//! `provider-std` 规范媒体路径解析与 Google Gemini Imagen / Veo 请求响应转换（纯函数，原生可单测）。
//!
//! 规范媒体路径：
//! - `POST /v1/images/generations`
//! - `POST /v1/images/edits`
//! - `POST /v1/videos`
//! - `GET /v1/videos/{id}`
//! - `GET /v1/videos/{id}/content`
//!
//! OpenAI 兼容实例直接零拷贝转发上述规范路径；Google Gemini 实例按 Imagen (`:predict`)、
//! Gemini 多模态生图 (`:generateContent`) 与 Veo (`:predictLongRunning` / `GET /v1beta/{op}`) 转换。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::join_url;

use crate::Instance;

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

/// 判断给定 HTTP 方法是否允许访问指定网关路径。
///
/// - `GET /v1/videos/{id}` 与 `GET /v1/videos/{id}/content` 仅允许 `GET`；
/// - `POST /v1/images/*`、`/v1/videos` 及对话/透传接口允许 `POST`（非媒体路径兼容原有直通语义）。
pub fn is_allowed_inference_method(method: &str, gateway_path: &str) -> bool {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path.starts_with("/v1/videos/") {
        return method.eq_ignore_ascii_case("GET");
    }
    if matches!(
        path,
        "/v1/images/generations" | "/v1/images/edits" | "/v1/videos"
    ) {
        return method.eq_ignore_ascii_case("POST");
    }
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 简单 RFC 3986 百分号解码（用于解析 URL 编码的 Veo operation 名称）。
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn valid_video_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('/')
        && !id.ends_with('/')
        && !id.contains("..")
        && !id.contains('#')
        && !id.contains('?')
        && !id.bytes().any(|b| b <= 0x20 || b == 0x7f)
}

/// 解析规范媒体方法与路径；非媒体路径返回 `None`。
pub fn parse_media_route(method: &str, gateway_path: &str) -> Option<MediaRoute> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if method.eq_ignore_ascii_case("POST") {
        return match path {
            "/v1/images/generations" => Some(MediaRoute::ImageGenerations),
            "/v1/images/edits" => Some(MediaRoute::ImageEdits),
            "/v1/videos" => Some(MediaRoute::VideoCreate),
            _ => None,
        };
    }
    if method.eq_ignore_ascii_case("GET")
        && let Some(rest) = path.strip_prefix("/v1/videos/")
    {
        if let Some(raw_id) = rest.strip_suffix("/content") {
            let decoded = percent_decode(raw_id);
            return valid_video_id(&decoded).then_some(MediaRoute::VideoContent(decoded));
        }
        let decoded = percent_decode(rest);
        return valid_video_id(&decoded).then_some(MediaRoute::VideoStatus(decoded));
    }
    None
}

/// 取 Gemini 原生根地址（剥离尾部的 `/v1beta/openai`、`/v1beta` 或 `/v1`）。
pub fn gemini_api_root(base_url: &str) -> &str {
    let trimmed = base_url.trim_end_matches('/');
    trimmed
        .strip_suffix("/v1beta/openai")
        .or_else(|| trimmed.strip_suffix("/v1beta"))
        .or_else(|| trimmed.strip_suffix("/v1"))
        .unwrap_or(trimmed)
}

/// 将 `1024x1024` / `1280x720` / `16:9` 尺寸规范化为常见宽高比字符串。
pub fn size_to_aspect_ratio(size: &str) -> Option<&'static str> {
    let s = size.trim().to_ascii_lowercase();
    match s.as_str() {
        "1:1" => return Some("1:1"),
        "16:9" => return Some("16:9"),
        "9:16" => return Some("9:16"),
        "4:3" => return Some("4:3"),
        "3:4" => return Some("3:4"),
        "3:2" => return Some("3:2"),
        "2:3" => return Some("2:3"),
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
    let ratio = w as f64 / h as f64;
    if ratio >= 1.65 {
        Some("16:9")
    } else if ratio >= 1.42 {
        Some("3:2")
    } else if ratio > 1.0 {
        Some("4:3")
    } else if ratio <= 0.62 {
        Some("9:16")
    } else if ratio <= 0.70 {
        Some("2:3")
    } else {
        Some("3:4")
    }
}

/// 解析 `data:<mime>;base64,<payload>` 返回 `(mime_type, base64_data)`。
pub fn parse_data_url(raw: &str) -> Option<(&str, &str)> {
    let rest = raw.trim().strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?.trim();
    if mime.is_empty() || data.trim().is_empty() {
        return None;
    }
    Some((mime, data.trim()))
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

/// 构造 Gemini Imagen (`:predict`) 或 Gemini 多模态生图 (`:generateContent`) 上游请求。
///
/// 返回 `(upstream_url, request_body, is_generate_content)`。
pub fn build_gemini_image_request(
    inst: &Instance,
    req: &Value,
    is_edit: bool,
) -> Result<(String, Value, bool), PluginError> {
    let raw_model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("imagen-3.0-generate-002");
    let model = raw_model.strip_prefix("models/").unwrap_or(raw_model);
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("生图请求缺少非空 prompt"))?;
    let root = gemini_api_root(&inst.base_url);
    let ref_urls = collect_image_urls(req);

    if model.to_ascii_lowercase().starts_with("gemini-") {
        let mut parts = vec![json!({"text": prompt})];
        for url in &ref_urls {
            if let Some((mime, b64)) = parse_data_url(url) {
                parts.push(json!({"inlineData": {"mimeType": mime, "data": b64}}));
            }
        }
        let mut gen_cfg = Map::new();
        gen_cfg.insert("responseModalities".into(), json!(["IMAGE", "TEXT"]));
        if let Some(ratio) = req
            .get("size")
            .and_then(Value::as_str)
            .and_then(size_to_aspect_ratio)
        {
            gen_cfg.insert("imageConfig".into(), json!({"aspectRatio": ratio}));
        }
        let url = join_url(root, &format!("/v1beta/models/{model}:generateContent"));
        let body = json!({
            "contents": [{"role": "user", "parts": parts}],
            "generationConfig": Value::Object(gen_cfg),
        });
        return Ok((url, body, true));
    }

    let mut instance_obj = Map::new();
    instance_obj.insert("prompt".into(), json!(prompt));
    if (is_edit || !ref_urls.is_empty())
        && let Some(first) = ref_urls.first()
        && let Some((mime, b64)) = parse_data_url(first)
    {
        instance_obj.insert(
            "image".into(),
            json!({"bytesBase64Encoded": b64, "mimeType": mime}),
        );
    }

    let n = req
        .get("n")
        .and_then(Value::as_u64)
        .map_or(1, |v| v.clamp(1, 4));
    let mut params = Map::new();
    params.insert("sampleCount".into(), json!(n));
    if let Some(ratio) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(size_to_aspect_ratio)
    {
        params.insert("aspectRatio".into(), json!(ratio));
    }
    if let Some(res) = req
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| matches!(*s, "1K" | "2K"))
    {
        params.insert("imageSize".into(), json!(res));
    }

    let url = join_url(root, &format!("/v1beta/models/{model}:predict"));
    let body = json!({
        "instances": [Value::Object(instance_obj)],
        "parameters": Value::Object(params),
    });
    Ok((url, body, false))
}

/// 将 Gemini Imagen (`:predict`) 或 `:generateContent` 响应转换为 OpenAI 兼容生图 JSON。
pub fn translate_gemini_image_response(
    model: &str,
    upstream: &Value,
    is_generate_content: bool,
) -> Result<Value, PluginError> {
    let mut data = Vec::new();
    if is_generate_content {
        if let Some(cands) = upstream.get("candidates").and_then(Value::as_array) {
            for cand in cands {
                let mut revised: Option<String> = None;
                let Some(parts) = cand.pointer("/content/parts").and_then(Value::as_array) else {
                    continue;
                };
                for part in parts {
                    if let Some(t) = part
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        revised = Some(t.to_string());
                    }
                    let inline = part.get("inlineData").or_else(|| part.get("inline_data"));
                    if let Some(inl) = inline
                        && let Some(b64) = inl
                            .get("data")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        let mime = inl
                            .get("mimeType")
                            .or_else(|| inl.get("mime_type"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("image/png");
                        let mut item = json!({"b64_json": b64, "mime_type": mime});
                        if let Some(ref r) = revised {
                            item["revised_prompt"] = json!(r);
                        }
                        data.push(item);
                    }
                }
            }
        }
    } else if let Some(preds) = upstream.get("predictions").and_then(Value::as_array) {
        for pred in preds {
            let Some(b64) = pred
                .get("bytesBase64Encoded")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mime = pred
                .get("mimeType")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("image/png");
            let mut item = json!({"b64_json": b64, "mime_type": mime});
            if let Some(rp) = pred
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                item["revised_prompt"] = json!(rp);
            }
            data.push(item);
        }
    }
    if data.is_empty() {
        return Err(PluginError::internal("Gemini 生图响应未返回图像数据"));
    }
    Ok(json!({
        "model": model.strip_prefix("models/").unwrap_or(model),
        "data": data,
    }))
}

/// 构造 Gemini Veo 视频任务提交请求（`:predictLongRunning`）。
pub fn build_gemini_veo_create_request(
    inst: &Instance,
    req: &Value,
) -> Result<(String, Value), PluginError> {
    let raw_model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("veo-2.0-generate-001");
    let model = raw_model.strip_prefix("models/").unwrap_or(raw_model);
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("视频生成请求缺少非空 prompt"))?;

    let mut instance_obj = Map::new();
    instance_obj.insert("prompt".into(), json!(prompt));
    let refs = collect_image_urls(req);
    if let Some(first) = refs.first()
        && let Some((mime, b64)) = parse_data_url(first)
    {
        instance_obj.insert(
            "image".into(),
            json!({"bytesBase64Encoded": b64, "mimeType": mime}),
        );
    }

    let mut params = Map::new();
    if let Some(ratio) = req
        .get("size")
        .and_then(Value::as_str)
        .and_then(size_to_aspect_ratio)
    {
        params.insert("aspectRatio".into(), json!(ratio));
    }
    if let Some(secs) = req.get("seconds").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    }) {
        params.insert("durationSeconds".into(), json!(secs));
    }

    let root = gemini_api_root(&inst.base_url);
    let url = join_url(root, &format!("/v1beta/models/{model}:predictLongRunning"));
    let body = json!({
        "instances": [Value::Object(instance_obj)],
        "parameters": Value::Object(params),
    });
    Ok((url, body))
}

/// 构造 Gemini Veo 异步操作轮询 URL（`GET /v1beta/{op}`）。
pub fn gemini_veo_operation_url(inst: &Instance, op_id: &str) -> Result<String, PluginError> {
    let trimmed = op_id.trim().trim_start_matches('/');
    let rel = trimmed.strip_prefix("v1beta/").unwrap_or(trimmed);
    if !valid_video_id(rel) {
        return Err(PluginError::invalid_input(format!(
            "非法的 Gemini 视频任务 ID：`{op_id}`"
        )));
    }
    let root = gemini_api_root(&inst.base_url);
    Ok(join_url(root, &format!("/v1beta/{rel}")))
}

fn infer_model_from_op(op_id: &str) -> Option<&str> {
    let rest = op_id.strip_prefix("models/")?;
    let (model, _) = rest.split_once("/operations/")?;
    (!model.is_empty()).then_some(model)
}

fn extract_veo_video_uri(upstream: &Value) -> Option<String> {
    upstream
        .pointer("/response/generateVideoResponse/generatedSamples/0/video/uri")
        .or_else(|| upstream.pointer("/response/videos/0/uri"))
        .or_else(|| upstream.pointer("/response/predictions/0/uri"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 规范化 Gemini Veo 提交响应为 OpenAI Videos 兼容结构。
pub fn translate_gemini_veo_create_response(
    model: &str,
    upstream: &Value,
) -> Result<Value, PluginError> {
    let id = upstream
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::internal("Gemini Veo 响应缺少操作 name"))?;
    let mut out = translate_gemini_veo_status_response(id, upstream);
    if out.get("model").is_none() {
        out["model"] = json!(model.strip_prefix("models/").unwrap_or(model));
    }
    if upstream.get("done").and_then(Value::as_bool) != Some(true)
        && upstream.get("error").is_none()
    {
        out["status"] = json!("queued");
    }
    Ok(out)
}

/// 规范化 Gemini Veo 轮询响应为 OpenAI Videos 兼容结构。
pub fn translate_gemini_veo_status_response(op_id: &str, upstream: &Value) -> Value {
    let id = upstream
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(op_id);
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    if let Some(model) = infer_model_from_op(id) {
        out.insert("model".into(), json!(model));
    }

    if let Some(err) = upstream.get("error").filter(|v| !v.is_null()) {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| err.as_str())
            .unwrap_or("Gemini 视频生成失败");
        out.insert("status".into(), json!("failed"));
        out.insert("error".into(), json!({"message": msg}));
        return Value::Object(out);
    }

    if upstream.get("done").and_then(Value::as_bool) == Some(true) {
        out.insert("status".into(), json!("completed"));
        if let Some(uri) = extract_veo_video_uri(upstream) {
            out.insert("video_url".into(), json!(uri));
        }
        return Value::Object(out);
    }

    let status = if upstream.get("metadata").is_some_and(|v| !v.is_null()) {
        "in_progress"
    } else {
        "queued"
    };
    out.insert("status".into(), json!(status));
    Value::Object(out)
}

/// 为 Gemini Veo 视频 URI 补齐 `alt=media` 并做基础协议校验。
pub fn gemini_video_download_url(raw_uri: &str) -> Result<String, PluginError> {
    let trimmed = raw_uri.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(PluginError::internal(format!(
            "非法的视频下载地址：`{trimmed}`"
        )));
    }
    if trimmed.contains("/files/") && !trimmed.contains("alt=media") {
        let sep = if trimmed.contains('?') { '&' } else { '?' };
        Ok(format!("{trimmed}{sep}alt=media"))
    } else {
        Ok(trimmed.to_string())
    }
}
