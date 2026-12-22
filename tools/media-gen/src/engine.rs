//! `tools-media-gen` 核心执行引擎（纯逻辑 + 可测试 `MediaIo` 抽象）。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::net::safe_result_url;
use zenpie_plugins_kit::{b64_decode, header, str_of};

use crate::jobs::{
    PollJob, completed_video_result, mint_job_id, poll_generation_job, save_job_record,
    valid_upstream_job_id,
};
use crate::multimodal::{
    build_chat_multimodal_image_request, build_gemini_generate_content_image_request,
    is_gemini_multimodal_image_model, is_multimodal_image_candidate,
    normalize_multimodal_image_body, should_fallback_from_images_endpoint,
};
use crate::telemetry::{build_telemetry, mcp_err_with_telemetry, refine_image_protocol};
use crate::{
    AvailableMediaModel, GENERATE_IMAGE, GENERATE_VIDEO, IMAGE_FALLBACK_STEP_TIMEOUT_MS,
    IMAGE_SINGLE_TIMEOUT_MS, INITIAL_VIDEO_WAIT_BUDGET_MS, MAX_DRAWINGS, MAX_INLINE_IMAGE_BYTES,
    MAX_VIDEO_SECONDS, META_FILES, META_MEDIA_BLOBS, META_TELEMETRY, MIN_VIDEO_SECONDS,
    VIDEO_CREATE_TIMEOUT_MS, parse_available_media_models, validate_media_ref,
};

pub use crate::jobs::{ParsedJobId, execute_generation_result, parse_video_job_id};

pub trait MediaIo {
    fn invoke_provider(&self, provider_plugin_id: &str, payload: &Value) -> Result<Value, String>;
    fn sleep_ms(&self, ms: u64);
    fn storage_read(&self, key: &str) -> Option<Vec<u8>>;
    fn storage_write(&self, key: &str, data: &[u8]);
    fn storage_delete(&self, key: &str);
    fn now_ms(&self) -> Option<u64> {
        None
    }
}

pub(crate) fn mcp_result(text: String, is_error: bool, meta: Option<Value>) -> Value {
    let mut out = json!({
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
    });
    if let Some(m) = meta {
        out["_meta"] = m;
    }
    out
}

pub(crate) fn mcp_err(msg: impl Into<String>) -> Value {
    mcp_result(msg.into(), true, None)
}

fn non_auto_setting(settings: &Value, key: &str) -> Option<String> {
    settings
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_string)
}

fn bare_model_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.rsplit_once('/').map_or(trimmed, |(_, tail)| tail)
}

fn resolve_media_model(
    is_video: bool,
    requested: Option<&str>,
    ctx: &Value,
    settings: &Value,
) -> Result<AvailableMediaModel, String> {
    let candidates: Vec<AvailableMediaModel> = parse_available_media_models(ctx)
        .into_iter()
        .filter(|m| {
            if is_video {
                m.supports_video()
            } else {
                m.supports_image()
            }
        })
        .collect();
    let kind_label = if is_video { "视频" } else { "生图" };
    if candidates.is_empty() {
        return Err(format!(
            "当前 API Key 没有可用的{kind_label}模型，请先在供应商中配置支持{kind_label}的模型密钥"
        ));
    }
    let setting_key = if is_video {
        "default_video_model"
    } else {
        "default_image_model"
    };
    let explicit = requested.map(str::trim).filter(|s| !s.is_empty());
    let target = explicit.or_else(|| {
        settings
            .get(setting_key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    });

    if let Some(wanted) = target {
        let wanted_suffix = format!("/{}", wanted.to_ascii_lowercase());
        let bare_wanted = bare_model_name(wanted);
        if let Some(m) = candidates
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(wanted))
            .or_else(|| {
                candidates
                    .iter()
                    .find(|m| m.upstream_model.eq_ignore_ascii_case(wanted))
            })
            .or_else(|| {
                candidates
                    .iter()
                    .find(|m| m.id.to_ascii_lowercase().ends_with(&wanted_suffix))
            })
            .or_else(|| {
                candidates.iter().find(|m| {
                    bare_model_name(&m.upstream_model).eq_ignore_ascii_case(bare_wanted)
                        || bare_model_name(&m.id).eq_ignore_ascii_case(bare_wanted)
                })
            })
        {
            return Ok(m.clone());
        }
        // 显式指定模型找不到时明确报错，避免默默切到未预期模型；默认配置失效时回退到第一个可用模型
        if explicit.is_some() {
            let names: Vec<&str> = candidates.iter().map(|m| m.id.as_str()).collect();
            return Err(format!(
                "未找到可用{kind_label}模型 `{wanted}`；当前可用：{}",
                names.join(", ")
            ));
        }
    }
    Ok(candidates[0].clone())
}

