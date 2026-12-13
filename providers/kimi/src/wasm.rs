//! Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    header, retry_after_ms, str_of, uuid_v4_from_seed,
    wasm::{
        acquire_key, bearer_json_headers as bearer, drop_req_body, http, http_status_error,
        load_json, pool_of as kit_pool_of, read_body_bounded, report_send_failure, save_json,
        settings,
    },
};

use super::*;

const METADATA_TIMEOUT_MS: u32 = 15_000;
const CONTROL_TIMEOUT_MS: u32 = 20_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const MAX_OAUTH_RETRY_BODY_BYTES: usize = 32 * 1024 * 1024;
const DEVICE_ID_STORAGE_KEY: &str = "oauth-device-id-v1";
const ENTROPY_KEY: &str = "oauth-entropy-v1";

fn pool_of(args: &Value, spec: &ProviderSpec) -> String {
    kit_pool_of(args, spec.id)
}

fn flow_storage_key(auth_id: &str) -> String {
    format!("oauth-flow-{auth_id}")
}

fn token_cache_key(pool: &str, key_id: &str) -> String {
    format!("oauth-token-{pool}-{key_id}")
}

fn next_entropy(label: &str, extra: &str) -> [u8; 32] {
    let mut st = load_json(ENTROPY_KEY);
    let prev = st
        .get("seed")
        .and_then(Value::as_str)
        .unwrap_or("zenpie-provider-kimi-initial-seed");
    let counter = st.get("counter").and_then(Value::as_u64).unwrap_or(0) + 1;
    let material = format!("{prev}\0{counter}\0{label}\0{extra}");
    let digest = zenpie_plugins_kit::sha256_digest(material.as_bytes());
    let next_hex = zenpie_plugins_kit::hex_lower(&digest);
    st = json!({ "seed": next_hex, "counter": counter });
    let _ = save_json(ENTROPY_KEY, &st);
    digest
}

/// 读取或生成持久化的 `X-Msh-Device-Id`（UUIDv4）。
fn ensure_device_id(hint: &str) -> String {
    let saved = load_json(DEVICE_ID_STORAGE_KEY);
    if let Some(id) = saved
        .get("device_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return id.to_string();
    }
    let id = uuid_v4_from_seed(&next_entropy("device-id", hint));
    let _ = save_json(DEVICE_ID_STORAGE_KEY, &json!({ "device_id": id }));
    id
}

fn post_oauth_form(
    url: &str,
    device_id: &str,
    form_body: &str,
) -> Result<(u16, Value, Value), PluginError> {
    let mut headers = vec![
        header("accept", "application/json"),
        header("content-type", "application/x-www-form-urlencoded"),
    ];
    headers.extend(msh_headers(device_id));
    let (status, resp_headers, raw) = http(
        "POST",
        url,
        headers,
        Some(form_body.as_bytes()),
        CONTROL_TIMEOUT_MS,
    )?;
    let parsed = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
    Ok((status, resp_headers, parsed))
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

fn load_effective_oauth(pool: &str, key_id: &str, base: &OAuthCredential) -> OAuthCredential {
    let cached = load_json(&token_cache_key(pool, key_id));
    if str_of(&cached, "seed_hash") != base.seed_hash() {
        return base.clone();
    }
    match parse_credential_json(&cached) {
        Ok(StoredCredential::OAuth(mut fresh)) => {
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
            fresh
        }
        _ => base.clone(),
    }
}

fn save_refreshed_oauth(pool: &str, key_id: &str, seed_hash: &str, refreshed: &OAuthCredential) {
    let mut payload = refreshed.to_json();
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("seed_hash".into(), json!(seed_hash));
    }
    let _ = save_json(&token_cache_key(pool, key_id), &payload);
}

fn refresh_oauth_token(
    raw_settings: &Value,
    spec: &ProviderSpec,
    current: &OAuthCredential,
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
        .unwrap_or_else(|| ensure_device_id(spec.id));
    let body = build_refresh_token_body(&client_id, refresh_token);
    let (status, _, resp) = post_oauth_form(&oauth_token_url(&oauth_host), &device_id, &body)?;
    interpret_refresh_response(status, &resp, current)
}

