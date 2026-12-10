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

pub fn call(args: Value) -> Option<Value> {
    let outcome = (|| {
        let inst = instance(&settings("default"), str_of(&args, "provider-id"))?;
        let pool = pool_of(&args);
        let (key_id, secret) = host::keypool_acquire(&pool)?;
        let req = &args["req"];
        let gateway_path = str_of(req, "url");
        let upstream = json!({
            "method": req.get("method").and_then(Value::as_str).unwrap_or("POST"),
            "url": inst.upstream_url(gateway_path),
            "headers": inst.auth_headers_for_path(&req["headers"], &secret, gateway_path),
            // 句柄直通：客户端请求体不进 Wasm 内存
            "body": req.get("body").cloned().unwrap_or(Value::Null),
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
        // 响应句柄原样交回网关（流式 SSE 直通）；状态码由网关决定是否跨源回退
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
                "message": format!("Connected to {target_id} ({count} models available)."),
            })))
        }
        Err(e) => result(Err(e)),
    }
}
