//! Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    quota::QuotaReply,
    retry_after_ms, str_of,
    wasm::{
        ForwardCall, KeyedJsonReq, acquire_valid_key as kit_acquire_valid_key,
        bearer_json_headers as bearer, drop_req_body, fetch_json_with_keypool,
        forward_inference_call, http, http_status_error, is_unconfigured_error,
        pool_of as kit_pool_of, report_send_failure, run_test_connection, settings,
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

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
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
            return Err(http_status_error(
                outcome,
                retry,
                format!("获取 {} 模型列表失败：HTTP {status}", spec.label),
            ));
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
        let req = &args["req"];
        let spec = match resolve_provider(str_of(&args, "provider-id")) {
            Ok(s) => s,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        if !is_allowed_inference_method(method) {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-stepfun 推理接口只支持 POST，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        let Some(url) = upstream_url(spec, gateway_path) else {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-stepfun `{}` 不支持推理路径 `{gateway_path}`",
                spec.id
            )));
        };
        let pool = pool_of(&args, spec);
        let (key_id, key) = match acquire_valid_key(&pool) {
            Ok(pair) => pair,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        forward_inference_call(
            ForwardCall {
                req,
                method: "POST",
                url: &url,
                headers: auth_headers(&req["headers"], &key, gateway_path),
                pool: &pool,
                key_id: Some(&key_id),
                default_timeout_ms: CALL_TIMEOUT_MS,
            },
            key_outcome,
        )
    })())
}

pub fn quota(args: Value) -> Option<Value> {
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
        let url = spec.quota_url();
        let err_prefix = format!("查询 {} 配额失败", spec.label);
        let v = fetch_json_with_keypool(KeyedJsonReq {
            method: "GET",
            url: &url,
            headers: bearer(&key),
            body: None,
            timeout_ms: METADATA_TIMEOUT_MS,
            pool: &pool,
            key_id: &key_id,
            error_prefix: &err_prefix,
        })?;
        if spec.is_plan {
            parse_plan_usage(spec, &v)
        } else {
            parse_accounts_balance(spec, &v)
        }
    })())
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    run_test_connection(
        &args,
        &[PLAN_CN.id, PAYG_CN.id, PLAN_GLOBAL.id, PAYG_GLOBAL.id],
        "provider-stepfun 不支持该操作",
        |pid| models(json!({ "provider-id": pid, "cred": {} })),
    )
}
