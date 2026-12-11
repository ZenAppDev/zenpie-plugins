//! Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    retry_after_ms, str_of,
    wasm::{
        acquire_key as acquire, bearer_json_headers as bearer, http, report_send_failure, settings,
    },
};

use super::*;

const METADATA_TIMEOUT_MS: u32 = 15_000;
const CALL_TIMEOUT_MS: u64 = 600_000;

fn pool_of(args: &Value, spec: &ProviderSpec) -> String {
    let pool = str_of(&args["cred"], "pool");
    if pool.is_empty() {
        spec.id.to_string()
    } else {
        pool.to_string()
    }
}

fn acquire_valid_key(pool: &str) -> Result<(String, String), PluginError> {
    let (key_id, secret) = acquire(pool)?;
    match check_key(&secret) {
        Ok(key) => Ok((key_id, key)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        let raw_settings = settings("default");
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        let allowlist = parse_allowlist(&raw_settings, spec)?;
        if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
            return Ok(Value::Array(Vec::new()));
        }
        let pool = pool_of(&args, spec);
        let (key_id, key) = acquire_valid_key(&pool)?;
        let (status, headers, body) = match http(
            "GET",
            &spec.models_url(),
            bearer(&key),
            None,
            METADATA_TIMEOUT_MS,
        ) {
            Ok(resp) => resp,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };

        if spec.is_plan && status == 404 {
            host::keypool_report(&pool, &key_id, "ok", None);
            return Ok(Value::Array(alibaba_plan_models(allowlist.as_deref())));
        }

        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            let msg = format!("获取 {} 模型列表失败：HTTP {status}", spec.label);
            return Err(match outcome {
                "unauthorized" => PluginError::new("unauthorized", msg),
                "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(msg, retry),
                _ => PluginError::internal(msg),
            });
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("Alibaba Qwen 模型列表不是合法 JSON"))?;
        let list = catalog_models(&v, allowlist.as_deref());
        if spec.is_plan && list.is_empty() {
            return Ok(Value::Array(alibaba_plan_models(allowlist.as_deref())));
        }
        Ok(Value::Array(list))
    })())
}

const ASYNC_IMAGE_POLL_ROUNDS: usize = 25;
const ASYNC_IMAGE_POLL_MS: u64 = 2_000;

fn json_response(status: u16, body: &Value) -> Value {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let handle = host::body_from_bytes(&bytes);
    json!({
        "status": status,
        "headers": [zenpie_plugins_kit::header("content-type", "application/json")],
        "body": handle,
    })
}

fn drop_req_body(req: &Value) {
    if let Some(handle) = req.get("body").and_then(Value::as_u64) {
        host::body_drop(handle as u32);
    }
}

fn read_req_json(req: &Value) -> Result<Value, PluginError> {
    let Some(handle) = req.get("body").and_then(Value::as_u64) else {
        return Ok(json!({}));
    };
    let raw = host::body_read_all(handle as u32)?;
    serde_json::from_slice(&raw)
        .map_err(|_| PluginError::invalid_input("媒体请求体必须是合法 JSON"))
}

struct MediaLease<'a> {
    pool: &'a str,
    key_id: &'a str,
    key: &'a str,
    timeout_ms: u32,
}

fn send_dashscope_json(
    lease: &MediaLease<'_>,
    method: &str,
    url: &str,
    async_header: bool,
    body: Option<&Value>,
) -> Result<(u16, Value), PluginError> {
    let mut hdrs = vec![zenpie_plugins_kit::header(
        "authorization",
        &format!("Bearer {}", lease.key),
    )];
    if async_header {
        hdrs.push(zenpie_plugins_kit::header("x-dashscope-async", "enable"));
    }
    let (status, resp_headers, parsed) =
        match zenpie_plugins_kit::wasm::http_json(method, url, hdrs, body, lease.timeout_ms) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(lease.pool, lease.key_id, &e);
                return Err(e);
            }
        };
    let (outcome, retry) = key_outcome(status, retry_after_ms(&resp_headers));
    host::keypool_report(lease.pool, lease.key_id, outcome, retry);
    Ok((status, parsed))
}

