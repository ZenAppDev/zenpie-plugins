//! `mcp-hub` Wasm 端 OAuth 2.1 运行时动作（`mcp-oauth-authorize` / `exchange` / `refresh` / `prepare-logout`）。
//!
//! 关键安全保证：
//! - 绝不把任何 `access_token`、`refresh_token` 或 `client_secret` 写入插件明文 `DirStorage`；
//! - 所有外部主机请求遇 `capability-denied` 时返回 `needs_host_grant`，由宿主向用户显式确认；
//! - 跨源重定向自动剥离敏感鉴权头并拒绝 HTTPS -> HTTP 降级。

use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::net::{headers_for_redirect, parse_http_url, resolve_redirect};
use zenpie_plugins_kit::wasm::{http, settings};
use zenpie_plugins_kit::{header, header_value, without_headers};

use crate::oauth::{
    OAuthErrorKind, OAuthMeta, RefreshDecision, TokenHttpError, TokenResponse,
    apply_oauth_dead_to_settings, apply_oauth_login_to_settings, apply_oauth_refresh_to_settings,
    apply_oauth_retry_to_settings, as_metadata_candidate_urls, build_authorize_url_template,
    build_dcr_body, build_token_request, classify_refresh_failure,
    classify_refresh_transport_failure, fallback_2025_03_26_meta, header_values,
    interpret_dcr_response, is_firewall_403, is_web_url, needs_host_grant_json,
    negotiate_dcr_auth_method, negotiate_static_app_method, oauth_error_json, parse_as_metadata,
    parse_oauth_callback, parse_prm, parse_token_response, parse_www_authenticate_bearer,
    prepare_logout_action, prm_candidate_urls, token_hash16, url_origin, with_offline_scope,
};
use crate::wasm::clear_server_session;
use crate::{
    MCP_PROTOCOL_VERSION, cat2, cat3, err_code, err_input, err_internal, initialize_request,
    opt_bool, opt_str_trimmed, opt_u64_pos, parse_json_bytes, put_opt_str, set_field,
    to_json_bytes, u_str,
};

const MAX_OAUTH_REDIRECTS: usize = 3;
const OAUTH_HTTP_TIMEOUT_MS: u32 = 20_000;

