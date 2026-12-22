mod oauth_flow;

use zenpie_plugin::guest::host;
use zenpie_plugin::result;
use zenpie_plugins_kit::wasm::{
    BoundedInspectDecision, acquire_key as acquire, drop_req_body, http,
    inspect_bounded_200_response, inspect_small_error_body, read_body_bounded, report_send_failure,
    run_test_connection, settings,
};
use zenpie_plugins_kit::{header, is_confirmed_quota_exhaustion, retry_after_ms, str_of};

use super::*;
use crate::routing::{extract_error_code_from_value, map_biz_http_status};
use oauth_flow::resolve_key_or_report;
pub use oauth_flow::{authorize, finish, refresh};

const METADATA_TIMEOUT_MS: u32 = 15_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const CHUNK: usize = 16 * 1024;
const MAX_PAT_RETRY_BODY_BYTES: usize = 32 * 1024 * 1024;
const ERROR_INSPECT_CAP: usize = 16 * 1024;

fn now_unix_secs(args: &Value) -> u64 {
    args.get("now-unix-secs")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0)
        .map_or(0, |n| n as u64)
}

fn current_settings() -> Result<PluginSettings, PluginError> {
    PluginSettings::parse(&settings("default"))
}

fn spec_of(args: &Value) -> Result<&'static ProviderSpec, PluginError> {
    let cfg = current_settings()?;
    let id = str_of(args, "provider-id");
    if let Some(spec) = resolve_provider(id, cfg) {
        return Ok(spec);
    }
    if let Some(disabled) = PROVIDERS.iter().find(|p| p.id == id) {
        return Err(PluginError::invalid_input(format!(
            "当前区域设置 `region = {}` 未启用 `{}`（请在插件设置切换 region 为 `{}` 或 `both`）",
            cfg.region.as_str(),
            disabled.id,
            disabled.site.region_code()
        )));
    }
    Err(PluginError::invalid_input(format!(
        "provider-glm 没有 `{id}` 这个 provider（可用：{}、glm、glm-coding、glm-payg）",
        visible_providers(cfg)
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>()
            .join("、")
    )))
}

fn pool_of(spec: &ProviderSpec, args: &Value) -> String {
    zenpie_plugins_kit::wasm::pool_of(args, spec.id)
}

fn unconfigured_pool_err(spec: &ProviderSpec, pool: &str, e: PluginError) -> PluginError {
    if e.code == "invalid-input" {
        let extra = if spec.supports_oauth() {
            " 或完成 ZCode OAuth 登录"
        } else {
            ""
        };
        PluginError::invalid_input(format!(
            "尚未配置 `{}` 凭据：请在设置页添加 API 密钥（分组 `{pool}`）{extra}",
            spec.id
        ))
    } else {
        e
    }
}

fn acquire_cred(
    spec: &ProviderSpec,
    pool: &str,
) -> Result<(String, StoredCredential), PluginError> {
    let (key_id, secret) = acquire(pool)?;
    match parse_stored_credential(spec, &secret) {
        Ok(cred) => Ok((key_id, cred)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

pub fn list_providers(_: Value) -> Option<Value> {
    result(current_settings().map(providers_payload))
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        let spec = spec_of(&args)?;
        let pool = pool_of(spec, &args);
        let now = now_unix_secs(&args);
        let (key_id, cred) = acquire_cred(spec, &pool)?;
        let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
        let url = format!("{}/models", spec.openai_base());

        let mut force_refresh = false;
        loop {
            let active_key = resolve_key_or_report(&pool, &key_id, &cred, force_refresh, now)?;
            let headers = vec![
                header("accept", "application/json"),
                header("authorization", &format!("Bearer {active_key}")),
            ];
            let (status, resp_headers, body) =
                match http("GET", &url, headers, None, METADATA_TIMEOUT_MS) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
            if matches!(status, 404 | 405) {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(curated_models(spec)));
            }
            if (200..300).contains(&status)
                && let Some(env) = parse_zhipu_envelope(&body)
            {
                let mapped_status = zhipu_code_status(env.code);
                if is_pat && mapped_status == 401 && !force_refresh {
                    force_refresh = true;
                    continue;
                }
                let (outcome, retry) = key_outcome(mapped_status, Some(env.code), None);
                host::keypool_report(&pool, &key_id, outcome, retry);
                return Err(match outcome {
                    "unauthorized" => PluginError::new("unauthorized", env.msg),
                    "quota-exhausted" | "rate-limited" => {
                        PluginError::quota_exhausted(env.msg, retry)
                    }
                    _ => PluginError::internal(env.msg),
                });
            }
            if is_pat && status == 401 && !force_refresh {
                force_refresh = true;
                continue;
            }
            let biz_code = if status >= 400 {
                extract_error_code(&body)
            } else {
                None
            };
            let (outcome, retry) = key_outcome(status, biz_code, retry_after_ms(&resp_headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let message = format!("获取 GLM 模型列表失败：上游返回 {status}");
                return Err(match outcome {
                    "unauthorized" => PluginError::new("unauthorized", message),
                    "quota-exhausted" | "rate-limited" => {
                        PluginError::quota_exhausted(message, retry)
                    }
                    _ => PluginError::internal(message),
                });
            }
            let parsed: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("GLM 模型列表不是合法 JSON"))?;
            let merged = merge_upstream_models(spec, &parsed);
            return if merged.is_empty() {
                Ok(Value::Array(curated_models(spec)))
            } else {
                Ok(Value::Array(merged))
            };
        }
    })())
}

