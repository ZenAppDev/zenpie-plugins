//! Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::{
    acquire_key, http, http_json, http_status_error, json_response, load_json,
    pool_of as kit_pool_of, read_body_bounded, report_send_failure, save_json, settings,
};
use zenpie_plugins_kit::{header, header_value, retry_after_ms, str_of};

use super::*;
use crate::oauth::{device_callback_uri, parse_credential_json};
use crate::routing::metadata_headers;

const CONTROL_TIMEOUT_MS: u32 = 20_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
const MAX_SSE_AGGREGATE_BYTES: usize = 32 * 1024 * 1024;
const ENTROPY_KEY: &str = "oauth-entropy-v1";

fn pool_of(args: &Value) -> String {
    kit_pool_of(args, PROVIDER_ID)
}

fn flow_storage_key(auth_id: &str) -> String {
    format!("oauth-flow-{auth_id}")
}

fn token_cache_key(pool: &str, key_id: &str) -> String {
    format!("oauth-token-{pool}-{key_id}")
}

/// 推进插件持久熵状态并返回新的 32 字节种子（Core Wasm 无 `getrandom`）。
fn next_entropy(label: &str, extra: &str) -> [u8; 32] {
    let mut st = load_json(ENTROPY_KEY);
    let prev = st
        .get("seed")
        .and_then(Value::as_str)
        .unwrap_or("zenpie-provider-codex-initial-seed");
    let counter = st.get("counter").and_then(Value::as_u64).unwrap_or(0) + 1;
    let material = format!("{prev}\0{counter}\0{label}\0{extra}");
    let digest = zenpie_plugins_kit::sha256_digest(material.as_bytes());
    let next_hex = zenpie_plugins_kit::hex_lower(&digest);
    st = json!({ "seed": next_hex, "counter": counter });
    let _ = save_json(ENTROPY_KEY, &st);
    digest
}

fn post_form_json(url: &str, body: &str) -> Result<(u16, Value, Value), PluginError> {
    let headers = vec![
        header("accept", "application/json"),
        header("content-type", "application/x-www-form-urlencoded"),
    ];
    let (status, resp_headers, raw) = http(
        "POST",
        url,
        headers,
        Some(body.as_bytes()),
        CONTROL_TIMEOUT_MS,
    )?;
    let parsed = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
    Ok((status, resp_headers, parsed))
}

