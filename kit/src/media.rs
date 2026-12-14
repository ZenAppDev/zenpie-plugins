//! 多供应商与媒体生成工具共用的纯函数：规范媒体路径解析、参考图提取、宽高比映射、
//! `data:` URL 解析、MIME 推断，以及 Gemini `:generateContent` 多模态生图请求/响应转换。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

/// 网关图像生成规范入口。
pub const IMAGES_GENERATIONS_PATH: &str = "/v1/images/generations";
/// 网关图像编辑规范入口。
pub const IMAGES_EDITS_PATH: &str = "/v1/images/edits";
/// 网关视频创建规范入口。
pub const VIDEOS_PATH: &str = "/v1/videos";

/// 媒体 JSON 请求体读入上限（含 base64 参考图，32 MiB）。
pub const MAX_MEDIA_REQ_BYTES: usize = 32 * 1024 * 1024;
/// 媒体响应体读入上限（含多张 base64 图像，64 MiB）。
pub const MAX_MEDIA_RESP_BYTES: usize = 64 * 1024 * 1024;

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

/// 校验单段视频/媒体任务 ID（禁止 `/`、`..`、`#`、`?` 与控制字符）。
pub fn valid_media_segment_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains("..")
        && !id.contains('#')
        && !id.contains('?')
        && !id.bytes().any(|b| b <= 0x20 || b == 0x7f)
}

/// 校验允许包含内部 `/` 的媒体操作 ID（如 Veo `models/.../operations/...`，禁止首尾 `/`、`..`、`#`、`?` 与控制字符）。
pub fn valid_media_operation_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('/')
        && !id.ends_with('/')
        && !id.contains("..")
        && !id.contains('#')
        && !id.contains('?')
        && !id.bytes().any(|b| b <= 0x20 || b == 0x7f)
}

/// RFC 3986 百分号解码（用于解析 URL 编码的视频操作名称等路径片段）。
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

/// 严格解析单段任务 ID 形式的规范媒体路径（拒绝包含 `?` 或 `#` 的路径）。
pub fn parse_media_route(method: &str, gateway_path: &str) -> Option<MediaRoute> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    if method.eq_ignore_ascii_case("POST") {
        return match gateway_path {
            IMAGES_GENERATIONS_PATH => Some(MediaRoute::ImageGenerations),
            IMAGES_EDITS_PATH => Some(MediaRoute::ImageEdits),
            VIDEOS_PATH => Some(MediaRoute::VideoCreate),
            _ => None,
        };
    }
    if method.eq_ignore_ascii_case("GET")
        && let Some(rest) = gateway_path.strip_prefix("/v1/videos/")
    {
        if let Some(id) = rest.strip_suffix("/content") {
            return valid_media_segment_id(id).then(|| MediaRoute::VideoContent(id.to_string()));
        }
        return valid_media_segment_id(rest).then(|| MediaRoute::VideoStatus(rest.to_string()));
    }
    None
}

/// 解析允许内部 `/` 的规范媒体路径（剥离 `?query`，按需做百分号解码，供 Gemini Veo / ZenMux 等使用）。
pub fn parse_media_route_with_operation_id(
    method: &str,
    gateway_path: &str,
    decode_percent: bool,
) -> Option<MediaRoute> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if method.eq_ignore_ascii_case("POST") {
        return match path {
            IMAGES_GENERATIONS_PATH => Some(MediaRoute::ImageGenerations),
            IMAGES_EDITS_PATH => Some(MediaRoute::ImageEdits),
            VIDEOS_PATH => Some(MediaRoute::VideoCreate),
            _ => None,
        };
    }
    if method.eq_ignore_ascii_case("GET")
        && let Some(rest) = path.strip_prefix("/v1/videos/")
    {
        let decode = |s: &str| {
            if decode_percent {
                percent_decode(s)
            } else {
                s.to_string()
            }
        };
        if let Some(raw_id) = rest.strip_suffix("/content") {
            let id = decode(raw_id);
            return valid_media_operation_id(&id).then_some(MediaRoute::VideoContent(id));
        }
        let id = decode(rest);
        return valid_media_operation_id(&id).then_some(MediaRoute::VideoStatus(id));
    }
    None
}

