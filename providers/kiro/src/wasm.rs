mod auth;

use serde_json::{Map, Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::provider::is_safe_gateway_path;
use zenpie_plugins_kit::wasm::oauth::next_entropy_at as kit_next_entropy_at;
use zenpie_plugins_kit::wasm::{
    drop_req_body, http, http_status_error, inspect_small_error_body, is_unconfigured_error,
    json_response, load_json, pool_of as kit_pool_of, read_body_bounded, report_send_failure,
    run_test_connection, save_json, settings,
};
use zenpie_plugins_kit::{header, percent_encode, retry_after_ms, sha256_hex_prefix, str_of};

use super::*;
use crate::translate::{
    aggregate_eventstream_to_anthropic_json, format_anthropic_sse_error, key_outcome_for_body,
    key_outcome_for_stream_error,
};
use auth::{
    acquire_credential, ensure_fresh_credential, load_effective_credential, try_refresh_for_pool,
};

pub use auth::{authorize, finish, refresh};

pub(super) const CONTROL_TIMEOUT_MS: u32 = 25_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
const MAX_AGGREGATE_BYTES: usize = 32 * 1024 * 1024;
const ERROR_INSPECT_CAP: usize = 16 * 1024;
const READ_CHUNK_BYTES: usize = 16 * 1024;
const ENTROPY_SEED: &str = "zenpie-provider-kiro-initial-seed";

pub(super) fn pool_of(args: &Value) -> String {
    kit_pool_of(args, PROVIDER_ID)
}

fn natives_key(pool: &str) -> String {
    format!("kiro-native-efforts-{}", sha256_hex_prefix(pool))
}

pub(super) fn next_hex_id(now: i64, prefix: &str, extra: &str) -> String {
    let bytes = kit_next_entropy_at(ENTROPY_SEED, now.max(0) as u64, prefix, extra);
    let mut out = String::with_capacity(prefix.len() + 25);
    out.push_str(prefix);
    out.push('_');
    for b in &bytes[..12] {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let raw_settings = settings("default");
        let cfg = Settings::from_value(&raw_settings);
        let allowlist = parse_allowlist(&raw_settings)?;
        if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
            return Ok(Value::Array(Vec::new()));
        }

        let pool = pool_of(&args);
        let (key_id, base) = acquire_credential(&pool)?;
        let now = args
            .get("now-unix-secs")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let active = load_effective_credential(&pool, &key_id, &base);
        let mut active = ensure_fresh_credential(&cfg, &pool, &key_id, &base, active, now)?;
        let mut refreshed_once = false;

        loop {
            let region = cfg.effective_region(Some(&active)).to_string();
            let mgmt = cfg.resolved_management_base(&region);
            let (status, headers, raw) = match active.auth_kind {
                AuthKind::ApiKey => {
                    let hdrs = kiro_headers(
                        &active.access_token,
                        active.auth_kind,
                        "application/x-amz-json-1.0",
                        Some("KiroControlPlaneBearerService.ListAvailableModels"),
                    );
                    let body = br#"{"origin":"KIRO_CLI"}"#;
                    match http("POST", &mgmt, hdrs, Some(body), CONTROL_TIMEOUT_MS) {
                        Ok(r) => r,
                        Err(e) => {
                            report_send_failure(&pool, &key_id, &e);
                            return Err(e);
                        }
                    }
                }
                AuthKind::SsoOidc | AuthKind::Social | AuthKind::ExternalIdp => {
                    let mut url = format!("{mgmt}/List-Available-Models?origin=KIRO_CLI");
                    if let Some(arn) = cfg.effective_profile_arn(&active) {
                        url.push_str("&profileArn=");
                        url.push_str(&percent_encode(&arn));
                    }
                    let hdrs = kiro_headers(
                        &active.access_token,
                        active.auth_kind,
                        "application/json",
                        None,
                    );
                    match http("GET", &url, hdrs, None, CONTROL_TIMEOUT_MS) {
                        Ok(r) => r,
                        Err(e) => {
                            report_send_failure(&pool, &key_id, &e);
                            return Err(e);
                        }
                    }
                }
            };

            if crate::is_expired_auth_response(status, active.expires_at, now)
                && !refreshed_once
                && active.can_refresh()
            {
                active = try_refresh_for_pool(&cfg, &pool, &key_id, &base, &active, now, true)?;
                refreshed_once = true;
                continue;
            }
            if status == 404 {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(seed_models(allowlist.as_deref())));
            }
            let err_body = if status >= 400 {
                serde_json::from_slice::<Value>(&raw)
                    .ok()
                    .or_else(|| Some(Value::String(String::from_utf8_lossy(&raw).into_owned())))
            } else {
                None
            };
            let (outcome, retry) =
                key_outcome_for_body(status, retry_after_ms(&headers), err_body.as_ref());
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format!("获取 Kiro 模型列表失败：HTTP {status}");
                return Err(http_status_error(outcome, retry, msg));
            }
            let v: Value = serde_json::from_slice(&raw)
                .map_err(|_| PluginError::internal("Kiro 模型列表不是合法 JSON"))?;
            let _ = save_json(&natives_key(&pool), &Value::Object(native_efforts(&v)));
            let list = catalog_models(&v, allowlist.as_deref());
            if list.is_empty() {
                return Ok(Value::Array(seed_models(allowlist.as_deref())));
            }
            return Ok(Value::Array(list));
        }
    })())
}

