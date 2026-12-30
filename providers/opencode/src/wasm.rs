//! Wasm 端宿主能力集成（KeyPool、HTTP、OAuth 存储与刷新锁）。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, guest::host, result};
use zenpie_plugins_kit::{
    header,
    quota::QuotaReply,
    retry_after_ms, str_of,
    wasm::{
        acquire_key, drop_req_body, http, http_json, http_status_error, load_json,
        oauth::{
            clear_cached_oauth_if_seed_matches, load_cached_oauth_json,
            load_newer_cached_oauth_if_rotated, mix_server_entropy, oauth_flow_storage_key,
            save_cached_oauth_json, with_oauth_refresh_lock,
        },
        pool_of as kit_pool_of, read_body_bounded, report_send_failure, run_test_connection,
        save_json, settings,
    },
};

use super::*;

const METADATA_TIMEOUT_MS: u32 = 15_000;
const OAUTH_TIMEOUT_MS: u32 = 20_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const MAX_OAUTH_BODY_BYTES: usize = 32 * 1024 * 1024;
const ENTROPY_SEED: &str = "zenpie-provider-opencode-seed";

fn now_unix_secs(args: &Value) -> u64 {
    args.get("now-unix-secs")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0)
        .map_or(0, |n| n as u64)
}

fn pool_of(args: &Value, channel: Channel) -> String {
    kit_pool_of(args, channel.provider_id())
}

fn oauth_base_headers() -> Vec<Value> {
    vec![
        header("user-agent", DEFAULT_USER_AGENT),
        header("x-opencode-client", "cli"),
    ]
}

