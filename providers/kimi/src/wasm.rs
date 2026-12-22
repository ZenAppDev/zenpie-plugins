//! Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    retry_after_ms, str_of, uuid_v4_from_seed,
    wasm::{
        acquire_key, bearer_json_headers as bearer, drop_req_body, http, http_status_error,
        load_json,
        oauth::{
            clear_cached_oauth_if_seed_matches, load_cached_oauth_json,
            load_newer_cached_oauth_if_rotated, mix_server_entropy as kit_mix_server_entropy,
            next_entropy_at as kit_next_entropy_at, oauth_flow_storage_key as flow_storage_key,
            post_form_json, save_cached_oauth_json, with_oauth_refresh_lock,
        },
        pool_of as kit_pool_of, read_body_bounded, report_send_failure, run_test_connection,
        save_json, settings,
    },
};

use super::*;

const METADATA_TIMEOUT_MS: u32 = 15_000;
const CONTROL_TIMEOUT_MS: u32 = 20_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const MAX_OAUTH_RETRY_BODY_BYTES: usize = 32 * 1024 * 1024;
const DEVICE_ID_STORAGE_KEY: &str = "oauth-device-id-v1";
const INITIAL_ENTROPY_SEED: &str = "zenpie-provider-kimi-initial-seed";

fn pool_of(args: &Value, spec: &ProviderSpec) -> String {
    kit_pool_of(args, spec.id)
}

fn now_unix_secs(args: &Value) -> u64 {
    args.get("now-unix-secs")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0)
        .map_or(0, |n| n as u64)
}

fn next_entropy_at(now: u64, label: &str, extra: &str) -> [u8; 32] {
    kit_next_entropy_at(INITIAL_ENTROPY_SEED, now, label, extra)
}

fn ensure_device_id(now: u64, hint: &str) -> String {
    let saved = load_json(DEVICE_ID_STORAGE_KEY);
    if let Some(id) = saved
        .get("device_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return id.to_string();
    }
    let id = uuid_v4_from_seed(&next_entropy_at(now, "device-id", hint));
    let _ = save_json(DEVICE_ID_STORAGE_KEY, &json!({ "device_id": id }));
    id
}

fn post_oauth_form(
    url: &str,
    device_id: &str,
    form_body: &str,
) -> Result<(u16, Value, Value), PluginError> {
    post_form_json(url, msh_headers(device_id), form_body, CONTROL_TIMEOUT_MS)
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

fn merge_cached_oauth(cached: &Value, base: &OAuthCredential) -> Option<OAuthCredential> {
    let Ok(StoredCredential::OAuth(mut fresh)) = parse_credential_json(cached) else {
        return None;
    };
    if fresh.refresh_token.is_none() {
        fresh.refresh_token = base.refresh_token.clone();
    }
    if fresh.device_id.is_none() {
        fresh.device_id = base.device_id.clone();
    }
    if fresh.oauth_host.is_none() {
        fresh.oauth_host = base.oauth_host.clone();
    }
    if fresh.scope.is_none() {
        fresh.scope = base.scope.clone();
    }
    Some(fresh)
}

fn load_effective_oauth(pool: &str, key_id: &str, base: &OAuthCredential) -> OAuthCredential {
    load_cached_oauth_json(pool, key_id, &base.seed_hash())
        .and_then(|cached| merge_cached_oauth(&cached, base))
        .unwrap_or_else(|| base.clone())
}

fn save_refreshed_oauth(pool: &str, key_id: &str, seed_hash: &str, refreshed: &OAuthCredential) {
    save_cached_oauth_json(pool, key_id, seed_hash, refreshed.to_json());
}

fn refresh_oauth_token(
    raw_settings: &Value,
    spec: &ProviderSpec,
    current: &OAuthCredential,
    now: u64,
) -> Result<OAuthCredential, PluginError> {
    let refresh_token = current.refresh_token.as_deref().ok_or_else(|| {
        PluginError::new(
            "needs-reauth",
            "Kimi Code OAuth 凭据缺少 refresh_token，无法自动刷新，请重新通过设备码登录",
        )
    })?;
    let oauth_host = current
        .oauth_host
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| resolve_oauth_host(raw_settings, spec));
    let client_id = resolve_oauth_client_id(raw_settings, spec);
    let device_id = current
        .device_id
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ensure_device_id(now, spec.id));
    let body = build_refresh_token_body(&client_id, refresh_token);
    let (status, resp_headers, resp) =
        post_oauth_form(&oauth_token_url(&oauth_host), &device_id, &body)?;
    kit_mix_server_entropy(INITIAL_ENTROPY_SEED, &resp_headers, spec.id);
    interpret_refresh_response(status, &resp, current)
}

