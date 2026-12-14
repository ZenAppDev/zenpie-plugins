//! `mcp-hub` 真实 `wasmi` OAuth 2.1 端到端测试（RFC 9728 / RFC 8414 / DCR / 静态 OAuth App /
//! 跨主机显式授权 `needs_host_grant` / Bearer 注入 / 401 刷新信号 / 退避与失效 / 零明文存储）。

use serde_json::{Value, json};
use zenpie_plugins_kit::sha256_hex_prefix;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

async fn invoke(fx: &Fixture, call: Value) -> Value {
    fx.call("ui-decl", "invoke-action", json!({"call": call}))
        .await
        .expect("invoke-action should succeed")
}

#[tokio::test]
async fn oauth_dcr_full_lifecycle_host_grant_bearer_401_refresh_logout_and_zero_plaintext() {
    let initial_settings = json!({
        "servers": [{
            "id": "notion",
            "label": "Notion",
            "url": "https://mcp.notion.com/mcp",
            "oauth": {"enabled": true}
        }],
        "assignments": [{
            "id": "notion",
            "enabled": true,
            "targets": {"mode": "global"},
            "load_mode": "static"
        }]
    });

    // 1. Only mcp.notion.com is granted -> hitting external AS auth.notion.com yields needs_host_grant
    let fx = Fixture::with_settings(&[], initial_settings.clone());
    fx.grant_hosts(&["mcp.notion.com"]);
    fx.http.push(
        Reply::json(401, &json!({"error": "unauthorized"})).with_header(
            "WWW-Authenticate",
            r#"Bearer resource_metadata="https://mcp.notion.com/.well-known/oauth-protected-resource", scope="read""#,
        ),
    );
    fx.http.push(Reply::json(
        200,
        &json!({
            "resource": "https://mcp.notion.com/mcp",
            "authorization_servers": ["https://auth.notion.com"]
        }),
    ));
    let grant_needed = invoke(
        &fx,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "notion",
            "redirect_uri": "http://127.0.0.1:43123/callback",
            "now_unix_secs": 1_700_000_000u64,
        }),
    )
    .await;
    assert_eq!(grant_needed["status"], "needs_host_grant");
    assert_eq!(grant_needed["hosts"], json!(["auth.notion.com"]));
    assert_eq!(grant_needed["stage"], "authorization_server_metadata");

    // 2. Grant external AS host -> discovery + DCR succeeds -> host_pkce + pending_client returned
    fx.grant_hosts(&["mcp.notion.com", "auth.notion.com"]);
    fx.http.push(
        Reply::json(401, &json!({"error": "unauthorized"})).with_header(
            "WWW-Authenticate",
            r#"Bearer resource_metadata="https://mcp.notion.com/.well-known/oauth-protected-resource", scope="read""#,
        ),
    );
    fx.http.push(Reply::json(
        200,
        &json!({
            "resource": "https://mcp.notion.com/mcp",
            "authorization_servers": ["https://auth.notion.com"]
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "issuer": "https://auth.notion.com",
            "authorization_endpoint": "https://auth.notion.com/oauth/authorize",
            "token_endpoint": "https://auth.notion.com/oauth/token",
            "registration_endpoint": "https://auth.notion.com/oauth/register",
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
            "scopes_supported": ["read", "offline_access"]
        }),
    ));
    fx.http.push(Reply::json(
        201,
        &json!({
            "client_id": "dcr-zenpie-1",
            "token_endpoint_auth_method": "none"
        }),
    ));

    let ready = invoke(
        &fx,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "notion",
            "redirect_uri": "http://127.0.0.1:43123/callback",
            "now_unix_secs": 1_700_000_000u64,
        }),
    )
    .await;
    assert_eq!(ready["status"], "ready");
    let auth_url = ready["host_pkce"]["authorization_url"]
        .as_str()
        .expect("authorization_url");
    assert!(auth_url.starts_with("https://auth.notion.com/oauth/authorize?"));
    assert!(auth_url.contains("client_id=dcr-zenpie-1"));
    assert!(auth_url.contains("scope=read%20offline_access"));
    assert!(!auth_url.contains("state="));
    assert!(!auth_url.contains("redirect_uri="));
    assert_eq!(
        ready["host_pkce"]["redirect_uri"],
        "http://127.0.0.1:43123/callback"
    );
    assert_eq!(ready["callback_paths"], json!(["/callback"]));
    assert_eq!(ready["pending_client"]["client_id"], "dcr-zenpie-1");
    assert_eq!(ready["pending_client"]["static_client"], false);

    // 3. Exchange authorization code for tokens -> returns encrypted-ready credential + settings
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": "at-initial-secret",
            "refresh_token": "rt-initial-secret",
            "expires_in": 3600,
            "scope": "read offline_access"
        }),
    ));
    let exchanged = invoke(
        &fx,
        json!({
            "action": "mcp-oauth-exchange",
            "server_id": "notion",
            "flow": ready["pending_client"],
            "callback_url": "http://127.0.0.1:43123/callback?code=auth-code-1&state=st-42",
            "expected_state": "st-42",
            "code_verifier": "pkce-verifier-xyz",
            "redirect_uri": "http://127.0.0.1:43123/callback",
            "now_unix_secs": 1_700_000_010u64,
            "settings": initial_settings,
            "existing_pools": []
        }),
    )
    .await;
    assert_eq!(exchanged["status"], "ok");
    assert_eq!(exchanged["pool"], "mcp-notion-oauth");
    assert_eq!(exchanged["credential"]["auth_type"], "mcp_oauth");
    assert_eq!(exchanged["credential"]["access_token"], "at-initial-secret");
    assert_eq!(
        exchanged["credential"]["refresh_token"],
        "rt-initial-secret"
    );
    assert_eq!(exchanged["credential"]["expires_at"], 1_700_003_610u64);
    assert_eq!(exchanged["oauth_meta"]["has_refresh_token"], true);
    assert!(
        fx.storage.is_empty(),
        "OAuth 令牌绝不得落盘到插件明文 DirStorage"
    );

    // 4. Runtime Bearer injection + 401 auth-expired signal + session cache eviction
    let cred_str = serde_json::to_string(&exchanged["credential"]).expect("cred json");
    let authed_settings = exchanged["settings"].clone();
    let fx_rt = Fixture::with_settings(
        &[("mcp-notion-oauth", cred_str.as_str())],
        authed_settings.clone(),
    );
    fx_rt.grant_hosts(&["mcp.notion.com", "auth.notion.com"]);
    fx_rt.http.push(
        Reply::json(200, &json!({"jsonrpc": "2.0", "id": 0, "result": {}}))
            .with_header("mcp-session-id", "sess-oauth-1"),
    );
    fx_rt.http.push(Reply::ok(Vec::new()));
    fx_rt.http.push(Reply::json(
        200,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {"tools": [{"name": "search_pages", "description": "Search Notion"}]}
        }),
    ));
    let tested = invoke(
        &fx_rt,
        json!({"action": "test-server", "server_id": "notion"}),
    )
    .await;
    assert_eq!(tested["tool_count"], 1);
    let sent = fx_rt.http.sent();
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer at-initial-secret")
    );
    assert_eq!(fx_rt.storage.len(), 1, "仅易失 mem.mcp.sess.* 会话键可存在");

    // 5. Next call hits HTTP 401 -> clears volatile session & returns auth-expired with hash16
    fx_rt
        .http
        .push(Reply::json(401, &json!({"error": "invalid_token"})));
    let call_err = fx_rt
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {},
                "tool-id": "notion::search_pages",
                "args": {"query": "roadmap"}
            }),
        )
        .await
        .expect_err("401 with refresh_token must signal auth-expired");
    assert_eq!(call_err.code.as_wit(), "auth-expired");
    let expected_hash16: String = sha256_hex_prefix("at-initial-secret")
        .chars()
        .take(16)
        .collect();
    assert_eq!(
        call_err.message,
        format!("mcp_oauth_401:notion:{expected_hash16}")
    );
    assert!(
        fx_rt.storage.is_empty(),
        "遇到 401 后必须清除易失 mcp-session-id 缓存"
    );

    // 6. Single-flight stale hash guard -> already_refreshed without HTTP
    let already = invoke(
        &fx_rt,
        json!({
            "action": "mcp-oauth-refresh",
            "server_id": "notion",
            "now_unix_secs": 1_700_004_000u64,
            "settings": authed_settings,
            "stale_access_hash": "0000000000000000"
        }),
    )
    .await;
    assert_eq!(already["status"], "already_refreshed");

    // 7. Refresh with matching stale hash rotates access_token & refresh_token
    fx_rt.http.push(Reply::json(
        200,
        &json!({
            "access_token": "at-rotated-secret",
            "refresh_token": "rt-rotated-secret",
            "expires_in": 7200
        }),
    ));
    let refreshed = invoke(
        &fx_rt,
        json!({
            "action": "mcp-oauth-refresh",
            "server_id": "notion",
            "now_unix_secs": 1_700_004_000u64,
            "settings": authed_settings,
            "stale_access_hash": expected_hash16
        }),
    )
    .await;
    assert_eq!(refreshed["status"], "ok");
    assert_eq!(refreshed["pool"], "mcp-notion-oauth");
    assert_eq!(refreshed["credential"]["access_token"], "at-rotated-secret");
    assert_eq!(
        refreshed["credential"]["refresh_token"],
        "rt-rotated-secret"
    );
    assert_eq!(refreshed["credential"]["expires_at"], 1_700_011_200u64);
    assert!(fx_rt.storage.is_empty());

    // 8. Logout clears runtime fields and returns orphan token pool
    let logged_out = invoke(
        &fx_rt,
        json!({
            "action": "mcp-oauth-prepare-logout",
            "server_id": "notion",
            "settings": refreshed["settings"]
        }),
    )
    .await;
    assert_eq!(logged_out["ok"], true);
    assert_eq!(logged_out["orphan_pools"], json!(["mcp-notion-oauth"]));
    assert_eq!(
        logged_out["settings"]["servers"][0]["oauth"]["enabled"],
        true
    );
    assert!(
        logged_out["settings"]["servers"][0]["oauth"]
            .get("pool")
            .is_none()
    );
}

