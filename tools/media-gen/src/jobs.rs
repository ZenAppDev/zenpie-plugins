//! 异步生图/生视频任务 ID 编码、易失存储记录与 `<= 20s` 轮询结果构造。

use serde_json::{Value, json};
use zenpie_plugins_kit::net::safe_result_url;
use zenpie_plugins_kit::{retry_after_ms, sha256_hex_prefix, str_of};

use crate::engine::{
    MediaIo, call_provider_http, format_image_data_result, mcp_err, mcp_result,
    provider_error_message,
};
use crate::telemetry::{build_telemetry, effective_upstream_model, mcp_err_with_telemetry};
use crate::{
    AvailableMediaModel, GENERATE_IMAGE, GENERATE_VIDEO, GENERATION_RESULT, META_PENDING,
    META_TELEMETRY, META_VIDEO_STREAM, POLL_INTERVAL_MS, WAIT_BUDGET_MS,
    parse_available_media_models,
};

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

pub(crate) fn format_job_id(
    is_video: bool,
    provider_id: &str,
    upstream_id: &str,
    started: u64,
) -> String {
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

pub(crate) fn save_job_record(
    io: &dyn MediaIo,
    job_id: &str,
    model: &AvailableMediaModel,
    protocol: &str,
    upstream_id: &str,
    started: u64,
    ctx: &Value,
) {
    let rec = json!({
        "provider_plugin_id": model.provider_plugin_id,
        "provider_id": model.provider_id,
        "pool": model.pool,
        "model": model.id,
        "upstream_model": effective_upstream_model(model),
        "protocol": protocol,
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
    let default_protocol = if parsed.is_video {
        "videos"
    } else {
        "images_generations"
    };
    let (model, protocol) = if let Some(rec) = stored {
        let plugin_id = str_of(&rec, "provider_plugin_id").trim().to_string();
        let pool = str_of(&rec, "pool").trim().to_string();
        let id = str_of(&rec, "model").trim().to_string();
        let upstream_model = str_of(&rec, "upstream_model").trim().to_string();
        let saved_proto = str_of(&rec, "protocol").trim().to_string();
        let proto = if saved_proto.is_empty() {
            default_protocol.to_string()
        } else {
            saved_proto
        };
        if !plugin_id.is_empty() {
            (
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
                    upstream_model,
                    output_modalities: vec![if parsed.is_video { "video" } else { "image" }.into()],
                    protocols: Vec::new(),
                    preferred_api: None,
                },
                proto,
            )
        } else {
            match recover_stateless_model(&parsed, ctx) {
                Ok(m) => (m, proto),
                Err(e) => return mcp_err(e),
            }
        }
    } else {
        match recover_stateless_model(&parsed, ctx) {
            Ok(m) => (m, default_protocol.to_string()),
            Err(e) => return mcp_err(e),
        }
    };

    poll_generation_job(
        io,
        &job_id,
        parsed.is_video,
        &model,
        &protocol,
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

pub(crate) fn poll_generation_job(
    io: &dyn MediaIo,
    job_id: &str,
    is_video: bool,
    model: &AvailableMediaModel,
    protocol: &str,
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
                return mcp_err_with_telemetry(
                    format!("polling generation job `{job_id}` failed: {e}"),
                    build_telemetry(model, protocol, None, None, "error"),
                );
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
                    build_telemetry(model, protocol, Some(status), Some(&body), "pending"),
                );
            }
            io.sleep_ms(next_wait);
            waited_ms = waited_ms.saturating_add(next_wait);
            continue;
        }

        if status >= 400 {
            return mcp_err_with_telemetry(
                format!(
                    "asking after generation ({job_id}): {}",
                    provider_error_message(&body, status)
                ),
                build_telemetry(model, protocol, Some(status), Some(&body), "error"),
            );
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
                    return format_image_data_result(model, used_model, protocol, status, &body);
                }
                return completed_video_result(
                    job_id,
                    model,
                    protocol,
                    status,
                    upstream_id,
                    &body,
                    ctx,
                );
            }
            "failed" | "error" | "canceled" | "cancelled" => {
                let msg = body
                    .pointer("/error/message")
                    .or_else(|| body.get("message"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("the provider reported failure without a reason");
                return mcp_err_with_telemetry(
                    format!(
                        "the {} failed: {msg}",
                        if is_video { "video" } else { "image" }
                    ),
                    build_telemetry(model, protocol, Some(status), Some(&body), "error"),
                );
            }
            _ => {}
        }

        if waited_ms.saturating_add(POLL_INTERVAL_MS) > WAIT_BUDGET_MS {
            let label = if job_status.is_empty() {
                "queued"
            } else {
                job_status.as_str()
            };
            return pending_result(
                job_id,
                is_video,
                label,
                waited_ms / 1000,
                None,
                build_telemetry(model, protocol, Some(status), Some(&body), "pending"),
            );
        }
        io.sleep_ms(POLL_INTERVAL_MS);
        waited_ms = waited_ms.saturating_add(POLL_INTERVAL_MS);
    }
}

fn completed_video_result(
    job_id: &str,
    model: &AvailableMediaModel,
    protocol: &str,
    upstream_status: u16,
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
    mcp_result(
        text,
        false,
        Some(json!({
            META_VIDEO_STREAM: stream_meta,
            META_TELEMETRY: build_telemetry(
                model,
                protocol,
                Some(upstream_status),
                Some(body),
                "completed",
            ),
        })),
    )
}

fn pending_result(
    job_id: &str,
    is_video: bool,
    status: &str,
    elapsed_secs: u64,
    retry_after_secs: Option<u64>,
    telemetry: Value,
) -> Value {
    let noun = if is_video { "video" } else { "image" };
    let wait_hint = match retry_after_secs {
        Some(s) => format!("in {s}s, call {GENERATION_RESULT} with id \"{job_id}\""),
        None => format!("call {GENERATION_RESULT} with id \"{job_id}\""),
    };
    let text = format!(
        "The {noun} is still being made ({status}, {elapsed_secs}s waited in this call; generation can take a few minutes). It continues on the provider without this call. Don't ask for it again: {wait_hint} to wait for it and get the result."
    );
    mcp_result(
        text,
        false,
        Some(json!({
            META_PENDING: job_id,
            META_TELEMETRY: telemetry,
        })),
    )
}
