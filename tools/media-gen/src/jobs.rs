use serde_json::{Value, json};
use zenpie_plugins_kit::media::valid_media_operation_id;
use zenpie_plugins_kit::net::{LruCache, Store, safe_result_url};
use zenpie_plugins_kit::{hex_lower, hmac_sha256, retry_after_ms, sha256_digest, str_of};

use crate::engine::{
    MediaIo, call_provider_http, format_image_data_result, mcp_err, mcp_result,
    provider_error_message,
};
use crate::telemetry::{build_telemetry, effective_upstream_model, mcp_err_with_telemetry};
use crate::{
    AvailableMediaModel, GENERATE_IMAGE, GENERATE_VIDEO, GENERATION_RESULT, META_PENDING,
    META_TELEMETRY, META_VIDEO_STREAM, POLL_HTTP_TIMEOUT_MS, POLL_INTERVAL_MS, WAIT_BUDGET_MS,
    parse_available_media_models,
};

const JOB_CACHE: LruCache = LruCache::new("mem.media.idx", "mem.media.j.", 256);
const JOB_MAC_KEY: &str = "media.job.mac.key";
const JOB_TAG_HEX_LEN: usize = 16;

struct IoStore<'a>(&'a dyn MediaIo);

impl Store for IoStore<'_> {
    fn read(&self, key: &str) -> Option<Vec<u8>> {
        self.0.storage_read(key)
    }

    fn write(&self, key: &str, data: &[u8]) {
        self.0.storage_write(key, data);
    }

    fn delete(&self, key: &str) {
        self.0.storage_delete(key);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedJobId {
    pub is_video: bool,
    pub provider_id: String,
    pub upstream_id: String,
    pub started_unix_secs: u64,
    pub auth_tag: String,
}

fn valid_provider_segment(provider: &str) -> bool {
    !provider.is_empty()
        && provider.len() <= 64
        && provider
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(crate) fn valid_upstream_job_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && valid_media_operation_id(id)
        && !id.contains('%')
        && !id.contains('\\')
        && id
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn load_or_create_mac_key(io: &dyn MediaIo, seed_hint: &str) -> [u8; 32] {
    if let Some(raw) = io.storage_read(JOB_MAC_KEY)
        && raw.len() == 32
    {
        let mut out = [0u8; 32];
        out.copy_from_slice(&raw);
        return out;
    }
    let key = sha256_digest(format!("zenpie-media-job-mac-v1|{seed_hint}").as_bytes());
    io.storage_write(JOB_MAC_KEY, &key);
    key
}

fn load_mac_key(io: &dyn MediaIo) -> Option<[u8; 32]> {
    let raw = io.storage_read(JOB_MAC_KEY)?;
    if raw.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&raw);
    Some(out)
}

fn compute_job_tag(
    key: &[u8; 32],
    is_video: bool,
    provider_id: &str,
    upstream_id: &str,
    started: u64,
    caller_key_id: &str,
) -> String {
    let kind = if is_video { "vid" } else { "img" };
    let msg = format!("{kind}\n{provider_id}\n{upstream_id}\n{started}\n{caller_key_id}");
    let mac = hmac_sha256(key, msg.as_bytes());
    hex_lower(&mac[..JOB_TAG_HEX_LEN / 2])
}

pub fn mint_job_id(
    io: &dyn MediaIo,
    is_video: bool,
    provider_id: &str,
    upstream_id: &str,
    started: u64,
    ctx: &Value,
) -> String {
    let caller_key = str_of(ctx, "caller_key_id").trim();
    let seed = format!(
        "{provider_id}|{upstream_id}|{started}|{caller_key}|{}",
        str_of(ctx, "base_url").trim()
    );
    let key = load_or_create_mac_key(io, &seed);
    let tag = compute_job_tag(
        &key,
        is_video,
        provider_id,
        upstream_id,
        started,
        caller_key,
    );
    let prefix = if is_video { "vid_" } else { "img_" };
    format!("{prefix}{provider_id}.{upstream_id}.{started}.{tag}")
}

fn verify_job_tag(io: &dyn MediaIo, parsed: &ParsedJobId, caller_key_id: &str) -> bool {
    let Some(key) = load_mac_key(io) else {
        return false;
    };
    let expected = compute_job_tag(
        &key,
        parsed.is_video,
        &parsed.provider_id,
        &parsed.upstream_id,
        parsed.started_unix_secs,
        caller_key_id,
    );
    ct_eq(parsed.auth_tag.as_bytes(), expected.as_bytes())
}

pub fn parse_video_job_id(raw: &str) -> Option<ParsedJobId> {
    let trimmed = raw.trim();
    let (is_video, rest) = if let Some(r) = trimmed.strip_prefix("vid_") {
        (true, r)
    } else {
        let r = trimmed.strip_prefix("img_")?;
        (false, r)
    };
    let (provider, tail) = rest.split_once('.')?;
    if !valid_provider_segment(provider) {
        return None;
    }
    let (body_and_started, tag_str) = tail.rsplit_once('.')?;
    if tag_str.len() != JOB_TAG_HEX_LEN
        || !tag_str
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let (upstream_id, started_str) = body_and_started.rsplit_once('.')?;
    if !valid_upstream_job_id(upstream_id) {
        return None;
    }
    let started_unix_secs = started_str.parse::<u64>().ok()?;
    Some(ParsedJobId {
        is_video,
        provider_id: provider.to_string(),
        upstream_id: upstream_id.to_string(),
        started_unix_secs,
        auth_tag: tag_str.to_string(),
    })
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
        "caller_key_id": str_of(ctx, "caller_key_id").trim(),
    });
    JOB_CACHE.put(&IoStore(io), job_id, &rec, started.max(1));
}