struct RefreshTarget<'a> {
    pool: &'a str,
    key_id: &'a str,
    now: u64,
    report_keypool_on_reauth: bool,
}

fn try_refresh_for_pool(
    raw_settings: &Value,
    spec: &ProviderSpec,
    target: &RefreshTarget<'_>,
    base: &OAuthCredential,
    stale: &OAuthCredential,
) -> Result<OAuthCredential, PluginError> {
    let seed_hash = base.seed_hash();
    with_oauth_refresh_lock(target.pool, target.key_id, target.now, |acquired| {
        let latest = load_effective_oauth(target.pool, target.key_id, base);
        if latest.access_token != stale.access_token {
            return Ok(latest);
        }
        if !acquired {
            return Err(PluginError::new(
                "timeout",
                "等待 Kimi OAuth 令牌刷新锁超时，请稍后重试",
            ));
        }
        let failed_rt = latest.refresh_token.clone();
        match refresh_oauth_token(raw_settings, spec, &latest, target.now) {
            Ok(refreshed) => {
                save_refreshed_oauth(target.pool, target.key_id, &seed_hash, &refreshed);
                Ok(refreshed)
            }
            Err(e) => {
                if e.code == "needs-reauth" {
                    if let Some(newer) = load_newer_cached_oauth_if_rotated(
                        target.pool,
                        target.key_id,
                        &seed_hash,
                        failed_rt.as_deref(),
                    )
                    .and_then(|v| merge_cached_oauth(&v, base))
                    {
                        return Ok(newer);
                    }
                    if clear_cached_oauth_if_seed_matches(target.pool, target.key_id, &seed_hash)
                        && target.report_keypool_on_reauth
                    {
                        host::keypool_report(target.pool, target.key_id, "unauthorized", None);
                    }
                }
                Err(e)
            }
        }
    })
}

fn metadata_headers_for(cred: &StoredCredential, fallback_device_id: &str) -> Vec<Value> {
    match cred {
        StoredCredential::ApiKey(key) => bearer(key),
        StoredCredential::OAuth(oa) => {
            let did = oa
                .device_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback_device_id);
            oauth_metadata_headers(&oa.access_token, did)
        }
    }
}

pub fn authorize(args: Value) -> Option<Value> {
    result((|| {
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        validate_oauth_authorize(spec, str_of(&args, "method"))?;
        let raw_settings = settings("default");
        let now = now_unix_secs(&args);
        let oauth_host = resolve_oauth_host(&raw_settings, spec);
        let client_id = resolve_oauth_client_id(&raw_settings, spec);
        let device_id = ensure_device_id(now, spec.id);
        let (status, resp_headers, resp) = post_oauth_form(
            &device_authorization_url(&oauth_host),
            &device_id,
            &build_device_auth_body(&client_id),
        )?;
        kit_mix_server_entropy(INITIAL_ENTROPY_SEED, &resp_headers, spec.id);
        let started = interpret_device_auth_start(status, &resp)?;
        save_json(
            &flow_storage_key(&started.device_code),
            &json!({
                "provider_id": spec.id,
                "device_code": started.device_code,
                "oauth_host": oauth_host,
                "client_id": client_id,
                "device_id": device_id,
            }),
        )
        .map_err(|e| {
            PluginError::internal(format!("暂存 Kimi Code 设备码会话失败：{}", e.message))
        })?;
        Ok(started.public_payload)
    })())
}