enum OAuthHttpErr {
    HostDenied { host: String, stage: &'static str },
    Transport(PluginError),
}

enum TokenPostOutcome {
    Ok(TokenResponse),
    HttpErr(TokenHttpError),
    HostGrant(Value),
    Transport(PluginError),
}

#[inline(never)]
fn host_grant_reply(host: String, stage: &str) -> Value {
    let msg = cat3("需要授权访问外部 OAuth 主机 `", &host, "` 以继续登录");
    needs_host_grant_json(&[host], stage, &msg)
}

#[inline(never)]
fn oauth_http_send(
    method: &str,
    url: &str,
    headers: Vec<Value>,
    body: Option<&[u8]>,
    stage: &'static str,
) -> Result<(u16, Value, Vec<u8>), OAuthHttpErr> {
    let mut cur_method = method.to_string();
    let mut cur_url = url.to_string();
    let mut cur_headers = headers;
    let mut cur_body = body.map(<[u8]>::to_vec);

    for hop in 0..=MAX_OAUTH_REDIRECTS {
        let hop_stage = if hop == 0 { stage } else { "redirect" };
        let (status, resp_headers, raw) = match http(
            &cur_method,
            &cur_url,
            cur_headers.clone(),
            cur_body.as_deref(),
            OAUTH_HTTP_TIMEOUT_MS,
        ) {
            Ok(resp) => resp,
            Err(e) if e.code == "capability-denied" => {
                let host = parse_http_url(&cur_url)
                    .map(|u| u.host_lower())
                    .unwrap_or_default();
                return Err(OAuthHttpErr::HostDenied {
                    host,
                    stage: hop_stage,
                });
            }
            Err(e) => return Err(OAuthHttpErr::Transport(e)),
        };

        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = header_value(&resp_headers, "location")
        {
            if hop == MAX_OAUTH_REDIRECTS {
                return Err(OAuthHttpErr::Transport(err_internal(
                    "OAuth 重定向次数过多",
                )));
            }
            let (next_url, same_origin) = resolve_redirect(&cur_url, &location)
                .map_err(|msg| OAuthHttpErr::Transport(err_internal(&msg)))?;
            cur_headers = headers_for_redirect(&cur_headers, same_origin);
            if status == 303
                || ((status == 301 || status == 302) && cur_method.eq_ignore_ascii_case("POST"))
            {
                cur_method = "GET".to_string();
                cur_body = None;
                cur_headers = without_headers(&Value::Array(cur_headers), &["content-type"]);
            }
            cur_url = next_url;
            continue;
        }
        return Ok((status, resp_headers, raw));
    }
    unreachable!("redirect loop returns on hop == MAX_OAUTH_REDIRECTS")
}

#[inline(never)]
fn mcp_headers(json_post: bool) -> Vec<Value> {
    if json_post {
        vec![
            header("content-type", "application/json"),
            header("accept", "application/json, text/event-stream"),
            header("mcp-protocol-version", MCP_PROTOCOL_VERSION),
        ]
    } else {
        vec![
            header("accept", "application/json"),
            header("mcp-protocol-version", MCP_PROTOCOL_VERSION),
        ]
    }
}

#[inline(never)]
fn oauth_get_json(url: &str, stage: &'static str) -> Result<Option<Value>, Value> {
    match oauth_http_send("GET", url, mcp_headers(false), None, stage) {
        Ok((st, _, raw)) if (200..300).contains(&st) => Ok(parse_json_bytes(&raw)),
        Ok(_) | Err(OAuthHttpErr::Transport(_)) => Ok(None),
        Err(OAuthHttpErr::HostDenied { host, stage }) => Err(host_grant_reply(host, stage)),
    }
}

#[inline(never)]
fn acquire_pool_secret_ok(pool: &str) -> Result<String, PluginError> {
    let (kid, secret) = host::keypool_acquire(pool)?;
    host::keypool_report(pool, &kid, "ok", None);
    Ok(secret)
}

#[inline(never)]
fn post_token_endpoint(
    token_endpoint: &str,
    client_id: &str,
    client_secret: Option<&str>,
    auth_method: &str,
    params: &[(&str, &str)],
    now_unix_secs: u64,
) -> TokenPostOutcome {
    let (req_headers, form_body) =
        build_token_request(client_id, client_secret, auth_method, params);
    match oauth_http_send(
        "POST",
        token_endpoint,
        req_headers,
        Some(form_body.as_bytes()),
        "token_endpoint",
    ) {
        Ok((status, resp_headers, raw)) => {
            match parse_token_response(status, &resp_headers, &raw, now_unix_secs) {
                Ok(tok) => TokenPostOutcome::Ok(tok),
                Err(err) => TokenPostOutcome::HttpErr(err),
            }
        }
        Err(OAuthHttpErr::HostDenied { host, stage }) => {
            TokenPostOutcome::HostGrant(host_grant_reply(host, stage))
        }
        Err(OAuthHttpErr::Transport(e)) => TokenPostOutcome::Transport(e),
    }
}

#[inline(never)]
fn effective_settings(call: &Value) -> Value {
    match call.get("settings") {
        Some(v) if v.is_object() => v.clone(),
        _ => settings("default"),
    }
}

#[inline(never)]
fn find_server_record<'a>(s: &'a Value, server_id: &str) -> Option<&'a Value> {
    s.get("servers")
        .and_then(Value::as_array)?
        .iter()
        .find(|e| e.get("id").and_then(Value::as_str) == Some(server_id))
}

#[inline(never)]
fn req_str<'a>(v: &'a Value, key: &str) -> Result<&'a str, PluginError> {
    opt_str_trimmed(v, key).ok_or_else(|| err_input(&cat2("缺少参数 ", key)))
}

#[inline(never)]
fn mark_dead_reply(
    s: &Value,
    server_id: &str,
    pool: &str,
    key_id: &str,
    msg: &str,
) -> Result<Value, PluginError> {
    host::keypool_report(pool, key_id, "unauthorized", None);
    let updated = apply_oauth_dead_to_settings(s, server_id).map_err(|e| err_internal(&e))?;
    Ok(jobj!("status": "dead", "settings": updated, "message": msg))
}