fn load_job_record(io: &dyn MediaIo, job_id: &str) -> Option<Value> {
    JOB_CACHE.get(&IoStore(io), job_id, 0)
}

fn delete_job_record(io: &dyn MediaIo, job_id: &str) {
    let storage_key = JOB_CACHE.storage_key(job_id);
    io.storage_delete(&storage_key);
    if let Some(raw) = io.storage_read("mem.media.idx")
        && let Ok(mut idx_val) = serde_json::from_slice::<Value>(&raw)
        && let Some(arr) = idx_val.get_mut("entries").and_then(Value::as_array_mut)
    {
        let before = arr.len();
        arr.retain(|item| item.get("k").and_then(Value::as_str) != Some(storage_key.as_str()));
        if arr.len() != before
            && let Ok(bytes) = serde_json::to_vec(&idx_val)
        {
            io.storage_write("mem.media.idx", &bytes);
        }
    }
}

pub fn execute_generation_result(io: &dyn MediaIo, arguments: &Value, ctx: &Value) -> Value {
    let job_id = str_of(arguments, "id").trim().to_string();
    if job_id.is_empty() {
        return mcp_err(format!(
            "{GENERATION_RESULT} needs the id returned by {GENERATE_IMAGE} or {GENERATE_VIDEO}"
        ));
    }
    let Some(parsed) = parse_video_job_id(&job_id) else {
        return mcp_err(format!(
            "invalid generation job id `{job_id}` (expected vid_<provider>.<id>.<ts>.<tag> or img_<provider>.<id>.<ts>.<tag>)"
        ));
    };

    let caller_key = str_of(ctx, "caller_key_id").trim();
    if !verify_job_tag(io, &parsed, caller_key) {
        return mcp_err(format!(
            "no generation job found for id `{job_id}` under this API key"
        ));
    }

    let stored = load_job_record(io, &job_id);
    if let Some(rec) = &stored {
        let owner = str_of(rec, "caller_key_id").trim();
        if !owner.is_empty() && owner != caller_key {
            return mcp_err(format!(
                "no generation job found for id `{job_id}` under this API key"
            ));
        }
    }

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
        PollJob {
            job_id: &job_id,
            is_video: parsed.is_video,
            model: &model,
            protocol: &protocol,
            upstream_id: &parsed.upstream_id,
            ctx,
            wait_budget_ms: WAIT_BUDGET_MS,
        },
    )
}

