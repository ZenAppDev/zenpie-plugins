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