/// 归一化 `bus_invoke("provider:<plugin>", "call", ...)` 返回值，拆出 `(status, headers, json_body)`（按值移动 `body`，零大图深拷贝）。
fn unpack_provider_reply(raw: Value) -> Result<(u16, Value, Value), String> {
    let Value::Object(mut obj) = raw else {
        return Err("供应商返回格式无效".into());
    };
    if let Some(status) = obj.get("status").and_then(Value::as_u64) {
        let headers = obj.remove("headers").unwrap_or(Value::Null);
        let body = if let Some(b) = obj.remove("body") {
            match b {
                Value::String(s) => serde_json::from_str::<Value>(&s).unwrap_or(Value::String(s)),
                other => other,
            }
        } else if let Some(b64) = obj.remove("body_b64").and_then(|v| match v {
            Value::String(s) => Some(s),
            _ => None,
        }) {
            let bytes =
                b64_decode(&b64).ok_or_else(|| "供应商响应 body_b64 解码失败".to_string())?;
            serde_json::from_slice::<Value>(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        } else {
            Value::Null
        };
        return Ok((status as u16, headers, body));
    }
    Ok((200, Value::Null, Value::Object(obj)))
}

pub(crate) fn provider_error_message(body: &Value, status: u16) -> String {
    if let Some(msg) = body
        .pointer("/error/message")
        .or_else(|| body.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return msg.to_string();
    }
    if let Some(s) = body.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return s.chars().take(300).collect();
    }
    format!("HTTP {status}")
}

pub(crate) struct ProviderHttpReq<'a> {
    pub(crate) provider_plugin_id: &'a str,
    pub(crate) provider_id: &'a str,
    pub(crate) pool: &'a str,
    pub(crate) method: &'a str,
    pub(crate) path: &'a str,
    pub(crate) body: Option<Value>,
    pub(crate) timeout_ms: u32,
}

pub(crate) fn call_provider_http(
    io: &dyn MediaIo,
    req: ProviderHttpReq<'_>,
) -> Result<(u16, Value, Value), String> {
    let mut headers = vec![header("accept", "application/json")];
    if req.body.is_some() {
        headers.push(header("content-type", "application/json"));
    }
    let payload = json!({
        "provider-id": req.provider_id,
        "cred": {"pool": req.pool},
        "req": {
            "method": req.method,
            "url": req.path,
            "headers": headers,
            "body": req.body.unwrap_or(Value::Null),
            "timeout-ms": req.timeout_ms,
        }
    });
    let raw = io.invoke_provider(req.provider_plugin_id, &payload)?;
    unpack_provider_reply(raw)
}

fn approx_b64_decoded_bytes(b64: &str) -> usize {
    let trimmed = b64.trim();
    let pad = trimmed.bytes().rev().take_while(|&b| b == b'=').count();
    (trimmed.len() / 4).saturating_mul(3).saturating_sub(pad)
}

pub(crate) fn format_image_data_result(
    model: &AvailableMediaModel,
    model_label: &str,
    protocol: &str,
    upstream_status: u16,
    body: &Value,
) -> Value {
    let normalized = if body.get("data").and_then(Value::as_array).is_some() {
        None
    } else {
        normalize_multimodal_image_body(body)
    };
    format_image_data_result_with_normalized(
        model,
        model_label,
        protocol,
        upstream_status,
        body,
        normalized.as_ref(),
    )
}