enum Responses200Action {
    RetryPat,
    Done(Option<Value>),
}

fn handle_responses_200(
    mut resp: Value,
    pool: &str,
    key_id: &str,
    can_retry_pat: bool,
) -> Responses200Action {
    if !can_retry_pat {
        let out = inspect_bounded_200_response(
            resp,
            ENVELOPE_INSPECT_CAP,
            pool,
            Some(key_id),
            |bytes, headers| {
                if let Some(env) = parse_zhipu_envelope(bytes) {
                    let mapped = zhipu_code_status(env.code);
                    let normalized = zhipu_error_body(&env);
                    let (outcome, retry) =
                        key_outcome(mapped, Some(env.code), retry_after_ms(headers));
                    BoundedInspectDecision::Replace {
                        status: mapped,
                        body: normalized,
                        outcome,
                        retry_after_ms: retry,
                    }
                } else {
                    BoundedInspectDecision::PassThrough
                }
            },
        );
        return Responses200Action::Done(out);
    }

    let Some(handle) = resp.get("body").and_then(Value::as_u64).map(|h| h as u32) else {
        host::keypool_report(pool, key_id, "ok", None);
        return Responses200Action::Done(result(Ok(resp)));
    };
    let mut bytes = Vec::new();
    let mut buf = [0u8; CHUNK];
    let mut exceeded = false;
    loop {
        match host::body_read_chunk(handle, &mut buf) {
            Ok(Some(n)) => {
                bytes.extend_from_slice(&buf[..n]);
                if bytes.len() > ENVELOPE_INSPECT_CAP {
                    exceeded = true;
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                host::body_drop(handle);
                report_send_failure(pool, key_id, &e);
                return Responses200Action::Done(result(Err(e)));
            }
        }
    }
    if exceeded {
        host::keypool_report(pool, key_id, "ok", None);
        let (read_h, write_h) = host::body_new_pipe();
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("body".into(), json!(read_h));
        }
        host::early_return(&json!({"ok": resp}));
        let mut pipe_err: Option<PluginError> = None;
        for chunk in bytes.chunks(CHUNK) {
            if let Err(e) = host::body_write_chunk(write_h, chunk) {
                pipe_err = Some(e);
                break;
            }
        }
        if pipe_err.is_none() {
            loop {
                match host::body_read_chunk(handle, &mut buf) {
                    Ok(Some(n)) => {
                        if let Err(e) = host::body_write_chunk(write_h, &buf[..n]) {
                            pipe_err = Some(e);
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        pipe_err = Some(e);
                        break;
                    }
                }
            }
        }
        host::body_drop(handle);
        host::body_finish(write_h, pipe_err.as_ref());
        return Responses200Action::Done(None);
    }
    host::body_drop(handle);
    if let Some(env) = parse_zhipu_envelope(&bytes) {
        let mapped = zhipu_code_status(env.code);
        if mapped == 401 {
            return Responses200Action::RetryPat;
        }
        let normalized = zhipu_error_body(&env);
        let (outcome, retry) =
            key_outcome(mapped, Some(env.code), retry_after_ms(&resp["headers"]));
        host::keypool_report(pool, key_id, outcome, retry);
        let rebuilt = host::body_from_bytes(&normalized);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("status".into(), json!(mapped));
            obj.insert("body".into(), json!(rebuilt));
        }
        return Responses200Action::Done(result(Ok(resp)));
    }
    host::keypool_report(pool, key_id, "ok", None);
    let rebuilt = host::body_from_bytes(&bytes);
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("body".into(), json!(rebuilt));
    }
    Responses200Action::Done(result(Ok(resp)))
}

