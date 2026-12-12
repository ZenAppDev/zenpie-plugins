//! `tools-media-gen` 核心执行引擎（纯逻辑 + 可测试 `MediaIo` 抽象）。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::net::safe_result_url;
use zenpie_plugins_kit::{b64_decode, header, retry_after_ms, sha256_hex_prefix, str_of};

use crate::multimodal::{
    build_chat_multimodal_image_request, build_gemini_generate_content_image_request,
    is_gemini_multimodal_image_model, is_multimodal_image_candidate,
    normalize_multimodal_image_body, should_fallback_from_images_endpoint,
};
use crate::{
    AvailableMediaModel, GENERATE_IMAGE, GENERATE_VIDEO, GENERATION_RESULT, MAX_DRAWINGS,
    MAX_INLINE_IMAGE_BYTES, MAX_VIDEO_SECONDS, META_FILES, META_MEDIA_BLOBS, META_PENDING,
    META_VIDEO_STREAM, MIN_VIDEO_SECONDS, POLL_INTERVAL_MS, WAIT_BUDGET_MS,
    parse_available_media_models, validate_media_ref,
};

/// `tools-media-gen` 运行期 I/O 抽象（Wasm 侧绑定 `bus-invoke` / `sleep-ms` / `storage-*`）。
pub trait MediaIo {
    /// 调用 `bus-invoke("provider:<provider_plugin_id>", "call", payload)`。
    fn invoke_provider(&self, provider_plugin_id: &str, payload: &Value) -> Result<Value, String>;
    /// 受控挂起 `ms` 毫秒。
    fn sleep_ms(&self, ms: u64);
    /// 读易失存储（`mem.*`）。
    fn storage_read(&self, key: &str) -> Option<Vec<u8>>;
    /// 写易失存储（`mem.*`）。
    fn storage_write(&self, key: &str, data: &[u8]);
}

/// 解析后的无状态媒体任务 ID（`vid_<provider>.<upstream_id>.<started>` 或 `img_...`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedJobId {
    /// 是否为视频任务（`vid_` 为真，`img_` 为假）。
    pub is_video: bool,
    /// 供应商 ID。
    pub provider_id: String,
    /// 上游厂商任务 ID。
    pub upstream_id: String,
    /// 创建时的 Unix 秒时间戳。
    pub started_unix_secs: u64,
}

fn format_job_id(is_video: bool, provider_id: &str, upstream_id: &str, started: u64) -> String {
    let prefix = if is_video { "vid_" } else { "img_" };
    format!("{prefix}{provider_id}.{upstream_id}.{started}")
}

/// 解析无状态任务 ID（`vid_<provider>.<upstream_id>.<started>` 或 `img_<provider>.<upstream_id>.<started>`）。
///
/// 允许 `upstream_id` 本身包含 `.`（例如 OpenAI / Google 某些长操作 ID）：首段为 `provider`，末段为数字 `started`。
pub fn parse_video_job_id(raw: &str) -> Option<ParsedJobId> {
    let trimmed = raw.trim();
    let (is_video, rest) = if let Some(r) = trimmed.strip_prefix("vid_") {
        (true, r)
    } else {
        let r = trimmed.strip_prefix("img_")?;
        (false, r)
    };
    let (provider, tail) = rest.split_once('.')?;
    let (upstream_id, started_str) = tail.rsplit_once('.')?;
    if provider.is_empty() || upstream_id.is_empty() {
        return None;
    }
    let started_unix_secs = started_str.parse::<u64>().ok()?;
    Some(ParsedJobId {
        is_video,
        provider_id: provider.to_string(),
        upstream_id: upstream_id.to_string(),
        started_unix_secs,
    })
}

fn job_storage_key(job_id: &str) -> String {
    format!("mem.media.{}", sha256_hex_prefix(job_id))
}

fn mcp_result(text: String, is_error: bool, meta: Option<Value>) -> Value {
    let mut out = json!({
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
    });
    if let Some(m) = meta {
        out["_meta"] = m;
    }
    out
}

