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
pub use zenpie_plugins_kit::media::{
    MediaRoute, is_gemini_multimodal_image_model, parse_data_url, percent_decode,
    size_to_aspect_ratio,
};
use zenpie_plugins_kit::media::{
    build_gemini_generate_content_image_body, collect_image_urls,
    extract_gemini_generate_content_images, parse_media_route_with_operation_id,
    valid_media_operation_id as valid_video_id,
};

use crate::Instance;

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

/// 解析规范媒体方法与路径；非媒体路径返回 `None`。
pub fn parse_media_route(method: &str, gateway_path: &str) -> Option<MediaRoute> {
    parse_media_route_with_operation_id(method, gateway_path, true)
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
    let without_models = raw_model.strip_prefix("models/").unwrap_or(raw_model);
    let model = without_models
        .strip_prefix("google/")
        .unwrap_or(without_models);
    let prompt = req
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("生图请求缺少非空 prompt"))?;
    let root = gemini_api_root(&inst.base_url);
    let ref_urls = collect_image_urls(req);

    if is_gemini_multimodal_image_model(model) {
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
            &ref_urls,
            size,
            resolution,
            ["IMAGE", "TEXT"],
            None,
            false,
        )?;
        let url = join_url(root, &format!("/v1beta/models/{model}:generateContent"));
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
    let mut data = if is_generate_content {
        extract_gemini_generate_content_images(upstream)
    } else {
        Vec::new()
    };
    if !is_generate_content
        && let Some(preds) = upstream.get("predictions").and_then(Value::as_array)
    {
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
