//! `provider-kiro` Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Map, Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::oauth::{
    clear_cached_oauth_if_seed_matches, load_cached_oauth_json, load_newer_cached_oauth_if_rotated,
    next_entropy as kit_next_entropy, oauth_flow_storage_key as flow_storage_key,
    save_cached_oauth_json, with_oauth_refresh_lock,
};
use zenpie_plugins_kit::wasm::{
    acquire_key, drop_req_body, http, http_json, http_status_error, is_unconfigured_error,
    json_response, load_json, pool_of as kit_pool_of, read_body_bounded, report_send_failure,
    run_test_connection, save_json, settings,
};
use zenpie_plugins_kit::{form_urlencoded, header, percent_encode, retry_after_ms, str_of};

use super::*;
use crate::oauth::{
    build_device_authorization_body, build_device_token_poll_body, build_oidc_refresh_body,
    build_oidc_register_body, kiro_ide_user_agent,
};
use crate::translate::aggregate_eventstream_to_anthropic_json;

const CONTROL_TIMEOUT_MS: u32 = 25_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
const MAX_AGGREGATE_BYTES: usize = 32 * 1024 * 1024;
const READ_CHUNK_BYTES: usize = 16 * 1024;
const ENTROPY_SEED: &str = "zenpie-provider-kiro-initial-seed";

fn pool_of(args: &Value) -> String {
    kit_pool_of(args, PROVIDER_ID)
}

/// 各模型原生思考字段（`ListAvailableModels` 的 schema）的存储键，按 KeyPool 区分账号。
fn natives_key(pool: &str) -> String {
    format!("kiro:native-efforts:{pool}")
}