fn acquire_credential(pool: &str) -> Result<(String, StoredCredential), PluginError> {
    let (key_id, secret) = acquire_key(pool)?;
    match parse_credential(&secret) {
        Ok(cred) => Ok((key_id, cred)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

fn merge_cached(cached: &Value, base: &OAuthCredential) -> Option<OAuthCredential> {
    let mut v = cached.clone();
    if v.get("refresh_token").is_none()
        && let Some(obj) = v.as_object_mut()
    {
        obj.insert("refresh_token".into(), json!(base.refresh_token));
    }
    let Ok(StoredCredential::OAuth(mut cred)) = parse_credential_json(&v) else {
        return None;
    };
    if cred.refresh_token.is_none() {
        cred.refresh_token = base.refresh_token.clone();
    }
    if cred.org_id.is_none() {
        cred.org_id = base.org_id.clone();
    }
    Some(cred)
}

fn effective_oauth(pool: &str, key_id: &str, base: &OAuthCredential) -> OAuthCredential {
    load_cached_oauth_json(pool, key_id, &base.seed_hash())
        .and_then(|cached| merge_cached(&cached, base))
        .unwrap_or_else(|| base.clone())
}

fn refresh_token_remote(oauth: &OAuthCredential, now: u64) -> Result<OAuthCredential, PluginError> {
    let refresh = oauth.refresh_token.as_deref().ok_or_else(|| {
        PluginError::new(
            "needs-reauth",
            "OpenCode 凭据缺少 refresh_token，请重新登录",
        )
    })?;
    let body = build_refresh_token_body(refresh);
    let (status, headers, parsed) = http_json(
        "POST",
        &device_token_url(CONSOLE_SERVER),
        oauth_base_headers(),
        Some(&body),
        OAUTH_TIMEOUT_MS,
    )?;
    mix_server_entropy(ENTROPY_SEED, &headers, "refresh");
    interpret_refresh_response(status, &parsed, oauth, now)
}

fn refresh_for_pool(
    pool: &str,
    key_id: &str,
    base: &OAuthCredential,
    now: u64,
) -> Result<OAuthCredential, PluginError> {
    let seed_hash = base.seed_hash();
    with_oauth_refresh_lock(pool, key_id, now, |acquired| {
        let latest = effective_oauth(pool, key_id, base);
        if latest.access_token != base.access_token {
            return Ok(latest);
        }
        if !acquired {
            return Err(PluginError::new(
                "timeout",
                "等待 OpenCode OAuth 刷新锁超时，请稍后重试",
            ));
        }
        let failed_rt = latest.refresh_token.clone();
        match refresh_token_remote(&latest, now) {
            Ok(refreshed) => {
                save_cached_oauth_json(pool, key_id, &seed_hash, refreshed.to_json());
                Ok(refreshed)
            }
            Err(e) => {
                if e.code == "needs-reauth" {
                    if let Some(newer) = load_newer_cached_oauth_if_rotated(
                        pool,
                        key_id,
                        &seed_hash,
                        failed_rt.as_deref(),
                    )
                    .and_then(|v| merge_cached(&v, base))
                    {
                        return Ok(newer);
                    }
                    if clear_cached_oauth_if_seed_matches(pool, key_id, &seed_hash) {
                        host::keypool_report(pool, key_id, "unauthorized", None);
                    }
                }
                Err(e)
            }
        }
    })
}

pub fn authorize(args: Value) -> Option<Value> {
    result((|| {
        let method = str_of(&args, "method");
        if method != "device_code" && method != "oauth" && !method.is_empty() {
            return Err(PluginError::unsupported(format!(
                "OpenCode 不支持授权方式 `{method}`（可用 `device_code` 或 `api_key`）"
            )));
        }
        let body = build_device_auth_body();
        let (status, headers, parsed) = http_json(
            "POST",
            &device_authorization_url(CONSOLE_SERVER),
            oauth_base_headers(),
            Some(&body),
            OAUTH_TIMEOUT_MS,
        )?;
        mix_server_entropy(ENTROPY_SEED, &headers, "device-code");
        let started = interpret_device_auth_start(status, &parsed)?;
        save_json(
            &oauth_flow_storage_key(&started.auth_id),
            &json!({"device_code": started.device_code}),
        )
        .map_err(|e| PluginError::internal(format!("暂存 OpenCode 授权会话失败：{}", e.message)))?;
        Ok(started.public_payload)
    })())
}

pub fn finish(args: Value) -> Option<Value> {
    result((|| {
        let auth_id = str_of(&args, "auth-id").trim().to_string();
        if auth_id.is_empty() {
            return Err(PluginError::invalid_input("缺少 auth-id"));
        }
        let key = oauth_flow_storage_key(&auth_id);
        let saved = load_json(&key);
        let device_code = saved
            .get("device_code")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                PluginError::new(
                    "needs-reauth",
                    "设备码授权会话不存在或已过期，请重新发起登录",
                )
            })?;
        let body = build_device_token_body(device_code);
        let (status, headers, parsed) = http_json(
            "POST",
            &device_token_url(CONSOLE_SERVER),
            oauth_base_headers(),
            Some(&body),
            OAUTH_TIMEOUT_MS,
        )?;
        mix_server_entropy(ENTROPY_SEED, &headers, &auth_id);
        match interpret_device_token_poll(status, &parsed, now_unix_secs(&args))? {
            DeviceTokenPoll::Approved(cred) => {
                let _ = host::storage_delete(&key);
                Ok(cred.to_json())
            }
            DeviceTokenPoll::Pending => Err(PluginError::new("refused", "authorization_pending")),
            DeviceTokenPoll::Expired(msg) => {
                let _ = host::storage_delete(&key);
                Err(PluginError::new("needs-reauth", msg))
            }
            DeviceTokenPoll::Transient(msg) => Err(PluginError::internal(msg)),
        }
    })())
}

pub fn refresh(args: Value) -> Option<Value> {
    result((|| {
        let cred_arg = &args["cred"];
        let now = now_unix_secs(&args);
        if let Some(secret) = cred_arg.get("secret").and_then(Value::as_str) {
            let cred = parse_credential(secret)?;
            let StoredCredential::OAuth(oa) = cred else {
                return Err(PluginError::unsupported("API 密钥长期有效，无需刷新"));
            };
            return Ok(refresh_token_remote(&oa, now)?.to_json());
        }
        if cred_arg.get("refresh_token").is_some() {
            let StoredCredential::OAuth(oa) = parse_credential_json(cred_arg)? else {
                return Err(PluginError::unsupported("非 OAuth 凭据"));
            };
            return Ok(refresh_token_remote(&oa, now)?.to_json());
        }
        let channel = Channel::resolve(str_of(&args, "provider-id"))?;
        let pool = pool_of(&args, channel);
        let (key_id, cred) = acquire_credential(&pool)?;
        let StoredCredential::OAuth(oa) = cred else {
            host::keypool_report(&pool, &key_id, "ok", None);
            return Err(PluginError::unsupported("API 密钥长期有效，无需刷新"));
        };
        let refreshed = refresh_for_pool(&pool, &key_id, &oa, now)?;
        host::keypool_report(&pool, &key_id, "ok", None);
        Ok(refreshed.to_json())
    })())
}

pub fn models(args: Value) -> Option<Value> {
    result(fetch_models_result(&args, str_of(&args, "provider-id")))
}

fn fetch_models_result(args: &Value, provider_id: &str) -> Result<Value, PluginError> {
    let raw_settings = settings("default");
    let channel = Channel::resolve(provider_id)?;
    let allowlist = parse_allowlist(&raw_settings, channel)?;
    if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
        return Ok(Value::Array(Vec::new()));
    }
    let pool = pool_of(args, channel);
    let (key_id, base_cred) = acquire_credential(&pool)?;
    let now = now_unix_secs(args);
    let mut cred = match &base_cred {
        StoredCredential::OAuth(oa) => StoredCredential::OAuth(effective_oauth(&pool, &key_id, oa)),
        other => other.clone(),
    };

    for attempt in 0..2 {
        let mut hdrs = oauth_base_headers();
        hdrs.push(header(
            "authorization",
            &format!("Bearer {}", cred.bearer_token()),
        ));
        if let Some(org) = cred.org_id() {
            hdrs.push(header("x-org-id", org));
        }
        let (status, headers, body) = match http(
            "GET",
            &channel.models_url(),
            hdrs,
            None,
            METADATA_TIMEOUT_MS,
        ) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };
        if status == 401
            && attempt == 0
            && let StoredCredential::OAuth(base_oa) = &base_cred
            && base_oa.refresh_token.is_some()
        {
            cred = StoredCredential::OAuth(refresh_for_pool(&pool, &key_id, base_oa, now)?);
            continue;
        }
        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            let msg = format!("获取 {} 模型列表失败（HTTP {status}）", channel.label());
            return Err(http_status_error(outcome, retry, msg));
        }
        let parsed: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("OpenCode 模型列表不是合法 JSON"))?;
        let include_free = raw_settings
            .get("include_free")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let list = catalog_models(&parsed, allowlist.as_deref(), include_free)?;
        if list.is_empty() {
            return Ok(Value::Array(seed_models(allowlist.as_deref())));
        }
        return Ok(Value::Array(list));
    }
    Err(PluginError::new(
        "needs-reauth",
        "OpenCode 模型列表请求鉴权失败",
    ))
}

