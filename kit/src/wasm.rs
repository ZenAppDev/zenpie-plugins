//! Wasm 端宿主能力封装（仅在 `wasm32` 目标编译）。
//!
//! 统一承载 HTTP 请求、有界 BodyHandle 读写（防句柄泄漏与 OOM）、KeyPool 凭证领取与校验、
//! JSON 响应封装及存储读写，消除多插件之间的 Wasm 胶水代码重复。

pub mod cas;
pub mod oauth;
pub mod simple_provider;

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};

use crate::str_of;

const READ_CHUNK_BYTES: usize = 16 * 1024;
pub const DEFAULT_HTTP_MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_MODEL_PAGES: usize = 20;

fn has_header(headers: &[Value], name: &str) -> bool {
    headers.iter().any(|h| {
        h.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    })
}

fn push_header_if_absent(headers: &mut Vec<Value>, name: &str, value: &str) {
    if !has_header(headers, name) {
        headers.push(crate::header(name, value));
    }
}

/// 增量读完 `BodyHandle` 并在所有退出路径（EOF / 超限 / 读取出错）强制释放句柄，防止句柄泄漏与 OOM。
pub fn read_body_bounded(
    handle: u32,
    limit: usize,
    over_msg: &str,
) -> Result<Vec<u8>, PluginError> {
    let mut bytes = Vec::new();
    let mut buf = [0u8; READ_CHUNK_BYTES];
    loop {
        match host::body_read_chunk(handle, &mut buf) {
            Ok(Some(n)) => {
                if bytes.len().saturating_add(n) > limit {
                    host::body_drop(handle);
                    return Err(PluginError::internal(over_msg));
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            Ok(None) => {
                host::body_drop(handle);
                return Ok(bytes);
            }
            Err(e) => {
                host::body_drop(handle);
                return Err(e);
            }
        }
    }
}

/// 释放请求对象中的 `body` 句柄（若存在）。
pub fn drop_req_body(req: &Value) {
    if let Some(handle) = req.get("body").and_then(Value::as_u64) {
        host::body_drop(handle as u32);
    }
}

/// 以字节上限读取请求中的 `body` 句柄并解析为 JSON（无 `body` 时返回 `{}`），始终安全释放句柄。
pub fn read_req_json(
    req: &Value,
    max_bytes: usize,
    over_msg: &str,
    invalid_msg: &str,
) -> Result<Value, PluginError> {
    let Some(handle) = req.get("body").and_then(Value::as_u64) else {
        return Ok(json!({}));
    };
    let raw = read_body_bounded(handle as u32, max_bytes, over_msg)?;
    serde_json::from_slice(&raw).map_err(|_| PluginError::invalid_input(invalid_msg))
}

/// 读取媒体请求体并解析为 JSON（上限 `crate::media::MAX_MEDIA_REQ_BYTES`，即 32 MiB）。
///
/// 供各 provider 的媒体分支统一复用，避免每个插件各抄一份参数相同的包装。
pub fn read_media_req_json(req: &Value) -> Result<Value, PluginError> {
    read_req_json(
        req,
        crate::media::MAX_MEDIA_REQ_BYTES,
        "媒体请求体超过 32 MiB 上限",
        "媒体请求体必须是合法 JSON",
    )
}

/// 构造 `application/json` 的 WIT HTTP 响应载荷。
pub fn json_response(status: u16, body: &Value) -> Value {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let handle = host::body_from_bytes(&bytes);
    json!({
        "status": status,
        "headers": [crate::header("content-type", "application/json")],
        "body": handle,
    })
}

pub fn http_bounded(
    method: &str,
    url: &str,
    headers: Vec<Value>,
    body: Option<&[u8]>,
    timeout_ms: u32,
    max_bytes: usize,
) -> Result<(u16, Value, Vec<u8>), PluginError> {
    let handle = body.map(host::body_from_bytes);
    let resp = host::http_send(&json!({
        "method": method, "url": url, "headers": headers, "body": handle, "timeout-ms": timeout_ms,
    }))?;
    let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
    let body_handle = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;
    let body = read_body_bounded(body_handle, max_bytes, "响应体超过上限")?;
    Ok((
        status,
        resp.get("headers").cloned().unwrap_or(Value::Null),
        body,
    ))
}

pub fn http(
    method: &str,
    url: &str,
    headers: Vec<Value>,
    body: Option<&[u8]>,
    timeout_ms: u32,
) -> Result<(u16, Value, Vec<u8>), PluginError> {
    http_bounded(
        method,
        url,
        headers,
        body,
        timeout_ms,
        DEFAULT_HTTP_MAX_BYTES,
    )
}

pub fn http_json(
    method: &str,
    url: &str,
    mut headers: Vec<Value>,
    body: Option<&Value>,
    timeout_ms: u32,
) -> Result<(u16, Value, Value), PluginError> {
    let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
    if bytes.is_some() {
        push_header_if_absent(&mut headers, "content-type", "application/json");
    }
    push_header_if_absent(&mut headers, "accept", "application/json");
    let (status, h, raw) = http(method, url, headers, bytes.as_deref(), timeout_ms)?;
    let v = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
    Ok((status, h, v))
}

pub fn http_post_json_with_optional_pool(
    url: &str,
    payload: &Value,
    pool: &str,
    auth_header: &str,
    bearer_prefix: bool,
    timeout_ms: u32,
) -> Result<u16, String> {
    let mut headers = Vec::new();
    if let Ok((key_id, secret)) = host::keypool_acquire(pool) {
        let trimmed = secret.trim();
        let val = if bearer_prefix {
            format!("Bearer {trimmed}")
        } else {
            trimmed.to_string()
        };
        headers.push(crate::header(auth_header, &val));
        match http_json("POST", url, headers, Some(payload), timeout_ms) {
            Ok((status, hdrs, _)) => {
                let (outcome, retry_ms) = crate::key_outcome(status, crate::retry_after_ms(&hdrs));
                host::keypool_report(pool, &key_id, outcome, retry_ms);
                if (200..300).contains(&status) {
                    Ok(status)
                } else {
                    Err(format!("HTTP {status}"))
                }
            }
            Err(e) => {
                host::keypool_report(pool, &key_id, "transient-error", None);
                Err(e.message)
            }
        }
    } else {
        let (status, _, _) =
            http_json("POST", url, headers, Some(payload), timeout_ms).map_err(|e| e.message)?;
        if (200..300).contains(&status) {
            Ok(status)
        } else {
            Err(format!("HTTP {status}"))
        }
    }
}

/// 读本插件某个模块的设置。
pub fn settings(module: &str) -> Value {
    host::settings(module, None).unwrap_or_else(|_| json!({}))
}

/// 读存储里的 JSON（不存在或损坏时为 `null`）。
pub fn load_json(key: &str) -> Value {
    host::storage_read(key)
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// 写存储 JSON。
pub fn save_json(key: &str, v: &Value) -> Result<(), PluginError> {
    host::storage_write(key, &serde_json::to_vec(v).unwrap_or_default())
}

/// 从调用参数 `cred.pool` 提取 KeyPool 名称，缺失或为空时回退到 `default_pool`。
pub fn pool_of(args: &Value, default_pool: &str) -> String {
    let pool = str_of(&args["cred"], "pool");
    if pool.is_empty() {
        default_pool.to_string()
    } else {
        pool.to_string()
    }
}

/// 从指定 KeyPool 领一把凭据，保留宿主的错误码并注明池名。
pub fn acquire_key(pool: &str) -> Result<(String, String), PluginError> {
    host::keypool_acquire(pool)
        .map_err(|e| PluginError::new(&e.code, format!("KeyPool `{pool}`：{}", e.message)))
}

/// 从指定 KeyPool 领一把凭据并执行格式校验；格式非法时立即向宿主回报 `unauthorized`。
pub fn acquire_valid_key(
    pool: &str,
    check: impl FnOnce(&str) -> Result<String, PluginError>,
) -> Result<(String, String), PluginError> {
    let (key_id, secret) = acquire_key(pool)?;
    match check(&secret) {
        Ok(key) => Ok((key_id, key)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

/// 将上游失败的 KeyPool `outcome` 映射为统一的 [`PluginError`]。
pub fn http_status_error(outcome: &str, retry: Option<u64>, msg: String) -> PluginError {
    match outcome {
        "unauthorized" => PluginError::new("unauthorized", msg),
        "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(msg, retry),
        _ => PluginError::internal(msg),
    }
}

/// 判断 KeyPool 领取错误是否属于尚未配置凭据 / 需重新登录（非上游错误）。
pub fn is_unconfigured_error(err: &PluginError) -> bool {
    matches!(
        err.code.as_str(),
        "invalid-input" | "needs-reauth" | "auth-expired" | "not-found" | "unconfigured"
    )
}

/// 带 Bearer Key 与 JSON Accept 的元数据请求头。
pub fn bearer_json_headers(key: &str) -> Vec<Value> {
    vec![
        crate::header("accept", "application/json"),
        crate::header("authorization", &format!("Bearer {key}")),
    ]
}

/// `http-send` 传输层失败时向宿主回报 `transient-error`（宿主仅记录观测指标，不拉黑 Key，允许安全重试）。
pub fn report_send_failure(pool: &str, key_id: &str, e: &PluginError) {
    if matches!(
        e.code.as_str(),
        "timeout" | "device-unavailable" | "internal"
    ) {
        host::keypool_report(pool, key_id, "transient-error", None);
    }
}

/// 尝试从指定 KeyPool 领一把凭据；仅在池尚未配置（`invalid-input` / `not-found` / `unconfigured`）
/// 或凭据为空白时返回 `Ok(None)`（供免密局域网服务使用）；`quota-exhausted`、`needs-reauth`
/// 等池状态错误必须原样向上传递，供路由器执行故障转移。
pub fn optional_key(pool: &str) -> Result<Option<(String, String)>, PluginError> {
    crate::provider::classify_optional_key_result(acquire_key(pool))
}

fn send_gemini_media_json(
    method: &str,
    url: &str,
    auth_header: Option<(&str, &str)>,
    body: Option<&Value>,
    timeout_ms: u32,
    pool: &str,
    key_id: Option<&str>,
) -> Result<(u16, Value), PluginError> {
    let mut headers = Vec::new();
    if let Some((name, val)) = auth_header
        && !name.is_empty()
        && !val.is_empty()
    {
        headers.push(crate::header(name, val));
    }
    let (status, resp_headers, parsed) = match http_json(method, url, headers, body, timeout_ms) {
        Ok(r) => r,
        Err(e) => {
            if let Some(kid) = key_id {
                host::keypool_report(pool, kid, "transient-error", None);
            }
            return Err(e);
        }
    };
    if let Some(kid) = key_id {
        let (outcome, retry) = crate::key_outcome_for_response(
            status,
            crate::retry_after_ms(&resp_headers),
            Some(&parsed),
        );
        host::keypool_report(pool, kid, outcome, retry);
    }
    Ok((status, parsed))
}

fn should_attach_gemini_download_auth(base_url: &str, download_url: &str) -> bool {
    let Ok(parsed) = crate::net::parse_http_url(download_url) else {
        return false;
    };
    if parsed.host_lower() == "generativelanguage.googleapis.com" {
        return true;
    }
    crate::net::parse_http_url(crate::provider::gemini_api_root(base_url))
        .is_ok_and(|base| parsed.same_origin(&base))
}

pub fn call_gemini_media_with_auth(
    base_url: &str,
    route: crate::media::MediaRoute,
    req: &Value,
    pool: &str,
    key_id: Option<&str>,
    auth_header: Option<(&str, &str)>,
) -> Result<Value, PluginError> {
    use crate::media::{
        MAX_MEDIA_REQ_BYTES, MediaRoute, build_gemini_image_request,
        build_gemini_veo_create_request, gemini_veo_operation_url, gemini_video_download_url,
        translate_gemini_image_response, translate_gemini_veo_create_response,
        translate_gemini_veo_status_response,
    };

    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(600_000)
        .min(u32::MAX as u64) as u32;
    match route {
        MediaRoute::ImageGenerations | MediaRoute::ImageEdits => {
            let is_edit = matches!(route, MediaRoute::ImageEdits);
            let req_json = read_req_json(
                req,
                MAX_MEDIA_REQ_BYTES,
                "媒体请求体超过 32 MiB 上限",
                "媒体请求体必须是合法 JSON",
            )?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("imagen-3.0-generate-002")
                .to_string();
            let (url, body, is_gen_content) =
                build_gemini_image_request(base_url, &req_json, is_edit)?;
            let (status, upstream) = send_gemini_media_json(
                "POST",
                &url,
                auth_header,
                Some(&body),
                timeout_ms,
                pool,
                key_id,
            )?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_gemini_image_response(&model, &upstream, is_gen_content)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoCreate => {
            let req_json = read_req_json(
                req,
                MAX_MEDIA_REQ_BYTES,
                "媒体请求体超过 32 MiB 上限",
                "媒体请求体必须是合法 JSON",
            )?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("veo-2.0-generate-001")
                .to_string();
            let (url, body) = build_gemini_veo_create_request(base_url, &req_json)?;
            let (status, upstream) = send_gemini_media_json(
                "POST",
                &url,
                auth_header,
                Some(&body),
                timeout_ms,
                pool,
                key_id,
            )?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_gemini_veo_create_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoStatus(op_id) => {
            drop_req_body(req);
            let url = gemini_veo_operation_url(base_url, &op_id)?;
            let (status, upstream) =
                send_gemini_media_json("GET", &url, auth_header, None, timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_gemini_veo_status_response(&op_id, &upstream);
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoContent(op_id) => {
            drop_req_body(req);
            let poll_url = gemini_veo_operation_url(base_url, &op_id)?;
            let (status, upstream) = send_gemini_media_json(
                "GET",
                &poll_url,
                auth_header,
                None,
                timeout_ms,
                pool,
                key_id,
            )?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_gemini_veo_status_response(&op_id, &upstream);
            let Some(raw_uri) = normalized.get("video_url").and_then(Value::as_str) else {
                return Ok(json_response(
                    409,
                    &json!({"error": {"message": "视频尚未生成完成或缺少下载地址"}}),
                ));
            };
            let download_url = gemini_video_download_url(raw_uri)?;
            let mut headers = Vec::new();
            if let Some(range) = crate::header_value(&req["headers"], "range") {
                headers.push(crate::header("range", &range));
            }
            if let Some((name, val)) = auth_header
                && !name.is_empty()
                && !val.is_empty()
                && should_attach_gemini_download_auth(base_url, &download_url)
            {
                headers.push(crate::header(name, val));
            }
            let resp = match host::http_send(&json!({
                "method": "GET",
                "url": download_url,
                "headers": headers,
                "body": Value::Null,
                "timeout-ms": timeout_ms,
            })) {
                Ok(r) => r,
                Err(e) => {
                    if let Some(kid) = key_id {
                        report_send_failure(pool, kid, &e);
                    }
                    return Err(e);
                }
            };
            if let Some(kid) = key_id {
                let dl_status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
                let (outcome, retry) =
                    crate::key_outcome(dl_status, crate::retry_after_ms(&resp["headers"]));
                host::keypool_report(pool, kid, outcome, retry);
            }
            Ok(resp)
        }
    }
}

pub fn call_gemini_media(
    base_url: &str,
    route: crate::media::MediaRoute,
    req: &Value,
    pool: &str,
    key_id: Option<&str>,
    secret: Option<&str>,
) -> Result<Value, PluginError> {
    let auth = secret
        .filter(|s| !s.is_empty())
        .map(|s| ("x-goog-api-key", s));
    call_gemini_media_with_auth(base_url, route, req, pool, key_id, auth)
}

/// [`forward_inference_call`] 的调用参数包。
pub struct ForwardCall<'a> {
    pub req: &'a Value,
    pub method: &'a str,
    pub url: &'a str,
    pub headers: Vec<Value>,
    pub pool: &'a str,
    pub key_id: Option<&'a str>,
    pub default_timeout_ms: u64,
}

pub fn forward_inference_call(
    call: ForwardCall<'_>,
    outcome_fn: impl FnOnce(u16, Option<u64>) -> (&'static str, Option<u64>),
) -> Result<Value, PluginError> {
    let gateway_path = str_of(call.req, "url");
    if !gateway_path.is_empty() && !crate::provider::is_safe_gateway_path(gateway_path) {
        drop_req_body(call.req);
        return Err(PluginError::invalid_input(format!(
            "非法网关请求路径：`{gateway_path}`"
        )));
    }
    let is_get = call.method.eq_ignore_ascii_case("GET");
    let body = if is_get {
        drop_req_body(call.req);
        Value::Null
    } else {
        call.req.get("body").cloned().unwrap_or(Value::Null)
    };
    let timeout_ms = call
        .req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(call.default_timeout_ms);
    let resp = match host::http_send(&json!({
        "method": call.method,
        "url": call.url,
        "headers": call.headers,
        "body": body,
        "timeout-ms": timeout_ms,
    })) {
        Ok(r) => r,
        Err(e) => {
            if let Some(kid) = call.key_id {
                report_send_failure(call.pool, kid, &e);
            }
            return Err(e);
        }
    };
    if let Some(kid) = call.key_id {
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let (outcome, retry) = outcome_fn(status, crate::retry_after_ms(&resp["headers"]));
        host::keypool_report(call.pool, kid, outcome, retry);
    }
    Ok(resp)
}

pub enum BoundedInspectDecision {
    PassThrough,
    Replace {
        status: u16,
        body: Vec<u8>,
        outcome: &'static str,
        retry_after_ms: Option<u64>,
    },
}

pub fn inspect_bounded_200_response(
    mut resp: Value,
    inspect_cap: usize,
    pool: &str,
    key_id: Option<&str>,
    inspect: impl FnOnce(&[u8], &Value) -> BoundedInspectDecision,
) -> Option<Value> {
    let Some(handle) = resp.get("body").and_then(Value::as_u64).map(|h| h as u32) else {
        if let Some(kid) = key_id {
            host::keypool_report(pool, kid, "ok", None);
        }
        return result(Ok(resp));
    };
    let mut bytes = Vec::new();
    let mut buf = [0u8; READ_CHUNK_BYTES];
    let mut exceeded = false;
    loop {
        match host::body_read_chunk(handle, &mut buf) {
            Ok(Some(n)) => {
                bytes.extend_from_slice(&buf[..n]);
                if bytes.len() > inspect_cap {
                    exceeded = true;
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                host::body_drop(handle);
                if let Some(kid) = key_id {
                    report_send_failure(pool, kid, &e);
                }
                return result(Err(e));
            }
        }
    }
    if exceeded {
        if let Some(kid) = key_id {
            host::keypool_report(pool, kid, "ok", None);
        }
        let (read_h, write_h) = host::body_new_pipe();
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("body".into(), json!(read_h));
        }
        host::early_return(&json!({"ok": resp}));
        let mut pipe_err: Option<PluginError> = None;
        for chunk in bytes.chunks(READ_CHUNK_BYTES) {
            if let Err(e) = host::body_write_chunk(write_h, chunk) {
                pipe_err = Some(e);
                break;
            }
        }
        if pipe_err.is_none() {
            loop {
                match host::body_read_chunk(handle, &mut buf) {
                    Ok(Some(n)) => {
                        if let Err(e) = host::body_write_chunk(write_h, &buf[..n]) {
                            pipe_err = Some(e);
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        pipe_err = Some(e);
                        break;
                    }
                }
            }
        }
        host::body_drop(handle);
        host::body_finish(write_h, pipe_err.as_ref());
        return None;
    }
    host::body_drop(handle);
    match inspect(&bytes, &resp["headers"]) {
        BoundedInspectDecision::PassThrough => {
            if let Some(kid) = key_id {
                host::keypool_report(pool, kid, "ok", None);
            }
            let rebuilt = host::body_from_bytes(&bytes);
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("body".into(), json!(rebuilt));
            }
            result(Ok(resp))
        }
        BoundedInspectDecision::Replace {
            status,
            body,
            outcome,
            retry_after_ms,
        } => {
            if let Some(kid) = key_id {
                host::keypool_report(pool, kid, outcome, retry_after_ms);
            }
            let rebuilt = host::body_from_bytes(&body);
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("status".into(), json!(status));
                obj.insert("body".into(), json!(rebuilt));
            }
            result(Ok(resp))
        }
    }
}

pub fn inspect_small_error_body(mut resp: Value, max_bytes: usize) -> (Value, Option<Value>) {
    let Some(handle) = resp.get("body").and_then(Value::as_u64).map(|h| h as u32) else {
        return (resp, None);
    };
    let mut bytes = Vec::new();
    let mut buf = [0u8; READ_CHUNK_BYTES];
    let mut read_err = false;
    loop {
        match host::body_read_chunk(handle, &mut buf) {
            Ok(Some(n)) => {
                let keep = n.min(max_bytes.saturating_sub(bytes.len()));
                if keep > 0 {
                    bytes.extend_from_slice(&buf[..keep]);
                }
            }
            Ok(None) => break,
            Err(_) => {
                read_err = true;
                break;
            }
        }
    }
    host::body_drop(handle);
    let parsed = if read_err {
        None
    } else {
        serde_json::from_slice::<Value>(&bytes).ok().or_else(|| {
            let text = String::from_utf8_lossy(&bytes).trim().to_string();
            (!text.is_empty()).then_some(Value::String(text))
        })
    };
    let rebuilt = host::body_from_bytes(&bytes);
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("body".into(), json!(rebuilt));
    }
    (resp, parsed)
}

pub struct KeyedJsonReq<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: Vec<Value>,
    pub body: Option<&'a Value>,
    pub timeout_ms: u32,
    pub pool: &'a str,
    pub key_id: &'a str,
    pub error_prefix: &'a str,
}

pub fn fetch_json_with_keypool(req: KeyedJsonReq<'_>) -> Result<Value, PluginError> {
    let (status, resp_headers, parsed) =
        match http_json(req.method, req.url, req.headers, req.body, req.timeout_ms) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(req.pool, req.key_id, &e);
                return Err(e);
            }
        };
    if status < 400 && crate::is_json_error_envelope(&parsed) {
        let retry = crate::retry_after_ms(&resp_headers);
        let outcome = if crate::is_confirmed_quota_exhaustion(&parsed) {
            "quota-exhausted"
        } else {
            "transient-error"
        };
        host::keypool_report(req.pool, req.key_id, outcome, retry);
        let detail = parsed
            .pointer("/error/message")
            .and_then(Value::as_str)
            .or_else(|| parsed.get("message").and_then(Value::as_str))
            .unwrap_or("上游返回错误信封");
        let msg = format!("{}：{detail}", req.error_prefix);
        return Err(http_status_error(outcome, retry, msg));
    }
    let (outcome, retry) = crate::key_outcome_for_response(
        status,
        crate::retry_after_ms(&resp_headers),
        Some(&parsed),
    );
    host::keypool_report(req.pool, req.key_id, outcome, retry);
    if status >= 400 {
        let msg = format!("{}：上游返回 {status}", req.error_prefix);
        return Err(http_status_error(outcome, retry, msg));
    }
    Ok(parsed)
}

pub fn fetch_anthropic_models_paginated(
    base_url: &str,
    headers: &[Value],
    timeout_ms: u32,
    pool: &str,
    key_id: Option<&str>,
    error_prefix: &str,
) -> Result<Value, PluginError> {
    let mut all = Vec::new();
    let mut after_id: Option<String> = None;
    for _ in 0..MAX_MODEL_PAGES {
        let sep = if base_url.contains('?') { '&' } else { '?' };
        let url = match after_id.as_deref() {
            Some(cursor) => format!(
                "{base_url}{sep}limit=1000&after_id={}",
                crate::percent_encode(cursor)
            ),
            None => format!("{base_url}{sep}limit=1000"),
        };
        let page = match key_id {
            Some(kid) => fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: &url,
                headers: headers.to_vec(),
                body: None,
                timeout_ms,
                pool,
                key_id: kid,
                error_prefix,
            })?,
            None => {
                let (status, _, parsed) =
                    http_json("GET", &url, headers.to_vec(), None, timeout_ms)?;
                if status >= 400 {
                    return Err(PluginError::internal(format!(
                        "{error_prefix}：上游返回 {status}"
                    )));
                }
                parsed
            }
        };
        if let Some(items) = page
            .get("data")
            .and_then(Value::as_array)
            .or_else(|| page.as_array())
        {
            all.extend(items.iter().cloned());
        } else if all.is_empty() {
            return Ok(page);
        }
        let has_more = page
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let next_cursor = page
            .get("last_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (has_more, next_cursor) {
            (true, Some(cursor)) if after_id.as_deref() != Some(cursor) => {
                after_id = Some(cursor.to_string());
            }
            _ => break,
        }
    }
    Ok(json!({ "data": all }))
}

pub fn fetch_gemini_models_paginated(
    base_url: &str,
    headers: &[Value],
    timeout_ms: u32,
    pool: &str,
    key_id: Option<&str>,
    error_prefix: &str,
) -> Result<Value, PluginError> {
    let mut all = Vec::new();
    let mut page_token: Option<String> = None;
    for _ in 0..MAX_MODEL_PAGES {
        let sep = if base_url.contains('?') { '&' } else { '?' };
        let url = match page_token.as_deref() {
            Some(tok) => format!(
                "{base_url}{sep}pageSize=1000&pageToken={}",
                crate::percent_encode(tok)
            ),
            None => format!("{base_url}{sep}pageSize=1000"),
        };
        let page = match key_id {
            Some(kid) => fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: &url,
                headers: headers.to_vec(),
                body: None,
                timeout_ms,
                pool,
                key_id: kid,
                error_prefix,
            })?,
            None => {
                let (status, _, parsed) =
                    http_json("GET", &url, headers.to_vec(), None, timeout_ms)?;
                if status >= 400 {
                    return Err(PluginError::internal(format!(
                        "{error_prefix}：上游返回 {status}"
                    )));
                }
                parsed
            }
        };
        if let Some(items) = page.get("models").and_then(Value::as_array) {
            all.extend(items.iter().cloned());
        } else if all.is_empty() {
            return Ok(page);
        }
        let next_tok = page
            .get("nextPageToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match next_tok {
            Some(tok) if page_token.as_deref() != Some(tok) => {
                page_token = Some(tok.to_string());
            }
            _ => break,
        }
    }
    Ok(json!({ "models": all }))
}

pub fn forward_video_content_download(
    req: &Value,
    download_url: &str,
    auth_header: Option<(&str, &str)>,
    pool: &str,
    key_id: Option<&str>,
    default_timeout_ms: u64,
) -> Result<Value, PluginError> {
    drop_req_body(req);
    let mut headers = Vec::new();
    if let Some(range) = crate::header_value(&req["headers"], "range") {
        headers.push(crate::header("range", &range));
    }
    if let Some((name, value)) = auth_header {
        headers.push(crate::header(name, value));
    }
    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(default_timeout_ms);
    let resp = match host::http_send(&json!({
        "method": "GET",
        "url": download_url,
        "headers": headers,
        "body": Value::Null,
        "timeout-ms": timeout_ms,
    })) {
        Ok(r) => r,
        Err(e) => {
            if let Some(kid) = key_id {
                report_send_failure(pool, kid, &e);
            }
            return Err(e);
        }
    };
    if let Some(kid) = key_id {
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let (outcome, retry) = crate::key_outcome(status, crate::retry_after_ms(&resp["headers"]));
        host::keypool_report(pool, kid, outcome, retry);
    }
    Ok(resp)
}

/// 统一 `ui-decl#invoke-action("test_connection")`：支持多渠道按候选列表依次探测已配置凭据。
pub fn run_test_connection<F>(
    args: &Value,
    candidates: &[&str],
    unsupported_msg: &str,
    mut fetch_models: F,
) -> Option<Value>
where
    F: FnMut(&str) -> Option<Value>,
{
    let call = args.get("call").unwrap_or(args);
    if str_of(call, "action") != "test_connection" {
        return result(Err(PluginError::unsupported(unsupported_msg)));
    }
    let explicit = call
        .get("provider_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let targets: Vec<&str> = match explicit {
        Some(id) => vec![id],
        None => candidates.to_vec(),
    };
    if targets.is_empty() {
        return result(Err(PluginError::invalid_input("未找到可测试的供应商渠道")));
    }

    let mut last_err: Option<PluginError> = None;
    for target_id in &targets {
        let Some(reply) = fetch_models(target_id) else {
            last_err = Some(PluginError::internal("测试连接未返回结果"));
            continue;
        };
        match zenpie_plugin::unwrap_result(reply) {
            Ok(list) => {
                let count = list.as_array().map_or(0, Vec::len);
                return result(Ok(json!({
                    "ok": true,
                    "provider_id": target_id,
                    "models_count": count,
                    "message": format!("已连接到 {target_id}（获取到 {count} 个可用模型）。"),
                })));
            }
            Err(e) => {
                let try_next = explicit.is_none() && is_unconfigured_error(&e);
                last_err = Some(e);
                if !try_next {
                    break;
                }
            }
        }
    }
    result(Err(last_err.unwrap_or_else(|| {
        PluginError::internal("测试连接未返回结果")
    })))
}