#[tokio::test]
async fn oauth_static_app_github_form_and_error_classifications_in_wasm() {
    // 1. Static OAuth App without DCR + GitHub form-urlencoded token response
    let gh_settings = json!({
        "servers": [{
            "id": "gh",
            "label": "GitHub",
            "url": "https://api.githubcopilot.com/mcp",
            "oauth": {
                "enabled": true,
                "client_id": "gh-client-1",
                "client_secret_pool": "mcp-gh-oauth-client",
                "callback_port": 48123
            }
        }],
        "assignments": []
    });
    let fx = Fixture::with_settings(
        &[("mcp-gh-oauth-client", "gh-secret-value")],
        gh_settings.clone(),
    );
    fx.grant_hosts(&["api.githubcopilot.com", "github.com"]);
    fx.http
        .push(Reply::json(401, &json!({"error": "unauthorized"})));
    fx.http.push(Reply::json(
        200,
        &json!({
            "resource": "https://api.githubcopilot.com/mcp",
            "authorization_servers": ["https://github.com"]
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "issuer": "https://github.com",
            "authorization_endpoint": "https://github.com/login/oauth/authorize",
            "token_endpoint": "https://github.com/login/oauth/access_token",
            "token_endpoint_auth_methods_supported": ["client_secret_post"]
        }),
    ));
    let ready = invoke(
        &fx,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "gh",
            "redirect_uri": "http://localhost:48123/callback",
            "now_unix_secs": 1_700_000_000u64,
        }),
    )
    .await;
    assert_eq!(ready["status"], "ready");
    assert_eq!(ready["pending_client"]["static_client"], true);
    assert_eq!(
        ready["pending_client"]["client_secret_pool"],
        "mcp-gh-oauth-client"
    );
    assert!(
        ready["pending_client"].get("client_secret").is_none(),
        "静态 client_secret 绝不得在 authorize 响应中以明文回传"
    );

    fx.http.push(Reply::raw(
        200,
        &[b"access_token=gho_tok_123&scope=repo&token_type=bearer"],
    ));
    let exchanged = invoke(
        &fx,
        json!({
            "action": "mcp-oauth-exchange",
            "server_id": "gh",
            "flow": ready["pending_client"],
            "callback_url": "http://localhost:48123/callback?code=gh-code&state=st-gh",
            "expected_state": "st-gh",
            "code_verifier": "ver-gh",
            "redirect_uri": "http://localhost:48123/callback",
            "now_unix_secs": 1_700_000_100u64,
            "settings": gh_settings,
            "existing_pools": ["mcp-gh-oauth-client"]
        }),
    )
    .await;
    assert_eq!(exchanged["status"], "ok");
    assert_eq!(exchanged["credential"]["access_token"], "gho_tok_123");
    assert!(
        exchanged["credential"].get("client_secret").is_none(),
        "静态 App 密钥留在 client_secret_pool，不在 token 池重复保存"
    );
    let token_sent = fx.http.sent().pop().expect("token post");
    let body_text = String::from_utf8(token_sent.body).unwrap();
    assert!(body_text.contains("client_secret=gh-secret-value"));

    // 2. Structured discovery error kinds: no_sign_in, firewall_blocked, no_registration, client_refused, unsupported_pkce
    let err_settings = json!({
        "servers": [{
            "id": "demo",
            "label": "Demo",
            "url": "https://mcp.demo.test/mcp",
            "oauth": {"enabled": true}
        }],
        "assignments": []
    });
    let fx_err = Fixture::with_settings(&[], err_settings);
    fx_err.grant_hosts(&["mcp.demo.test", "auth.demo.test"]);

    // 2a. no_sign_in (200 + PRM 404)
    fx_err.http.push(Reply::json(
        200,
        &json!({"jsonrpc": "2.0", "id": 0, "result": {}}),
    ));
    fx_err.http.push(Reply::raw(404, &[b"not found"]));
    fx_err.http.push(Reply::raw(404, &[b"not found"]));
    let no_sign_in = invoke(
        &fx_err,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "demo",
            "redirect_uri": "http://127.0.0.1:40001/callback",
        }),
    )
    .await;
    assert_eq!(no_sign_in["status"], "error");
    assert_eq!(no_sign_in["error_kind"], "no_sign_in");

    // 2b. firewall_blocked (403 Cloudflare HTML + PRM/AS 404)
    fx_err.http.push(
        Reply::raw(403, &[b"<html>Just a moment...</html>"])
            .with_header("content-type", "text/html")
            .with_header("cf-mitigated", "challenge"),
    );
    for _ in 0..4 {
        fx_err.http.push(Reply::raw(404, &[b"not found"]));
    }
    let waf = invoke(
        &fx_err,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "demo",
            "redirect_uri": "http://127.0.0.1:40001/callback",
        }),
    )
    .await;
    assert_eq!(waf["status"], "error");
    assert_eq!(waf["error_kind"], "firewall_blocked");

    // 2c. no_registration (AS has no registration_endpoint)
    fx_err
        .http
        .push(Reply::json(401, &json!({"error": "unauthorized"})));
    fx_err.http.push(Reply::json(
        200,
        &json!({"authorization_servers": ["https://auth.demo.test"]}),
    ));
    fx_err.http.push(Reply::json(
        200,
        &json!({
            "issuer": "https://auth.demo.test",
            "authorization_endpoint": "https://auth.demo.test/authorize",
            "token_endpoint": "https://auth.demo.test/token"
        }),
    ));
    let no_reg = invoke(
        &fx_err,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "demo",
            "redirect_uri": "http://127.0.0.1:40001/callback",
        }),
    )
    .await;
    assert_eq!(no_reg["status"], "error");
    assert_eq!(no_reg["error_kind"], "no_registration");

    // 2d. client_refused (Figma-style DCR 403)
    fx_err
        .http
        .push(Reply::json(401, &json!({"error": "unauthorized"})));
    fx_err.http.push(Reply::json(
        200,
        &json!({"authorization_servers": ["https://auth.demo.test"]}),
    ));
    fx_err.http.push(Reply::json(
        200,
        &json!({
            "issuer": "https://auth.demo.test",
            "authorization_endpoint": "https://auth.demo.test/authorize",
            "token_endpoint": "https://auth.demo.test/token",
            "registration_endpoint": "https://auth.demo.test/register"
        }),
    ));
    fx_err
        .http
        .push(Reply::json(403, &json!({"error": "forbidden"})));
    let refused = invoke(
        &fx_err,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "demo",
            "redirect_uri": "http://127.0.0.1:40001/callback",
        }),
    )
    .await;
    assert_eq!(refused["status"], "error");
    assert_eq!(refused["error_kind"], "client_refused");

    // 2e. unsupported_pkce (plain only)
    fx_err
        .http
        .push(Reply::json(401, &json!({"error": "unauthorized"})));
    fx_err.http.push(Reply::json(
        200,
        &json!({"authorization_servers": ["https://auth.demo.test"]}),
    ));
    fx_err.http.push(Reply::json(
        200,
        &json!({
            "issuer": "https://auth.demo.test",
            "authorization_endpoint": "https://auth.demo.test/authorize",
            "token_endpoint": "https://auth.demo.test/token",
            "code_challenge_methods_supported": ["plain"]
        }),
    ));
    let no_pkce = invoke(
        &fx_err,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "demo",
            "redirect_uri": "http://127.0.0.1:40001/callback",
        }),
    )
    .await;
    assert_eq!(no_pkce["status"], "error");
    assert_eq!(no_pkce["error_kind"], "unsupported_pkce");
}