fn format_image_data_result_with_normalized(
    model: &AvailableMediaModel,
    model_label: &str,
    protocol: &str,
    upstream_status: u16,
    body: &Value,
    pre_normalized: Option<&Value>,
) -> Value {
    let body_ref = if body.get("data").and_then(Value::as_array).is_some() {
        body
    } else {
        pre_normalized.unwrap_or(body)
    };
    let Some(items) = body_ref.get("data").and_then(Value::as_array) else {
        return mcp_err_with_telemetry(
            "no image came back from provider",
            build_telemetry(model, protocol, Some(upstream_status), Some(body), "error"),
        );
    };
    if items.is_empty() {
        return mcp_err_with_telemetry(
            "no image came back from provider",
            build_telemetry(model, protocol, Some(upstream_status), Some(body), "error"),
        );
    }

    let mut blobs = Vec::new();
    let mut files = Vec::new();
    let mut revised = Vec::new();
    let mut inline_count = 0usize;

    for item in items {
        let mime = item
            .get("mime_type")
            .or_else(|| item.get("mimeType"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| m.starts_with("image/"))
            .unwrap_or("image/png");
        if let Some(b64) = item
            .get("b64_json")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let inline = approx_b64_decoded_bytes(b64) <= MAX_INLINE_IMAGE_BYTES;
            if inline {
                inline_count += 1;
            }
            blobs.push(json!({
                "data_b64": b64,
                "mime_type": mime,
                "inline": inline,
            }));
        } else if let Some(url) = item
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| safe_result_url(u))
        {
            files.push(json!({
                "url": url,
                "inline": false,
            }));
        }
        if let Some(rp) = item
            .get("revised_prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            revised.push(rp.to_string());
        }
    }

    let total = blobs.len() + files.len();
    if total == 0 {
        return mcp_err_with_telemetry(
            "provider returned no usable image data or safe URL",
            build_telemetry(model, protocol, Some(upstream_status), Some(body), "error"),
        );
    }

    let mut text = format!(
        "Generated {} {} with {model_label}.",
        total,
        if total == 1 { "image" } else { "images" }
    );
    if !blobs.is_empty() {
        if inline_count < blobs.len() {
            text.push_str(&format!(
                " Images up to {} MB are returned inline; larger images are available at their signed gateway URLs.",
                MAX_INLINE_IMAGE_BYTES >> 20
            ));
        } else {
            text.push_str(" The image is attached in this answer and available at its temporary signed gateway URL.");
        }
    }
    if !files.is_empty() {
        text.push_str("\nImage URLs:\n");
        for f in &files {
            if let Some(u) = f["url"].as_str() {
                text.push_str(&format!("- {u}\n"));
            }
        }
    }
    if let Some(first_revised) = revised.first() {
        text.push_str(&format!("\nRevised prompt: {first_revised}"));
    }

    let mut meta = Map::new();
    if !blobs.is_empty() {
        meta.insert(META_MEDIA_BLOBS.into(), Value::Array(blobs));
    }
    if !files.is_empty() {
        meta.insert(META_FILES.into(), Value::Array(files));
    }
    meta.insert(
        META_TELEMETRY.into(),
        build_telemetry(
            model,
            protocol,
            Some(upstream_status),
            Some(body),
            "completed",
        ),
    );
    mcp_result(text, false, Some(Value::Object(meta)))
}

fn parse_video_seconds(val: Option<&Value>) -> Result<Option<u64>, String> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let parsed = if let Some(n) = v.as_u64() {
        Some(n)
    } else if let Some(f) = v.as_f64() {
        (f.is_finite() && f >= 0.0 && f.fract() == 0.0).then_some(f as u64)
    } else if let Some(s) = v.as_str() {
        s.trim().parse::<u64>().ok()
    } else {
        None
    };
    match parsed {
        Some(n) if (MIN_VIDEO_SECONDS..=MAX_VIDEO_SECONDS).contains(&n) => Ok(Some(n)),
        _ => Err(format!(
            "seconds must be a whole number from {MIN_VIDEO_SECONDS} to {MAX_VIDEO_SECONDS}"
        )),
    }
}