fn call_media(
    spec: &ProviderSpec,
    route: MediaRoute,
    req: &Value,
    lease: &MediaLease<'_>,
) -> Result<Value, PluginError> {
    match route {
        MediaRoute::ImageGenerations | MediaRoute::ImageEdits => {
            let is_edit = matches!(route, MediaRoute::ImageEdits);
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("wanx2.1-t2i-turbo")
                .to_string();
            let (url, body, is_async) = build_dashscope_image_request(spec, &req_json, is_edit)?;
            let (status, mut upstream) =
                send_dashscope_json(lease, "POST", &url, is_async, Some(&body))?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            if is_async
                && upstream.pointer("/output/results").is_none()
                && let Some(task_id) = upstream
                    .pointer("/output/task_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            {
                let poll_url = dashscope_task_url(spec, &task_id);
                for _ in 0..ASYNC_IMAGE_POLL_ROUNDS {
                    let st = upstream
                        .pointer("/output/task_status")
                        .and_then(Value::as_str)
                        .map(normalize_dashscope_status)
                        .unwrap_or("queued");
                    if matches!(st, "completed" | "failed") {
                        break;
                    }
                    host::sleep_ms(ASYNC_IMAGE_POLL_MS);
                    let (ps, polled) = send_dashscope_json(lease, "GET", &poll_url, false, None)?;
                    if ps >= 400 {
                        return Ok(json_response(ps, &polled));
                    }
                    upstream = polled;
                }
            }
            let normalized = translate_dashscope_image_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoCreate => {
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("wan2.1-t2v-turbo")
                .to_string();
            let (url, body) = build_dashscope_video_request(spec, &req_json)?;
            let (status, upstream) = send_dashscope_json(lease, "POST", &url, true, Some(&body))?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_dashscope_video_create_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoStatus(id) => {
            drop_req_body(req);
            let url = dashscope_task_url(spec, &id);
            let (status, upstream) = send_dashscope_json(lease, "GET", &url, false, None)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            Ok(json_response(
                200,
                &translate_dashscope_task_status_response(&id, &upstream),
            ))
        }
        MediaRoute::VideoContent(id) => {
            drop_req_body(req);
            let url = dashscope_task_url(spec, &id);
            let (status, upstream) = send_dashscope_json(lease, "GET", &url, false, None)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_dashscope_task_status_response(&id, &upstream);
            let Some(video_url) = normalized.get("video_url").and_then(Value::as_str) else {
                return Ok(json_response(
                    409,
                    &json!({"error": {"message": "视频尚未生成完成或缺少下载地址"}}),
                ));
            };
            if !video_url.starts_with("https://") {
                return Err(PluginError::internal("DashScope 返回了非 HTTPS 视频地址"));
            }
            let mut dl_headers = Vec::new();
            if let Some(range) = zenpie_plugins_kit::header_value(&req["headers"], "range") {
                dl_headers.push(zenpie_plugins_kit::header("range", &range));
            }
            if video_url.starts_with(&format!("https://{}/", spec.host)) {
                dl_headers.push(zenpie_plugins_kit::header(
                    "authorization",
                    &format!("Bearer {}", lease.key),
                ));
            }
            let resp = match host::http_send(&json!({
                "method": "GET",
                "url": video_url,
                "headers": dl_headers,
                "body": Value::Null,
                "timeout-ms": lease.timeout_ms,
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(lease.pool, lease.key_id, &e);
                    return Err(e);
                }
            };
            Ok(resp)
        }
    }
}

pub fn call(args: Value) -> Option<Value> {
    result((|| {
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        let req = &args["req"];
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        if !is_allowed_inference_method(method) {
            return Err(PluginError::invalid_input(format!(
                "provider-qwen 推理接口只支持 POST / GET，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        if let Some(route) = parse_media_route(method, gateway_path) {
            let pool = pool_of(&args, spec);
            let (key_id, key) = acquire_valid_key(&pool)?;
            let timeout_ms = req
                .get("timeout-ms")
                .and_then(Value::as_u64)
                .unwrap_or(CALL_TIMEOUT_MS)
                .min(u32::MAX as u64) as u32;
            let lease = MediaLease {
                pool: &pool,
                key_id: &key_id,
                key: &key,
                timeout_ms,
            };
            return call_media(spec, route, req, &lease);
        }
        if !method.eq_ignore_ascii_case("POST") {
            return Err(PluginError::invalid_input(format!(
                "provider-qwen 对话接口 `{gateway_path}` 只支持 POST，收到 `{method}`"
            )));
        }
        let url = upstream_url(spec, gateway_path).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-qwen `{}` 不支持推理路径 `{gateway_path}`",
                spec.id
            ))
        })?;
        let pool = pool_of(&args, spec);
        let (key_id, key) = acquire_valid_key(&pool)?;
        let resp = match host::http_send(&json!({
            "method": "POST",
            "url": url,
            "headers": auth_headers(&req["headers"], &key, gateway_path),
            "body": req.get("body").cloned().unwrap_or(Value::Null),
            "timeout-ms": req.get("timeout-ms").and_then(Value::as_u64).unwrap_or(CALL_TIMEOUT_MS),
        })) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
        host::keypool_report(&pool, &key_id, outcome, retry);
        Ok(resp)
    })())
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    if str_of(call, "action") != "test_connection" {
        return api_key_only(args);
    }
    let target_id = call
        .get("provider_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(QWEN_CN.id);
    let Some(reply) = models(json!({ "provider-id": target_id, "cred": {} })) else {
        return result(Err(PluginError::internal("测试连接未返回结果")));
    };
    match zenpie_plugin::unwrap_result(reply) {
        Ok(list) => {
            let count = list.as_array().map_or(0, Vec::len);
            result(Ok(json!({
                "ok": true,
                "provider_id": target_id,
                "models_count": count,
                "message": format!("已连接到 {target_id}（获取到 {count} 个可用模型）。"),
            })))
        }
        Err(e) => result(Err(e)),
    }
}