#[tokio::test]
async fn oauth_refresh_retry_later_dead_and_unauthenticated_rpc_paths() {
    let cred = json!({
        "auth_type": "mcp_oauth",
        "server_url": "https://mcp.demo.test/mcp",
        "resource": "https://mcp.demo.test/mcp",
        "issuer": "https://auth.demo.test",
        "token_endpoint": "https://auth.demo.test/token",
        "client_id": "cid-1",
        "auth_method": "none",
        "access_token": "at-1",
        "refresh_token": "rt-1",
        "expires_at": 1_700_000_100u64,
        "signed_in_at": 1_700_000_000u64
    });
    let cred_str = serde_json::to_string(&cred).unwrap();
    let settings = json!({
        "servers": [
            {
                "id": "demo",
                "url": "https://mcp.demo.test/mcp",
                "oauth": {
                    "enabled": true,
                    "pool": "mcp-demo-oauth",
                    "has_refresh_token": true,
                    "dead": false
                }
            },
            {
                "id": "unsigned",
                "url": "https://mcp.demo.test/unsigned",
                "oauth": {"enabled": true}
            },
            {
                "id": "no-rt",
                "url": "https://mcp.demo.test/nort",
                "oauth": {
                    "enabled": true,
                    "pool": "mcp-nort-oauth",
                    "has_refresh_token": false,
                    "dead": false
                }
            }
        ],
        "assignments": []
    });
    let no_rt_cred = serde_json::to_string(&json!({
        "auth_type": "mcp_oauth",
        "server_url": "https://mcp.demo.test/nort",
        "token_endpoint": "https://auth.demo.test/token",
        "client_id": "cid-2",
        "auth_method": "none",
        "access_token": "at-nort"
    }))
    .unwrap();
    let fx = Fixture::with_settings(
        &[
            ("mcp-demo-oauth", cred_str.as_str()),
            ("mcp-nort-oauth", no_rt_cred.as_str()),
        ],
        settings.clone(),
    );
    fx.grant_hosts(&["mcp.demo.test", "auth.demo.test"]);

    // 1. Unsigned OAuth server fails fast with needs-reauth (no outbound HTTP)
    let unsigned_err = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {"action": "test-server", "server_id": "unsigned"}}),
        )
        .await
        .expect_err("unsigned oauth server must require reauth");
    assert_eq!(unsigned_err.code.as_wit(), "needs-reauth");
    assert!(fx.http.sent().is_empty());

    // 2. Server without refresh_token hitting 401 returns needs-reauth directly
    fx.http
        .push(Reply::json(401, &json!({"error": "invalid_token"})));
    let nort_err = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {"action": "test-server", "server_id": "no-rt"}}),
        )
        .await
        .expect_err("no refresh_token 401 must return needs-reauth");
    assert_eq!(nort_err.code.as_wit(), "needs-reauth");

    // 3. 429 Retry-After -> retry_later
    fx.http
        .push(Reply::json(429, &json!({"error": "rate_limit"})).with_header("Retry-After", "90"));
    let rl = invoke(
        &fx,
        json!({
            "action": "mcp-oauth-refresh",
            "server_id": "demo",
            "now_unix_secs": 1_700_000_500u64,
            "settings": settings
        }),
    )
    .await;
    assert_eq!(rl["status"], "retry_later");
    assert_eq!(rl["retry_at"], 1_700_000_590u64);
    assert_eq!(rl["rate_limits"], 1);
    assert_eq!(rl["retry_unavailable"], false);

    // 4. invalid_grant -> dead
    fx.http.push(Reply::json(
        400,
        &json!({"error": "invalid_grant", "error_description": "refresh token expired"}),
    ));
    let dead = invoke(
        &fx,
        json!({
            "action": "mcp-oauth-refresh",
            "server_id": "demo",
            "now_unix_secs": 1_700_000_700u64,
            "settings": settings
        }),
    )
    .await;
    assert_eq!(dead["status"], "dead");
    assert_eq!(dead["settings"]["servers"][0]["oauth"]["dead"], true);
}

