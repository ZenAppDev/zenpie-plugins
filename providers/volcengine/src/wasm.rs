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
            return Ok(Value::Array(ark_plan_seed_models(
                spec,
                allowlist.as_deref(),
            )));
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
            .map_err(|_| PluginError::internal("Volcengine Ark 模型列表不是合法 JSON"))?;
        let list = catalog_models(spec, &v, allowlist.as_deref());
        if spec.is_plan && list.is_empty() {
            return Ok(Value::Array(ark_plan_seed_models(
                spec,
                allowlist.as_deref(),
            )));
        }
        Ok(Value::Array(list))
    })())
}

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

fn send_ark_json(
    method: &str,
    url: &str,
    key: &str,
    body: Option<&Value>,
    timeout_ms: u32,
    pool: &str,
    key_id: &str,
) -> Result<(u16, Value), PluginError> {
    let (status, headers, parsed) = match zenpie_plugins_kit::wasm::http_json(
        method,
        url,
        vec![zenpie_plugins_kit::header(
            "authorization",
            &format!("Bearer {key}"),
        )],
        body,
        timeout_ms,
    ) {
        Ok(r) => r,
        Err(e) => {
            report_send_failure(pool, key_id, &e);
            return Err(e);
        }
    };
    let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
    host::keypool_report(pool, key_id, outcome, retry);
    Ok((status, parsed))
}

fn call_media(
    spec: &ProviderSpec,
    route: MediaRoute,
    req: &Value,
    pool: &str,
    key_id: &str,
    key: &str,
) -> Result<Value, PluginError> {
    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(CALL_TIMEOUT_MS)
        .min(u32::MAX as u64) as u32;
    let url = media_upstream_url(spec, &route);
    match route {
        MediaRoute::ImageGenerations | MediaRoute::ImageEdits => {
            let is_edit = matches!(route, MediaRoute::ImageEdits);
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("doubao-seedream-5-0-260128")
                .to_string();
            let body = build_ark_image_request(&req_json, is_edit)?;
            let (status, upstream) =
                send_ark_json("POST", &url, key, Some(&body), timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            Ok(json_response(
                200,
                &translate_ark_image_response(&model, &upstream),
            ))
        }
        MediaRoute::VideoCreate => {
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("doubao-seedance-1-0-pro-250528")
                .to_string();
            let body = build_ark_video_request(&req_json)?;
            let (status, upstream) =
                send_ark_json("POST", &url, key, Some(&body), timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_ark_video_create_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoStatus(id) => {
            drop_req_body(req);
            let (status, upstream) =
                send_ark_json("GET", &url, key, None, timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            Ok(json_response(
                200,
                &translate_ark_video_status_response(&id, &upstream),
            ))
        }
        MediaRoute::VideoContent(id) => {
            drop_req_body(req);
            let (status, upstream) =
                send_ark_json("GET", &url, key, None, timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_ark_video_status_response(&id, &upstream);
            let Some(video_url) = normalized.get("video_url").and_then(Value::as_str) else {
                return Ok(json_response(
                    409,
                    &json!({"error": {"message": "视频尚未生成完成或缺少下载地址"}}),
                ));
            };
            if !video_url.starts_with("https://") {
                return Err(PluginError::internal(
                    "Volcengine Ark 返回了非 HTTPS 视频地址",
                ));
            }
            let mut dl_headers = Vec::new();
            if let Some(range) = zenpie_plugins_kit::header_value(&req["headers"], "range") {
                dl_headers.push(zenpie_plugins_kit::header("range", &range));
            }
            if video_url.starts_with("https://ark.cn-beijing.volces.com/") {
                dl_headers.push(zenpie_plugins_kit::header(
                    "authorization",
                    &format!("Bearer {key}"),
                ));
            }
            let resp = match host::http_send(&json!({
                "method": "GET",
                "url": video_url,
                "headers": dl_headers,
                "body": Value::Null,
                "timeout-ms": timeout_ms,
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(pool, key_id, &e);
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
                "provider-volcengine 推理接口只支持 POST / GET，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        if let Some(route) = parse_media_route(method, gateway_path) {
            let pool = pool_of(&args, spec);
            let (key_id, key) = acquire_valid_key(&pool)?;
            return call_media(spec, route, req, &pool, &key_id, &key);
        }
        if !method.eq_ignore_ascii_case("POST") {
            return Err(PluginError::invalid_input(format!(
                "provider-volcengine 对话接口 `{gateway_path}` 只支持 POST，收到 `{method}`"
            )));
        }
        let url = upstream_url(spec, gateway_path).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-volcengine `{}` 不支持推理路径 `{gateway_path}`",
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
        .unwrap_or(CODING.id);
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