pub fn call(args: Value) -> Option<Value> {
    let req = &args["req"];
    if let Err(e) = validate_provider_id(str_of(&args, "provider-id")) {
        drop_req_body(req);
        return result(Err(e));
    }
    let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
    if !is_allowed_inference_method(method) {
        drop_req_body(req);
        return result(Err(PluginError::invalid_input(format!(
            "provider-kiro 推理接口只支持 POST，收到 `{method}`"
        ))));
    }
    let gateway_path = str_of(req, "url");
    let clean_path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if !is_safe_gateway_path(gateway_path) || clean_path != MESSAGES_PATH {
        drop_req_body(req);
        return result(Err(PluginError::invalid_input(format!(
            "provider-kiro 仅支持 `{MESSAGES_PATH}`（Anthropic Messages 协议），收到 `{gateway_path}`"
        ))));
    }

    let raw_body = match req.get("body").and_then(Value::as_u64) {
        Some(h) => match read_body_bounded(
            h as u32,
            MAX_REQUEST_BYTES,
            "Kiro 推理请求体超过 32 MiB 上限",
        ) {
            Ok(b) => b,
            Err(e) => return result(Err(e)),
        },
        None => Vec::new(),
    };

    let cfg = Settings::from_value(&settings("default"));
    let pool = pool_of(&args);
    let (key_id, base) = match acquire_credential(&pool) {
        Ok(pair) => pair,
        Err(e) => return result(Err(e)),
    };
    let now = args
        .get("now-unix-secs")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let active = load_effective_credential(&pool, &key_id, &base);
    let mut active = match ensure_fresh_credential(&cfg, &pool, &key_id, &base, active, now) {
        Ok(active) => active,
        Err(e) => return result(Err(e)),
    };
    let profile_arn = cfg.effective_profile_arn(&active);
    let conv_id = next_hex_id(now, "kiro", &pool);
    let natives = match load_json(&natives_key(&pool)) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let prepared = match build_kiro_request(&raw_body, profile_arn.as_deref(), &conv_id, &natives) {
        Ok(p) => p,
        Err(e) => return result(Err(e)),
    };

    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(CALL_TIMEOUT_MS);
    let mut refreshed_once = false;

    loop {
        let region = cfg.effective_region(Some(&active)).to_string();
        let url = cfg.inference_url(&region);
        let headers = kiro_headers(
            &active.access_token,
            active.auth_kind,
            "application/vnd.amazon.eventstream",
            None,
        );
        let resp = match host::http_send(&json!({
            "method": "POST",
            "url": url,
            "headers": headers,
            "body": host::body_from_bytes(&prepared.body),
            "timeout-ms": timeout_ms,
        })) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return result(Err(e));
            }
        };

        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let expired_auth_response = crate::is_expired_auth_response(status, active.expires_at, now);
        if expired_auth_response && !refreshed_once && active.can_refresh() {
            if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                host::body_drop(h as u32);
            }
            match try_refresh_for_pool(&cfg, &pool, &key_id, &base, &active, now, true) {
                Ok(fresh) => {
                    active = fresh;
                    refreshed_once = true;
                    continue;
                }
                Err(e) => return result(Err(e)),
            }
        }

        let (resp, err_body) = if matches!(status, 400 | 403 | 429) {
            inspect_small_error_body(resp, ERROR_INSPECT_CAP)
        } else {
            (resp, None)
        };
        let (outcome, retry) =
            key_outcome_for_body(status, retry_after_ms(&resp["headers"]), err_body.as_ref());
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            return result(Ok(resp));
        }

        let upstream_handle = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;
        let msg_id = next_hex_id(now, "msg_kiro", &prepared.model);

        if !prepared.client_wants_stream {
            let bytes = match read_body_bounded(
                upstream_handle,
                MAX_AGGREGATE_BYTES,
                "Kiro 非流式 EventStream 响应体超过 32 MiB 上限",
            ) {
                Ok(b) => b,
                Err(e) => return result(Err(e)),
            };
            return result(
                aggregate_eventstream_to_anthropic_json(
                    &bytes,
                    &msg_id,
                    &prepared.model,
                    prepared.think_tags,
                )
                .map(|v| json_response(status, &v)),
            );
        }

        let (pipe_reader, pipe_writer) = host::body_new_pipe();
        host::early_return(&json!({
            "ok": {
                "status": status,
                "headers": [
                    header("content-type", "text/event-stream"),
                    header("cache-control", "no-cache"),
                ],
                "body": pipe_reader,
            }
        }));

        let mut decoder = EventStreamDecoder::new();
        let mut conv = AnthropicStreamConverter::new(msg_id, &prepared.model)
            .with_think_tags(prepared.think_tags);
        let mut buf = [0u8; READ_CHUNK_BYTES];
        let mut stream_err: Option<PluginError> = None;

        'pump: loop {
            match host::body_read_chunk(upstream_handle, &mut buf) {
                Ok(Some(n)) => match decoder.push(&buf[..n]) {
                    Ok(frames) => {
                        for frame in frames {
                            match conv.push_frame(&frame) {
                                Ok(sse) if !sse.is_empty() => {
                                    if let Err(e) = host::body_write_chunk(pipe_writer, &sse) {
                                        stream_err = Some(e);
                                        break 'pump;
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    if let Some((out, retry_ms)) =
                                        key_outcome_for_stream_error(&e.message)
                                    {
                                        host::keypool_report(&pool, &key_id, out, retry_ms);
                                    }
                                    let err_frame =
                                        format_anthropic_sse_error("api_error", &e.message);
                                    let _ = host::body_write_chunk(pipe_writer, &err_frame);
                                    stream_err = Some(e);
                                    break 'pump;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let err_frame = format_anthropic_sse_error("api_error", &e.message);
                        let _ = host::body_write_chunk(pipe_writer, &err_frame);
                        stream_err = Some(e);
                        break 'pump;
                    }
                },
                Ok(None) => {
                    if decoder.has_pending_bytes() {
                        if let Err(e) = host::body_write_chunk(
                            pipe_writer,
                            crate::translate::TRUNCATED_SSE_ERROR,
                        ) {
                            stream_err = Some(e);
                        }
                    } else {
                        let tail = conv.finish();
                        if !tail.is_empty()
                            && let Err(e) = host::body_write_chunk(pipe_writer, &tail)
                        {
                            stream_err = Some(e);
                        }
                    }
                    break 'pump;
                }
                Err(e) => {
                    stream_err = Some(e);
                    break 'pump;
                }
            }
        }
        host::body_drop(upstream_handle);
        host::body_finish(pipe_writer, stream_err.as_ref());
        return None;
    }
}

pub fn quota(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::quota::QuotaReply;

    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let cfg = Settings::from_value(&settings("default"));
        let pool = pool_of(&args);
        let (key_id, base) = match acquire_credential(&pool) {
            Ok(pair) => pair,
            Err(e) if is_unconfigured_error(&e) => {
                return Ok(QuotaReply::unconfigured(e.message)
                    .plan(PROVIDER_ID)
                    .label(PROVIDER_LABEL)
                    .quota_pool(Some(pool))
                    .into_value());
            }
            Err(e) => return Err(e),
        };
        let now = args
            .get("now-unix-secs")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let active = load_effective_credential(&pool, &key_id, &base);
        let mut active = ensure_fresh_credential(&cfg, &pool, &key_id, &base, active, now)?;
        let mut refreshed_once = false;

        loop {
            let region = cfg.effective_region(Some(&active)).to_string();
            let mgmt = cfg.resolved_management_base(&region);
            let (status, headers, raw) = match active.auth_kind {
                AuthKind::ApiKey => {
                    let hdrs = kiro_headers(
                        &active.access_token,
                        active.auth_kind,
                        "application/x-amz-json-1.0",
                        Some("AmazonCodeWhispererService.GetUsageLimits"),
                    );
                    let body = br#"{"origin":"KIRO_CLI","resourceType":"CREDIT"}"#;
                    match http("POST", &mgmt, hdrs, Some(body), CONTROL_TIMEOUT_MS) {
                        Ok(r) => r,
                        Err(e) => {
                            report_send_failure(&pool, &key_id, &e);
                            return Err(e);
                        }
                    }
                }
                AuthKind::SsoOidc | AuthKind::Social | AuthKind::ExternalIdp => {
                    let mut url = format!(
                        "{mgmt}/getUsageLimits?origin=KIRO_CLI&resourceType=CREDIT&isEmailRequired=true"
                    );
                    if let Some(arn) = cfg.effective_profile_arn(&active) {
                        url.push_str("&profileArn=");
                        url.push_str(&percent_encode(&arn));
                    }
                    let hdrs = kiro_headers(
                        &active.access_token,
                        active.auth_kind,
                        "application/json",
                        None,
                    );
                    match http("GET", &url, hdrs, None, CONTROL_TIMEOUT_MS) {
                        Ok(r) => r,
                        Err(e) => {
                            report_send_failure(&pool, &key_id, &e);
                            return Err(e);
                        }
                    }
                }
            };

            if crate::is_expired_auth_response(status, active.expires_at, now)
                && !refreshed_once
                && active.can_refresh()
            {
                active = try_refresh_for_pool(&cfg, &pool, &key_id, &base, &active, now, true)?;
                refreshed_once = true;
                continue;
            }
            let err_body = if status >= 400 {
                serde_json::from_slice::<Value>(&raw)
                    .ok()
                    .or_else(|| Some(Value::String(String::from_utf8_lossy(&raw).into_owned())))
            } else {
                None
            };
            let (outcome, retry) =
                key_outcome_for_body(status, retry_after_ms(&headers), err_body.as_ref());
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format!("查询 Kiro 配额失败：HTTP {status}");
                return Err(http_status_error(outcome, retry, msg));
            }
            let v: Value = serde_json::from_slice(&raw)
                .map_err(|_| PluginError::internal("Kiro 配额响应不是合法 JSON"))?;
            return parse_usage_response(&v);
        }
    })())
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&settings("default"))))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    run_test_connection(
        &args,
        &[PROVIDER_ID],
        "provider-kiro 不支持该界面操作",
        |id| models(json!({ "provider-id": id, "cred": {} })),
    )
}