fn try_refresh_for_pool(
    raw_settings: &Value,
    spec: &ProviderSpec,
    pool: &str,
    key_id: &str,
    seed_hash: &str,
    current: &OAuthCredential,
) -> Result<OAuthCredential, PluginError> {
    match refresh_oauth_token(raw_settings, spec, current) {
        Ok(refreshed) => {
            save_refreshed_oauth(pool, key_id, seed_hash, &refreshed);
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
        let oauth_host = resolve_oauth_host(&raw_settings, spec);
        let client_id = resolve_oauth_client_id(&raw_settings, spec);
        let device_id = ensure_device_id(spec.id);
        let (status, _, resp) = post_oauth_form(
            &device_authorization_url(&oauth_host),
            &device_id,
            &build_device_auth_body(&client_id),
        )?;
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
        let device_id = saved
            .get("device_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| ensure_device_id(spec.id));

        let body = build_device_token_body(&client_id, &auth_id);
        let (status, _, resp) = post_oauth_form(&oauth_token_url(&oauth_host), &device_id, &body)?;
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
        let cred_arg = &args["cred"];
        let (pool_lease, stored) = if cred_arg.is_object()
            && (cred_arg.get("access_token").is_some()
                || cred_arg.get("refresh_token").is_some()
                || cred_arg.get("api_key").is_some())
        {
            (None, parse_credential_json(cred_arg)?)
        } else if let Some(raw) = cred_arg.get("secret").and_then(Value::as_str) {
            (None, parse_credential(raw)?)
        } else {
            let pool = pool_of(&args, spec);
            let (key_id, cred) = acquire_credential(&pool)?;
            (Some((pool, key_id)), cred)
        };

        let StoredCredential::OAuth(base_oa) = stored else {
            if let Some((pool, key_id)) = &pool_lease {
                host::keypool_report(pool, key_id, "ok", None);
            }
            return Err(PluginError::unsupported(
                "Moonshot Kimi API 密钥长期有效，无需刷新；仅 Kimi Code OAuth 凭据支持 refresh",
            ));
        };

        let seed_hash = base_oa.seed_hash();
        let current = match &pool_lease {
            Some((pool, key_id)) => load_effective_oauth(pool, key_id, &base_oa),
            None => base_oa,
        };
        let refreshed = match refresh_oauth_token(&raw_settings, spec, &current) {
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
            save_refreshed_oauth(pool, key_id, &seed_hash, &refreshed);
            host::keypool_report(pool, key_id, "ok", None);
        }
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
        let fallback_did = ensure_device_id(spec.id);
        let (seed_hash, mut active_cred) = match &base_cred {
            StoredCredential::ApiKey(_) => (String::new(), base_cred),
            StoredCredential::OAuth(oa) => (
                oa.seed_hash(),
                StoredCredential::OAuth(load_effective_oauth(&pool, &key_id, oa)),
            ),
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
                && let StoredCredential::OAuth(oa) = &active_cred
                && oa.refresh_token.is_some()
            {
                let fresh =
                    try_refresh_for_pool(&raw_settings, spec, &pool, &key_id, &seed_hash, oa)?;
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
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        let req = &args["req"];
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
        let (key_id, base_cred) = acquire_credential(&pool)?;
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
                let seed_hash = base_oa.seed_hash();
                let mut active = load_effective_oauth(&pool, &key_id, &base_oa);
                let fallback_did = ensure_device_id(spec.id);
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
                        active = try_refresh_for_pool(
                            &raw_settings,
                            spec,
                            &pool,
                            &key_id,
                            &seed_hash,
                            &active,
                        )?;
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
        let fallback_did = ensure_device_id(spec.id);
        let (seed_hash, mut active_cred) = match &base_cred {
            StoredCredential::ApiKey(_) => (String::new(), base_cred),
            StoredCredential::OAuth(oa) => (
                oa.seed_hash(),
                StoredCredential::OAuth(load_effective_oauth(&pool, &key_id, oa)),
            ),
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
                && let StoredCredential::OAuth(oa) = &active_cred
                && oa.refresh_token.is_some()
            {
                let fresh =
                    try_refresh_for_pool(&raw_settings, spec, &pool, &key_id, &seed_hash, oa)?;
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

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    if str_of(call, "action") != "test_connection" {
        return result(Err(PluginError::unsupported(
            "provider-kimi 不支持该界面操作",
        )));
    }
    let target_id = call
        .get("provider_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(CODE_CN.id);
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
