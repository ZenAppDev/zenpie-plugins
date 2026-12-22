use serde_json::{Map, Value, json};
use zenpie_plugins_kit::media::{
    build_gemini_generate_content_image_body, extract_gemini_generate_content_images,
    parse_data_url, size_to_aspect_ratio,
};
use zenpie_plugins_kit::str_of;

use crate::AvailableMediaModel;

pub fn is_gemini_multimodal_image_model(model: &str) -> bool {
    zenpie_plugins_kit::media::is_gemini_multimodal_image_model(model)
}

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

pub fn build_gemini_generate_content_image_request(
    upstream_model: &str,
    prompt: &str,
    n: u64,
    size: Option<&str>,
    resolution: Option<&str>,
    ref_images: &[String],
) -> (String, Value) {
    let model = upstream_model
        .trim()
        .trim_start_matches("models/")
        .trim_matches('/');
    let path = format!("/v1beta/models/{model}:generateContent");
    let mut body = build_gemini_generate_content_image_body(
        prompt,
        ref_images,
        size,
        resolution,
        ["TEXT", "IMAGE"],
        None,
        true,
    )
    .unwrap_or_default();
    if n > 1
        && let Some(cfg) = body
            .get_mut("generationConfig")
            .and_then(Value::as_object_mut)
    {
        cfg.insert("candidateCount".into(), json!(n.clamp(1, 4)));
    }
    (path, body)
}

pub fn build_chat_multimodal_image_request(
    upstream_model: &str,
    prompt: &str,
    n: u64,
    size: Option<&str>,
    resolution: Option<&str>,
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
    let mut body = json!({
        "model": upstream_model,
        "modalities": ["text", "image"],
        "messages": [{"role": "user", "content": content}],
    });
    if let Some(obj) = body.as_object_mut() {
        if n > 1 {
            obj.insert("n".into(), json!(n.clamp(1, 4)));
        }
        let mut img_cfg = Map::new();
        if let Some(ratio) = size.and_then(size_to_aspect_ratio) {
            img_cfg.insert("aspect_ratio".into(), json!(ratio));
        }
        if let Some(res) = resolution
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| matches!(s.as_str(), "1K" | "2K" | "4K"))
        {
            img_cfg.insert("image_size".into(), json!(res));
        }
        if !img_cfg.is_empty() {
            obj.insert("image_config".into(), Value::Object(img_cfg));
        }
    }
    body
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