#[inline(never)]
fn probe_mcp_initialize(server_url: &str) -> Result<(u16, Value), Value> {
    let init_body = to_json_bytes(&initialize_request());
    for attempt in 0..2 {
        match oauth_http_send(
            "POST",
            server_url,
            mcp_headers(true),
            Some(&init_body),
            "resource_metadata",
        ) {
            Ok((st, hdrs, _)) => return Ok((st, hdrs)),
            Err(OAuthHttpErr::HostDenied { host, stage }) => {
                return Err(host_grant_reply(host, stage));
            }
            Err(OAuthHttpErr::Transport(e)) if attempt == 1 => {
                return Err(oauth_error_json(
                    OAuthErrorKind::DiscoveryFailed,
                    &cat3("无法连接 MCP 服务：", server_url, &cat2(" — ", &e.message)),
                ));
            }
            Err(OAuthHttpErr::Transport(_)) => {}
        }
    }
    unreachable!("probe loop exits on attempt 1")
}

#[inline(never)]
fn discover_oauth_meta(
    server_url: &str,
    init_status: u16,
    init_headers: &Value,
    custom_scopes: Option<&str>,
    static_client: bool,
) -> Result<OAuthMeta, Value> {
    let open = (200..300).contains(&init_status);
    let (prm_hint, challenge_scope) = if open {
        (None, None)
    } else {
        parse_www_authenticate_bearer(&header_values(init_headers, "www-authenticate"))
    };

    let prm_tries = prm_candidate_urls(server_url, prm_hint.as_deref())
        .map_err(|m| oauth_error_json(OAuthErrorKind::DiscoveryFailed, &m))?;
    let mut prm = None;
    for url in &prm_tries {
        if let Some(v) = oauth_get_json(url, "resource_metadata")?
            && let Some(parsed) = parse_prm(&v)
        {
            prm = Some(parsed);
            break;
        }
    }
    if open && prm.is_none() {
        return Err(oauth_error_json(
            OAuthErrorKind::NoSignIn,
            "该 MCP 服务无需 OAuth 登录即可直接访问（如需密钥请改用请求头鉴权）",
        ));
    }

    let mut resource = server_url.to_string();
    let mut discovered_scope = challenge_scope.unwrap_or_default();
    let issuer = if let Some(ref p) = prm {
        if let Some(ref r) = p.resource {
            resource = r.clone();
        }
        if discovered_scope.is_empty() && !p.scopes_joined.is_empty() {
            discovered_scope = p.scopes_joined.clone();
        }
        p.issuer.clone()
    } else {
        url_origin(
            &parse_http_url(server_url)
                .map_err(|m| oauth_error_json(OAuthErrorKind::DiscoveryFailed, &m))?,
        )
    };

    let as_tries = as_metadata_candidate_urls(&issuer)
        .map_err(|m| oauth_error_json(OAuthErrorKind::DiscoveryFailed, &m))?;
    let mut found_as = None;
    for url in &as_tries {
        if let Some(v) = oauth_get_json(url, "authorization_server_metadata")? {
            match parse_as_metadata(&v, &issuer, &resource) {
                Ok(Some(meta)) => {
                    found_as = Some(meta);
                    break;
                }
                Ok(None) => {}
                Err((kind, msg)) => return Err(oauth_error_json(kind, &msg)),
            }
        }
    }

    let base_scope = custom_scopes.unwrap_or(&discovered_scope);
    if let Some(mut meta) = found_as {
        meta.scope = with_offline_scope(base_scope, meta.offline_supported, static_client);
        return Ok(meta);
    }
    if prm.is_some() {
        return Err(oauth_error_json(
            OAuthErrorKind::DiscoveryFailed,
            &cat3("无法读取授权服务器 `", &issuer, "` 的 OAuth 元数据"),
        ));
    }
    if init_status != 401 {
        if is_firewall_403(
            init_status,
            header_value(init_headers, "content-type").as_deref(),
            header_value(init_headers, "cf-mitigated").as_deref(),
        ) {
            return Err(oauth_error_json(
                OAuthErrorKind::FirewallBlocked,
                "前置防火墙（WAF / Cloudflare）拦截了连接（403），请切换网络或配置代理后重试",
            ));
        }
        return Err(oauth_error_json(
            OAuthErrorKind::DiscoveryFailed,
            &cat3(
                "MCP 服务返回 HTTP ",
                &u_str(init_status as usize),
                "，未提供 OAuth 元数据",
            ),
        ));
    }
    fallback_2025_03_26_meta(server_url, &resource, base_scope)
        .map_err(|m| oauth_error_json(OAuthErrorKind::DiscoveryFailed, &m))
}

