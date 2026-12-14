//! 多模态生图模型识别、请求构造（`:generateContent` / `/v1/chat/completions`）与响应提取。

use serde_json::{Value, json};
use zenpie_plugins_kit::media::{
    build_gemini_generate_content_image_body, extract_gemini_generate_content_images,
    parse_data_url,
};
use zenpie_plugins_kit::str_of;

use crate::AvailableMediaModel;

/// 判断模型名是否属于需要多模态生图协议兼容的 Gemini 家族（复用 `kit::media` 统一判定）。
pub fn is_gemini_multimodal_image_model(model: &str) -> bool {
    zenpie_plugins_kit::media::is_gemini_multimodal_image_model(model)
}

/// 判断候选模型是否支持经多模态对话/Gemini 端点生图（优先依据 `output_modalities`、`protocols` 与 `preferred_api`）。
pub fn is_multimodal_image_candidate(model: &AvailableMediaModel) -> bool {
    let has_text = model
        .output_modalities
        .iter()
        .any(|m| m.eq_ignore_ascii_case("text"));
    let has_chat_or_gemini_proto = model.protocols.iter().any(|p| {
        matches!(
            p.as_str(),
            "gemini" | "google" | "google_gemini" | "openai" | "openai_chat"
        )
    }) || matches!(
        model.preferred_api.as_deref(),
        Some("gemini" | "google" | "google_gemini" | "openai" | "openai_chat")
    );
    (model.supports_image() && (has_text || has_chat_or_gemini_proto))
        || is_gemini_multimodal_image_model(&model.upstream_model)
        || is_gemini_multimodal_image_model(&model.id)
}

/// 判断 `/v1/images/*` 报错是否表示该供应商不支持标准图像端点，值得降级到多模态对话/Gemini 端点。
pub fn should_fallback_from_images_endpoint(err_or_status: Result<u16, &str>) -> bool {
    match err_or_status {
        Ok(status) => matches!(status, 404 | 405 | 501),
        Err(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("unsupported")
                || lower.contains("not found")
                || lower.contains("不支持")
                || lower.contains("[invalid-input]")
        }
    }
}

/// 构造 Gemini `:generateContent` 多模态生图路径与请求体（`responseModalities: ["TEXT", "IMAGE"]`）。
pub fn build_gemini_generate_content_image_request(
    upstream_model: &str,
    prompt: &str,
    size: Option<&str>,
    resolution: Option<&str>,
    ref_images: &[String],
) -> (String, Value) {
    let model = upstream_model
        .trim()
        .trim_start_matches("models/")
        .trim_matches('/');
    let path = format!("/v1beta/models/{model}:generateContent");
    // pass_other_refs_as_file_uri = true 保证不返回错误（unwrap_or_default 仅作不可达兜底）。
    let body = build_gemini_generate_content_image_body(
        prompt,
        ref_images,
        size,
        resolution,
        ["TEXT", "IMAGE"],
        None,
        true,
    )
    .unwrap_or_default();
    (path, body)
}

/// 构造 OpenAI 兼容 `/v1/chat/completions` 多模态生图请求体（`modalities: ["text", "image"]`）。
pub fn build_chat_multimodal_image_request(
    upstream_model: &str,
    prompt: &str,
    ref_images: &[String],
) -> Value {
    let content = if ref_images.is_empty() {
        json!(prompt)
    } else {
        let mut parts = vec![json!({"type": "text", "text": prompt})];
        for url in ref_images {
            parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
        }
        Value::Array(parts)
    };
    json!({
        "model": upstream_model,
        "modalities": ["text", "image"],
        "messages": [{"role": "user", "content": content}],
    })
}

/// 将 Gemini `:generateContent` 或 OpenAI 多模态 `/v1/chat/completions` 响应归一化为 `{data: [...]}`。
pub fn normalize_multimodal_image_body(body: &Value) -> Option<Value> {
    let mut items = extract_gemini_generate_content_images(body);
    // OpenAI multimodal chat choices[].message.{images, content[]}
    if items.is_empty()
        && let Some(choices) = body.get("choices").and_then(Value::as_array)
    {
        for choice in choices {
            let msg = choice.get("message").unwrap_or(&Value::Null);
            let revised = msg
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            for img in msg
                .get("images")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let url = img
                    .as_str()
                    .or_else(|| img.pointer("/image_url/url").and_then(Value::as_str))
                    .or_else(|| img.get("url").and_then(Value::as_str));
                if let Some(u) = url {
                    let mut obj = if let Some((mime, b64)) = parse_data_url(u) {
                        json!({"b64_json": b64, "mime_type": mime})
                    } else {
                        json!({"url": u})
                    };
                    if let Some(ref r) = revised {
                        obj["revised_prompt"] = json!(r);
                    }
                    items.push(obj);
                } else if let Some(b64) = img
                    .get("b64_json")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let mime = str_of(img, "mime_type");
                    let mut obj = json!({
                        "b64_json": b64,
                        "mime_type": if mime.is_empty() { "image/png" } else { mime },
                    });
                    if let Some(ref r) = revised {
                        obj["revised_prompt"] = json!(r);
                    }
                    items.push(obj);
                }
            }
            if let Some(parts) = msg.get("content").and_then(Value::as_array) {
                for part in parts {
                    if let Some(u) = part.pointer("/image_url/url").and_then(Value::as_str) {
                        if let Some((mime, b64)) = parse_data_url(u) {
                            items.push(json!({"b64_json": b64, "mime_type": mime}));
                        } else {
                            items.push(json!({"url": u}));
                        }
                    } else if let Some(inl) =
                        part.get("inline_data").or_else(|| part.get("inlineData"))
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
                        items.push(json!({"b64_json": b64, "mime_type": mime}));
                    }
                }
            }
        }
    }
    (!items.is_empty()).then(|| json!({ "data": items }))
}