fn next_hex_id(prefix: &str, extra: &str) -> String {
    let bytes = kit_next_entropy(ENTROPY_SEED, prefix, extra);
    let mut out = String::with_capacity(prefix.len() + 25);
    out.push_str(prefix);
    out.push('_');
    for b in &bytes[..12] {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn acquire_credential(pool: &str) -> Result<(String, KiroCredential), PluginError> {
    let (key_id, secret) = acquire_key(pool).map_err(|e| {
        if e.code == "invalid-input" {
            PluginError::invalid_input(format!(
                "尚未配置 Kiro 凭据：请完成设备码登录或填入 ksk_ API Key（分组 `provider-kiro/{pool}`）"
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

fn merge_cached_credential(cached: &Value, base: &KiroCredential) -> Option<KiroCredential> {
    let mut fresh = parse_credential_json(cached).ok()?;
    if fresh.refresh_token.is_none() {
        fresh.refresh_token = base.refresh_token.clone();
    }
    if fresh.client_id.is_none() {
        fresh.client_id = base.client_id.clone();
    }
    if fresh.client_secret.is_none() {
        fresh.client_secret = base.client_secret.clone();
    }
    if fresh.profile_arn.is_none() {
        fresh.profile_arn = base.profile_arn.clone();
    }
    if fresh.region.is_none() {
        fresh.region = base.region.clone();
    }
    if fresh.auth_region.is_none() {
        fresh.auth_region = base.auth_region.clone();
    }
    if fresh.token_endpoint.is_none() {
        fresh.token_endpoint = base.token_endpoint.clone();
    }
    if fresh.scopes.is_none() {
        fresh.scopes = base.scopes.clone();
    }
    if fresh.email.is_none() {
        fresh.email = base.email.clone();
    }
    if fresh.login_provider.is_none() {
        fresh.login_provider = base.login_provider.clone();
    }
    Some(fresh)
}

fn load_effective_credential(pool: &str, key_id: &str, base: &KiroCredential) -> KiroCredential {
    load_cached_oauth_json(pool, key_id, &base.seed_hash())
        .and_then(|cached| merge_cached_credential(&cached, base))
        .unwrap_or_else(|| base.clone())
}

fn with_refresh_expiry(
    result: Result<KiroCredential, PluginError>,
    body: &Value,
    now: i64,
) -> Result<KiroCredential, PluginError> {
    result.map(|mut cred| {
        crate::oauth::apply_refresh_expiry(&mut cred, body, now);
        cred
    })
}

fn refresh_credential(
    cfg: &Settings,
    current: &KiroCredential,
    now: i64,
) -> Result<KiroCredential, PluginError> {
    let region = cfg.effective_region(Some(current)).to_string();
    match current.auth_kind {
        AuthKind::ApiKey => Err(PluginError::new(
            "needs-reauth",
            "Kiro API Key（ksk_）不支持自动刷新，请在设置中更换有效 API Key",
        )),
        AuthKind::Social => {
            let rt = current.refresh_token.as_deref().ok_or_else(|| {
                PluginError::new(
                    "needs-reauth",
                    "当前 Kiro 社交令牌缺少 refreshToken，无法自动刷新，请重新导入",
                )
            })?;
            let refresh_region =
                if matches!(current.login_provider.as_deref(), Some("Google" | "Github")) {
                    DEFAULT_REGION
                } else {
                    region.as_str()
                };
            let (status, _, body) = http_json(
                "POST",
                &cfg.social_refresh_url(refresh_region),
                vec![header("user-agent", "Kiro-Desktop/0.2.13 (darwin; arm64)")],
                Some(&json!({ "refreshToken": rt })),
                CONTROL_TIMEOUT_MS,
            )?;
            with_refresh_expiry(interpret_social_refresh(status, &body, current), &body, now)
        }
        AuthKind::ExternalIdp => {
            let (Some(rt), Some(cid), Some(endpoint)) = (
                current.refresh_token.as_deref(),
                current.client_id.as_deref(),
                current.token_endpoint.as_deref(),
            ) else {
                return Err(PluginError::new(
                    "needs-reauth",
                    "External IdP 凭据缺少 refresh_token/client_id/token_endpoint，请重新导入",
                ));
            };
            let scope = current.scopes.as_deref().unwrap_or("");
            let form = form_urlencoded(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", rt),
                ("client_id", cid),
                ("scope", scope),
            ]);
            let (status, _, raw) = http(
                "POST",
                endpoint,
                vec![
                    header("content-type", "application/x-www-form-urlencoded"),
                    header("accept", "application/json"),
                ],
                Some(form.as_bytes()),
                CONTROL_TIMEOUT_MS,
            )?;
            let body = serde_json::from_slice::<Value>(&raw)
                .unwrap_or_else(|_| json!({ "message": String::from_utf8_lossy(&raw) }));
            with_refresh_expiry(
                interpret_external_idp_refresh(status, &body, current),
                &body,
                now,
            )
        }
        AuthKind::SsoOidc => {
            let (Some(rt), Some(cid), Some(csec)) = (
                current.refresh_token.as_deref(),
                current.client_id.as_deref(),
                current.client_secret.as_deref(),
            ) else {
                return Err(PluginError::new(
                    "needs-reauth",
                    "当前 AWS Builder ID / IdC 凭据缺少 client_id/client_secret/refresh_token，请重新登录",
                ));
            };
            let oidc_region = current
                .auth_region
                .as_deref()
                .or(current.region.as_deref())
                .unwrap_or(cfg.region.as_str());
            let url = format!("{}/token", cfg.oidc_base(oidc_region));
            let body = build_oidc_refresh_body(cid, csec, rt);
            let (status, _, resp) =
                http_json("POST", &url, Vec::new(), Some(&body), CONTROL_TIMEOUT_MS)?;
            with_refresh_expiry(interpret_idc_token(status, &resp, current), &resp, now)
        }
    }
}

fn try_refresh_for_pool(
    cfg: &Settings,
    pool: &str,
    key_id: &str,
    base: &KiroCredential,
    stale: &KiroCredential,
    now: i64,
    report_keypool_on_reauth: bool,
) -> Result<KiroCredential, PluginError> {
    let seed_hash = base.seed_hash();
    with_oauth_refresh_lock(pool, key_id, now.max(0) as u64, |acquired| {
        let latest = load_effective_credential(pool, key_id, base);
        if latest.access_token != stale.access_token {
            return Ok(latest);
        }
        if !acquired {
            return Err(PluginError::new(
                "timeout",
                "等待 Kiro OAuth 令牌刷新锁超时，请稍后重试",
            ));
        }
        let failed_rt = latest.refresh_token.clone();
        match refresh_credential(cfg, &latest, now) {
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
                    .and_then(|v| merge_cached_credential(&v, base))
                    {
                        return Ok(newer);
                    }
                    if clear_cached_oauth_if_seed_matches(pool, key_id, &seed_hash)
                        && report_keypool_on_reauth
                    {
                        host::keypool_report(pool, key_id, "unauthorized", None);
                    }
                }
                Err(e)
            }
        }
    })
}

fn ensure_fresh_credential(
    cfg: &Settings,
    pool: &str,
    key_id: &str,
    base: &KiroCredential,
    current: KiroCredential,
    now: i64,
) -> Result<KiroCredential, PluginError> {
    if current.expires_at.is_some_and(|expires| expires <= now) && current.can_refresh() {
        try_refresh_for_pool(cfg, pool, key_id, base, &current, now, true)
    } else {
        Ok(current)
    }
}

fn maybe_discover_profile_arn(cfg: &Settings, cred: &mut KiroCredential) {
    if cred.profile_arn.is_some() {
        return;
    }
    if let Some(arn) = cfg.effective_profile_arn(cred) {
        cred.profile_arn = Some(arn);
        return;
    }
    let region = cfg.effective_region(Some(cred)).to_string();
    let mgmt = cfg.resolved_management_base(&region);
    match cred.auth_kind {
        AuthKind::ApiKey => {
            let hdrs = kiro_headers(
                &cred.access_token,
                cred.auth_kind,
                "application/x-amz-json-1.0",
                Some("AmazonCodeWhispererService.GetProfile"),
            );
            if let Ok((200..=299, _, raw)) =
                http("POST", &mgmt, hdrs, Some(b"{}"), CONTROL_TIMEOUT_MS)
                && let Ok(v) = serde_json::from_slice::<Value>(&raw)
                && let Some(arn) = v
                    .pointer("/profile/arn")
                    .or_else(|| v.get("profileArn"))
                    .and_then(Value::as_str)
            {
                cred.profile_arn = Some(arn.to_string());
            }
        }
        AuthKind::SsoOidc | AuthKind::Social | AuthKind::ExternalIdp => {
            let url = format!("{mgmt}/List-Available-Profiles");
            let hdrs = kiro_headers(&cred.access_token, cred.auth_kind, "application/json", None);
            if let Ok((200..=299, _, raw)) =
                http("POST", &url, hdrs, Some(b"{}"), CONTROL_TIMEOUT_MS)
                && let Ok(v) = serde_json::from_slice::<Value>(&raw)
                && let Some(arn) = v
                    .get("profiles")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|p| p.get("arn").or_else(|| p.get("profileArn")))
                    .and_then(Value::as_str)
            {
                cred.profile_arn = Some(arn.to_string());
            }
        }
    }
}

/// 向 Kiro Management 查询当前凭据对应的账号邮箱（`Ok(email)`），返回 `Err(status)` 表示上游拒绝。
fn probe_account_email(cfg: &Settings, cred: &KiroCredential) -> Result<Option<String>, u16> {
    let region = cfg.effective_region(Some(cred)).to_string();
    let mgmt = cfg.resolved_management_base(&region);
    let res = match cred.auth_kind {
        AuthKind::ApiKey => {
            let hdrs = kiro_headers(
                &cred.access_token,
                cred.auth_kind,
                "application/x-amz-json-1.0",
                Some("AmazonCodeWhispererService.GetUsageLimits"),
            );
            http(
                "POST",
                &mgmt,
                hdrs,
                Some(br#"{"origin":"KIRO_CLI","resourceType":"CREDIT"}"#),
                CONTROL_TIMEOUT_MS,
            )
        }
        AuthKind::SsoOidc | AuthKind::Social | AuthKind::ExternalIdp => {
            let mut url = format!(
                "{mgmt}/getUsageLimits?origin=KIRO_CLI&resourceType=CREDIT&isEmailRequired=true"
            );
            if let Some(arn) = cfg.effective_profile_arn(cred) {
                url.push_str("&profileArn=");
                url.push_str(&percent_encode(&arn));
            }
            let hdrs = kiro_headers(&cred.access_token, cred.auth_kind, "application/json", None);
            http("GET", &url, hdrs, None, CONTROL_TIMEOUT_MS)
        }
    };
    match res {
        Ok((200..=299, _, raw)) => {
            let email = serde_json::from_slice::<Value>(&raw).ok().and_then(|v| {
                v.pointer("/userInfo/email")
                    .or_else(|| v.get("email"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
            Ok(email)
        }
        Ok((status, _, _)) => Err(status),
        Err(_) => Ok(None),
    }
}

fn best_effort_enrich_email(cfg: &Settings, cred: &mut KiroCredential) {
    if let Ok(Some(email)) = probe_account_email(cfg, cred) {
        cred.email = Some(email);
    }
}

/// 导入凭据的在线校验与按需续期：
/// - 无 `access_token` 时先刷令牌；
/// - 有 `access_token` 时优先探活并反查真实邮箱，遇到 401/403 再触发刷新并复核。
fn verify_and_enrich_imported(
    cfg: &Settings,
    mut cred: KiroCredential,
    now_unix_secs: i64,
) -> Result<KiroCredential, PluginError> {
    if cred.auth_kind == AuthKind::ApiKey {
        maybe_discover_profile_arn(cfg, &mut cred);
        return Ok(cred);
    }

    let expired = cred
        .expires_at
        .is_some_and(|expires_at| expires_at <= now_unix_secs.saturating_add(120));
    let mut refreshed = false;
    if cred.access_token.is_empty() || expired {
        cred = refresh_credential(cfg, &cred, now_unix_secs)?;
        refreshed = true;
    }
    maybe_discover_profile_arn(cfg, &mut cred);

    match probe_account_email(cfg, &cred) {
        Ok(Some(email)) => cred.email = Some(email),
        Err(401) if !refreshed && cred.can_refresh() => {
            cred = refresh_credential(cfg, &cred, now_unix_secs)?;
            maybe_discover_profile_arn(cfg, &mut cred);
            if let Ok(Some(email)) = probe_account_email(cfg, &cred) {
                cred.email = Some(email);
            }
        }
        _ => {}
    }

    Ok(cred)
}

pub fn authorize(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let method = str_of(&args, "method").trim().to_ascii_lowercase();
        match method.as_str() {
            "local_import" => {
                let auth_id = next_hex_id("kiro_imp", "local");
                save_json(
                    &flow_storage_key(&auth_id),
                    &json!({ "flow": "local_import" }),
                )
                .map_err(|e| {
                    PluginError::internal(format!("暂存 Kiro 本机导入会话失败：{}", e.message))
                })?;
                Ok(build_local_import_descriptor(&auth_id))
            }
            "oauth" | "pkce" | "browser" => Ok(json!({
                "auth_id": "host-pkce",
                "host_pkce": {
                    "authorization_url": "https://app.kiro.dev/signin?redirect_from=KiroIDE",
                    "redirect_uri": format!("http://localhost:{KIRO_PKCE_PORT}"),
                },
                "redirect_uri": format!("http://localhost:{KIRO_PKCE_PORT}"),
                "callback_paths": ["/oauth/callback", "/signin/callback"],
                "interval": 15,
                "instructions": "请在浏览器打开 Kiro 登录页使用 Google 或 GitHub 登录；桌面端会自动接收本地回调。AWS Builder ID / IAM Identity Center 请使用「AWS 设备码」。",
            })),
            "" | "device_code" => {
                let cfg = Settings::from_value(&settings("default"));
                let oidc = cfg.oidc_base(&cfg.region);
                let (reg_status, _, reg_body) = http_json(
                    "POST",
                    &format!("{oidc}/client/register"),
                    Vec::new(),
                    Some(&build_oidc_register_body()),
                    CONTROL_TIMEOUT_MS,
                )?;
                let client = interpret_oidc_register(reg_status, &reg_body)?;

                let (dev_status, _, dev_body) = http_json(
                    "POST",
                    &format!("{oidc}/device_authorization"),
                    Vec::new(),
                    Some(&build_device_authorization_body(&client, &cfg.start_url)),
                    CONTROL_TIMEOUT_MS,
                )?;
                let started = interpret_device_start(dev_status, &dev_body)?;
                save_json(
                    &flow_storage_key(&started.device_code),
                    &json!({
                        "flow": "device_code",
                        "client_id": client.client_id,
                        "client_secret": client.client_secret,
                        "region": cfg.region,
                        "start_url": cfg.start_url,
                    }),
                )
                .map_err(|e| {
                    PluginError::internal(format!("暂存 Kiro 设备码会话失败：{}", e.message))
                })?;
                Ok(started.public_payload)
            }
            other => Err(PluginError::invalid_input(format!(
                "provider-kiro 的 authorize 支持 `local_import`、`device_code`、`oauth`（API Key 请直接写入密钥），收到 `{other}`"
            ))),
        }
    })())
}

pub fn finish(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let auth_id = str_of(&args, "auth-id").trim().to_string();
        if auth_id.is_empty() {
            return Err(PluginError::invalid_input(
                "缺少 auth-id（Kiro 登录会话 ID）",
            ));
        }
        let cfg = Settings::from_value(&settings("default"));
        let input = str_of(&args, "input");
        let now = args
            .get("now-unix-secs")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if let Ok(host_pkce) = serde_json::from_str::<Value>(input)
            && let (Some(callback_url), Some(code_verifier)) = (
                host_pkce.get("callback_url").and_then(Value::as_str),
                host_pkce.get("code_verifier").and_then(Value::as_str),
            )
        {
            let redirect_origin = host_pkce
                .get("redirect_origin")
                .and_then(Value::as_str)
                .unwrap_or("");
            let cb = parse_kiro_portal_callback(callback_url, &auth_id, redirect_origin)?;
            let body = build_social_token_exchange_body(&cb.code, code_verifier, &cb.redirect_uri);
            let (status, _, resp) = http_json(
                "POST",
                &cfg.social_token_url(),
                vec![header("user-agent", &kiro_ide_user_agent(&auth_id))],
                Some(&body),
                CONTROL_TIMEOUT_MS,
            )?;
            let mut cred = interpret_social_token_exchange(status, &resp, &cb.login_provider)?;
            crate::oauth::apply_refresh_expiry(&mut cred, &resp, now);
            maybe_discover_profile_arn(&cfg, &mut cred);
            best_effort_enrich_email(&cfg, &mut cred);
            return Ok(cred.to_json());
        }
        let key = flow_storage_key(&auth_id);
        let saved = load_json(&key);
        let flow = str_of(&saved, "flow").trim().to_string();

        match flow.as_str() {
            "local_import" => {
                let input = str_of(&args, "input");
                let parsed = parse_import_input(input)?;
                let cred = verify_and_enrich_imported(&cfg, parsed, now)?;
                let _ = host::storage_delete(&key);
                Ok(cred.to_json())
            }
            "pkce" => Err(PluginError::new(
                "state-mismatch",
                "旧版 PKCE 会话已失效，请重新发起浏览器登录",
            )),
            _ => {
                let client = OidcClient {
                    client_id: str_of(&saved, "client_id").trim().to_string(),
                    client_secret: str_of(&saved, "client_secret").trim().to_string(),
                };
                if client.client_id.is_empty() || client.client_secret.is_empty() {
                    return Err(PluginError::new(
                        "state-mismatch",
                        "找不到对应的 Kiro 登录会话，请重新发起登录",
                    ));
                }
                let region = {
                    let r = str_of(&saved, "region").trim();
                    if r.is_empty() {
                        cfg.region.clone()
                    } else {
                        r.to_string()
                    }
                };
                let start_url = {
                    let u = str_of(&saved, "start_url").trim();
                    if u.is_empty() {
                        cfg.start_url.clone()
                    } else {
                        u.to_string()
                    }
                };
                let url = format!("{}/token", cfg.oidc_base(&region));
                let (status, _, body) = http_json(
                    "POST",
                    &url,
                    Vec::new(),
                    Some(&build_device_token_poll_body(&client, &auth_id)),
                    CONTROL_TIMEOUT_MS,
                )?;
                match interpret_device_poll(status, &body, &client, &region, &start_url) {
                    DevicePollOutcome::Pending => {
                        Err(PluginError::new("refused", "authorization_pending"))
                    }
                    DevicePollOutcome::Expired(msg) => {
                        let _ = host::storage_delete(&key);
                        Err(PluginError::new("needs-reauth", msg))
                    }
                    DevicePollOutcome::Transient(msg) => Err(PluginError::internal(msg)),
                    DevicePollOutcome::Authorized(mut cred) => {
                        crate::oauth::apply_refresh_expiry(&mut cred, &body, now);
                        maybe_discover_profile_arn(&cfg, &mut cred);
                        best_effort_enrich_email(&cfg, &mut cred);
                        let _ = host::storage_delete(&key);
                        Ok(cred.to_json())
                    }
                }
            }
        }
    })())
}

pub fn refresh(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let cfg = Settings::from_value(&settings("default"));
        let cred_arg = &args["cred"];
        let now = args
            .get("now-unix-secs")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if cred_arg.is_object()
            && (cred_arg.get("access_token").is_some()
                || cred_arg.get("accessToken").is_some()
                || cred_arg.get("refresh_token").is_some()
                || cred_arg.get("refreshToken").is_some())
        {
            let current = parse_credential_json(cred_arg)?;
            return Ok(refresh_credential(&cfg, &current, now)?.to_json());
        }
        if let Some(raw) = cred_arg.get("secret").and_then(Value::as_str) {
            let base = parse_credential(raw)?;
            let pool = str_of(cred_arg, "pool").trim();
            let key_id = str_of(cred_arg, "key_id").trim();
            if !pool.is_empty() && !key_id.is_empty() {
                let effective = load_effective_credential(pool, key_id, &base);
                let refreshed =
                    try_refresh_for_pool(&cfg, pool, key_id, &base, &effective, now, false)?;
                return Ok(refreshed.to_json());
            }
            return Ok(refresh_credential(&cfg, &base, now)?.to_json());
        }
        let pool = pool_of(&args);
        let (key_id, base) = acquire_credential(&pool)?;
        let effective = load_effective_credential(&pool, &key_id, &base);
        let refreshed =
            match try_refresh_for_pool(&cfg, &pool, &key_id, &base, &effective, now, true) {
                Ok(r) => r,
                Err(e) => {
                    if e.code != "needs-reauth" {
                        report_send_failure(&pool, &key_id, &e);
                    }
                    return Err(e);
                }
            };
        host::keypool_report(&pool, &key_id, "ok", None);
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
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format!("获取 Kiro 模型列表失败：HTTP {status}");
                return Err(http_status_error(outcome, retry, msg));
            }
            let v: Value = serde_json::from_slice(&raw)
                .map_err(|_| PluginError::internal("Kiro 模型列表不是合法 JSON"))?;
            // 推理时按模型选择原生思考字段；写失败只会退回提示词预算，不影响列表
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
    if !gateway_path.ends_with(MESSAGES_PATH) {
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
        Err(e) => {
            drop_req_body(req);
            return result(Err(e));
        }
    };
    let profile_arn = cfg.effective_profile_arn(&active);
    let conv_id = next_hex_id("kiro", &pool);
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

        let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            return result(Ok(resp));
        }

        let upstream_handle = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;
        let msg_id = next_hex_id("msg_kiro", &prepared.model);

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

        // 流式请求：开启管道并提前返回 HTTP 响应头，随后逐块转译 AWS EventStream -> Anthropic SSE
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
                                    stream_err = Some(e);
                                    break 'pump;
                                }
                            }
                        }
                    }
                    Err(e) => {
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
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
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
