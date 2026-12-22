//! Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::wasm::oauth::{
    clear_cached_oauth_if_seed_matches, load_cached_oauth_json, load_newer_cached_oauth_if_rotated,
    oauth_flow_storage_key as flow_storage_key, post_form_json as kit_post_form_json,
    save_cached_oauth_json, with_oauth_refresh_lock,
};
use zenpie_plugins_kit::wasm::{
    acquire_key, drop_req_body, http, http_json, http_status_error, json_response, load_json,
    pool_of as kit_pool_of, read_body_bounded, report_send_failure, run_test_connection, save_json,
    settings,
};
use zenpie_plugins_kit::{header_value, retry_after_ms, str_of, without_headers};

use super::*;
use crate::oauth::{device_callback_uri, parse_credential_json};
use crate::routing::{device_auth_headers, metadata_headers, usage_headers};

const CONTROL_TIMEOUT_MS: u32 = 20_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
const MAX_SSE_AGGREGATE_BYTES: usize = 32 * 1024 * 1024;
const STREAM_CHUNK_BYTES: usize = 16 * 1024;

fn pool_of(args: &Value) -> String {
    kit_pool_of(args, PROVIDER_ID)
}

fn now_unix_secs(args: &Value) -> u64 {
    args.get("now-unix-secs")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0)
        .map_or(0, |n| n as u64)
}

fn post_form_json(
    url: &str,
    body: &str,
    client_version: &str,
) -> Result<(u16, Value, Value), PluginError> {
    kit_post_form_json(
        url,
        device_auth_headers(client_version),
        body,
        CONTROL_TIMEOUT_MS,
    )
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

fn merge_cached_credential(cached: &Value, base: &StoredCredential) -> Option<StoredCredential> {
    let mut fresh = parse_credential_json(cached).ok()?;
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
    if fresh.last_refresh.is_none() {
        fresh.last_refresh = base.last_refresh;
    }
    Some(fresh)
}

/// 合并 KeyPool 原始凭据与插件隔离存储中缓存的最新刷新令牌。
fn load_effective_credential(
    pool: &str,
    key_id: &str,
    base: &StoredCredential,
) -> StoredCredential {
    load_cached_oauth_json(pool, key_id, &base.seed_hash())
        .and_then(|cached| merge_cached_credential(&cached, base))
        .unwrap_or_else(|| base.clone())
}

fn save_refreshed_credential(
    pool: &str,
    key_id: &str,
    seed_hash: &str,
    refreshed: &StoredCredential,
) {
    save_cached_oauth_json(pool, key_id, seed_hash, refreshed.to_json());
}

fn refresh_with_oauth(
    cfg: &Settings,
    current: &StoredCredential,
    reason: &str,
    now: u64,
) -> Result<StoredCredential, PluginError> {
    let refresh_token = current.refresh_token.as_deref().ok_or_else(|| {
        PluginError::new(
            "needs-reauth",
            "当前 ChatGPT Codex 凭据不包含 refresh_token，无法自动刷新，请重新登录",
        )
    })?;
    let payload = build_refresh_payload(&cfg.client_id, refresh_token, reason);
    let (status, _, resp) = http_json(
        "POST",
        &oauth_token_url(&cfg.auth_base),
        device_auth_headers(&cfg.client_version),
        Some(&payload),
        CONTROL_TIMEOUT_MS,
    )?;
    interpret_token_exchange_with_now(status, &resp, Some(current), now)
}

enum RefreshMode<'a> {
    Proactive {
        now: u64,
    },
    UnauthorizedRecovery {
        stale_access_token: &'a str,
        now: u64,
    },
    Explicit {
        reason: &'a str,
        pre_lock_access_token: &'a str,
        now: u64,
    },
}

struct RefreshOutcome {
    cred: StoredCredential,
    performed_http_refresh: bool,
}

