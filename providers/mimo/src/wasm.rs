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

fn acquire_valid_key(spec: &ProviderSpec, pool: &str) -> Result<(String, String), PluginError> {
    kit_acquire_valid_key(pool, |secret| check_key(spec, secret))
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
        let (key_id, key) = acquire_valid_key(spec, &pool)?;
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

        // Token Plan 上游不支持或尚未开放 /v1/models（返回 404 或空列表）时，保留 Key 健康并回退内置种子目录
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
                "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(msg, retry),
                _ => PluginError::internal(msg),
            });
        }

        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("Xiaomi MiMo 模型列表不是合法 JSON"))?;
        let list = catalog_models(spec, Some(&v), allowlist.as_deref());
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
                "provider-mimo 推理接口只支持 POST，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        let url = upstream_url(spec, gateway_path).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-mimo `{}` 不支持推理路径 `{gateway_path}`",
                spec.id
            ))
        })?;
        let pool = pool_of(&args, spec);
        let (key_id, key) = acquire_valid_key(spec, &pool)?;
        let body_val = match req.get("body").and_then(Value::as_u64) {
            Some(handle) if should_sanitize_inference_body(gateway_path) => {
                let raw = host::body_read_all(handle as u32)?;
                let rewritten = sanitize_inference_body(gateway_path, &raw);
                let final_bytes = rewritten.as_deref().unwrap_or(&raw);
                json!(host::body_from_bytes(final_bytes))
            }
            _ => req.get("body").cloned().unwrap_or(Value::Null),
        };
        let resp = match host::http_send(&json!({
            "method": "POST",
            "url": url,
            "headers": auth_headers(&req["headers"], &key, gateway_path),
            "body": body_val,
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
        let (key_id, key) = match acquire_valid_key(spec, &pool) {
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
                "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(msg, retry),
                _ => PluginError::internal(msg),
            });
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("Xiaomi MiMo 配额响应不是合法 JSON"))?;
        if spec.is_plan {
            parse_token_plan_quota(spec, &v)
        } else {
            parse_payg_balance(spec, &v)
        }
    })())
}

fn validate_date_opt(raw: Option<&str>, field: &str) -> Result<Option<String>, PluginError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let b = s.as_bytes();
    let valid = b.len() == 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit);
    if !valid {
        return Err(PluginError::invalid_input(format!(
            "`{field}` 日期格式必须是 YYYY-MM-DD"
        )));
    }
    Ok(Some(s.to_string()))
}

fn build_daily_url(path: &str, start: Option<&str>, end: Option<&str>) -> String {
    let mut params = Vec::new();
    if let Some(s) = start {
        params.push(format!("start_date={s}"));
    }
    if let Some(e) = end {
        params.push(format!("end_date={e}"));
    }
    if params.is_empty() {
        format!("https://{}{path}", PAYG.host)
    } else {
        format!("https://{}{path}?{}", PAYG.host, params.join("&"))
    }
}

fn invoke_daily_usage(call: &Value) -> Result<Value, PluginError> {
    let inputs = call.get("inputs").unwrap_or(call);
    let start = validate_date_opt(
        inputs
            .get("start_date")
            .and_then(Value::as_str)
            .or_else(|| call.get("start_date").and_then(Value::as_str)),
        "start_date",
    )?;
    let end = validate_date_opt(
        inputs
            .get("end_date")
            .and_then(Value::as_str)
            .or_else(|| call.get("end_date").and_then(Value::as_str)),
        "end_date",
    )?;
    let pool = str_of(call, "pool");
    let pool = if pool.is_empty() { PAYG.id } else { pool };
    let (key_id, key) = acquire_valid_key(&PAYG, pool)?;

    let usage_url = build_daily_url("/v1/platform/usage/daily", start.as_deref(), end.as_deref());
    let (u_status, u_headers, u_body) =
        match http("GET", &usage_url, bearer(&key), None, METADATA_TIMEOUT_MS) {
            Ok(resp) => resp,
            Err(e) => {
                report_send_failure(pool, &key_id, &e);
                return Err(e);
            }
        };
    let (u_outcome, u_retry) = key_outcome(u_status, retry_after_ms(&u_headers));
    if u_outcome == "unauthorized" {
        host::keypool_report(pool, &key_id, "unauthorized", None);
        return Err(PluginError::new(
            "unauthorized",
            format!("查询 MiMo 每日用量失败：HTTP {u_status}"),
        ));
    }
    let usage_json = if u_status < 400 {
        serde_json::from_slice::<Value>(&u_body).ok()
    } else {
        None
    };

    // 拉取 /v1/platform/bill/daily 作为账单明细补充或 usage 不可用时的回退
    let bill_url = build_daily_url("/v1/platform/bill/daily", start.as_deref(), end.as_deref());
    let bill_resp = http("GET", &bill_url, bearer(&key), None, METADATA_TIMEOUT_MS);
    let bill_json = match bill_resp {
        Ok((b_status, b_headers, b_body)) => {
            if usage_json.is_none() && b_status >= 400 {
                let (b_outcome, b_retry) = key_outcome(b_status, retry_after_ms(&b_headers));
                host::keypool_report(pool, &key_id, b_outcome, b_retry);
                return Err(match b_outcome {
                    "unauthorized" => PluginError::new(
                        "unauthorized",
                        format!("查询 MiMo 每日账单失败：HTTP {b_status}"),
                    ),
                    "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(
                        format!("查询 MiMo 每日用量限流：HTTP {b_status}"),
                        b_retry,
                    ),
                    _ => PluginError::internal(format!(
                        "查询 MiMo 每日用量失败（usage HTTP {u_status}，bill HTTP {b_status}）"
                    )),
                });
            }
            if b_status < 400 {
                serde_json::from_slice::<Value>(&b_body).ok()
            } else {
                None
            }
        }
        Err(e) => {
            if usage_json.is_none() {
                report_send_failure(pool, &key_id, &e);
                return Err(match u_outcome {
                    "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(
                        format!("查询 MiMo 每日用量限流：HTTP {u_status}"),
                        u_retry,
                    ),
                    _ => e,
                });
            }
            None
        }
    };

    if usage_json.is_none() && bill_json.is_none() {
        host::keypool_report(pool, &key_id, u_outcome, u_retry);
        return Err(PluginError::internal(
            "MiMo 用量与账单接口均未返回有效 JSON",
        ));
    }

    host::keypool_report(pool, &key_id, "ok", None);
    Ok(parse_daily_usage_summary(
        usage_json.as_ref(),
        bill_json.as_ref(),
        start.as_deref(),
        end.as_deref(),
    ))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    match str_of(call, "action") {
        "test_connection" => {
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
        "query_daily_usage" => result(invoke_daily_usage(call)),
        _ => api_key_only(args),
    }
}