#[tokio::test]
async fn oauth_exchange_rejects_url_mismatch_and_redirect_limit_errors() {
    // 1. Exchange rejects mismatched flow.server_url vs current server URL before any HTTP call
    let changed_settings = json!({
        "servers": [{
            "id": "demo",
            "url": "https://mcp.new.test/mcp",
            "oauth": {"enabled": true}
        }],
        "assignments": []
    });
    let fx = Fixture::with_settings(&[], changed_settings.clone());
    fx.grant_hosts(&["mcp.new.test", "auth.old.test"]);

    let mismatch = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-oauth-exchange",
                    "server_id": "demo",
                    "flow": {
                        "server_id": "demo",
                        "server_url": "https://mcp.old.test/mcp",
                        "resource": "https://mcp.old.test/mcp",
                        "issuer": "https://auth.old.test",
                        "token_endpoint": "https://auth.old.test/token",
                        "client_id": "cid-1",
                        "static_client": false,
                        "auth_method": "none"
                    },
                    "callback_url": "http://127.0.0.1:41000/callback?code=c1&state=s1",
                    "expected_state": "s1",
                    "code_verifier": "verifier-1",
                    "redirect_uri": "http://127.0.0.1:41000/callback",
                    "now_unix_secs": 1_700_000_000u64,
                    "settings": changed_settings,
                    "existing_pools": []
                }
            }),
        )
        .await
        .expect_err("exchange must fail when server URL changed mid-flow");
    assert_eq!(mismatch.code.as_wit(), "state-mismatch");
    assert!(
        fx.http.sent().is_empty(),
        "URL 不一致时绝不得向旧 token_endpoint 发请求"
    );

    // 2. 4 consecutive redirects exceed MAX_OAUTH_REDIRECTS (3) and surface an explicit error
    let redir_settings = json!({
        "servers": [{
            "id": "redir",
            "url": "https://mcp.redir.test/mcp",
            "oauth": {"enabled": true}
        }],
        "assignments": []
    });
    let fx_redir = Fixture::with_settings(&[], redir_settings);
    fx_redir.grant_hosts(&["mcp.redir.test", "auth.redir.test"]);
    fx_redir.http.push(
        Reply::json(401, &json!({"error": "unauthorized"})).with_header(
            "WWW-Authenticate",
            r#"Bearer resource_metadata="https://mcp.redir.test/.well-known/oauth-protected-resource""#,
        ),
    );
    fx_redir.http.push(Reply::json(
        200,
        &json!({
            "resource": "https://mcp.redir.test/mcp",
            "authorization_servers": ["https://auth.redir.test"]
        }),
    ));
    fx_redir.http.push(Reply::json(
        200,
        &json!({
            "issuer": "https://auth.redir.test",
            "authorization_endpoint": "https://auth.redir.test/authorize",
            "token_endpoint": "https://auth.redir.test/token",
            "registration_endpoint": "https://auth.redir.test/register",
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"]
        }),
    ));
    for hop in 1..=4 {
        let loc = format!("https://auth.redir.test/register?hop={hop}");
        fx_redir
            .http
            .push(Reply::json(302, &json!({})).with_header("Location", &loc));
    }

    let too_many = invoke(
        &fx_redir,
        json!({
            "action": "mcp-oauth-authorize",
            "server_id": "redir",
            "redirect_uri": "http://127.0.0.1:41001/callback",
        }),
    )
    .await;
    assert_eq!(too_many["status"], "error");
    assert_eq!(too_many["error_kind"], "discovery_failed");
    assert!(
        too_many["message"]
            .as_str()
            .is_some_and(|m| m.contains("OAuth 重定向次数过多")),
        "expected redirect limit error message, got: {too_many}"
    );
    assert_eq!(
        fx_redir.http.sent().len(),
        7,
        "1 probe + 1 PRM + 1 AS + 4 redirect hops"
    );
}
