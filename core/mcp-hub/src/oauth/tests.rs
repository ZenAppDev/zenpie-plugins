//! `oauth` 纯 Rust 单元测试（发现、DCR、PKCE、回调校验、令牌解析、退避与登出）。

use serde_json::json;
use zenpie_plugins_kit::header;

use super::*;

#[test]
fn www_authenticate_parses_multi_headers_quoted_and_unquoted() {
    let headers = vec![
        r#"Basic realm="ignored""#.to_string(),
        r#"Bearer realm="mcp", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/v1", scope="read write""#.to_string(),
    ];
    let (meta, scope) = parse_www_authenticate_bearer(&headers);
    assert_eq!(
        meta.as_deref(),
        Some("https://mcp.example.com/.well-known/oauth-protected-resource/v1")
    );
    assert_eq!(scope.as_deref(), Some("read write"));

    let combined = vec![
        r#"Basic realm="x", Bearer resource_metadata=https://auth.example.com/prm, scope="a \"b\" c""#.to_string(),
    ];
    let (meta2, scope2) = parse_www_authenticate_bearer(&combined);
    assert_eq!(meta2.as_deref(), Some("https://auth.example.com/prm"));
    assert_eq!(scope2.as_deref(), Some(r#"a "b" c"#));

    let fake = vec![r#"BearerPlus resource_metadata="https://evil.test""#.to_string()];
    assert_eq!(parse_www_authenticate_bearer(&fake), (None, None));
}

#[test]
fn firewall_403_detects_html_and_cloudflare_but_not_json() {
    assert!(is_firewall_403(403, Some("text/html; charset=utf-8"), None));
    assert!(is_firewall_403(
        403,
        Some("application/json"),
        Some("challenge")
    ));
    assert!(!is_firewall_403(403, Some("application/json"), None));
    assert!(!is_firewall_403(401, Some("text/html"), Some("challenge")));
}

#[test]
fn prm_and_as_candidate_urls_cover_path_and_root_variants() {
    let prm = prm_candidate_urls(
        "https://mcp.example.com/v1/mcp/",
        Some("https://meta.example.com/custom-prm"),
    )
    .expect("prm");
    assert_eq!(
        prm,
        vec![
            "https://meta.example.com/custom-prm",
            "https://mcp.example.com/.well-known/oauth-protected-resource/v1/mcp",
            "https://mcp.example.com/.well-known/oauth-protected-resource",
        ]
    );

    let as_path = as_metadata_candidate_urls("https://auth.example.com/realms/team/").expect("as");
    assert_eq!(
        as_path,
        vec![
            "https://auth.example.com/.well-known/oauth-authorization-server/realms/team",
            "https://auth.example.com/.well-known/openid-configuration/realms/team",
            "https://auth.example.com/realms/team/.well-known/openid-configuration",
            "https://auth.example.com/realms/team/.well-known/oauth-authorization-server",
        ]
    );

    let as_root = as_metadata_candidate_urls("https://auth.example.com").expect("as root");
    assert_eq!(
        as_root,
        vec![
            "https://auth.example.com/.well-known/oauth-authorization-server",
            "https://auth.example.com/.well-known/openid-configuration",
        ]
    );
}

#[test]
fn as_metadata_rejects_missing_s256_and_non_web_urls() {
    let no_s256 = json!({
        "issuer": "https://auth.example.com",
        "authorization_endpoint": "https://auth.example.com/authorize",
        "token_endpoint": "https://auth.example.com/token",
        "code_challenge_methods_supported": ["plain"]
    });
    let err = parse_as_metadata(
        &no_s256,
        "https://auth.example.com",
        "https://mcp.example.com",
    )
    .unwrap_err();
    assert_eq!(err.0, OAuthErrorKind::UnsupportedPkce);

    let file_scheme = json!({
        "issuer": "https://auth.example.com",
        "authorization_endpoint": "file:///C:/Windows/System32/calc.exe",
        "token_endpoint": "https://auth.example.com/token"
    });
    let err2 = parse_as_metadata(
        &file_scheme,
        "https://auth.example.com",
        "https://mcp.example.com",
    )
    .unwrap_err();
    assert_eq!(err2.0, OAuthErrorKind::DiscoveryFailed);

    assert!(!is_web_url("javascript:alert(1)"));
    assert!(!is_web_url("smb://evil/share"));
    assert!(!is_web_url("https://user:pass@auth.example.com/authorize"));
    assert!(!is_web_url("http://169.254.169.254/latest/meta-data"));
    assert!(is_web_url("https://auth.example.com/authorize"));
    assert!(is_web_url("http://127.0.0.1:8080/authorize"));
}

#[test]
fn offline_scope_and_google_authorize_url_template() {
    assert_eq!(
        with_offline_scope("openid", true, false),
        "openid offline_access"
    );
    assert_eq!(
        with_offline_scope("openid offline_access", true, false),
        "openid offline_access"
    );
    assert_eq!(with_offline_scope("", true, false), "");
    assert_eq!(with_offline_scope("", true, true), "offline_access");
    assert_eq!(with_offline_scope("openid", false, true), "openid");

    let meta = OAuthMeta {
        resource: "https://calendarmcp.googleapis.com/mcp/v1".into(),
        issuer: "https://accounts.google.com".into(),
        authorize_url: "https://accounts.google.com/o/oauth2/v2/auth?hd=corp.test&prompt=none+select_account&state=old".into(),
        token_url: "https://oauth2.googleapis.com/token".into(),
        register_url: None,
        scope: "openid email".into(),
        auth_methods: vec!["client_secret_post".into()],
        offline_supported: false,
    };
    let url = build_authorize_url_template(&meta, "cid-123").expect("google url");
    assert!(url.starts_with("https://accounts.google.com/o/oauth2/v2/auth?"));
    assert!(url.contains("hd=corp.test"));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("client_id=cid-123"));
    assert!(url.contains("access_type=offline"));
    assert!(url.contains("prompt=select_account%20consent"));
    assert!(!url.contains("state="), "host_pkce appends state later");
    assert!(
        !url.contains("redirect_uri="),
        "host_pkce appends redirect_uri later"
    );
    assert!(!url.contains("code_challenge="));
}

#[test]
fn dcr_negotiation_and_response_handling() {
    assert_eq!(negotiate_dcr_auth_method(&[]).unwrap(), "none");
    assert_eq!(
        negotiate_dcr_auth_method(&["private_key_jwt".into(), "client_secret_basic".into()])
            .unwrap(),
        "client_secret_basic"
    );
    assert_eq!(
        negotiate_dcr_auth_method(&["client_secret_basic".into(), "client_secret_post".into()])
            .unwrap(),
        "client_secret_post"
    );
    assert!(negotiate_dcr_auth_method(&["private_key_jwt".into()]).is_err());

    assert_eq!(negotiate_static_app_method(&[], false), "none");
    assert_eq!(
        negotiate_static_app_method(&["client_secret_basic".into()], true),
        "client_secret_basic"
    );
    assert_eq!(
        negotiate_static_app_method(
            &["client_secret_basic".into(), "client_secret_post".into()],
            true
        ),
        "client_secret_post"
    );

    let refused = interpret_dcr_response(403, br#"{"error":"forbidden"}"#, "none").unwrap_err();
    assert_eq!(refused.0, OAuthErrorKind::ClientRefused);

    let (cid, sec, method) = interpret_dcr_response(
        201,
        br#"{"client_id":"dcr-1","client_secret":"sec-1","token_endpoint_auth_method":"none"}"#,
        "none",
    )
    .expect("dcr ok");
    assert_eq!(cid, "dcr-1");
    assert_eq!(sec.as_deref(), Some("sec-1"));
    assert_eq!(
        method, "client_secret_post",
        "secret issued upgrades none -> post"
    );
}

#[test]
fn callback_validation_and_token_request_basic_auth() {
    let code = parse_oauth_callback(
        "http://127.0.0.1:43210/callback?code=abc%2B123&state=st-9",
        "st-9",
    )
    .expect("valid callback");
    assert_eq!(code, "abc+123");

    let mismatch = parse_oauth_callback(
        "http://127.0.0.1:43210/callback?code=abc&state=wrong",
        "st-9",
    )
    .unwrap_err();
    assert_eq!(mismatch.code, "state-mismatch");

    let missing_state =
        parse_oauth_callback("http://127.0.0.1:43210/callback?code=abc", "st-9").unwrap_err();
    assert_eq!(missing_state.code, "state-mismatch");

    let denied = parse_oauth_callback(
        "http://127.0.0.1:43210/callback?error=access_denied&error_description=user+cancelled",
        "st-9",
    )
    .unwrap_err();
    assert_eq!(denied.code, "needs-reauth");
    assert!(denied.message.contains("access_denied"));

    let (hdrs, body) = build_token_request(
        "id:with/special",
        Some("sec+ret=1"),
        "client_secret_basic",
        &[("grant_type", "refresh_token"), ("refresh_token", "rt-1")],
    );
    assert!(!body.contains("client_id="));
    assert!(!body.contains("client_secret="));
    let auth_hdr = zenpie_plugins_kit::header_value(&Value::Array(hdrs), "authorization")
        .expect("basic header");
    assert!(auth_hdr.starts_with("Basic "));
    let decoded =
        String::from_utf8(b64_decode(auth_hdr.strip_prefix("Basic ").unwrap()).expect("b64"))
            .unwrap();
    assert_eq!(decoded, "id%3Awith%2Fspecial:sec%2Bret%3D1");
}

#[test]
fn token_response_supports_json_github_200_error_form_and_retry_after() {
    let ok = parse_token_response(
        200,
        &Value::Array(vec![]),
        br#"{"access_token":"at-1","refresh_token":"rt-1","expires_in":3600,"scope":"mcp"}"#,
        1_700_000_000,
    )
    .expect("json token");
    assert_eq!(ok.access_token, "at-1");
    assert_eq!(ok.refresh_token.as_deref(), Some("rt-1"));
    assert_eq!(ok.expires_at, 1_700_003_600);

    let gh_200_err = parse_token_response(
        200,
        &Value::Array(vec![]),
        br#"{"error":"bad_refresh_token","error_description":"token revoked"}"#,
        1_700_000_000,
    )
    .unwrap_err();
    assert_eq!(gh_200_err.code, "bad_refresh_token");
    assert!(matches!(
        classify_refresh_failure(&gh_200_err, 0, 1_700_000_000),
        RefreshDecision::Dead(_)
    ));

    let gh_form = parse_token_response(
        200,
        &Value::Array(vec![]),
        b"access_token=gho_xyz&scope=repo+read%3Aorg&token_type=bearer&expires_in=28800",
        1_700_000_000,
    )
    .expect("form token");
    assert_eq!(gh_form.access_token, "gho_xyz");
    assert_eq!(gh_form.scope.as_deref(), Some("repo read:org"));
    assert_eq!(gh_form.expires_at, 1_700_028_800);

    let rl_headers = Value::Array(vec![header("Retry-After", "120")]);
    let rl_err =
        parse_token_response(429, &rl_headers, br#"{"error":"rate_limit"}"#, 1000).unwrap_err();
    assert_eq!(rl_err.retry_after_secs, Some(120));
    match classify_refresh_failure(&rl_err, 2, 1000) {
        RefreshDecision::RetryLater {
            retry_at,
            rate_limits,
            retry_unavailable,
            ..
        } => {
            assert_eq!(retry_at, 1120);
            assert_eq!(rate_limits, 3);
            assert!(!retry_unavailable);
        }
        other => panic!("expected RetryLater, got {other:?}"),
    }

    // HTTP-date Retry-After + 24h cap
    let base_now = 784_111_700u64; // 1994-11-06 08:48:20 UTC
    assert_eq!(
        parse_retry_after_secs("Sun, 06 Nov 1994 08:49:37 GMT", base_now),
        Some(77)
    );
    assert_eq!(
        parse_retry_after_secs("Sunday, 06-Nov-94 08:49:37 GMT", base_now),
        Some(77)
    );
    assert_eq!(
        parse_retry_after_secs("Sun Nov  6 08:49:37 1994", base_now),
        Some(77)
    );
    assert_eq!(
        parse_retry_after_secs("999999", 1000),
        Some(MAX_RETRY_AFTER_SECS)
    );

    // Exponential backoff 30 -> 60 -> 120 -> 240 -> 480 -> 900 -> 900
    assert_eq!(refresh_backoff_secs(0), 30);
    assert_eq!(refresh_backoff_secs(1), 60);
    assert_eq!(refresh_backoff_secs(4), 480);
    assert_eq!(refresh_backoff_secs(5), 900);
    assert_eq!(refresh_backoff_secs(9), 900);
}

#[test]
fn settings_login_refresh_retry_dead_and_logout_preserve_static_app() {
    let settings = json!({
        "servers": [{
            "id": "notion",
            "label": "Notion",
            "url": "https://mcp.notion.com/mcp",
            "oauth": {
                "enabled": true,
                "client_id": "my-app",
                "client_secret_pool": "mcp-notion-oauth-client",
                "callback_port": 48123,
                "custom_scopes": "read"
            }
        }],
        "assignments": []
    });
    let cred = json!({
        "auth_type": "mcp_oauth",
        "server_url": "https://mcp.notion.com/mcp",
        "resource": "https://mcp.notion.com/mcp",
        "issuer": "https://auth.notion.com",
        "token_endpoint": "https://auth.notion.com/oauth/token",
        "client_id": "my-app",
        "auth_method": "client_secret_post",
        "scope": "read offline_access",
        "access_token": "at-1",
        "refresh_token": "rt-1",
        "expires_at": 2000u64,
        "signed_in_at": 1000u64
    });
    let (pool, s1, meta) = apply_oauth_login_to_settings(
        &settings,
        "notion",
        &BTreeSet::new(),
        &cred,
        Some("mcp-notion-oauth-client"),
    )
    .expect("login apply");
    assert_eq!(pool, "mcp-notion-oauth");
    assert_eq!(meta["has_refresh_token"], true);
    assert_eq!(s1["servers"][0]["oauth"]["pool"], "mcp-notion-oauth");
    assert_eq!(s1["servers"][0]["oauth"]["client_id"], "my-app");

    let s2 = apply_oauth_retry_to_settings(&s1, "notion", 2500, 1, true).expect("retry");
    assert_eq!(s2["servers"][0]["oauth"]["retry_at"], 2500);
    assert_eq!(s2["servers"][0]["oauth"]["retry_unavailable"], true);

    let s3 = apply_oauth_dead_to_settings(&s2, "notion").expect("dead");
    assert_eq!(s3["servers"][0]["oauth"]["dead"], true);

    // Direct re-login over existing session with non-expiring token (expires_at=0) and omitted scope/resource
    let relogin_cred = json!({
        "auth_type": "mcp_oauth",
        "server_url": "https://mcp.notion.com/mcp",
        "issuer": "https://auth2.notion.com",
        "token_endpoint": "https://auth2.notion.com/token",
        "client_id": "my-app",
        "auth_method": "client_secret_post",
        "access_token": "at-2",
        "expires_at": 0u64,
        "signed_in_at": 3000u64
    });
    let (re_pool, s_relogin, re_meta) = apply_oauth_login_to_settings(
        &s3,
        "notion",
        &BTreeSet::new(),
        &relogin_cred,
        Some("mcp-notion-oauth-client"),
    )
    .expect("relogin apply");
    assert_eq!(re_pool, "mcp-notion-oauth");
    assert_eq!(re_meta["has_refresh_token"], false);
    assert!(re_meta["expires_at"].is_null());
    let re_oauth = &s_relogin["servers"][0]["oauth"];
    assert_eq!(re_oauth["pool"], "mcp-notion-oauth");
    assert_eq!(re_oauth["issuer"], "https://auth2.notion.com");
    assert_eq!(re_oauth["dead"], false);
    assert_eq!(re_oauth["has_refresh_token"], false);
    assert!(re_oauth.get("expires_at").is_none());
    assert!(re_oauth.get("scope").is_none());
    assert!(re_oauth.get("resource").is_none());
    assert_eq!(re_oauth["client_id"], "my-app");
    assert_eq!(re_oauth["client_secret_pool"], "mcp-notion-oauth-client");
    assert_eq!(re_oauth["callback_port"], 48123);
    assert_eq!(re_oauth["custom_scopes"], "read");

    let logout = prepare_logout_action(&json!({
        "server_id": "notion",
        "settings": s_relogin,
    }))
    .expect("logout");
    assert_eq!(logout["ok"], true);
    assert_eq!(logout["orphan_pools"], json!(["mcp-notion-oauth"]));
    let after = &logout["settings"]["servers"][0]["oauth"];
    assert_eq!(after["enabled"], true);
    assert_eq!(after["client_id"], "my-app");
    assert_eq!(after["client_secret_pool"], "mcp-notion-oauth-client");
    assert_eq!(after["callback_port"], 48123);
    assert_eq!(after["custom_scopes"], "read");
    assert!(after.get("pool").is_none());
    assert_eq!(after["dead"], false);
}