fn fetch_models_for(args: &Value, provider_id: &str) -> Option<Value> {
    result(fetch_models_result(args, provider_id))
}

pub fn call(args: Value) -> Option<Value> {
    result((|| {
        let req = &args["req"];
        let channel = match Channel::resolve(str_of(&args, "provider-id")) {
            Ok(c) => c,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        if !method.eq_ignore_ascii_case("POST") {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-opencode 推理接口只支持 POST，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        let Some(url) = upstream_url(channel, gateway_path) else {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-opencode 不支持推理路径 `{gateway_path}`"
            )));
        };
        let pool = pool_of(&args, channel);
        let (key_id, base_cred) = match acquire_credential(&pool) {
            Ok(pair) => pair,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        let timeout_ms = req
            .get("timeout-ms")
            .and_then(Value::as_u64)
            .unwrap_or(CALL_TIMEOUT_MS);
        let now = now_unix_secs(&args);

        let raw_settings = settings("default");
        let custom_ua = raw_settings
            .get("user_agent")
            .and_then(Value::as_str)
            .map(str::to_string);
        let StoredCredential::OAuth(base_oa) = base_cred else {
            let StoredCredential::ApiKey(key) = &base_cred else {
                unreachable!()
            };
            let session = session_id_for(&req["headers"], None, &pool, &key_id);
            let hdrs = auth_headers_with_identity(
                &req["headers"],
                key,
                gateway_path,
                None,
                &session,
                custom_ua.as_deref(),
            );
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": hdrs,
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": timeout_ms,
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
            return Ok(resp);
        };

        let buffered = match req.get("body").and_then(Value::as_u64) {
            Some(h) => match read_body_bounded(h as u32, MAX_OAUTH_BODY_BYTES, "请求体过大") {
                Ok(b) => Some(b),
                Err(e) => return Err(e),
            },
            None => Some(Vec::new()),
        };
        let session = session_id_for(&req["headers"], buffered.as_deref(), &pool, &key_id);
        let mut active = effective_oauth(&pool, &key_id, &base_oa);
        if active.is_expired(now) && base_oa.refresh_token.is_some() {
            active = refresh_for_pool(&pool, &key_id, &base_oa, now)?;
        }
        let mut refreshed_once = false;
        loop {
            let hdrs = auth_headers_with_identity(
                &req["headers"],
                active.bearer_token(),
                gateway_path,
                active.org_id(),
                &session,
                custom_ua.as_deref(),
            );
            let body_val = buffered
                .as_deref()
                .map(|b| json!(host::body_from_bytes(b)))
                .unwrap_or(Value::Null);
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": hdrs,
                "body": body_val,
                "timeout-ms": timeout_ms,
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            if status == 401 && !refreshed_once && base_oa.refresh_token.is_some() {
                if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                    host::body_drop(h as u32);
                }
                active = refresh_for_pool(&pool, &key_id, &base_oa, now)?;
                refreshed_once = true;
                continue;
            }
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);
            return Ok(resp);
        }
    })())
}