fn recover_stateless_model(
    parsed: &ParsedJobId,
    ctx: &Value,
) -> Result<AvailableMediaModel, String> {
    let all = parse_available_media_models(ctx);
    if let Some(m) = all.into_iter().find(|m| {
        m.provider_id.eq_ignore_ascii_case(&parsed.provider_id)
            && if parsed.is_video {
                m.supports_video()
            } else {
                m.supports_image()
            }
    }) {
        return Ok(m);
    }
    Err(format!(
        "provider `{}` is not available for this API key to poll job `{}`",
        parsed.provider_id, parsed.upstream_id
    ))
}

fn is_transient_poll_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("connection")
        || lower.contains("device-unavailable")
        || lower.contains("reset")
}

pub(crate) struct PollJob<'a> {
    pub(crate) job_id: &'a str,
    pub(crate) is_video: bool,
    pub(crate) model: &'a AvailableMediaModel,
    pub(crate) protocol: &'a str,
    pub(crate) upstream_id: &'a str,
    pub(crate) ctx: &'a Value,
    pub(crate) wait_budget_ms: u64,
}

pub(crate) fn poll_generation_job(io: &dyn MediaIo, job: PollJob<'_>) -> Value {
    let PollJob {
        job_id,
        is_video,
        model,
        protocol,
        upstream_id,
        ctx,
        wait_budget_ms,
    } = job;
    let poll_path = format!("/v1/videos/{upstream_id}");
    let start_ms = io.now_ms();
    let mut waited_ms: u64 = 0;

    loop {
        let (status, resp_headers, body) = match call_provider_http(
            io,
            crate::engine::ProviderHttpReq {
                provider_plugin_id: &model.provider_plugin_id,
                provider_id: &model.provider_id,
                pool: &model.pool,
                method: "GET",
                path: &poll_path,
                body: None,
                timeout_ms: POLL_HTTP_TIMEOUT_MS,
            },
        ) {
            Ok(r) => r,
            Err(e) => {
                if is_transient_poll_error(&e) {
                    let elapsed = match (start_ms, io.now_ms()) {
                        (Some(s), Some(now)) => now.saturating_sub(s).max(waited_ms),
                        _ => waited_ms,
                    };
                    return pending_result(
                        job_id,
                        is_video,
                        "in_progress",
                        elapsed / 1000,
                        Some(POLL_INTERVAL_MS / 1000),
                        build_telemetry(model, protocol, None, None, "pending"),
                    );
                }
                return mcp_err_with_telemetry(
                    format!("polling generation job `{job_id}` failed: {e}"),
                    build_telemetry(model, protocol, None, None, "error"),
                );
            }
        };

        let elapsed_ms = match (start_ms, io.now_ms()) {
            (Some(s), Some(now)) => now.saturating_sub(s).max(waited_ms),
            _ => waited_ms,
        };

        if status == 429 {
            let next_wait = retry_after_ms(&resp_headers)
                .unwrap_or(POLL_INTERVAL_MS)
                .max(POLL_INTERVAL_MS);
            if elapsed_ms.saturating_add(next_wait) > wait_budget_ms {
                return pending_result(
                    job_id,
                    is_video,
                    "rate_limited",
                    elapsed_ms / 1000,
                    Some(next_wait.div_ceil(1000)),
                    build_telemetry(model, protocol, Some(status), Some(&body), "pending"),
                );
            }
            io.sleep_ms(next_wait);
            waited_ms = elapsed_ms.saturating_add(next_wait);
            continue;
        }

        if status >= 400 {
            if matches!(status, 404 | 410) {
                delete_job_record(io, job_id);
            }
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
                delete_job_record(io, job_id);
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
                delete_job_record(io, job_id);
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

        if elapsed_ms.saturating_add(POLL_INTERVAL_MS) > wait_budget_ms {
            let label = if job_status.is_empty() {
                "queued"
            } else {
                job_status.as_str()
            };
            return pending_result(
                job_id,
                is_video,
                label,
                elapsed_ms / 1000,
                None,
                build_telemetry(model, protocol, Some(status), Some(&body), "pending"),
            );
        }
        io.sleep_ms(POLL_INTERVAL_MS);
        waited_ms = elapsed_ms.saturating_add(POLL_INTERVAL_MS);
    }
}

pub(crate) fn completed_video_result(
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
    } else {
        format!("/v1/videos/{job_id}/content")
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
