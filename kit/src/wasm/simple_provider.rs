use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};

use super::{
    ForwardCall, KeyedJsonReq, acquire_valid_key, bearer_json_headers, drop_req_body,
    fetch_json_with_keypool, forward_inference_call, pool_of as kit_pool_of, run_test_connection,
    settings,
};
use crate::provider::{SimpleProviderSpec, parse_simple_allowlist};
use crate::{check_non_blank_key, key_outcome, str_of};

pub const SIMPLE_METADATA_TIMEOUT_MS: u32 = 15_000;
pub const SIMPLE_CALL_TIMEOUT_MS: u64 = 600_000;

pub fn simple_models<F>(spec: &SimpleProviderSpec, args: &Value, parse_models: F) -> Option<Value>
where
    F: FnOnce(&Value, Option<&[String]>) -> Result<Vec<Value>, PluginError>,
{
    result((|| {
        let pool = kit_pool_of(args, spec.id);
        let allowlist = parse_simple_allowlist(&settings("default"));
        let (key_id, key) =
            acquire_valid_key(&pool, |s| check_non_blank_key(s, spec.display_name))?;
        let body = fetch_json_with_keypool(KeyedJsonReq {
            method: "GET",
            url: spec.models_url,
            headers: bearer_json_headers(&key),
            body: None,
            timeout_ms: SIMPLE_METADATA_TIMEOUT_MS,
            pool: &pool,
            key_id: &key_id,
            error_prefix: spec.models_error_prefix,
        })?;
        Ok(Value::Array(parse_models(&body, allowlist.as_deref())?))
    })())
}

pub fn simple_call<U, H>(
    spec: &SimpleProviderSpec,
    args: &Value,
    allow_method: impl FnOnce(&str, &str) -> bool,
    resolve_url: U,
    build_headers: H,
) -> Option<Value>
where
    U: FnOnce(&str) -> Option<String>,
    H: FnOnce(&Value, &str, &str) -> Vec<Value>,
{
    result((|| {
        let req = &args["req"];
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        let gateway_path = str_of(req, "url");
        if !allow_method(method, gateway_path) {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "{} 不支持方法 `{method}` 访问 `{gateway_path}`",
                spec.plugin_id
            )));
        }
        let Some(url) = resolve_url(gateway_path) else {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "{} 不支持推理路径 `{gateway_path}`",
                spec.plugin_id
            )));
        };
        let pool = kit_pool_of(args, spec.id);
        let (key_id, key) =
            match acquire_valid_key(&pool, |s| check_non_blank_key(s, spec.display_name)) {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
        let upper_method = method.to_ascii_uppercase();
        forward_inference_call(
            ForwardCall {
                req,
                method: &upper_method,
                url: &url,
                headers: build_headers(&req["headers"], &key, gateway_path),
                pool: &pool,
                key_id: Some(&key_id),
                default_timeout_ms: SIMPLE_CALL_TIMEOUT_MS,
            },
            key_outcome,
        )
    })())
}

pub fn simple_post_call(
    spec: &SimpleProviderSpec,
    args: &Value,
    resolve_url: impl FnOnce(&str) -> Option<&'static str>,
    build_headers: impl FnOnce(&Value, &str, &str) -> Vec<Value>,
) -> Option<Value> {
    simple_call(
        spec,
        args,
        |method, _| method.eq_ignore_ascii_case("POST"),
        |path| resolve_url(path).map(str::to_string),
        build_headers,
    )
}

pub fn simple_test_connection<F>(
    spec: &SimpleProviderSpec,
    args: &Value,
    mut run_models: F,
) -> Option<Value>
where
    F: FnMut(&str) -> Option<Value>,
{
    let err_msg = format!("{} 不支持该操作", spec.plugin_id);
    run_test_connection(args, &[spec.id], &err_msg, |pid| {
        run_models(pid).or_else(|| {
            Some(json!({
                "ok": false,
            }))
        })
    })
}