/// 执行 `generate_image`。
pub fn execute_generate_image(
    io: &dyn MediaIo,
    arguments: &Value,
    ctx: &Value,
    settings: &Value,
) -> Value {
    let prompt = str_of(arguments, "prompt").trim().to_string();
    if prompt.is_empty() {
        return mcp_err(format!("{GENERATE_IMAGE} needs a non-empty prompt"));
    }
    let model = match resolve_media_model(
        false,
        arguments.get("model").and_then(Value::as_str),
        ctx,
        settings,
    ) {
        Ok(m) => m,
        Err(e) => return mcp_err(e),
    };

    let n = arguments
        .get("n")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .clamp(1, MAX_DRAWINGS);

    let mut req = json!({
        "model": model.upstream_model,
        "prompt": prompt,
        "n": n,
        "response_format": "b64_json",
    });

    let size = arguments
        .get("size")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| non_auto_setting(settings, "default_image_size"));
    if let Some(s) = size {
        req["size"] = json!(s);
    }

    let resolution = arguments
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        .map(str::to_string)
        .or_else(|| non_auto_setting(settings, "default_resolution"));
    if let Some(r) = resolution {
        req["resolution"] = json!(r);
    }

    for field in ["quality", "complexity", "background"] {
        if let Some(v) = arguments
            .get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            req[field] = json!(v);
        }
    }

    let mut is_edit = false;
    let mut validated_refs = Vec::new();
    if let Some(refs) = arguments.get("reference_images").and_then(Value::as_array)
        && !refs.is_empty()
    {
        is_edit = true;
        let mut images = Vec::with_capacity(refs.len());
        for raw in refs {
            let Some(s) = raw.as_str() else {
                return mcp_err("reference_images entries must be strings");
            };
            let checked = match validate_media_ref(s) {
                Ok(u) => u,
                Err(e) => return mcp_err(e),
            };
            images.push(json!({"image_url": checked}));
            validated_refs.push(checked);
        }
        req["images"] = Value::Array(images);
    }

    let (path, base_protocol) = if is_edit {
        ("/v1/images/edits", "images_edits")
    } else {
        ("/v1/images/generations", "images_generations")
    };

    let size_ref = req.get("size").and_then(Value::as_str).map(str::to_string);
    let res_ref = req
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::to_string);

    let multimodal_candidate = is_multimodal_image_candidate(&model);
    let first_timeout = if multimodal_candidate {
        IMAGE_FALLBACK_STEP_TIMEOUT_MS
    } else {
        IMAGE_SINGLE_TIMEOUT_MS
    };
    let first_call = call_provider_http(
        io,
        ProviderHttpReq {
            provider_plugin_id: &model.provider_plugin_id,
            provider_id: &model.provider_id,
            pool: &model.pool,
            method: "POST",
            path,
            body: Some(req),
            timeout_ms: first_timeout,
        },
    );

    let (status, body, used_protocol) = match first_call {
        Ok((st, _, b))
            if st < 400
                || !multimodal_candidate
                || !should_fallback_from_images_endpoint(Ok(st)) =>
        {
            (st, b, base_protocol)
        }
        Err(e) if !multimodal_candidate || !should_fallback_from_images_endpoint(Err(&e)) => {
            return mcp_err_with_telemetry(
                format!("image generation failed: {e}"),
                build_telemetry(&model, base_protocol, None, None, "error"),
            );
        }
        first_failed => {
            match try_multimodal_image_fallback(
                io,
                &model,
                &prompt,
                n,
                size_ref.as_deref(),
                res_ref.as_deref(),
                &validated_refs,
            ) {
                Ok((st, b, proto)) => (st, b, proto),
                Err((fallback_err, fb_proto)) => match first_failed {
                    Ok((st, _, b)) => (st, b, base_protocol),
                    Err(_) => {
                        return mcp_err_with_telemetry(
                            format!("image generation failed: {fallback_err}"),
                            build_telemetry(&model, fb_proto, None, None, "error"),
                        );
                    }
                },
            }
        }
    };

    let protocol = refine_image_protocol(used_protocol, &body);
    if status >= 400 {
        return mcp_err_with_telemetry(
            format!("no image: {}", provider_error_message(&body, status)),
            build_telemetry(&model, protocol, Some(status), Some(&body), "error"),
        );
    }

    let has_data_array = body.get("data").and_then(Value::as_array).is_some();
    let pre_normalized = if has_data_array {
        None
    } else {
        normalize_multimodal_image_body(&body)
    };
    let is_multimodal_resp = pre_normalized.is_some()
        || body.get("choices").is_some()
        || body.get("candidates").is_some();
    if !is_multimodal_resp
        && !has_data_array
        && let Some(task_id) = body
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        if !valid_upstream_job_id(task_id) {
            return mcp_err_with_telemetry(
                format!("no image: provider returned invalid task id `{task_id}`"),
                build_telemetry(&model, protocol, Some(status), Some(&body), "error"),
            );
        }
        let started = ctx
            .get("now_unix_secs")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let job_id = mint_job_id(io, false, &model.provider_id, task_id, started, ctx);
        save_job_record(io, &job_id, &model, protocol, task_id, started, ctx);
        return poll_generation_job(
            io,
            PollJob {
                job_id: &job_id,
                is_video: false,
                model: &model,
                protocol,
                upstream_id: task_id,
                ctx,
                wait_budget_ms: INITIAL_VIDEO_WAIT_BUDGET_MS,
            },
        );
    }

    format_image_data_result_with_normalized(
        &model,
        &model.id,
        protocol,
        status,
        &body,
        pre_normalized.as_ref(),
    )
}