/// 从规范媒体请求 JSON 中提取去重后的参考图 URL / `data:` URI 列表。
///
/// 按顺序读取 `images`、`reference_images`（支持纯字符串、`image_url`、`image_url.url`、`url`），
/// 并将单图字段 `input_reference.image_url` / `image` 置于最前。
pub fn collect_image_urls(req: &Value) -> Vec<String> {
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

/// 将 `1024x1024`、`1280*720` 或常见比例串（`1:1`、`16:9`、`9:16`、`4:3`、`3:4`、`3:2`、`2:3`、`4:5`、`5:4`、`21:9`）规范化为宽高比。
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
        "4:5" => return Some("4:5"),
        "5:4" => return Some("5:4"),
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
    let ratio = w as f64 / h as f64;
    if ratio >= 2.0 {
        Some("21:9")
    } else if ratio >= 1.65 {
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
    let payload = data.trim();
    if mime.is_empty() || payload.is_empty() {
        return None;
    }
    Some((mime, payload))
}

/// 根据图片 URL 扩展名推断 MIME 类型（默认 `image/png`）。
pub fn guess_image_mime(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else {
        "image/png"
    }
}

/// 结合 Base64 魔数前缀与 URL 扩展名推断图片 MIME 类型（兜底 `image/jpeg`）。
pub fn infer_image_mime(b64: Option<&str>, url: Option<&str>) -> &'static str {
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
        let p = u.split(['?', '#']).next().unwrap_or(u).to_ascii_lowercase();
        if p.ends_with(".png") {
            return "image/png";
        }
        if p.ends_with(".webp") {
            return "image/webp";
        }
        if p.ends_with(".gif") {
            return "image/gif";
        }
    }
    "image/jpeg"
}

/// 判断生图模型名是否属于走 Gemini `:generateContent` 多模态生图接口的模型（含 Nano Banana 家族，排除 Imagen）。
pub fn is_gemini_multimodal_image_model(raw_model: &str) -> bool {
    let trimmed = raw_model.trim();
    let model = trimmed.strip_prefix("models/").unwrap_or(trimmed);
    let bare = model
        .rsplit_once('/')
        .map_or(model, |(_, b)| b)
        .to_ascii_lowercase();
    if bare.starts_with("imagen") {
        return false;
    }
    bare.starts_with("gemini-") || bare.contains("nano-banana") || bare.contains("banana")
}

/// 构造 Gemini / Vertex `:generateContent` 多模态生图请求体。
///
/// - `reject_invalid_ref_msg` 非 `None` 时，遇到既非 `data:...;base64,...` 又非 `http(s)://` 的参考图直接报错；
///   为 `None` 时忽略非法参考图（或直接作为 `fileUri` 透传，视 `pass_other_refs_as_file_uri` 而定）。
pub fn build_gemini_generate_content_image_body(
    prompt: &str,
    ref_images: &[String],
    size: Option<&str>,
    resolution: Option<&str>,
    response_modalities: [&str; 2],
    reject_invalid_ref_msg: Option<&str>,
    pass_other_refs_as_file_uri: bool,
) -> Result<Value, PluginError> {
    let mut parts = vec![json!({"text": prompt})];
    for url in ref_images {
        if let Some((mime, b64)) = parse_data_url(url) {
            parts.push(json!({"inlineData": {"mimeType": mime, "data": b64}}));
        } else if url.starts_with("https://")
            || url.starts_with("http://")
            || pass_other_refs_as_file_uri
        {
            parts.push(json!({
                "fileData": {
                    "mimeType": guess_image_mime(url),
                    "fileUri": url,
                }
            }));
        } else if let Some(msg) = reject_invalid_ref_msg {
            return Err(PluginError::invalid_input(msg));
        }
    }

    let mut gen_cfg = Map::new();
    gen_cfg.insert("responseModalities".into(), json!(response_modalities));
    let ratio = size.and_then(size_to_aspect_ratio);
    let image_size = resolution
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| matches!(s.as_str(), "1K" | "2K" | "4K"));
    if ratio.is_some() || image_size.is_some() {
        let mut img_cfg = Map::new();
        if let Some(r) = ratio {
            img_cfg.insert("aspectRatio".into(), json!(r));
        }
        if let Some(sz) = image_size {
            img_cfg.insert("imageSize".into(), json!(sz));
        }
        gen_cfg.insert("imageConfig".into(), Value::Object(img_cfg));
    }

    Ok(json!({
        "contents": [{"role": "user", "parts": parts}],
        "generationConfig": Value::Object(gen_cfg),
    }))
}