pub fn quota(args: Value) -> Option<Value> {
    result((|| {
        let channel = Channel::resolve(str_of(&args, "provider-id"))?;
        if !channel.quota_supported() {
            return Ok(QuotaReply::unsupported(
                "OpenCode 按量付费（PAYG）余额请在 Console 网页 Billing 页面查看；余额耗尽时推理接口返回 HTTP 402。",
            )
            .into_value());
        }
        let pool = pool_of(&args, channel);
        let (key_id, base_cred) = match acquire_credential(&pool) {
            Ok(pair) => pair,
            Err(e) => return Ok(QuotaReply::unconfigured(e.message).into_value()),
        };
        let now = now_unix_secs(&args);
        let mut cred = match &base_cred {
            StoredCredential::OAuth(oa) => {
                StoredCredential::OAuth(effective_oauth(&pool, &key_id, oa))
            }
            other => other.clone(),
        };
        for attempt in 0..2 {
            let mut hdrs = oauth_base_headers();
            hdrs.push(header(
                "authorization",
                &format!("Bearer {}", cred.bearer_token()),
            ));
            if let Some(org) = cred.org_id() {
                hdrs.push(header("x-org-id", org));
            }
            let Some(qurl) = channel.quota_url() else {
                break;
            };
            let (status, headers, parsed) =
                match http_json("GET", &qurl, hdrs, None, METADATA_TIMEOUT_MS) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Ok(QuotaReply::error(e.message).into_value());
                    }
                };
            if status == 401 && attempt == 0 {
                if let StoredCredential::OAuth(base_oa) = &base_cred
                    && base_oa.refresh_token.is_some()
                {
                    if let Ok(fresh) = refresh_for_pool(&pool, &key_id, base_oa, now) {
                        cred = StoredCredential::OAuth(fresh);
                        continue;
                    }
                }
            }
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status == 401 || status == 403 {
                let msg = parsed
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("当前密钥未包含 OpenCode Go 订阅权限");
                return Ok(QuotaReply::unsupported(format!("{msg}（HTTP {status}）")).into_value());
            }
            if status >= 400 {
                return Ok(QuotaReply::error(format!(
                    "查询 OpenCode Go 额度失败（HTTP {status}）"
                ))
                .into_value());
            }
            return Ok(go_quota_view(&parsed));
        }
        Ok(QuotaReply::error("查询 OpenCode Go 额度失败").into_value())
    })())
}

pub fn ui_describe(args: Value) -> Option<Value> {
    let _ = args;
    Some(describe(&settings("default")))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call_args = args.get("call").unwrap_or(&args);
    let explicit = call_args
        .get("provider_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let candidates: Vec<&str> = match explicit {
        Some(pid) => vec![pid],
        None => vec![GO_PROVIDER_ID, PAYG_PROVIDER_ID],
    };
    run_test_connection(
        &args,
        &candidates,
        "provider-opencode 不支持该操作",
        |pid| fetch_models_for(&json!({"provider-id": pid, "cred": {}}), pid),
    )
}