pub fn call(args: Value) -> Option<Value> {
    let req = &args["req"];
    let spec = match spec_of(&args) {
        Ok(s) => s,
        Err(e) => {
            drop_req_body(req);
            return result(Err(e));
        }
    };
    let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
    if !is_allowed_inference_method(method) {
        drop_req_body(req);
        return result(Err(PluginError::invalid_input(format!(
            "provider-glm 推理接口只支持 POST，收到 `{method}`"
        ))));
    }
    let gateway_path = str_of(req, "url");
    let url = match upstream_url(spec, gateway_path) {
        Some(u) => u,
        None => {
            drop_req_body(req);
            return result(Err(
                if gateway_path == RESPONSES_PATH && spec.plan == PlanKind::Payg {
                    PluginError::invalid_input(format!(
                        "`{}`（按量付费）不支持 {RESPONSES_PATH}，请改用 {CHAT_PATH} / {MESSAGES_PATH} 或切换到 Coding Plan",
                        spec.id
                    ))
                } else {
                    PluginError::invalid_input(format!(
                        "provider-glm 不支持推理路径 `{gateway_path}`"
                    ))
                },
            ));
        }
    };
    let pool = pool_of(spec, &args);
    let now = now_unix_secs(&args);
    let (key_id, cred) = match acquire_cred(spec, &pool) {
        Ok(pair) => pair,
        Err(e) => {
            drop_req_body(req);
            return result(Err(e));
        }
    };
    let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
    let timeout = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(CALL_TIMEOUT_MS);

    let buffered_req = if is_pat {
        match req.get("body").and_then(Value::as_u64) {
            Some(h) => match read_body_bounded(
                h as u32,
                MAX_PAT_RETRY_BODY_BYTES,
                "GLM OAuth PAT 请求体超过 32 MiB 上限",
            ) {
                Ok(b) => Some(b),
                Err(e) => return result(Err(e)),
            },
            None => Some(Vec::new()),
        }
    } else {
        None
    };

    let mut force_refresh = false;
    loop {
        let active_key = match resolve_key_or_report(&pool, &key_id, &cred, force_refresh, now) {
            Ok(k) => k,
            Err(e) => return result(Err(e)),
        };
        let body_val = match &buffered_req {
            Some(bytes) => json!(host::body_from_bytes(bytes)),
            None => req.get("body").cloned().unwrap_or(Value::Null),
        };
        let resp = match host::http_send(&json!({
            "method": "POST",
            "url": url,
            "headers": auth_headers(&req["headers"], &active_key, gateway_path),
            "body": body_val,
            "timeout-ms": timeout,
        })) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return result(Err(e));
            }
        };
        let raw_status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        if raw_status == 200
            && matches!(gateway_path, RESPONSES_PATH | CHAT_PATH | MESSAGES_PATH)
            && should_inspect_responses_200(&resp["headers"])
        {
            match handle_responses_200(resp, &pool, &key_id, is_pat && !force_refresh) {
                Responses200Action::RetryPat => {
                    force_refresh = true;
                    continue;
                }
                Responses200Action::Done(out) => return out,
            }
        }
        if is_pat && raw_status == 401 && !force_refresh {
            if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                host::body_drop(h as u32);
            }
            force_refresh = true;
            continue;
        }
        let (resp, biz_code, quota_hit) = if matches!(raw_status, 400 | 403 | 429) {
            let (rebuilt, parsed) = inspect_small_error_body(resp, ERROR_INSPECT_CAP);
            let code = parsed.as_ref().and_then(extract_error_code_from_value);
            let exhausted = parsed.as_ref().is_some_and(is_confirmed_quota_exhaustion);
            (rebuilt, code, exhausted)
        } else {
            (resp, None, false)
        };
        let retry_ms = retry_after_ms(&resp["headers"]);
        let (outcome, retry) = if quota_hit && matches!(raw_status, 400 | 429) {
            ("quota-exhausted", retry_ms)
        } else {
            key_outcome(raw_status, biz_code, retry_ms)
        };
        host::keypool_report(&pool, &key_id, outcome, retry);
        return result(Ok(resp));
    }
}