fn acquire_credential(pool: &str) -> Result<(String, StoredCredential), PluginError> {
    let (key_id, secret) = acquire_key(pool).map_err(|e| {
        if e.code == "invalid-input" {
            PluginError::invalid_input(format!(
                "尚未配置 ChatGPT Codex OAuth 凭据：请先在界面点击账号登录完成授权（分组 `provider-codex/{pool}`）"
            ))
        } else {
            e
        }
    })?;
    match parse_credential(&secret) {
        Ok(cred) => Ok((key_id, cred)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

/// 合并 KeyPool 原始凭据与插件隔离存储中缓存的最新刷新令牌。
fn load_effective_credential(
    pool: &str,
    key_id: &str,
    base: &StoredCredential,
) -> StoredCredential {
    let cache_key = token_cache_key(pool, key_id);
    let cached = load_json(&cache_key);
    let expected_seed = base.seed_hash();
    if str_of(&cached, "seed_hash") != expected_seed {
        return base.clone();
    }
    match parse_credential_json(&cached) {
        Ok(mut fresh) => {
            if fresh.refresh_token.is_none() {
                fresh.refresh_token = base.refresh_token.clone();
            }
            if fresh.account_id.is_none() {
                fresh.account_id = base.account_id.clone();
            }
            if fresh.email.is_none() {
                fresh.email = base.email.clone();
            }
            if fresh.plan_type.is_none() {
                fresh.plan_type = base.plan_type.clone();
            }
            fresh
        }
        Err(_) => base.clone(),
    }
}

fn save_refreshed_credential(
    pool: &str,
    key_id: &str,
    seed_hash: &str,
    refreshed: &StoredCredential,
) {
    let mut payload = refreshed.to_json();
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("seed_hash".into(), json!(seed_hash));
    }
    let _ = save_json(&token_cache_key(pool, key_id), &payload);
}

fn refresh_with_oauth(
    cfg: &Settings,
    current: &StoredCredential,
) -> Result<StoredCredential, PluginError> {
    let refresh_token = current.refresh_token.as_deref().ok_or_else(|| {
        PluginError::new(
            "needs-reauth",
            "当前 ChatGPT Codex 凭据不包含 refresh_token，无法自动刷新，请重新登录",
        )
    })?;
    let body = build_refresh_body(&cfg.client_id, refresh_token);
    let (status, _, resp) = post_form_json(&oauth_token_url(&cfg.auth_base), &body)?;
    interpret_token_exchange(status, &resp, Some(current))
}

/// 遇到上游 `401` 时尝试用 `refresh_token` 刷新并写回隔离缓存。
fn try_refresh_for_pool(
    cfg: &Settings,
    pool: &str,
    key_id: &str,
    seed_hash: &str,
    current: &StoredCredential,
) -> Result<StoredCredential, PluginError> {
    match refresh_with_oauth(cfg, current) {
        Ok(refreshed) => {
            save_refreshed_credential(pool, key_id, seed_hash, &refreshed);
            Ok(refreshed)
        }
        Err(e) => {
            if e.code == "needs-reauth" {
                let _ = host::storage_delete(&token_cache_key(pool, key_id));
                host::keypool_report(pool, key_id, "unauthorized", None);
            }
            Err(e)
        }
    }
}

pub fn authorize(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let method = resolve_oauth_method(str_of(&args, "method"))?;
        let cfg = Settings::from_value(&settings("default"));
        match method {
            OAuthMethod::DeviceCode => {
                let (status, _, resp) = http_json(
                    "POST",
                    &device_usercode_url(&cfg.auth_base),
                    Vec::new(),
                    Some(&json!({ "client_id": cfg.client_id })),
                    CONTROL_TIMEOUT_MS,
                )?;
                let started = interpret_device_start(&cfg.auth_base, status, &resp)?;
                save_json(
                    &flow_storage_key(&started.device_auth_id),
                    &json!({
                        "flow": "device_code",
                        "device_auth_id": started.device_auth_id,
                        "user_code": started.user_code,
                    }),
                )
                .map_err(|e| {
                    PluginError::internal(format!("暂存 ChatGPT 设备码会话失败：{}", e.message))
                })?;
                Ok(started.public_payload)
            }
            OAuthMethod::Pkce => {
                let verifier_seed = next_entropy("pkce-verifier", &cfg.client_id);
                let state_full = next_entropy("pkce-state", &cfg.auth_base);
                let mut state_seed = [0u8; 16];
                state_seed.copy_from_slice(&state_full[..16]);
                let pkce = build_pkce_authorize_url(
                    &cfg.auth_base,
                    &cfg.client_id,
                    &verifier_seed,
                    &state_seed,
                );
                save_json(
                    &flow_storage_key(&pkce.state),
                    &json!({
                        "flow": "pkce",
                        "state": pkce.state,
                        "code_verifier": pkce.code_verifier,
                        "redirect_uri": pkce.redirect_uri,
                    }),
                )
                .map_err(|e| {
                    PluginError::internal(format!("暂存 ChatGPT PKCE 会话失败：{}", e.message))
                })?;
                Ok(json!({
                    "auth_id": pkce.state,
                    "verification_uri": pkce.authorize_url,
                    "interval": 15,
                    "instructions": "请在浏览器打开链接完成 ChatGPT 登录；跳转到 http://localhost:1455/auth/callback（提示无法访问属正常现象）后，复制地址栏完整链接粘贴到下方「回填授权码」，再点击「立即验证登录」。",
                }))
            }
        }
    })())
}