#[inline(never)]
fn resolve_oauth_client(
    meta: &OAuthMeta,
    redirect_uri: &str,
    static_client_id: Option<&str>,
    has_client_secret: bool,
) -> Result<(String, Option<String>, String), Value> {
    if let Some(cid) = static_client_id {
        let method = negotiate_static_app_method(&meta.auth_methods, has_client_secret).to_string();
        return Ok((cid.to_string(), None, method));
    }
    let Some(ref reg_url) = meta.register_url else {
        return Err(oauth_error_json(
            OAuthErrorKind::NoRegistration,
            "授权服务器不支持动态客户端注册（DCR），请在高级设置中填写自有 OAuth App",
        ));
    };
    let req_method = negotiate_dcr_auth_method(&meta.auth_methods)
        .map_err(|m| oauth_error_json(OAuthErrorKind::DiscoveryFailed, &m))?;
    let body = to_json_bytes(&build_dcr_body(
        redirect_uri,
        req_method,
        (!meta.scope.is_empty()).then_some(meta.scope.as_str()),
    ));
    match oauth_http_send(
        "POST",
        reg_url,
        vec![
            header("content-type", "application/json"),
            header("accept", "application/json"),
        ],
        Some(&body),
        "registration",
    ) {
        Ok((st, _, raw)) => interpret_dcr_response(st, &raw, req_method)
            .map_err(|(kind, msg)| oauth_error_json(kind, &msg)),
        Err(OAuthHttpErr::HostDenied { host, stage }) => Err(host_grant_reply(host, stage)),
        Err(OAuthHttpErr::Transport(e)) => Err(oauth_error_json(
            OAuthErrorKind::DiscoveryFailed,
            &cat2("动态客户端注册请求失败：", &e.message),
        )),
    }
}

/// `ui-decl#invoke-action("mcp-oauth-authorize")`。
#[inline(never)]
pub fn handle_oauth_authorize(call: &Value) -> Result<Value, PluginError> {
    let server_id = req_str(call, "server_id")?;
    let redirect_uri = req_str(call, "redirect_uri")?;
    if !is_web_url(redirect_uri) {
        return Err(err_input("redirect_uri 不是合法 HTTP(S) URL"));
    }

    let s = effective_settings(call);
    let Some(srv) = find_server_record(&s, server_id) else {
        return Err(err_input(&cat3("未知 MCP 服务 `", server_id, "`")));
    };
    if opt_str_trimmed(srv, "command").is_some() {
        return Err(err_input("stdio MCP 不支持 OAuth 登录"));
    }
    let server_url = req_str(srv, "url")?;
    let oauth_obj = srv.get("oauth").filter(|v| v.is_object());
    let static_client_id = opt_str_trimmed(call, "client_id")
        .or_else(|| oauth_obj.and_then(|o| opt_str_trimmed(o, "client_id")));
    let client_secret_pool = oauth_obj.and_then(|o| opt_str_trimmed(o, "client_secret_pool"));
    let has_client_secret = call
        .get("has_client_secret")
        .and_then(Value::as_bool)
        .unwrap_or(client_secret_pool.is_some());
    let custom_scopes = opt_str_trimmed(call, "scopes").or_else(|| {
        oauth_obj.and_then(|o| {
            opt_str_trimmed(o, "custom_scopes").or_else(|| opt_str_trimmed(o, "scopes"))
        })
    });

    let (init_status, init_headers) = match probe_mcp_initialize(server_url) {
        Ok(r) => r,
        Err(reply) => return Ok(reply),
    };
    let meta = match discover_oauth_meta(
        server_url,
        init_status,
        &init_headers,
        custom_scopes,
        static_client_id.is_some(),
    ) {
        Ok(m) => m,
        Err(reply) => return Ok(reply),
    };
    let (client_id, dcr_secret, auth_method) =
        match resolve_oauth_client(&meta, redirect_uri, static_client_id, has_client_secret) {
            Ok(c) => c,
            Err(reply) => return Ok(reply),
        };
    let authorize_url = match build_authorize_url_template(&meta, &client_id) {
        Ok(u) => u,
        Err(msg) => return Ok(oauth_error_json(OAuthErrorKind::DiscoveryFailed, &msg)),
    };

    let static_client = static_client_id.is_some();
    let mut pending = jobj!(
        "server_id": server_id,
        "server_url": server_url,
        "resource": meta.resource.as_str(),
        "issuer": meta.issuer.as_str(),
        "token_endpoint": meta.token_url.as_str(),
        "client_id": client_id.as_str(),
        "static_client": static_client,
        "auth_method": auth_method.as_str(),
    );
    put_opt_str(&mut pending, "client_secret", dcr_secret.as_deref());
    if static_client {
        put_opt_str(&mut pending, "client_secret_pool", client_secret_pool);
    }
    put_opt_str(
        &mut pending,
        "scope",
        (!meta.scope.is_empty()).then_some(meta.scope.as_str()),
    );

    Ok(jobj!(
        "status": "ready",
        "host_pkce": jobj!("authorization_url": authorize_url, "redirect_uri": redirect_uri),
        "callback_paths": vec![Value::String("/callback".to_string())],
        "pending_client": pending,
        "instructions": "请在浏览器中完成授权；若未自动回跳，可复制回调地址手动粘贴。",
    ))
}