/// 从 Gemini / Vertex `:generateContent` 响应中提取所有内联图像，返回 OpenAI `data` 数组元素
/// （含 `b64_json`、`mime_type` 与与分片顺序无关的 `revised_prompt`）。
pub fn extract_gemini_generate_content_images(upstream: &Value) -> Vec<Value> {
    let mut data = Vec::new();
    let Some(cands) = upstream.get("candidates").and_then(Value::as_array) else {
        return data;
    };
    for cand in cands {
        let Some(parts) = cand.pointer("/content/parts").and_then(Value::as_array) else {
            continue;
        };
        let revised: Option<String> = parts.iter().rev().find_map(|part| {
            part.get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        for part in parts {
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
    data
}

/// 构造 Gemini Imagen（`:predict`）或 Gemini 多模态生图（`:generateContent`）上游请求。
///
/// 返回 `(upstream_url, request_body, is_generate_content)`。
pub fn build_gemini_image_request(
    base_url: &str,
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
    let root = crate::provider::gemini_api_root(base_url);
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
        let url = crate::join_url(root, &format!("/v1beta/models/{model}:generateContent"));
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

    let url = crate::join_url(root, &format!("/v1beta/models/{model}:predict"));
    let body = json!({
        "instances": [Value::Object(instance_obj)],
        "parameters": Value::Object(params),
    });
    Ok((url, body, false))
}

/// 将 Gemini Imagen（`:predict`）或 `:generateContent` 响应转换为 OpenAI 兼容生图 JSON。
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
    base_url: &str,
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

    let root = crate::provider::gemini_api_root(base_url);
    let url = crate::join_url(root, &format!("/v1beta/models/{model}:predictLongRunning"));
    let body = json!({
        "instances": [Value::Object(instance_obj)],
        "parameters": Value::Object(params),
    });
    Ok((url, body))
}

/// 构造 Gemini Veo 异步操作轮询 URL（`GET /v1beta/{op}`）。
pub fn gemini_veo_operation_url(base_url: &str, op_id: &str) -> Result<String, PluginError> {
    let trimmed = op_id.trim().trim_start_matches('/');
    let rel = trimmed.strip_prefix("v1beta/").unwrap_or(trimmed);
    if !valid_media_operation_id(rel) {
        return Err(PluginError::invalid_input(format!(
            "非法的 Gemini 视频任务 ID：`{op_id}`"
        )));
    }
    let root = crate::provider::gemini_api_root(base_url);
    Ok(crate::join_url(root, &format!("/v1beta/{rel}")))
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

/// 将 OpenAI 兼容生图响应（`data[].{b64_json, url, mime_type, revised_prompt}`）归一化为标准生图 JSON。
pub fn translate_openai_image_response(
    model: &str,
    upstream: &Value,
    empty_err: &str,
) -> Result<Value, PluginError> {
    let mut data = Vec::new();
    if let Some(items) = upstream.get("data").and_then(Value::as_array) {
        for item in items {
            let b64 = item
                .get("b64_json")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let url = item
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if b64.is_none() && url.is_none() {
                continue;
            }
            let mime = item
                .get("mime_type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| infer_image_mime(b64, url));
            let mut out = Map::new();
            if let Some(b) = b64 {
                out.insert("b64_json".into(), json!(b));
            }
            if let Some(u) = url {
                out.insert("url".into(), json!(u));
            }
            out.insert("mime_type".into(), json!(mime));
            if let Some(rp) = item
                .get("revised_prompt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.insert("revised_prompt".into(), json!(rp));
            }
            data.push(Value::Object(out));
        }
    }
    if data.is_empty() {
        return Err(PluginError::internal(empty_err));
    }
    Ok(json!({
        "model": model.trim(),
        "data": data,
    }))
}