pub fn finish(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let auth_id = str_of(&args, "auth-id").trim().to_string();
        if auth_id.is_empty() {
            return Err(PluginError::invalid_input("缺少 auth-id（OAuth 会话 ID）"));
        }
        let cfg = Settings::from_value(&settings("default"));
        let key = flow_storage_key(&auth_id);
        let saved = load_json(&key);
        let flow = str_of(&saved, "flow");
        match flow {
            "device_code" => {
                let user_code = str_of(&saved, "user_code").trim().to_string();
                if user_code.is_empty() {
                    return Err(PluginError::new(
                        "state-mismatch",
                        "设备码会话数据不完整，请重新获取验证码",
                    ));
                }
                let (status, _, resp) = http_json(
                    "POST",
                    &device_token_url(&cfg.auth_base),
                    Vec::new(),
                    Some(&json!({
                        "device_auth_id": auth_id,
                        "user_code": user_code,
                    })),
                    CONTROL_TIMEOUT_MS,
                )?;
                match interpret_device_poll(status, &resp) {
                    DeviceTokenPoll::Pending => {
                        Err(PluginError::new("refused", "authorization_pending"))
                    }
                    DeviceTokenPoll::Expired(msg) => {
                        let _ = host::storage_delete(&key);
                        Err(PluginError::new("needs-reauth", msg))
                    }
                    DeviceTokenPoll::Transient(msg) => Err(PluginError::internal(msg)),
                    DeviceTokenPoll::Authorized {
                        authorization_code,
                        code_verifier,
                    } => {
                        let exchange_body = build_pkce_token_exchange_body(
                            &cfg.client_id,
                            &authorization_code,
                            &device_callback_uri(&cfg.auth_base),
                            &code_verifier,
                        );
                        let (tok_status, _, tok_resp) =
                            post_form_json(&oauth_token_url(&cfg.auth_base), &exchange_body)?;
                        let cred = interpret_token_exchange(tok_status, &tok_resp, None)?;
                        let _ = host::storage_delete(&key);
                        Ok(cred.to_json())
                    }
                }
            }
            "pkce" => {
                let code_verifier = str_of(&saved, "code_verifier").trim().to_string();
                let redirect_uri = str_of(&saved, "redirect_uri").trim().to_string();
                if code_verifier.is_empty() || redirect_uri.is_empty() {
                    return Err(PluginError::new(
                        "state-mismatch",
                        "PKCE 登录会话数据不完整，请重新发起登录",
                    ));
                }
                let code = parse_pkce_callback_input(str_of(&args, "input"), &auth_id)?;
                let exchange_body = build_pkce_token_exchange_body(
                    &cfg.client_id,
                    &code,
                    &redirect_uri,
                    &code_verifier,
                );
                let (tok_status, _, tok_resp) =
                    post_form_json(&oauth_token_url(&cfg.auth_base), &exchange_body)?;
                let cred = interpret_token_exchange(tok_status, &tok_resp, None)?;
                let _ = host::storage_delete(&key);
                Ok(cred.to_json())
            }
            _ => Err(PluginError::new(
                "state-mismatch",
                "找不到对应的 ChatGPT OAuth 授权会话，请重新发起登录",
            )),
        }
    })())
}

pub fn refresh(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let cfg = Settings::from_value(&settings("default"));
        let cred_arg = &args["cred"];
        let (pool_lease, seed_hash, current) = if cred_arg.is_object()
            && (cred_arg.get("access_token").is_some()
                || cred_arg.get("refresh_token").is_some()
                || cred_arg.get("tokens").is_some())
        {
            let c = parse_credential_json(cred_arg)?;
            let sh = c.seed_hash();
            (None, sh, c)
        } else if let Some(raw) = cred_arg.get("secret").and_then(Value::as_str) {
            let c = parse_credential(raw)?;
            let sh = c.seed_hash();
            (None, sh, c)
        } else {
            let pool = pool_of(&args);
            let (key_id, base) = acquire_credential(&pool)?;
            let sh = base.seed_hash();
            let effective = load_effective_credential(&pool, &key_id, &base);
            (Some((pool, key_id)), sh, effective)
        };

        let refreshed = match refresh_with_oauth(&cfg, &current) {
            Ok(r) => r,
            Err(e) => {
                if let Some((pool, key_id)) = &pool_lease {
                    if e.code == "needs-reauth" {
                        let _ = host::storage_delete(&token_cache_key(pool, key_id));
                        host::keypool_report(pool, key_id, "unauthorized", None);
                    } else {
                        report_send_failure(pool, key_id, &e);
                    }
                }
                return Err(e);
            }
        };

        if let Some((pool, key_id)) = &pool_lease {
            save_refreshed_credential(pool, key_id, &seed_hash, &refreshed);
            host::keypool_report(pool, key_id, "ok", None);
        }
        Ok(refreshed.to_json())
    })())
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
        let seed_hash = base.seed_hash();
        let mut active = load_effective_credential(&pool, &key_id, &base);
        let url = cfg.models_url();
        let mut refreshed_once = false;

        loop {
            let hdrs = metadata_headers(&active.access_token, active.account_id.as_deref());
            let (status, headers, raw) = match http("GET", &url, hdrs, None, CONTROL_TIMEOUT_MS) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            if status == 401 && !refreshed_once && active.refresh_token.is_some() {
                active = try_refresh_for_pool(&cfg, &pool, &key_id, &seed_hash, &active)?;
                refreshed_once = true;
                continue;
            }
            if status == 404 {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(seed_models(allowlist.as_deref())));
            }
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format!("获取 ChatGPT Codex 模型列表失败：HTTP {status}");
                return Err(http_status_error(outcome, retry, msg));
            }
            let v: Value = serde_json::from_slice(&raw)
                .map_err(|_| PluginError::internal("ChatGPT Codex 模型列表不是合法 JSON"))?;
            let list = catalog_models(&v, allowlist.as_deref());
            if list.is_empty() {
                return Ok(Value::Array(seed_models(allowlist.as_deref())));
            }
            return Ok(Value::Array(list));
        }
    })())
}