/// `ui-decl#invoke-action("mcp-oauth-exchange")`。
#[inline(never)]
pub fn handle_oauth_exchange(call: &Value) -> Result<Value, PluginError> {
    let server_id = req_str(call, "server_id")?;
    let flow = call
        .get("flow")
        .filter(|v| v.is_object())
        .ok_or_else(|| err_input("缺少 flow 对象"))?;
    if req_str(flow, "server_id")? != server_id {
        return Err(err_input("flow.server_id 不一致"));
    }
    let server_url = req_str(flow, "server_url")?;
    let s = effective_settings(call);
    let Some(srv) = find_server_record(&s, server_id) else {
        return Err(err_input(&cat3("未知 MCP 服务 `", server_id, "`")));
    };
    let Some(current_url) = opt_str_trimmed(srv, "url") else {
        return Err(err_code(
            "state-mismatch",
            "MCP 服务地址已变更，请重新发起 OAuth 授权登录",
        ));
    };
    if crate::servers_crud::normalize_mcp_url(current_url)
        != crate::servers_crud::normalize_mcp_url(server_url)
    {
        return Err(err_code(
            "state-mismatch",
            "MCP 服务地址已变更，请重新发起 OAuth 授权登录",
        ));
    }
    let token_endpoint = req_str(flow, "token_endpoint")?;
    if !is_web_url(token_endpoint) {
        return Err(err_input("flow.token_endpoint 不合法"));
    }
    let client_id = req_str(flow, "client_id")?;
    let auth_method = opt_str_trimmed(flow, "auth_method").unwrap_or("none");
    let static_client = opt_bool(flow, "static_client");
    let cs_pool = opt_str_trimmed(flow, "client_secret_pool");
    let resource = opt_str_trimmed(flow, "resource").unwrap_or_default();

    let callback_url = req_str(call, "callback_url")?;
    let expected_state = opt_str_trimmed(call, "expected_state").unwrap_or_default();
    let code_verifier = req_str(call, "code_verifier")?;
    let redirect_uri = req_str(call, "redirect_uri")?;
    let now_unix_secs = call
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let code = parse_oauth_callback(callback_url, expected_state)?;
    let effective_secret = if static_client && let Some(p) = cs_pool {
        Some(acquire_pool_secret_ok(p)?)
    } else {
        opt_str_trimmed(flow, "client_secret").map(str::to_string)
    };

    let mut params = vec![
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", redirect_uri),
        ("code_verifier", code_verifier),
    ];
    if !resource.is_empty() {
        params.push(("resource", resource));
    }
    let tok = match post_token_endpoint(
        token_endpoint,
        client_id,
        effective_secret.as_deref(),
        auth_method,
        &params,
        now_unix_secs,
    ) {
        TokenPostOutcome::Ok(t) => t,
        TokenPostOutcome::HostGrant(g) => return Ok(g),
        TokenPostOutcome::HttpErr(e) => {
            return Err(err_code("needs-reauth", &e.display_message()));
        }
        TokenPostOutcome::Transport(e) => return Err(e),
    };

    let mut cred = jobj!(
        "auth_type": "mcp_oauth",
        "server_url": server_url,
        "resource": resource,
        "issuer": opt_str_trimmed(flow, "issuer").unwrap_or_default(),
        "token_endpoint": token_endpoint,
        "client_id": client_id,
        "auth_method": auth_method,
        "access_token": tok.access_token.as_str(),
        "expires_at": tok.expires_at,
        "signed_in_at": now_unix_secs,
    );
    if !(static_client && cs_pool.is_some()) {
        put_opt_str(
            &mut cred,
            "client_secret",
            opt_str_trimmed(flow, "client_secret"),
        );
    }
    put_opt_str(
        &mut cred,
        "scope",
        tok.scope
            .as_deref()
            .or_else(|| opt_str_trimmed(flow, "scope")),
    );
    put_opt_str(&mut cred, "refresh_token", tok.refresh_token.as_deref());

    let mut existing_pools = crate::servers_crud::referenced_pools_in_settings(&s, None);
    for item in call
        .get("existing_pools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(p) = item.as_str().map(str::trim).filter(|p| !p.is_empty()) {
            existing_pools.insert(p.to_string());
        }
    }
    let (pool, updated_settings, oauth_meta) =
        apply_oauth_login_to_settings(&s, server_id, &existing_pools, &cred, cs_pool)
            .map_err(|e| err_input(&e))?;
    clear_server_session(server_id, server_url);

    Ok(jobj!(
        "status": "ok",
        "pool": pool,
        "credential": cred,
        "settings": updated_settings,
        "oauth_meta": oauth_meta,
    ))
}