fn mcp_err(msg: impl Into<String>) -> Value {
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

/// 归一化 `bus_invoke("provider:<plugin>", "call", ...)` 返回值，拆出 `(status, headers, json_body)`。
fn unpack_provider_reply(raw: Value) -> Result<(u16, Value, Value), String> {
    let Some(obj) = raw.as_object() else {
        return Err("供应商返回格式无效".into());
    };
    if let Some(status) = obj.get("status").and_then(Value::as_u64) {
        let headers = obj.get("headers").cloned().unwrap_or(Value::Null);
        let body = if let Some(b) = obj.get("body") {
            match b {
                Value::String(s) => {
                    serde_json::from_str::<Value>(s).unwrap_or_else(|_| Value::String(s.clone()))
                }
                other => other.clone(),
            }
        } else if let Some(b64) = obj.get("body_b64").and_then(Value::as_str) {
            let bytes =
                b64_decode(b64).ok_or_else(|| "供应商响应 body_b64 解码失败".to_string())?;
            serde_json::from_slice::<Value>(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        } else {
            Value::Null
        };
        return Ok((status as u16, headers, body));
    }
    Ok((200, Value::Null, raw))
}

fn provider_error_message(body: &Value, status: u16) -> String {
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

fn call_provider_http(
    io: &dyn MediaIo,
    provider_plugin_id: &str,
    provider_id: &str,
    pool: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Result<(u16, Value, Value), String> {
    let mut headers = vec![header("accept", "application/json")];
    if body.is_some() {
        headers.push(header("content-type", "application/json"));
    }
    let payload = json!({
        "provider-id": provider_id,
        "cred": {"pool": pool},
        "req": {
            "method": method,
            "url": path,
            "headers": headers,
            "body": body.unwrap_or(Value::Null),
            "timeout-ms": 55_000,
        }
    });
    let raw = io.invoke_provider(provider_plugin_id, &payload)?;
    unpack_provider_reply(raw)
}

fn approx_b64_decoded_bytes(b64: &str) -> usize {
    let trimmed = b64.trim();
    let pad = trimmed.bytes().rev().take_while(|&b| b == b'=').count();
    (trimmed.len() / 4).saturating_mul(3).saturating_sub(pad)
}

fn format_image_data_result(model_label: &str, body: &Value) -> Value {
    let normalized;
    let body_ref = if body.get("data").and_then(Value::as_array).is_some() {
        body
    } else if let Some(n) = normalize_multimodal_image_body(body) {
        normalized = n;
        &normalized
    } else {
        body
    };
    let Some(items) = body_ref.get("data").and_then(Value::as_array) else {
        return mcp_err("no image came back from provider");
    };
    if items.is_empty() {
        return mcp_err("no image came back from provider");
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
        return mcp_err("provider returned no usable image data or safe URL");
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

    let path = if is_edit {
        "/v1/images/edits"
    } else {
        "/v1/images/generations"
    };

    let size_ref = req.get("size").and_then(Value::as_str).map(str::to_string);
    let res_ref = req
        .get("resolution")
        .and_then(Value::as_str)
        .map(str::to_string);

    let first_call = call_provider_http(
        io,
        &model.provider_plugin_id,
        &model.provider_id,
        &model.pool,
        "POST",
        path,
        Some(req),
    );

    let (status, body) = match first_call {
        Ok((st, _, b))
            if st < 400
                || !is_multimodal_image_candidate(&model)
                || !should_fallback_from_images_endpoint(Ok(st)) =>
        {
            (st, b)
        }
        Err(e)
            if !is_multimodal_image_candidate(&model)
                || !should_fallback_from_images_endpoint(Err(&e)) =>
        {
            return mcp_err(format!("image generation failed: {e}"));
        }
        first_failed => {
            match try_multimodal_image_fallback(
                io,
                &model,
                &prompt,
                size_ref.as_deref(),
                res_ref.as_deref(),
                &validated_refs,
            ) {
                Ok((st, b)) => (st, b),
                Err(fallback_err) => match first_failed {
                    Ok((st, _, b)) => (st, b),
                    Err(_) => return mcp_err(format!("image generation failed: {fallback_err}")),
                },
            }
        }
    };

    if status >= 400 {
        return mcp_err(format!(
            "no image: {}",
            provider_error_message(&body, status)
        ));
    }

    // 兼容异步生图厂商（如 DashScope Wanx 返回 task id）：排除多模态聊天/Gemini 同步体后再进入 20s 轮询
    let is_multimodal_resp = normalize_multimodal_image_body(&body).is_some()
        || body.get("choices").is_some()
        || body.get("candidates").is_some();
    if !is_multimodal_resp
        && body.get("data").and_then(Value::as_array).is_none()
        && let Some(task_id) = body
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let started = ctx
            .get("now_unix_secs")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let job_id = format_job_id(false, &model.provider_id, task_id, started);
        save_job_record(io, &job_id, &model, task_id, started, ctx);
        return poll_generation_job(io, &job_id, false, &model, task_id, ctx);
    }

    format_image_data_result(&model.id, &body)
}

/// 当供应商不支持 `/v1/images/*` 时，对 Gemini Nano Banana / 多模态模型依次回退到
/// `:generateContent`（`responseModalities: ["TEXT", "IMAGE"]`）与 `/v1/chat/completions`（`modalities: ["text", "image"]`）。
fn try_multimodal_image_fallback(
    io: &dyn MediaIo,
    model: &AvailableMediaModel,
    prompt: &str,
    size: Option<&str>,
    resolution: Option<&str>,
    ref_images: &[String],
) -> Result<(u16, Value), String> {
    let mut last_err: Option<String> = None;
    let mut last_resp: Option<(u16, Value)> = None;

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
            size,
            resolution,
            ref_images,
        );
        match call_provider_http(
            io,
            &model.provider_plugin_id,
            &model.provider_id,
            &model.pool,
            "POST",
            &gc_path,
            Some(gc_body),
        ) {
            Ok((st, _, b)) if st < 400 => return Ok((st, b)),
            Ok((st, _, b)) if !should_fallback_from_images_endpoint(Ok(st)) => return Ok((st, b)),
            Ok((st, _, b)) => last_resp = Some((st, b)),
            Err(e) => last_err = Some(e),
        }
    }

    let chat_body = build_chat_multimodal_image_request(&model.upstream_model, prompt, ref_images);
    match call_provider_http(
        io,
        &model.provider_plugin_id,
        &model.provider_id,
        &model.pool,
        "POST",
        "/v1/chat/completions",
        Some(chat_body),
    ) {
        Ok((st, _, b)) => Ok((st, b)),
        Err(e) => {
            if let Some(resp) = last_resp {
                Ok(resp)
            } else {
                Err(last_err.unwrap_or(e))
            }
        }
    }
}

fn save_job_record(
    io: &dyn MediaIo,
    job_id: &str,
    model: &AvailableMediaModel,
    upstream_id: &str,
    started: u64,
    ctx: &Value,
) {
    let rec = json!({
        "provider_plugin_id": model.provider_plugin_id,
        "provider_id": model.provider_id,
        "pool": model.pool,
        "model": model.id,
        "upstream_id": upstream_id,
        "started": started,
        "caller_key_id": str_of(ctx, "caller_key_id"),
    });
    io.storage_write(
        &job_storage_key(job_id),
        &serde_json::to_vec(&rec).unwrap_or_default(),
    );
}

fn load_job_record(io: &dyn MediaIo, job_id: &str) -> Option<Value> {
    let raw = io.storage_read(&job_storage_key(job_id))?;
    serde_json::from_slice(&raw).ok()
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
        &model.provider_plugin_id,
        &model.provider_id,
        &model.pool,
        "POST",
        "/v1/videos",
        Some(req),
    ) {
        Ok(r) => r,
        Err(e) => return mcp_err(format!("video generation failed: {e}")),
    };

    if status >= 400 {
        return mcp_err(format!(
            "no video: {}",
            provider_error_message(&body, status)
        ));
    }
    let upstream_id = str_of(&body, "id").trim().to_string();
    if upstream_id.is_empty() {
        return mcp_err(format!(
            "no video: provider response missing task id ({})",
            provider_error_message(&body, status)
        ));
    }

    let started = ctx
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let vid_id = format_job_id(true, &model.provider_id, &upstream_id, started);
    save_job_record(io, &vid_id, &model, &upstream_id, started, ctx);

    poll_generation_job(io, &vid_id, true, &model, &upstream_id, ctx)
}

/// 执行 `generation_result`（凭无状态 `vid_` / `img_` ID 继续轮询最多 20 秒）。
pub fn execute_generation_result(io: &dyn MediaIo, arguments: &Value, ctx: &Value) -> Value {
    let job_id = str_of(arguments, "id").trim().to_string();
    if job_id.is_empty() {
        return mcp_err(format!(
            "{GENERATION_RESULT} needs the id returned by {GENERATE_IMAGE} or {GENERATE_VIDEO}"
        ));
    }
    let Some(parsed) = parse_video_job_id(&job_id) else {
        return mcp_err(format!(
            "invalid generation job id `{job_id}` (expected vid_<provider>.<id>.<ts> or img_<provider>.<id>.<ts>)"
        ));
    };

    let caller_key = str_of(ctx, "caller_key_id").trim();
    let stored = load_job_record(io, &job_id);
    if let Some(rec) = &stored {
        let owner = str_of(rec, "caller_key_id").trim();
        if !owner.is_empty() && !caller_key.is_empty() && owner != caller_key {
            return mcp_err(format!(
                "no generation job found for id `{job_id}` under this API key"
            ));
        }
    }

    // 优先使用已记录的元数据，重启丢失易失缓存时按无状态 provider_id 从 ctx.available_media_models 恢复
    let model = if let Some(rec) = stored {
        let plugin_id = str_of(&rec, "provider_plugin_id").trim().to_string();
        let pool = str_of(&rec, "pool").trim().to_string();
        let id = str_of(&rec, "model").trim().to_string();
        if !plugin_id.is_empty() {
            AvailableMediaModel {
                id: if id.is_empty() {
                    parsed.provider_id.clone()
                } else {
                    id
                },
                provider_plugin_id: plugin_id,
                provider_id: parsed.provider_id.clone(),
                pool: if pool.is_empty() {
                    parsed.provider_id.clone()
                } else {
                    pool
                },
                upstream_model: String::new(),
                output_modalities: vec![if parsed.is_video { "video" } else { "image" }.into()],
                protocols: Vec::new(),
                preferred_api: None,
            }
        } else {
            match recover_stateless_model(&parsed, ctx) {
                Ok(m) => m,
                Err(e) => return mcp_err(e),
            }
        }
    } else {
        match recover_stateless_model(&parsed, ctx) {
            Ok(m) => m,
            Err(e) => return mcp_err(e),
        }
    };

    poll_generation_job(
        io,
        &job_id,
        parsed.is_video,
        &model,
        &parsed.upstream_id,
        ctx,
    )
}

fn recover_stateless_model(
    parsed: &ParsedJobId,
    ctx: &Value,
) -> Result<AvailableMediaModel, String> {
    let all = parse_available_media_models(ctx);
    if let Some(m) = all
        .into_iter()
        .find(|m| m.provider_id.eq_ignore_ascii_case(&parsed.provider_id))
    {
        return Ok(m);
    }
    Err(format!(
        "provider `{}` is not available for this API key to poll job `{}`",
        parsed.provider_id, parsed.upstream_id
    ))
}

fn poll_generation_job(
    io: &dyn MediaIo,
    job_id: &str,
    is_video: bool,
    model: &AvailableMediaModel,
    upstream_id: &str,
    ctx: &Value,
) -> Value {
    let poll_path = format!("/v1/videos/{upstream_id}");
    let mut waited_ms: u64 = 0;

    loop {
        let (status, resp_headers, body) = match call_provider_http(
            io,
            &model.provider_plugin_id,
            &model.provider_id,
            &model.pool,
            "GET",
            &poll_path,
            None,
        ) {
            Ok(r) => r,
            Err(e) => {
                return mcp_err(format!("polling generation job `{job_id}` failed: {e}"));
            }
        };

        if status == 429 {
            let next_wait = retry_after_ms(&resp_headers)
                .unwrap_or(POLL_INTERVAL_MS)
                .max(POLL_INTERVAL_MS);
            if waited_ms.saturating_add(next_wait) > WAIT_BUDGET_MS {
                return pending_result(
                    job_id,
                    is_video,
                    "rate_limited",
                    waited_ms / 1000,
                    Some(next_wait.div_ceil(1000)),
                );
            }
            io.sleep_ms(next_wait);
            waited_ms = waited_ms.saturating_add(next_wait);
            continue;
        }

        if status >= 400 {
            return mcp_err(format!(
                "asking after generation ({job_id}): {}",
                provider_error_message(&body, status)
            ));
        }

        let job_status = str_of(&body, "status").trim().to_ascii_lowercase();
        match job_status.as_str() {
            "completed" | "succeeded" | "success" => {
                if !is_video && body.get("data").and_then(Value::as_array).is_some() {
                    let used_model = body
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&model.id);
                    return format_image_data_result(used_model, &body);
                }
                return completed_video_result(job_id, model, upstream_id, &body, ctx);
            }
            "failed" | "error" | "canceled" | "cancelled" => {
                let msg = body
                    .pointer("/error/message")
                    .or_else(|| body.get("message"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("the provider reported failure without a reason");
                return mcp_err(format!(
                    "the {} failed: {msg}",
                    if is_video { "video" } else { "image" }
                ));
            }
            _ => {}
        }

        if waited_ms.saturating_add(POLL_INTERVAL_MS) > WAIT_BUDGET_MS {
            let label = if job_status.is_empty() {
                "queued"
            } else {
                job_status.as_str()
            };
            return pending_result(job_id, is_video, label, waited_ms / 1000, None);
        }
        io.sleep_ms(POLL_INTERVAL_MS);
        waited_ms = waited_ms.saturating_add(POLL_INTERVAL_MS);
    }
}

fn completed_video_result(
    job_id: &str,
    model: &AvailableMediaModel,
    upstream_id: &str,
    body: &Value,
    ctx: &Value,
) -> Value {
    let used_model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&model.id);
    let seconds_prefix = body
        .get("seconds")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .filter(|s| !s.is_empty())
        .map(|s| format!("{s}-second "))
        .unwrap_or_default();

    let upstream_content_path = format!("/v1/videos/{upstream_id}/content");
    let base_url = str_of(ctx, "base_url").trim().trim_end_matches('/');
    let upstream_video_url = body
        .get("video_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| safe_result_url(u));

    let download_url = if !base_url.is_empty() {
        format!("{base_url}/v1/videos/{job_id}/content")
    } else if let Some(u) = upstream_video_url {
        u.to_string()
    } else {
        upstream_content_path.clone()
    };

    let mut stream_meta = json!({
        "id": job_id,
        "provider_plugin_id": model.provider_plugin_id,
        "provider_id": model.provider_id,
        "pool": model.pool,
        "upstream_content_path": upstream_content_path,
        "mime_type": "video/mp4",
    });
    if let Some(u) = upstream_video_url {
        stream_meta["video_url"] = json!(u);
    }

    let text = format!(
        "Generated a {seconds_prefix}video with {used_model}. Download the mp4 from:\n- {download_url}\n"
    );
    mcp_result(text, false, Some(json!({ META_VIDEO_STREAM: stream_meta })))
}

fn pending_result(
    job_id: &str,
    is_video: bool,
    status: &str,
    elapsed_secs: u64,
    retry_after_secs: Option<u64>,
) -> Value {
    let noun = if is_video { "video" } else { "image" };
    let wait_hint = match retry_after_secs {
        Some(s) => format!("in {s}s, call {GENERATION_RESULT} with id \"{job_id}\""),
        None => format!("call {GENERATION_RESULT} with id \"{job_id}\""),
    };
    let text = format!(
        "The {noun} is still being made ({status}, {elapsed_secs}s waited in this call; generation can take a few minutes). It continues on the provider without this call. Don't ask for it again: {wait_hint} to wait for it and get the result."
    );
    mcp_result(text, false, Some(json!({ META_PENDING: job_id })))
}