pub fn finish(args: Value) -> Option<Value> {
    result((|| {
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        if !spec.is_coding {
            return Err(PluginError::unsupported(format!(
                "`{}` 仅支持 API 密钥，不支持 OAuth 登录",
                spec.id
            )));
        }
        let auth_id = str_of(&args, "auth-id").trim().to_string();
        if auth_id.is_empty() {
            return Err(PluginError::invalid_input(
                "缺少 auth-id（Kimi Code 设备码会话 ID）",
            ));
        }
        let raw_settings = settings("default");
        let key = flow_storage_key(&auth_id);
        let saved = load_json(&key);
        let oauth_host = saved
            .get("oauth_host")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| resolve_oauth_host(&raw_settings, spec));
        let client_id = saved
            .get("client_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| resolve_oauth_client_id(&raw_settings, spec));
        let now = now_unix_secs(&args);
        let device_id = saved
            .get("device_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| ensure_device_id(now, spec.id));

        let body = build_device_token_body(&client_id, &auth_id);
        let (status, resp_headers, resp) =
            post_oauth_form(&oauth_token_url(&oauth_host), &device_id, &body)?;
        kit_mix_server_entropy(INITIAL_ENTROPY_SEED, &resp_headers, &auth_id);
        match interpret_device_token_poll(status, &resp, &device_id, &oauth_host) {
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
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        let raw_settings = settings("default");
        let now = now_unix_secs(&args);
        let cred_arg = &args["cred"];
        let (pool_lease, lock_hint, stored) = if cred_arg.is_object()
            && (cred_arg.get("access_token").is_some()
                || cred_arg.get("refresh_token").is_some()
                || cred_arg.get("api_key").is_some())
        {
            (None, None, parse_credential_json(cred_arg)?)
        } else if let Some(raw) = cred_arg.get("secret").and_then(Value::as_str) {
            let pool = str_of(cred_arg, "pool").trim().to_string();
            let key_id = str_of(cred_arg, "key_id").trim().to_string();
            let hint = (!pool.is_empty() && !key_id.is_empty()).then_some((pool, key_id));
            (None, hint, parse_credential(raw)?)
        } else {
            let pool = pool_of(&args, spec);
            let (key_id, cred) = acquire_credential(&pool)?;
            (Some((pool, key_id)), None, cred)
        };

        let StoredCredential::OAuth(base_oa) = stored else {
            if let Some((pool, key_id)) = &pool_lease {
                host::keypool_report(pool, key_id, "ok", None);
            }
            return Err(PluginError::unsupported(
                "Moonshot Kimi API 密钥长期有效，无需刷新；仅 Kimi Code OAuth 凭据支持 refresh",
            ));
        };

        if let Some((pool, key_id)) = &pool_lease {
            let effective = load_effective_oauth(pool, key_id, &base_oa);
            let target = RefreshTarget {
                pool,
                key_id,
                now,
                report_keypool_on_reauth: true,
            };
            let refreshed =
                match try_refresh_for_pool(&raw_settings, spec, &target, &base_oa, &effective) {
                    Ok(r) => r,
                    Err(e) => {
                        if e.code != "needs-reauth" {
                            report_send_failure(pool, key_id, &e);
                        }
                        return Err(e);
                    }
                };
            host::keypool_report(pool, key_id, "ok", None);
            return Ok(refreshed.to_json());
        }
        if let Some((pool, key_id)) = &lock_hint {
            let effective = load_effective_oauth(pool, key_id, &base_oa);
            let target = RefreshTarget {
                pool,
                key_id,
                now,
                report_keypool_on_reauth: false,
            };
            let refreshed =
                try_refresh_for_pool(&raw_settings, spec, &target, &base_oa, &effective)?;
            return Ok(refreshed.to_json());
        }
        let refreshed = refresh_oauth_token(&raw_settings, spec, &base_oa, now)?;
        Ok(refreshed.to_json())
    })())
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
        let (key_id, base_cred) = acquire_credential(&pool)?;
        let now = now_unix_secs(&args);
        let fallback_did = ensure_device_id(now, spec.id);
        let (base_oa, mut active_cred) = match base_cred {
            StoredCredential::ApiKey(k) => (None, StoredCredential::ApiKey(k)),
            StoredCredential::OAuth(oa) => {
                let effective = load_effective_oauth(&pool, &key_id, &oa);
                (Some(oa), StoredCredential::OAuth(effective))
            }
        };
        let mut refreshed_once = false;

        loop {
            let hdrs = metadata_headers_for(&active_cred, &fallback_did);
            let (status, headers, body) =
                match http("GET", &spec.models_url(), hdrs, None, METADATA_TIMEOUT_MS) {
                    Ok(resp) => resp,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };

            if status == 401
                && !refreshed_once
                && let (Some(base), StoredCredential::OAuth(oa)) = (&base_oa, &active_cred)
                && oa.refresh_token.is_some()
            {
                let target = RefreshTarget {
                    pool: &pool,
                    key_id: &key_id,
                    now,
                    report_keypool_on_reauth: true,
                };
                let fresh = try_refresh_for_pool(&raw_settings, spec, &target, base, oa)?;
                active_cred = StoredCredential::OAuth(fresh);
                refreshed_once = true;
                continue;
            }

            if spec.is_coding && status == 404 {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(seed_models(allowlist.as_deref())));
            }

            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format!("获取 {} 模型列表失败：HTTP {status}", spec.label);
                return Err(http_status_error(outcome, retry, msg));
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("Moonshot Kimi 模型列表不是合法 JSON"))?;
            let list = catalog_models(&v, allowlist.as_deref());
            if spec.is_coding && list.is_empty() {
                return Ok(Value::Array(seed_models(allowlist.as_deref())));
            }
            return Ok(Value::Array(list));
        }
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
                "provider-kimi 推理接口只支持 POST，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        let Some(url) = upstream_url(spec, gateway_path) else {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-kimi `{}` 不支持推理路径 `{gateway_path}`",
                spec.id
            )));
        };
        let pool = pool_of(&args, spec);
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

        match base_cred {
            StoredCredential::ApiKey(key) => {
                // API Key 路径保持零拷贝 BodyHandle 直通
                let resp = match host::http_send(&json!({
                    "method": "POST",
                    "url": url,
                    "headers": auth_headers(&req["headers"], &key, gateway_path),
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
                Ok(resp)
            }
            StoredCredential::OAuth(base_oa) => {
                let raw_settings = settings("default");
                let now = now_unix_secs(&args);
                let mut active = load_effective_oauth(&pool, &key_id, &base_oa);
                let fallback_did = ensure_device_id(now, spec.id);
                let buffered_body = match req.get("body").and_then(Value::as_u64) {
                    Some(h) => Some(read_body_bounded(
                        h as u32,
                        MAX_OAUTH_RETRY_BODY_BYTES,
                        "Kimi OAuth 请求体超过 32 MiB 上限",
                    )?),
                    None => None,
                };
                let mut refreshed_once = false;
                loop {
                    let did = active
                        .device_id
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&fallback_did);
                    let headers = oauth_auth_headers(
                        &req["headers"],
                        &active.access_token,
                        did,
                        gateway_path,
                    );
                    let body_val = buffered_body
                        .as_deref()
                        .map(|b| json!(host::body_from_bytes(b)))
                        .unwrap_or(Value::Null);
                    let resp = match host::http_send(&json!({
                        "method": "POST",
                        "url": url,
                        "headers": headers,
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
                    if status == 401 && !refreshed_once && active.refresh_token.is_some() {
                        if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                            host::body_drop(h as u32);
                        }
                        let target = RefreshTarget {
                            pool: &pool,
                            key_id: &key_id,
                            now,
                            report_keypool_on_reauth: true,
                        };
                        active =
                            try_refresh_for_pool(&raw_settings, spec, &target, &base_oa, &active)?;
                        refreshed_once = true;
                        continue;
                    }
                    let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
                    host::keypool_report(&pool, &key_id, outcome, retry);
                    return Ok(resp);
                }
            }
        }
    })())
}

