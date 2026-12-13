//! `provider-custom` 的 `wasm32` 宿主交互包装层。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, guest::host, result};
use zenpie_plugins_kit::{
    check_non_blank_key, key_outcome, key_outcome_for_response,
    media::parse_media_route_with_operation_id,
    provider::is_allowed_inference_method,
    retry_after_ms, str_of,
    wasm::{
        call_gemini_media, drop_req_body, http_json, http_status_error, optional_key,
        pool_of as kit_pool_of, report_send_failure, settings,
    },
};

use crate::{
    config::{AuthMode, instance, instances, list_presets_payload},
    ui::describe,
};

fn pool_of(args: &Value, default_pool: &str) -> String {
    kit_pool_of(args, default_pool)
}

fn acquire_optional_valid_key(
    pool: &str,
    label: &str,
    auth_mode: AuthMode,
) -> Result<Option<(String, String)>, PluginError> {
    if auth_mode == AuthMode::None {
        return Ok(None);
    }
    let Some((key_id, secret)) = optional_key(pool) else {
        return Ok(None);
    };
    match check_non_blank_key(&secret, label) {
        Ok(valid) => Ok(Some((key_id, valid))),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

pub fn list_providers(_: Value) -> Option<Value> {
    let list: Vec<Value> = instances(&settings("default"))
        .into_iter()
        .map(|i| {
            json!({
                "id": i.id,
                "name": i.label,
                "kind": i.kind,
                "protocols": i.protocols,
                "auth": ["api_key", "none"],
                "quota_supported": false,
                "supports_custom_instances": true,
            })
        })
        .collect();
    result(Ok(Value::Array(list)))
}

pub fn models(args: Value) -> Option<Value> {
    let outcome = (|| {
        let inst = instance(&settings("default"), str_of(&args, "provider-id"))?;
        let pool = pool_of(&args, &inst.id);
        let cred = acquire_optional_valid_key(&pool, &inst.label, inst.auth_mode)?;
        let req_path = inst.models_request_path();
        let secret = cred.as_ref().map(|(_, s)| s.as_str());
        let headers = inst.auth_headers_for_path(&Value::Null, secret, req_path);
        let (status, resp_headers, body) =
            match http_json("GET", &inst.upstream_url(req_path), headers, None, 15_000) {
                Ok(r) => r,
                Err(e) => {
                    if let Some((key_id, _)) = &cred {
                        report_send_failure(&pool, key_id, &e);
                    }
                    return Err(e);
                }
            };
        if matches!(status, 404 | 405) {
            if let Some((key_id, _)) = &cred {
                host::keypool_report(&pool, key_id, "ok", None);
            }
            return Ok(Value::Array(Vec::new()));
        }
        let (outcome, retry) =
            key_outcome_for_response(status, retry_after_ms(&resp_headers), Some(&body));
        if let Some((key_id, _)) = &cred {
            host::keypool_report(&pool, key_id, outcome, retry);
        }
        if status >= 400 {
            let msg = format!("获取 {} 模型列表失败：上游返回 {status}", inst.id);
            return Err(http_status_error(outcome, retry, msg));
        }
        Ok(Value::Array(inst.parse_models_response(&body)?))
    })();
    result(outcome)
}

pub fn call(args: Value) -> Option<Value> {
    let req = &args["req"];
    let outcome = (|| {
        let inst = match instance(&settings("default"), str_of(&args, "provider-id")) {
            Ok(inst) => inst,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        let gateway_path = str_of(req, "url");
        if !is_allowed_inference_method(method, gateway_path) {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-custom 不支持方法 `{method}` 访问 `{gateway_path}`"
            )));
        }
        let pool = pool_of(&args, &inst.id);
        let cred = match acquire_optional_valid_key(&pool, &inst.label, inst.auth_mode) {
            Ok(cred) => cred,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        let key_id = cred.as_ref().map(|(id, _)| id.as_str());
        let secret = cred.as_ref().map(|(_, s)| s.as_str());

        if inst.kind == "gemini"
            && let Some(route) = parse_media_route_with_operation_id(method, gateway_path, true)
        {
            return call_gemini_media(&inst.base_url, route, req, &pool, key_id, secret);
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
            "headers": inst.auth_headers_for_path(&req["headers"], secret, gateway_path),
            "body": body,
            "timeout-ms": req.get("timeout-ms").cloned().unwrap_or(json!(600_000)),
        });
        let resp = match host::http_send(&upstream) {
            Ok(r) => r,
            Err(e) => {
                if let Some(kid) = key_id {
                    report_send_failure(&pool, kid, &e);
                }
                return Err(e);
            }
        };
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        if let Some(kid) = key_id {
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, kid, outcome, retry);
        }
        Ok(resp)
    })();
    result(outcome)
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&settings("default"))))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call_obj = args.get("call").unwrap_or(&args);
    let action = str_of(call_obj, "action");
    match action {
        "list_presets" => return result(Ok(list_presets_payload())),
        "test_connection" => {}
        _ => {
            return result(Err(PluginError::unsupported(format!(
                "自定义模型接口不支持操作 `{action}`"
            ))));
        }
    }

    let cfg = settings("default");
    let explicit_id = call_obj
        .get("inputs")
        .and_then(|v| v.get("provider_id"))
        .or_else(|| call_obj.get("input").and_then(|v| v.get("provider_id")))
        .or_else(|| call_obj.get("provider_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let target_id = match explicit_id {
        Some(id) => id.to_string(),
        None => {
            let list = instances(&cfg);
            let Some(first) = list.first() else {
                return result(Err(PluginError::invalid_input(
                    "尚未配置任何自定义模型接口，请先填写接口地址（api_base）或 instances 后再测试连接",
                )));
            };
            first.id.clone()
        }
    };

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