fn try_multimodal_image_fallback(
    io: &dyn MediaIo,
    model: &AvailableMediaModel,
    prompt: &str,
    n: u64,
    size: Option<&str>,
    resolution: Option<&str>,
    ref_images: &[String],
) -> Result<(u16, Value, &'static str), (String, &'static str)> {
    let mut last_err: Option<(String, &'static str)> = None;
    let mut last_resp: Option<(u16, Value, &'static str)> = None;

    let can_try_gemini = (is_gemini_multimodal_image_model(&model.upstream_model)
        || is_gemini_multimodal_image_model(&model.id))
        && (model.protocols.is_empty()
            || model
                .protocols
                .iter()
                .any(|p| matches!(p.as_str(), "gemini" | "google" | "google_gemini"))
            || model.preferred_api.as_deref() == Some("gemini"));
    if can_try_gemini {
        let (gc_path, gc_body) = build_gemini_generate_content_image_request(
            &model.upstream_model,
            prompt,
            n,
            size,
            resolution,
            ref_images,
        );
        match call_provider_http(
            io,
            ProviderHttpReq {
                provider_plugin_id: &model.provider_plugin_id,
                provider_id: &model.provider_id,
                pool: &model.pool,
                method: "POST",
                path: &gc_path,
                body: Some(gc_body),
                timeout_ms: IMAGE_FALLBACK_STEP_TIMEOUT_MS,
            },
        ) {
            Ok((st, _, b)) if st < 400 => return Ok((st, b, "gemini")),
            Ok((st, _, b)) if !should_fallback_from_images_endpoint(Ok(st)) => {
                return Ok((st, b, "gemini"));
            }
            Ok((st, _, b)) => last_resp = Some((st, b, "gemini")),
            Err(e) => last_err = Some((e, "gemini")),
        }
    }

    let chat_body = build_chat_multimodal_image_request(
        &model.upstream_model,
        prompt,
        n,
        size,
        resolution,
        ref_images,
    );
    match call_provider_http(
        io,
        ProviderHttpReq {
            provider_plugin_id: &model.provider_plugin_id,
            provider_id: &model.provider_id,
            pool: &model.pool,
            method: "POST",
            path: "/v1/chat/completions",
            body: Some(chat_body),
            timeout_ms: IMAGE_FALLBACK_STEP_TIMEOUT_MS,
        },
    ) {
        Ok((st, _, b)) => Ok((st, b, "openai_chat")),
        Err(e) => {
            if let Some(resp) = last_resp {
                Ok(resp)
            } else {
                Err(last_err.unwrap_or((e, "openai_chat")))
            }
        }
    }
}

/// 执行 `generate_video`（提交异步任务 + 最多等待 20 秒，每 5 秒轮询一次）。
pub fn execute_generate_video(
    io: &dyn MediaIo,
    arguments: &Value,
    ctx: &Value,
    settings: &Value,
) -> Value {
    let prompt = str_of(arguments, "prompt").trim().to_string();
    if prompt.is_empty() {
        return mcp_err(format!("{GENERATE_VIDEO} needs a non-empty prompt"));
    }
    let model = match resolve_media_model(
        true,
        arguments.get("model").and_then(Value::as_str),
        ctx,
        settings,
    ) {
        Ok(m) => m,
        Err(e) => return mcp_err(e),
    };

    let seconds = match parse_video_seconds(arguments.get("seconds")) {
        Ok(Some(s)) => Some(s),
        Ok(None) => settings
            .get("default_video_seconds")
            .and_then(|v| parse_video_seconds(Some(v)).ok().flatten()),
        Err(e) => return mcp_err(e),
    };

    let mut req = json!({
        "model": model.upstream_model,
        "prompt": prompt,
    });
    if let Some(secs) = seconds {
        req["seconds"] = json!(secs.to_string());
    }
    let size = arguments
        .get("size")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| non_auto_setting(settings, "default_video_size"));
    if let Some(s) = size {
        req["size"] = json!(s);
    }

    if let Some(img) = arguments
        .get("image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let checked = match validate_media_ref(img) {
            Ok(u) => u,
            Err(e) => return mcp_err(e),
        };
        req["input_reference"] = json!({"image_url": checked});
    }

    if let Some(refs) = arguments.get("reference_images").and_then(Value::as_array)
        && !refs.is_empty()
    {
        let mut out = Vec::with_capacity(refs.len());
        for raw in refs {
            let Some(s) = raw.as_str() else {
                return mcp_err("reference_images entries must be strings");
            };
            let checked = match validate_media_ref(s) {
                Ok(u) => u,
                Err(e) => return mcp_err(e),
            };
            out.push(json!({"image_url": checked}));
        }
        req["reference_images"] = Value::Array(out);
    }

    let (status, _, body) = match call_provider_http(
        io,
        ProviderHttpReq {
            provider_plugin_id: &model.provider_plugin_id,
            provider_id: &model.provider_id,
            pool: &model.pool,
            method: "POST",
            path: "/v1/videos",
            body: Some(req),
            timeout_ms: VIDEO_CREATE_TIMEOUT_MS,
        },
    ) {
        Ok(r) => r,
        Err(e) => {
            return mcp_err_with_telemetry(
                format!("video generation failed: {e}"),
                build_telemetry(&model, "videos", None, None, "error"),
            );
        }
    };

    if status >= 400 {
        return mcp_err_with_telemetry(
            format!("no video: {}", provider_error_message(&body, status)),
            build_telemetry(&model, "videos", Some(status), Some(&body), "error"),
        );
    }
    let upstream_id = str_of(&body, "id").trim().to_string();
    if upstream_id.is_empty() || !valid_upstream_job_id(&upstream_id) {
        return mcp_err_with_telemetry(
            format!(
                "no video: provider response missing or invalid task id ({})",
                provider_error_message(&body, status)
            ),
            build_telemetry(&model, "videos", Some(status), Some(&body), "error"),
        );
    }

    let started = ctx
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let vid_id = mint_job_id(io, true, &model.provider_id, &upstream_id, started, ctx);

    let initial_status = str_of(&body, "status").trim().to_ascii_lowercase();
    if matches!(
        initial_status.as_str(),
        "completed" | "succeeded" | "success"
    ) {
        return completed_video_result(&vid_id, &model, "videos", status, &upstream_id, &body, ctx);
    }
    if matches!(
        initial_status.as_str(),
        "failed" | "error" | "canceled" | "cancelled"
    ) {
        let msg = body
            .pointer("/error/message")
            .or_else(|| body.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("the provider reported failure without a reason");
        return mcp_err_with_telemetry(
            format!("the video failed: {msg}"),
            build_telemetry(&model, "videos", Some(status), Some(&body), "error"),
        );
    }

    save_job_record(io, &vid_id, &model, "videos", &upstream_id, started, ctx);

    poll_generation_job(
        io,
        PollJob {
            job_id: &vid_id,
            is_video: true,
            model: &model,
            protocol: "videos",
            upstream_id: &upstream_id,
            ctx,
            wait_budget_ms: INITIAL_VIDEO_WAIT_BUDGET_MS,
        },
    )
}