pub fn quota(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::quota::QuotaReply;
    use zenpie_plugins_kit::wasm::is_unconfigured_error;

    result((|| {
        let raw_settings = settings("default");
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        let pool = pool_of(&args, spec);
        let (key_id, base_cred) = match acquire_credential(&pool) {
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
        let now = now_unix_secs(&args);
        let fallback_did = ensure_device_id(now, spec.id);
        let (base_oa, mut active_cred) = match base_cred {
            StoredCredential::ApiKey(k) => (None, StoredCredential::ApiKey(k)),
            StoredCredential::OAuth(oa) => {
                let effective = load_effective_oauth(&pool, &key_id, &oa);
                (Some(oa), StoredCredential::OAuth(effective))
            }
        };
        let mut refreshed_once = false;

        loop {
            let hdrs = metadata_headers_for(&active_cred, &fallback_did);
            let (status, headers, body) =
                match http("GET", &spec.quota_url(), hdrs, None, METADATA_TIMEOUT_MS) {
                    Ok(resp) => resp,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
            if status == 401
                && !refreshed_once
                && let (Some(base), StoredCredential::OAuth(oa)) = (&base_oa, &active_cred)
                && oa.refresh_token.is_some()
            {
                let target = RefreshTarget {
                    pool: &pool,
                    key_id: &key_id,
                    now,
                    report_keypool_on_reauth: true,
                };
                let fresh = try_refresh_for_pool(&raw_settings, spec, &target, base, oa)?;
                active_cred = StoredCredential::OAuth(fresh);
                refreshed_once = true;
                continue;
            }
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format!("查询 {} 配额失败：HTTP {status}", spec.label);
                return Err(http_status_error(outcome, retry, msg));
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("Moonshot Kimi 配额响应不是合法 JSON"))?;
            return if spec.is_coding {
                parse_coding_usages(spec, &v)
            } else {
                parse_moonshot_balance(spec, &v)
            };
        }
    })())
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    run_test_connection(
        &args,
        &[CODE_CN.id, CODE_GLOBAL.id, PAYG_CN.id, PAYG_GLOBAL.id],
        "provider-kimi 不支持该界面操作",
        |id| models(json!({ "provider-id": id, "cred": {} })),
    )
}