/// 在 `mem.*` 易失 CAS 单飞锁保护下执行刷新，支持锁内双重检查与 `needs-reauth` 并发轮换保护。
fn refresh_for_pool_locked(
    cfg: &Settings,
    pool: &str,
    key_id: &str,
    base: &StoredCredential,
    mode: RefreshMode<'_>,
    report_keypool_on_reauth: bool,
) -> Result<RefreshOutcome, PluginError> {
    let seed_hash = base.seed_hash();
    let (now, reason) = match mode {
        RefreshMode::Proactive { now } => (now, REFRESH_REASON_PROACTIVE),
        RefreshMode::UnauthorizedRecovery { now, .. } => (now, REFRESH_REASON_UNAUTHORIZED),
        RefreshMode::Explicit { reason, now, .. } => (now, reason),
    };
    with_oauth_refresh_lock(pool, key_id, now, |acquired| {
        let latest = load_effective_credential(pool, key_id, base);
        let already_fresh = match mode {
            RefreshMode::Proactive { now } => !latest.needs_proactive_refresh(now),
            RefreshMode::UnauthorizedRecovery {
                stale_access_token, ..
            } => latest.access_token != stale_access_token,
            RefreshMode::Explicit {
                reason,
                pre_lock_access_token,
                now,
            } => {
                latest.access_token != pre_lock_access_token
                    || (reason == REFRESH_REASON_PROACTIVE
                        && now > 0
                        && !latest.needs_proactive_refresh(now))
            }
        };
        if already_fresh {
            return Ok(RefreshOutcome {
                cred: latest,
                performed_http_refresh: false,
            });
        }
        if !acquired {
            return Err(PluginError::new(
                "timeout",
                "等待 ChatGPT Codex OAuth 令牌刷新锁超时，请稍后重试",
            ));
        }

        let failed_rt = latest.refresh_token.clone();
        match refresh_with_oauth(cfg, &latest, reason, now) {
            Ok(refreshed) => {
                save_refreshed_credential(pool, key_id, &seed_hash, &refreshed);
                Ok(RefreshOutcome {
                    cred: refreshed,
                    performed_http_refresh: true,
                })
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
                        return Ok(RefreshOutcome {
                            cred: newer,
                            performed_http_refresh: false,
                        });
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

/// 当 JWT 距离过期不足 5 分钟时提前主动刷新；若仍在有效期内且刷新遇临时故障，则继续使用当前令牌。
fn maybe_proactive_refresh(
    cfg: &Settings,
    pool: &str,
    key_id: &str,
    base: &StoredCredential,
    current: StoredCredential,
    now: u64,
) -> Result<(StoredCredential, bool), PluginError> {
    if !current.needs_proactive_refresh(now) {
        return Ok((current, false));
    }
    match refresh_for_pool_locked(
        cfg,
        pool,
        key_id,
        base,
        RefreshMode::Proactive { now },
        true,
    ) {
        Ok(outcome) => Ok((outcome.cred, outcome.performed_http_refresh)),
        Err(e) if e.code == "needs-reauth" => Err(e),
        Err(e) => {
            if current.effective_exp().is_some_and(|exp| exp > now) {
                Ok((current, false))
            } else {
                report_send_failure(pool, key_id, &e);
                Err(e)
            }
        }
    }
}

/// 遇到上游 `401` 时在单飞锁保护下尝试刷新并写回隔离缓存。
fn try_refresh_for_pool(
    cfg: &Settings,
    pool: &str,
    key_id: &str,
    base: &StoredCredential,
    stale: &StoredCredential,
    now: u64,
) -> Result<StoredCredential, PluginError> {
    refresh_for_pool_locked(
        cfg,
        pool,
        key_id,
        base,
        RefreshMode::UnauthorizedRecovery {
            stale_access_token: &stale.access_token,
            now,
        },
        true,
    )
    .map(|o| o.cred)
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
                    device_auth_headers(&cfg.client_version),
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
            OAuthMethod::Pkce => Ok(json!({
                "auth_id": "host-pkce",
                "host_pkce": {
                    "authorization_url": build_host_pkce_authorization_url(&cfg.auth_base, &cfg.client_id),
                    "redirect_uri": DEFAULT_PKCE_REDIRECT_URI,
                },
                "redirect_uri": DEFAULT_PKCE_REDIRECT_URI,
                "interval": 15,
                "instructions": "请在浏览器打开链接完成 ChatGPT 登录；桌面端会自动接收本地回调，若未能自动完成可复制地址栏完整链接粘贴到下方「回填授权码」。",
            })),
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
        let now = now_unix_secs(&args);
        let input = str_of(&args, "input");
        if let Ok(host_pkce) = serde_json::from_str::<Value>(input)
            && let (Some(callback_url), Some(code_verifier)) = (
                host_pkce.get("callback_url").and_then(Value::as_str),
                host_pkce.get("code_verifier").and_then(Value::as_str),
            )
        {
            let code = parse_pkce_callback_input(callback_url, &auth_id)?;
            let exchange_body = build_pkce_token_exchange_body(
                &cfg.client_id,
                &code,
                DEFAULT_PKCE_REDIRECT_URI,
                code_verifier,
            );
            let (tok_status, _, tok_resp) = post_form_json(
                &oauth_token_url(&cfg.auth_base),
                &exchange_body,
                &cfg.client_version,
            )?;
            let cred = interpret_token_exchange_with_now(tok_status, &tok_resp, None, now)?;
            return Ok(cred.to_json());
        }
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
                    device_auth_headers(&cfg.client_version),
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
                        let (tok_status, _, tok_resp) = post_form_json(
                            &oauth_token_url(&cfg.auth_base),
                            &exchange_body,
                            &cfg.client_version,
                        )?;
                        let cred =
                            interpret_token_exchange_with_now(tok_status, &tok_resp, None, now)?;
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
                let (tok_status, _, tok_resp) = post_form_json(
                    &oauth_token_url(&cfg.auth_base),
                    &exchange_body,
                    &cfg.client_version,
                )?;
                let cred = interpret_token_exchange_with_now(tok_status, &tok_resp, None, now)?;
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
        let now = now_unix_secs(&args);
        let reason = resolve_refresh_reason(&args);
        let cred_arg = &args["cred"];

        if cred_arg.is_object()
            && (cred_arg.get("access_token").is_some()
                || cred_arg.get("refresh_token").is_some()
                || cred_arg.get("tokens").is_some())
        {
            let current = parse_credential_json(cred_arg)?;
            let refreshed = refresh_with_oauth(&cfg, &current, &reason, now)?;
            return Ok(refreshed.to_json());
        }

        if let Some(raw) = cred_arg.get("secret").and_then(Value::as_str) {
            let base = parse_credential(raw)?;
            let pool = str_of(cred_arg, "pool").trim();
            let key_id = str_of(cred_arg, "key_id").trim();
            if !pool.is_empty() && !key_id.is_empty() {
                let pre_lock = load_effective_credential(pool, key_id, &base);
                let outcome = refresh_for_pool_locked(
                    &cfg,
                    pool,
                    key_id,
                    &base,
                    RefreshMode::Explicit {
                        reason: &reason,
                        pre_lock_access_token: &pre_lock.access_token,
                        now,
                    },
                    false,
                )?;
                return Ok(outcome.cred.to_json());
            }
            let refreshed = refresh_with_oauth(&cfg, &base, &reason, now)?;
            return Ok(refreshed.to_json());
        }

        let pool = pool_of(&args);
        let (key_id, base) = acquire_credential(&pool)?;
        let pre_lock = load_effective_credential(&pool, &key_id, &base);
        let outcome = match refresh_for_pool_locked(
            &cfg,
            &pool,
            &key_id,
            &base,
            RefreshMode::Explicit {
                reason: &reason,
                pre_lock_access_token: &pre_lock.access_token,
                now,
            },
            true,
        ) {
            Ok(outcome) => outcome,
            Err(e) => {
                if e.code != "needs-reauth" {
                    report_send_failure(&pool, &key_id, &e);
                }
                return Err(e);
            }
        };
        host::keypool_report(&pool, &key_id, "ok", None);
        Ok(outcome.cred.to_json())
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
        let now = now_unix_secs(&args);
        let active = load_effective_credential(&pool, &key_id, &base);
        let (mut active, mut refreshed_once) =
            maybe_proactive_refresh(&cfg, &pool, &key_id, &base, active, now)?;
        let url = cfg.models_url();

        loop {
            let hdrs = metadata_headers(
                &active.access_token,
                active.account_id.as_deref(),
                &cfg.client_version,
            );
            let (status, headers, raw) = match http("GET", &url, hdrs, None, CONTROL_TIMEOUT_MS) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            if status == 401
                && !refreshed_once
                && active.refresh_token.is_some()
                && !is_cloudflare_challenge(&raw)
            {
                active = try_refresh_for_pool(&cfg, &pool, &key_id, &base, &active, now)?;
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
            let instr_obj = extract_base_instructions_object(&v);
            if !instr_obj.is_empty() {
                let _ = save_json(BASE_INSTRUCTIONS_STORAGE_KEY, &Value::Object(instr_obj));
            }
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
            "provider-codex 推理接口只支持 POST，收到 `{method}`"
        ))));
    }
    let cfg = Settings::from_value(&settings("default"));
    let gateway_path = str_of(req, "url");
    let Some(url) = upstream_url(&cfg.codex_base, gateway_path) else {
        drop_req_body(req);
        return result(Err(PluginError::invalid_input(format!(
            "provider-codex 不支持推理路径 `{gateway_path}`（仅支持 `/v1/responses`）"
        ))));
    };

    let raw_body = match req.get("body").and_then(Value::as_u64) {
        Some(h) => match read_body_bounded(
            h as u32,
            MAX_REQUEST_BYTES,
            "ChatGPT Codex 请求体超过 32 MiB 上限",
        ) {
            Ok(b) => b,
            Err(e) => return result(Err(e)),
        },
        None => Vec::new(),
    };

    let is_compact = gateway_path.ends_with("/compact");
    let parsed_req_json = serde_json::from_slice::<Value>(&raw_body).ok();
    let prepared = match if is_compact {
        normalize_compact_body(&raw_body)
    } else {
        let cached_instr = parsed_req_json
            .as_ref()
            .and_then(|v| {
                v.get("model")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
            })
            .filter(|m| !m.is_empty())
            .and_then(|model_id| {
                let stored = load_json(BASE_INSTRUCTIONS_STORAGE_KEY);
                let fallback = if stored.is_object() {
                    stored
                } else {
                    load_json(BASE_INSTRUCTIONS_MEM_KEY)
                };
                fallback
                    .as_object()
                    .and_then(|map| lookup_base_instructions(map, &model_id))
            });
        normalize_responses_body_with_instructions(&raw_body, cached_instr.as_deref())
    } {
        Ok(p) => p,
        Err(e) => return result(Err(e)),
    };

    let turn_key = parsed_req_json
        .as_ref()
        .and_then(|v| extract_turn_key(&req["headers"], v, prepared.prompt_cache_key.as_deref()));
    let client_turn_state = header_value(&req["headers"], "x-codex-turn-state");

    let pool = pool_of(&args);
    let (key_id, base) = match acquire_credential(&pool) {
        Ok(pair) => pair,
        Err(e) => return result(Err(e)),
    };
    let now = now_unix_secs(&args);
    let active = load_effective_credential(&pool, &key_id, &base);
    let (mut active, mut refreshed_once) =
        match maybe_proactive_refresh(&cfg, &pool, &key_id, &base, active, now) {
            Ok(pair) => pair,
            Err(e) => return result(Err(e)),
        };
    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(CALL_TIMEOUT_MS);

    loop {
        let scope = account_scope_hash(&pool, &key_id, active.account_id.as_deref());
        let ts_key = turn_state_mem_key(&scope);
        let ck_key = cookie_jar_mem_key(&scope);
        let ts_store = load_json(&ts_key);
        let ck_store = load_json(&ck_key);
        let turn_state = resolve_turn_state(
            &ts_store,
            client_turn_state.as_deref(),
            turn_key.as_deref(),
            now,
        );
        let cookie_header = render_cookie_header(&ck_store, now);

        let headers = auth_headers_with_context(
            &req["headers"],
            &CodexHeaderCtx {
                access_token: &active.access_token,
                account_id: active.account_id.as_deref(),
                client_version: &cfg.client_version,
                expect_sse: !is_compact,
                prompt_cache_key: prepared.prompt_cache_key.as_deref(),
                model: prepared.model.as_deref(),
                service_tier: prepared.service_tier.as_deref(),
                turn_state: turn_state.as_deref(),
                cookie_header: cookie_header.as_deref(),
            },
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
        if status == 401 && !refreshed_once && active.refresh_token.is_some() {
            if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                host::body_drop(h as u32);
            }
            active = match try_refresh_for_pool(&cfg, &pool, &key_id, &base, &active, now) {
                Ok(a) => a,
                Err(e) => return result(Err(e)),
            };
            refreshed_once = true;
            continue;
        }

        if let Some(new_ts) = header_value(&resp["headers"], "x-codex-turn-state")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            let updated = record_turn_state(&ts_store, turn_key.as_deref(), &new_ts, now);
            let _ = save_json(&ts_key, &updated);
        }
        let cookie_updates = extract_allowed_set_cookies(&resp["headers"], now);
        if !cookie_updates.is_empty() {
            let merged = merge_cookie_jar(&ck_store, &cookie_updates, now);
            let _ = save_json(&ck_key, &merged);
        }

        let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
        host::keypool_report(&pool, &key_id, outcome, retry);

        let is_sse = header_value(&resp["headers"], "content-type")
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
        if !prepared.client_wants_stream && status < 400 && is_sse {
            let body_handle = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;
            let sse_bytes = match read_body_bounded(
                body_handle,
                MAX_SSE_AGGREGATE_BYTES,
                "ChatGPT Codex 非流式 SSE 响应体超过 32 MiB 上限",
            ) {
                Ok(b) => b,
                Err(e) => return result(Err(e)),
            };
            let mut completed = match extract_completed_response_from_sse(&sse_bytes) {
                Ok(v) => v,
                Err(e) => return result(Err(e)),
            };
            restore_tool_names_in_value(&mut completed, &prepared.renamed_tools);
            return result(Ok(json_response(status, &completed)));
        }
        if !is_sse && status < 400 && !prepared.renamed_tools.is_empty() {
            let Some(body_handle) = resp.get("body").and_then(Value::as_u64).map(|h| h as u32)
            else {
                return result(Ok(resp));
            };
            let raw_resp = match read_body_bounded(
                body_handle,
                MAX_SSE_AGGREGATE_BYTES,
                "ChatGPT Codex 响应工具名还原超过 32 MiB 上限",
            ) {
                Ok(b) => b,
                Err(e) => return result(Err(e)),
            };
            if let Ok(mut parsed) = serde_json::from_slice::<Value>(&raw_resp)
                && restore_tool_names_in_value(&mut parsed, &prepared.renamed_tools)
            {
                return result(Ok(json_response(status, &parsed)));
            }
            let mut patched = resp;
            if let Some(obj) = patched.as_object_mut() {
                obj.insert("body".into(), Value::from(host::body_from_bytes(&raw_resp)));
            }
            return result(Ok(patched));
        }
        if prepared.client_wants_stream
            && status < 400
            && is_sse
            && !prepared.renamed_tools.is_empty()
        {
            let Some(upstream) = resp.get("body").and_then(Value::as_u64).map(|h| h as u32) else {
                return result(Ok(resp));
            };
            let (reader, writer) = host::body_new_pipe();
            let headers = without_headers(&resp["headers"], &["content-length"]);
            host::early_return(&json!({
                "ok": {
                    "status": status,
                    "headers": headers,
                    "body": reader,
                }
            }));
            let mut restorer = SseToolNameRestorer::new(&prepared.renamed_tools);
            let mut buf = [0u8; STREAM_CHUNK_BYTES];
            loop {
                match host::body_read_chunk(upstream, &mut buf) {
                    Ok(Some(n)) => {
                        let out = restorer.push(&buf[..n]);
                        if !out.is_empty() && host::body_write_chunk(writer, &out).is_err() {
                            host::body_drop(upstream);
                            host::body_finish(writer, None);
                            return None;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        host::body_drop(upstream);
                        host::body_finish(writer, Some(&e));
                        return None;
                    }
                }
            }
            let tail = restorer.finish();
            if !tail.is_empty() {
                let _ = host::body_write_chunk(writer, &tail);
            }
            host::body_drop(upstream);
            host::body_finish(writer, None);
            return None;
        }
        return result(Ok(resp));
    }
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
        let now = now_unix_secs(&args);
        let active = load_effective_credential(&pool, &key_id, &base);
        let (mut active, mut refreshed_once) =
            maybe_proactive_refresh(&cfg, &pool, &key_id, &base, active, now)?;
        let url = cfg.resolved_usage_url();

        loop {
            let hdrs = usage_headers(
                &active.access_token,
                active.account_id.as_deref(),
                &cfg.client_version,
            );
            let (status, headers, raw) = match http("GET", &url, hdrs, None, CONTROL_TIMEOUT_MS) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            if status == 401
                && !refreshed_once
                && active.refresh_token.is_some()
                && !is_cloudflare_challenge(&raw)
            {
                active = try_refresh_for_pool(&cfg, &pool, &key_id, &base, &active, now)?;
                refreshed_once = true;
                continue;
            }
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let msg = format_usage_http_error(status, &raw);
                return Err(http_status_error(outcome, retry, msg));
            }
            let v: Value = serde_json::from_slice(&raw)
                .map_err(|_| PluginError::internal("ChatGPT Codex 配额响应不是合法 JSON"))?;
            return parse_usage_response_with_now(&v, now);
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
        "provider-codex 不支持该界面操作",
        |id| models(json!({ "provider-id": id, "cred": {} })),
    )
}
