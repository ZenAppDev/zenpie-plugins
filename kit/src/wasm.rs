//! Wasm 端宿主能力封装（仅在 `wasm32` 目标编译）。
//!
//! 统一承载 HTTP 请求、有界 BodyHandle 读写（防句柄泄漏与 OOM）、KeyPool 凭证领取与校验、
//! JSON 响应封装及存储读写，消除多插件之间的 Wasm 胶水代码重复。

pub mod oauth;

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};

use crate::str_of;

const READ_CHUNK_BYTES: usize = 16 * 1024;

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

/// 发请求并读完整个响应体，返回 `(status, headers, body bytes)`；读取出错也会释放响应句柄。
pub fn http(
    method: &str,
    url: &str,
    headers: Vec<Value>,
    body: Option<&[u8]>,
    timeout_ms: u32,
) -> Result<(u16, Value, Vec<u8>), PluginError> {
    let handle = body.map(host::body_from_bytes);
    let resp = host::http_send(&json!({
        "method": method, "url": url, "headers": headers, "body": handle, "timeout-ms": timeout_ms,
    }))?;
    let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
    let body_handle = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;
    let body = read_body_bounded(body_handle, usize::MAX, "响应体过大")?;
    Ok((
        status,
        resp.get("headers").cloned().unwrap_or(Value::Null),
        body,
    ))
}

/// 发 JSON 请求并把响应解析成 JSON（非 JSON 时返回原文字符串）。
pub fn http_json(
    method: &str,
    url: &str,
    mut headers: Vec<Value>,
    body: Option<&Value>,
    timeout_ms: u32,
) -> Result<(u16, Value, Value), PluginError> {
    let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
    if bytes.is_some() {
        headers.push(crate::header("content-type", "application/json"));
    }
    headers.push(crate::header("accept", "application/json"));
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
    secret: Option<&str>,
    body: Option<&Value>,
    timeout_ms: u32,
    pool: &str,
    key_id: Option<&str>,
) -> Result<(u16, Value), PluginError> {
    let mut headers = Vec::new();
    if let Some(s) = secret.filter(|s| !s.is_empty()) {
        headers.push(crate::header("x-goog-api-key", s));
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

/// 统一执行 Google Gemini 规范媒体接口（Imagen `:predict`、Nano Banana `:generateContent`、
/// Veo `:predictLongRunning` / 状态轮询 / 零拷贝视频流下载）并按需向 KeyPool 回报。
pub fn call_gemini_media(
    base_url: &str,
    route: crate::media::MediaRoute,
    req: &Value,
    pool: &str,
    key_id: Option<&str>,
    secret: Option<&str>,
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
                secret,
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
                secret,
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
                send_gemini_media_json("GET", &url, secret, None, timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_gemini_veo_status_response(&op_id, &upstream);
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoContent(op_id) => {
            drop_req_body(req);
            let poll_url = gemini_veo_operation_url(base_url, &op_id)?;
            let (status, upstream) =
                send_gemini_media_json("GET", &poll_url, secret, None, timeout_ms, pool, key_id)?;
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
            if let Some(s) = secret.filter(|s| !s.is_empty())
                && (download_url.contains("generativelanguage.googleapis.com")
                    || download_url.starts_with(crate::provider::gemini_api_root(base_url)))
            {
                headers.push(crate::header("x-goog-api-key", s));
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
                        host::keypool_report(pool, kid, "transient-error", None);
                    }
                    return Err(e);
                }
            };
            Ok(resp)
        }
    }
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

/// 零拷贝转发推理请求并统一保障请求体句柄释放、传输错误回报与 KeyPool 状态上报。
pub fn forward_inference_call(
    call: ForwardCall<'_>,
    outcome_fn: impl FnOnce(u16, Option<u64>) -> (&'static str, Option<u64>),
) -> Result<Value, PluginError> {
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

/// [`fetch_json_with_keypool`] 的元数据 JSON 请求参数包。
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

/// 带 KeyPool 健康状态回报的元数据 JSON 请求（自动检查 402/429 额度耗尽响应体并映射为规范错误）。
pub fn fetch_json_with_keypool(req: KeyedJsonReq<'_>) -> Result<Value, PluginError> {
    let (status, resp_headers, parsed) =
        match http_json(req.method, req.url, req.headers, req.body, req.timeout_ms) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(req.pool, req.key_id, &e);
                return Err(e);
            }
        };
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

/// 零拷贝转发视频流内容下载（保留客户端 `Range` 头，并按需附加鉴权头）。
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