#[inline(never)]
fn finish_refresh_failure(
    s: &Value,
    server_id: &str,
    pool: &str,
    key_id: &str,
    decision: RefreshDecision,
) -> Result<Value, PluginError> {
    match decision {
        RefreshDecision::RetryLater {
            retry_at,
            rate_limits,
            retry_unavailable,
            message,
        } => {
            host::keypool_report(
                pool,
                key_id,
                if retry_unavailable {
                    "transient-error"
                } else {
                    "rate-limited"
                },
                None,
            );
            let updated = apply_oauth_retry_to_settings(
                s,
                server_id,
                retry_at,
                rate_limits,
                retry_unavailable,
            )
            .map_err(|e| err_internal(&e))?;
            Ok(jobj!(
                "status": "retry_later",
                "retry_at": retry_at,
                "rate_limits": rate_limits,
                "retry_unavailable": retry_unavailable,
                "settings": updated,
                "message": message,
            ))
        }
        RefreshDecision::Dead(message) => mark_dead_reply(s, server_id, pool, key_id, &message),
        RefreshDecision::OtherError(message) => {
            host::keypool_report(pool, key_id, "transient-error", None);
            Err(err_internal(&message))
        }
    }
}

/// `ui-decl#invoke-action("mcp-oauth-refresh")`。
#[inline(never)]
pub fn handle_oauth_refresh(call: &Value) -> Result<Value, PluginError> {
    let server_id = req_str(call, "server_id")?;
    let now_unix_secs = call
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let stale_hash = opt_str_trimmed(call, "stale_access_hash");
    let s = effective_settings(call);

    let Some(srv) = find_server_record(&s, server_id) else {
        return Err(err_input(&cat3("未知 MCP 服务 `", server_id, "`")));
    };
    let Some(oauth_obj) = srv
        .get("oauth")
        .filter(|v| v.is_object() && opt_bool(v, "enabled"))
    else {
        return Err(err_input(&cat3("MCP 服务 `", server_id, "` 未启用 OAuth")));
    };
    if opt_bool(oauth_obj, "dead") {
        return Ok(
            jobj!("status": "dead", "settings": s, "message": "OAuth 授权已失效，请重新登录"),
        );
    }
    let Some(pool) = opt_str_trimmed(oauth_obj, "pool") else {
        return Ok(jobj!("status": "dead", "settings": s, "message": "尚未完成 OAuth 授权登录"));
    };

    let (key_id, raw_cred) = host::keypool_acquire(pool)?;
    let Some(mut cred) = parse_json_bytes(raw_cred.as_bytes()).filter(|v| v.is_object()) else {
        return mark_dead_reply(&s, server_id, pool, &key_id, "OAuth 凭据损坏，请重新登录");
    };
    let Some(cur_access) = opt_str_trimmed(&cred, "access_token") else {
        return mark_dead_reply(&s, server_id, pool, &key_id, "OAuth 凭据缺少 access_token");
    };
    if let Some(stale) = stale_hash
        && token_hash16(cur_access) != stale
    {
        host::keypool_report(pool, &key_id, "ok", None);
        return Ok(jobj!("status": "already_refreshed"));
    }
    if let Some(retry_at) = opt_u64_pos(oauth_obj, "retry_at")
        && retry_at > now_unix_secs
    {
        host::keypool_report(pool, &key_id, "ok", None);
        return Ok(jobj!(
            "status": "retry_later",
            "retry_at": retry_at,
            "rate_limits": opt_u64_pos(oauth_obj, "rate_limits").unwrap_or(1) as u32,
            "retry_unavailable": opt_bool(oauth_obj, "retry_unavailable"),
            "settings": s,
            "message": "令牌刷新冷却中，稍后自动重试",
        ));
    }

    let Some(refresh_token) = opt_str_trimmed(&cred, "refresh_token").map(str::to_string) else {
        return mark_dead_reply(
            &s,
            server_id,
            pool,
            &key_id,
            "缺少 refresh_token，请重新登录",
        );
    };
    let token_endpoint = opt_str_trimmed(&cred, "token_endpoint").unwrap_or_default();
    if !is_web_url(token_endpoint) {
        return mark_dead_reply(&s, server_id, pool, &key_id, "凭据缺少合法 token_endpoint");
    }
    let client_id = opt_str_trimmed(&cred, "client_id").unwrap_or_default();
    let auth_method = opt_str_trimmed(&cred, "auth_method").unwrap_or("none");
    let resource = opt_str_trimmed(&cred, "resource").unwrap_or_default();
    let effective_secret = if let Some(cs_pool) = opt_str_trimmed(oauth_obj, "client_secret_pool") {
        Some(acquire_pool_secret_ok(cs_pool)?)
    } else {
        opt_str_trimmed(&cred, "client_secret").map(str::to_string)
    };

    let mut params = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token.as_str()),
    ];
    if !resource.is_empty() {
        params.push(("resource", resource));
    }
    let prev_rl = opt_u64_pos(oauth_obj, "rate_limits").unwrap_or(0) as u32;
    let decision = match post_token_endpoint(
        token_endpoint,
        client_id,
        effective_secret.as_deref(),
        auth_method,
        &params,
        now_unix_secs,
    ) {
        TokenPostOutcome::Ok(tok) => {
            set_field(&mut cred, "access_token", Value::String(tok.access_token));
            put_opt_str(&mut cred, "refresh_token", tok.refresh_token.as_deref());
            set_field(&mut cred, "expires_at", Value::from(tok.expires_at));
            put_opt_str(&mut cred, "scope", tok.scope.as_deref());
            let updated = apply_oauth_refresh_to_settings(&s, server_id, &cred)
                .map_err(|e| err_internal(&e))?;
            if let Some(url) = opt_str_trimmed(&cred, "server_url") {
                clear_server_session(server_id, url);
            }
            host::keypool_report(pool, &key_id, "ok", None);
            return Ok(jobj!(
                "status": "ok",
                "pool": pool,
                "credential": cred,
                "settings": updated,
            ));
        }
        TokenPostOutcome::HostGrant(g) => {
            host::keypool_report(pool, &key_id, "ok", None);
            return Ok(g);
        }
        TokenPostOutcome::HttpErr(err) => classify_refresh_failure(&err, prev_rl, now_unix_secs),
        TokenPostOutcome::Transport(e) => {
            classify_refresh_transport_failure(prev_rl, now_unix_secs, &e.message)
        }
    };
    finish_refresh_failure(&s, server_id, pool, &key_id, decision)
}

/// `ui-decl#invoke-action("mcp-oauth-prepare-logout")`（清理内存会话缓存并委托纯逻辑）。
#[inline(never)]
pub fn handle_oauth_prepare_logout(call: &Value) -> Result<Value, PluginError> {
    let s = effective_settings(call);
    let mut effective_call = call.clone();
    if !effective_call.get("settings").is_some_and(Value::is_object) {
        set_field(&mut effective_call, "settings", s.clone());
    }
    if let Some(sid) = opt_str_trimmed(&effective_call, "server_id")
        .or_else(|| opt_str_trimmed(&effective_call, "id"))
        && let Some(srv) = find_server_record(&s, sid)
        && let Some(url) = opt_str_trimmed(srv, "url")
    {
        clear_server_session(sid, url);
    }
    prepare_logout_action(&effective_call).map_err(|e| err_input(&e))
}
