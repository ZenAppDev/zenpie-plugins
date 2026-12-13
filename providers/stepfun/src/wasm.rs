//! Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    retry_after_ms, str_of,
    wasm::{
        acquire_valid_key as kit_acquire_valid_key, bearer_json_headers as bearer, http,
        pool_of as kit_pool_of, report_send_failure, settings,
    },
};

use super::*;

const METADATA_TIMEOUT_MS: u32 = 15_000;
const CALL_TIMEOUT_MS: u64 = 600_000;

fn pool_of(args: &Value, spec: &ProviderSpec) -> String {
    kit_pool_of(args, spec.id)
}

fn acquire_valid_key(pool: &str) -> Result<(String, String), PluginError> {
    kit_acquire_valid_key(pool, check_key)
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
            return Ok(Value::Array(seed_models(allowlist.as_deref())));
        }

        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            let msg = format!("获取 {} 模型列表失败：HTTP {status}", spec.label);
            return Err(match outcome {
                "unauthorized" => PluginError::new("unauthorized", msg),
                "rate-limited" => PluginError::quota_exhausted(msg, retry),
                _ => PluginError::internal(msg),
            });
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("StepFun 模型列表不是合法 JSON"))?;
        let list = catalog_models(&v, allowlist.as_deref());
        if spec.is_plan && list.is_empty() {
            return Ok(Value::Array(seed_models(allowlist.as_deref())));
        }
        Ok(Value::Array(list))
    })())
}

pub fn call(args: Value) -> Option<Value> {
    result((|| {
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        let req = &args["req"];
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        if !is_allowed_inference_method(method) {
            return Err(PluginError::invalid_input(format!(
                "provider-stepfun 推理接口只支持 POST，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        let url = upstream_url(spec, gateway_path).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-stepfun `{}` 不支持推理路径 `{gateway_path}`",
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

pub fn quota(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::quota::QuotaReply;
    use zenpie_plugins_kit::wasm::is_unconfigured_error;

    result((|| {
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        let pool = pool_of(&args, spec);
        let (key_id, key) = match acquire_valid_key(&pool) {
            Ok(pair) => pair,
            Err(e) if is_unconfigured_error(&e) => {
                return Ok(QuotaReply::unconfigured(e.message)
                    .plan(spec.id)
                    .label(spec.label)
                    .quota_pool(Some(pool))
                    .into_value());
            }
            Err(e) => return Err(e),
        };
        let (status, headers, body) = match http(
            "GET",
            &spec.quota_url(),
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
        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            let msg = format!("查询 {} 配额失败：HTTP {status}", spec.label);
            return Err(match outcome {
                "unauthorized" => PluginError::new("unauthorized", msg),
                "rate-limited" => PluginError::quota_exhausted(msg, retry),
                _ => PluginError::internal(msg),
            });
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("StepFun 配额响应不是合法 JSON"))?;
        if spec.is_plan {
            parse_plan_usage(spec, &v)
        } else {
            parse_accounts_balance(spec, &v)
        }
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
        .unwrap_or(PLAN_CN.id);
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