pub fn call(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let req = &args["req"];
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        if !is_allowed_inference_method(method) {
            zenpie_plugins_kit::wasm::drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-codex 推理接口只支持 POST，收到 `{method}`"
            )));
        }
        let cfg = Settings::from_value(&settings("default"));
        let gateway_path = str_of(req, "url");
        let Some(url) = upstream_url(&cfg.codex_base, gateway_path) else {
            zenpie_plugins_kit::wasm::drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-codex 不支持推理路径 `{gateway_path}`（仅支持 `/v1/responses`）"
            )));
        };

        let raw_body = match req.get("body").and_then(Value::as_u64) {
            Some(h) => read_body_bounded(
                h as u32,
                MAX_REQUEST_BYTES,
                "ChatGPT Codex 请求体超过 32 MiB 上限",
            )?,
            None => Vec::new(),
        };

        let is_compact = gateway_path.ends_with("/compact");
        let prepared = if is_compact {
            PreparedRequest {
                body: raw_body,
                client_wants_stream: true,
            }
        } else {
            normalize_responses_body(&raw_body)?
        };

        let pool = pool_of(&args);
        let (key_id, base) = acquire_credential(&pool)?;
        let seed_hash = base.seed_hash();
        let mut active = load_effective_credential(&pool, &key_id, &base);
        let timeout_ms = req
            .get("timeout-ms")
            .and_then(Value::as_u64)
            .unwrap_or(CALL_TIMEOUT_MS);
        let mut refreshed_once = false;

        loop {
            let headers = auth_headers(
                &req["headers"],
                &active.access_token,
                active.account_id.as_deref(),
                !is_compact,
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
                    return Err(e);
                }
            };

            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            if status == 401 && !refreshed_once && active.refresh_token.is_some() {
                if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                    host::body_drop(h as u32);
                }
                active = try_refresh_for_pool(&cfg, &pool, &key_id, &seed_hash, &active)?;
                refreshed_once = true;
                continue;
            }

            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);

            let is_sse = header_value(&resp["headers"], "content-type")
                .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
            if !prepared.client_wants_stream && status < 400 && is_sse {
                let body_handle = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;
                let sse_bytes = read_body_bounded(
                    body_handle,
                    MAX_SSE_AGGREGATE_BYTES,
                    "ChatGPT Codex 非流式 SSE 响应体超过 32 MiB 上限",
                )?;
                let completed = extract_completed_response_from_sse(&sse_bytes)?;
                return Ok(json_response(status, &completed));
            }
            return Ok(resp);
        }
    })())
}

pub fn quota(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::quota::QuotaReply;
    use zenpie_plugins_kit::wasm::is_unconfigured_error;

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
        let seed_hash = base.seed_hash();
        let mut active = load_effective_credential(&pool, &key_id, &base);
        let url = cfg.resolved_usage_url();
        let mut refreshed_once = false;

        loop {
            let hdrs = metadata_headers(&active.access_token, active.account_id.as_deref());
            let (status, headers, raw) = match http("GET", &url, hdrs, None, CONTROL_TIMEOUT_MS) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            if status == 401 && !refreshed_once && active.refresh_token.is_some() {
                active = try_refresh_for_pool(&cfg, &pool, &key_id, &seed_hash, &active)?;
                refreshed_once = true;
                continue;
            }
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format!("查询 ChatGPT Codex 配额失败：HTTP {status}");
                return Err(http_status_error(outcome, retry, msg));
            }
            let v: Value = serde_json::from_slice(&raw)
                .map_err(|_| PluginError::internal("ChatGPT Codex 配额响应不是合法 JSON"))?;
            return parse_usage_response(&v);
        }
    })())
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&settings("default"))))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    if str_of(call, "action") != "test_connection" {
        return result(Err(PluginError::unsupported(
            "provider-codex 不支持该界面操作",
        )));
    }
    let Some(reply) = models(json!({ "provider-id": PROVIDER_ID, "cred": {} })) else {
        return result(Err(PluginError::internal("测试连接未返回结果")));
    };
    match zenpie_plugin::unwrap_result(reply) {
        Ok(list) => {
            let count = list.as_array().map_or(0, Vec::len);
            result(Ok(json!({
                "ok": true,
                "provider_id": PROVIDER_ID,
                "models_count": count,
                "message": format!("已连接到 ChatGPT Codex（获取到 {count} 个可用模型）。"),
            })))
        }
        Err(e) => result(Err(e)),
    }
}