pub fn quota(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::quota::QuotaReply;
    use zenpie_plugins_kit::wasm::is_unconfigured_error;

    result((|| {
        let spec = spec_of(&args)?;
        let pool = pool_of(spec, &args);
        let (key_id, cred) = match acquire_cred(spec, &pool) {
            Ok(pair) => pair,
            Err(e) => {
                let err = unconfigured_pool_err(spec, &pool, e);
                if is_unconfigured_error(&err) {
                    return Ok(QuotaReply::unconfigured(err.message)
                        .plan(spec.id)
                        .label(spec.label)
                        .quota_pool(Some(pool))
                        .into_value());
                }
                return Err(err);
            }
        };
        let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
        let origin = spec.site.api_origin();
        let now = now_unix_secs(&args);

        let mut force_refresh = false;
        loop {
            let active_key = resolve_key_or_report(&pool, &key_id, &cred, force_refresh, now)?;

            if spec.plan == PlanKind::Payg {
                let url = format!("{origin}/api/biz/account/query-customer-account-report");
                let (status, resp_headers, raw) = match http(
                    "GET",
                    &url,
                    vec![
                        header("accept", "application/json"),
                        header("authorization", &format!("Bearer {active_key}")),
                    ],
                    None,
                    METADATA_TIMEOUT_MS,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
                let data = match unwrap_biz_envelope(status, &raw) {
                    Ok(d) => {
                        host::keypool_report(&pool, &key_id, "ok", None);
                        d
                    }
                    Err(e) => {
                        let biz_code = extract_error_code(&raw);
                        let mapped = map_biz_http_status(status, biz_code);
                        if is_pat && mapped == 401 && !force_refresh {
                            force_refresh = true;
                            continue;
                        }
                        let (outcome, retry) =
                            key_outcome(mapped, biz_code, retry_after_ms(&resp_headers));
                        host::keypool_report(&pool, &key_id, outcome, retry);
                        return Err(e);
                    }
                };
                return payg_balance_view(spec, &data);
            }

            let limit_url = format!("{origin}/api/monitor/usage/quota/limit");
            let (status, resp_headers, raw) = match http(
                "GET",
                &limit_url,
                vec![
                    header("accept", "application/json"),
                    header("authorization", &active_key),
                ],
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let limit_data = match unwrap_biz_envelope(status, &raw) {
                Ok(d) => {
                    host::keypool_report(&pool, &key_id, "ok", None);
                    d
                }
                Err(e) => {
                    let biz_code = extract_error_code(&raw);
                    let mapped = map_biz_http_status(status, biz_code);
                    if is_pat && mapped == 401 && !force_refresh {
                        force_refresh = true;
                        continue;
                    }
                    let (outcome, retry) =
                        key_outcome(mapped, biz_code, retry_after_ms(&resp_headers));
                    host::keypool_report(&pool, &key_id, outcome, retry);
                    return Err(e);
                }
            };
            let subs_data = http(
                "GET",
                &format!("{origin}/api/biz/subscription/list"),
                vec![
                    header("accept", "application/json"),
                    header("authorization", &active_key),
                ],
                None,
                METADATA_TIMEOUT_MS,
            )
            .ok()
            .and_then(|(s, _, b)| unwrap_biz_envelope(s, &b).ok());

            return Ok(coding_quota_view(spec, &limit_data, subs_data.as_ref()));
        }
    })())
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&settings("default"))))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let cfg = match current_settings() {
        Ok(c) => c,
        Err(e) => return result(Err(e)),
    };
    let candidates: Vec<&str> = visible_providers(cfg).into_iter().map(|p| p.id).collect();
    run_test_connection(
        &args,
        &candidates,
        "智谱 GLM 请在设置页调整区域与密钥，或使用浏览器授权登录",
        |id| models(json!({ "provider-id": id, "cred": {} })),
    )
}
