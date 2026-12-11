use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{key_outcome, retry_after_ms, str_of, wasm::settings};

use super::*;

pub fn list_providers(_: Value) -> Option<Value> {
    let list: Vec<Value> = instances(&settings("default"))
        .iter()
        .map(|i| json!({"id": i.id, "kind": i.kind, "protocols": i.protocols(), "auth": ["api_key"]}))
        .collect();
    result(Ok(Value::Array(list)))
}

fn pool_of(args: &Value) -> String {
    let p = str_of(&args["cred"], "pool");
    if p.is_empty() {
        str_of(args, "provider-id").to_string()
    } else {
        p.to_string()
    }
}

pub fn models(args: Value) -> Option<Value> {
    let outcome = (|| {
        let inst = instance(&settings("default"), str_of(&args, "provider-id"))?;
        let pool = pool_of(&args);
        let (key_id, secret) = host::keypool_acquire(&pool)?;
        let req_path = inst.models_request_path();
        let mut headers = inst.auth_headers_for_path(&Value::Null, &secret, req_path);
        headers.push(header("accept", "application/json"));
        let (status, resp_headers, body) = match zenpie_plugins_kit::wasm::http_json(
            "GET",
            &inst.upstream_url(req_path),
            headers,
            None,
            15_000,
        ) {
            Ok(r) => r,
            Err(e) => {
                host::keypool_report(&pool, &key_id, "transient-error", None);
                return Err(e);
            }
        };
        if matches!(status, 404 | 405) {
            host::keypool_report(&pool, &key_id, "ok", None);
            return Ok(Value::Array(Vec::new()));
        }
        let (outcome, retry) = key_outcome(status, retry_after_ms(&resp_headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            let msg = format!("获取 {} 模型列表失败：上游返回 {status}", inst.id);
            return Err(match status {
                401 | 403 => PluginError::new("unauthorized", msg),
                429 => PluginError::quota_exhausted(msg, retry),
                _ => PluginError::internal(msg),
            });
        }
        Ok(Value::Array(parse_models_response(&inst, &body)?))
    })();
    result(outcome)
}

fn json_response(status: u16, body: &Value) -> Value {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let handle = host::body_from_bytes(&bytes);
    json!({
        "status": status,
        "headers": [header("content-type", "application/json")],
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

fn send_gemini_json(
    method: &str,
    url: &str,
    secret: &str,
    body: Option<&Value>,
    timeout_ms: u32,
    pool: &str,
    key_id: &str,
) -> Result<(u16, Value), PluginError> {
    let headers = vec![header("x-goog-api-key", secret)];
    let (status, resp_headers, parsed) =
        match zenpie_plugins_kit::wasm::http_json(method, url, headers, body, timeout_ms) {
            Ok(r) => r,
            Err(e) => {
                host::keypool_report(pool, key_id, "transient-error", None);
                return Err(e);
            }
        };
    let (outcome, retry) = key_outcome(status, retry_after_ms(&resp_headers));
    host::keypool_report(pool, key_id, outcome, retry);
    Ok((status, parsed))
}

fn call_gemini_media(
    inst: &Instance,
    route: MediaRoute,
    req: &Value,
    pool: &str,
    key_id: &str,
    secret: &str,
) -> Result<Value, PluginError> {
    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(600_000)
        .min(u32::MAX as u64) as u32;
    match route {
        MediaRoute::ImageGenerations | MediaRoute::ImageEdits => {
            let is_edit = matches!(route, MediaRoute::ImageEdits);
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("imagen-3.0-generate-002")
                .to_string();
            let (url, body, is_gen_content) = build_gemini_image_request(inst, &req_json, is_edit)?;
            let (status, upstream) =
                send_gemini_json("POST", &url, secret, Some(&body), timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_gemini_image_response(&model, &upstream, is_gen_content)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoCreate => {
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("veo-2.0-generate-001")
                .to_string();
            let (url, body) = build_gemini_veo_create_request(inst, &req_json)?;
            let (status, upstream) =
                send_gemini_json("POST", &url, secret, Some(&body), timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_gemini_veo_create_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoStatus(op_id) => {
            drop_req_body(req);
            let url = gemini_veo_operation_url(inst, &op_id)?;
            let (status, upstream) =
                send_gemini_json("GET", &url, secret, None, timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_gemini_veo_status_response(&op_id, &upstream);
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoContent(op_id) => {
            drop_req_body(req);
            let poll_url = gemini_veo_operation_url(inst, &op_id)?;
            let (status, upstream) =
                send_gemini_json("GET", &poll_url, secret, None, timeout_ms, pool, key_id)?;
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
            if let Some(range) = zenpie_plugins_kit::header_value(&req["headers"], "range") {
                headers.push(header("range", &range));
            }
            if download_url.contains("generativelanguage.googleapis.com")
                || download_url.starts_with(gemini_api_root(&inst.base_url))
            {
                headers.push(header("x-goog-api-key", secret));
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
                    host::keypool_report(pool, key_id, "transient-error", None);
                    return Err(e);
                }
            };
            Ok(resp)
        }
    }
}

pub fn call(args: Value) -> Option<Value> {
    let outcome = (|| {
        let inst = instance(&settings("default"), str_of(&args, "provider-id"))?;
        let req = &args["req"];
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        let gateway_path = str_of(req, "url");
        if !is_allowed_inference_method(method, gateway_path) {
            return Err(PluginError::invalid_input(format!(
                "provider-std 不支持方法 `{method}` 访问 `{gateway_path}`"
            )));
        }
        let pool = pool_of(&args);
        let (key_id, secret) = host::keypool_acquire(&pool)?;
        if inst.kind == "gemini"
            && let Some(route) = parse_media_route(method, gateway_path)
        {
            return call_gemini_media(&inst, route, req, &pool, &key_id, &secret);
        }
        let body = if method.eq_ignore_ascii_case("GET") {
            drop_req_body(req);
            Value::Null
        } else {
            req.get("body").cloned().unwrap_or(Value::Null)
        };
        let upstream = json!({
            "method": method,
            "url": inst.upstream_url(gateway_path),
            "headers": inst.auth_headers_for_path(&req["headers"], &secret, gateway_path),
            // 句柄直通：客户端请求体不进 Wasm 内存
            "body": body,
            "timeout-ms": req.get("timeout-ms").cloned().unwrap_or(json!(600_000)),
        });
        let resp = match host::http_send(&upstream) {
            Ok(r) => r,
            Err(e) => {
                host::keypool_report(&pool, &key_id, "transient-error", None);
                return Err(e);
            }
        };
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
        host::keypool_report(&pool, &key_id, outcome, retry);
        // 响应句柄原样交回网关（流式 SSE / 视频流直通）；状态码由网关决定是否跨源回退
        Ok(resp)
    })();
    result(outcome)
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&settings("default"))))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    if str_of(call, "action") != "test_connection" {
        return api_key_only(args);
    }
    let target_id = call
        .get("inputs")
        .and_then(|v| v.get("provider_id"))
        .or_else(|| call.get("provider_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("openai");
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
