use serde_json::json;
use zenpie_plugins_kit::{b64url_encode, header, header_value};

use crate::*;

fn make_jwt(payload: &serde_json::Value) -> String {
    let h = b64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let p = b64url_encode(&serde_json::to_vec(payload).expect("payload json"));
    format!("{h}.{p}.sig")
}

#[test]
fn settings_and_ui_schema_validate() {
    let d = Settings::from_value(&json!({}));
    assert_eq!(d.client_id, DEFAULT_CLIENT_ID);
    assert_eq!(d.auth_base, DEFAULT_AUTH_BASE);
    assert_eq!(d.codex_base, DEFAULT_CODEX_BASE);
    assert_eq!(
        d.resolved_usage_url(),
        "https://chatgpt.com/backend-api/wham/usage"
    );
    assert_eq!(
        d.models_url(),
        "https://chatgpt.com/backend-api/codex/models?client_version=0.179.0"
    );

    let custom = Settings::from_value(&json!({
        "auth_base": "http://127.0.0.1:9001/",
        "codex_base": "http://127.0.0.1:9002/backend-api/codex/",
        "client_version": "0.105.0",
    }));
    assert_eq!(
        custom.resolved_usage_url(),
        "http://127.0.0.1:9002/backend-api/wham/usage"
    );

    let ui: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(describe(&json!({}))).expect("zenpie-decl 1.1 envelope");
    zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("schema"))
        .expect("valid schema");
    zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
    zenpie_decl::validate_status_view(ui.status.as_ref().expect("status")).expect("valid status");
}

#[test]
fn jwt_and_credential_parsing_cover_oauth_and_codex_cli_auth_json() {
    let jwt = make_jwt(&json!({
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct-xyz-123",
            "chatgpt_plan_type": "plus"
        },
        "https://api.openai.com/profile": {
            "email": "dev@example.com"
        }
    }));
    let claims = decode_jwt_claims(&jwt);
    assert_eq!(claims.account_id.as_deref(), Some("acct-xyz-123"));
    assert_eq!(claims.email.as_deref(), Some("dev@example.com"));
    assert_eq!(claims.plan_type.as_deref(), Some("plus"));

    // Codex CLI ~/.codex/auth.json nested tokens shape
    let auth_json = json!({
        "tokens": {
            "access_token": jwt,
            "refresh_token": "rt_12345",
            "id_token": jwt
        }
    })
    .to_string();
    let parsed = parse_credential(&auth_json).expect("parse auth.json");
    assert_eq!(parsed.refresh_token.as_deref(), Some("rt_12345"));
    assert_eq!(parsed.account_id.as_deref(), Some("acct-xyz-123"));
    assert_eq!(parsed.email.as_deref(), Some("dev@example.com"));
    assert_eq!(parsed.plan_type.as_deref(), Some("plus"));

    // Raw JWT token paste
    let raw = parse_credential(&jwt).expect("parse raw jwt");
    assert_eq!(raw.account_id.as_deref(), Some("acct-xyz-123"));
    assert!(raw.refresh_token.is_none());
}

#[test]
fn device_and_pkce_oauth_helpers() {
    assert_eq!(
        resolve_oauth_method("").expect("default"),
        OAuthMethod::DeviceCode
    );
    assert_eq!(
        resolve_oauth_method("device_code").expect("device"),
        OAuthMethod::DeviceCode
    );
    assert_eq!(
        resolve_oauth_method("oauth").expect("oauth"),
        OAuthMethod::Pkce
    );
    assert!(resolve_oauth_method("password").is_err());

    let started = interpret_device_start(
        DEFAULT_AUTH_BASE,
        200,
        &json!({
            "device_auth_id": "da_001",
            "user_code": "ABCD-1234",
            "interval": "7"
        }),
    )
    .expect("device start");
    assert_eq!(started.device_auth_id, "da_001");
    assert_eq!(started.user_code, "ABCD-1234");
    assert_eq!(started.public_payload["interval"], 7);
    assert_eq!(
        started.public_payload["verification_uri"],
        "https://auth.openai.com/codex/device"
    );

    assert_eq!(
        interpret_device_poll(403, &json!({})),
        DeviceTokenPoll::Pending
    );
    assert_eq!(
        interpret_device_poll(404, &json!({})),
        DeviceTokenPoll::Pending
    );
    assert_eq!(
        interpret_device_poll(
            200,
            &json!({
                "authorization_code": "ac_99",
                "code_verifier": "cv_99"
            })
        ),
        DeviceTokenPoll::Authorized {
            authorization_code: "ac_99".into(),
            code_verifier: "cv_99".into(),
        }
    );

    let auth_url = build_host_pkce_authorization_url(DEFAULT_AUTH_BASE, DEFAULT_CLIENT_ID);
    assert!(auth_url.starts_with("https://auth.openai.com/oauth/authorize?"));
    assert!(auth_url.contains("codex_cli_simplified_flow=true"));

    let state = "pkce_state_1";
    let callback = format!("http://localhost:1455/auth/callback?code=auth_code_1&state={state}");
    assert_eq!(
        parse_pkce_callback_input(&callback, state).expect("callback ok"),
        "auth_code_1"
    );
    assert_eq!(
        parse_pkce_callback_input("raw_code_2", state).expect("raw code ok"),
        "raw_code_2"
    );
    assert_eq!(
        parse_pkce_callback_input("", state)
            .expect_err("empty waits")
            .code,
        "refused"
    );
    assert_eq!(
        parse_pkce_callback_input(
            "http://localhost:1455/auth/callback?code=x&state=wrong",
            state
        )
        .expect_err("mismatch")
        .code,
        "state-mismatch"
    );
}

#[test]
fn normalize_responses_body_and_sse_aggregation() {
    let long_call_id = "call_".to_string() + &"a".repeat(80);
    let raw = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "stream": false,
        "store": true,
        "temperature": 0.7,
        "max_output_tokens": 2048,
        "previous_response_id": "resp_old",
        "service_tier": "fast",
        "prompt_cache_options": {"retention": "24h"},
        "session_id": "legacy_s",
        "conversation_id": "legacy_c",
        "input": [
            {"role": "system", "content": "Be concise."},
            {"type": "item_reference", "id": "ref_1"},
            {"type": "message", "id": "msg_1", "status": "completed", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
            {"type": "function_call", "id": "fc_1", "call_id": long_call_id, "name": "ls", "arguments": "{}"},
            {"type": "function_call_output", "id": "fco_1", "call_id": long_call_id, "output": "ok"},
            {"type": "function_call_output", "call_id": "orphan_call_99", "output": "stale output"}
        ]
    }))
    .expect("json");
    let prep = normalize_responses_body(&raw).expect("normalize");
    assert!(!prep.client_wants_stream);
    assert_eq!(prep.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(prep.service_tier.as_deref(), Some("priority"));
    let cache_key = prep.prompt_cache_key.as_deref().expect("cache key");
    assert_eq!(cache_key.len(), 36);
    let out: serde_json::Value = serde_json::from_slice(&prep.body).expect("out json");
    assert_eq!(out["stream"], true);
    assert_eq!(out["store"], false);
    assert_eq!(out["instructions"], "Be concise.");
    assert_eq!(out["service_tier"], "priority");
    assert_eq!(out["tool_choice"], "auto");
    assert_eq!(out["prompt_cache_key"], cache_key);
    assert!(out.get("temperature").is_none());
    assert!(out.get("max_output_tokens").is_none());
    assert!(out.get("previous_response_id").is_none());
    assert!(out.get("prompt_cache_options").is_none());
    assert!(out.get("session_id").is_none());
    assert!(out.get("conversation_id").is_none());

    let items = out["input"].as_array().expect("arr");
    assert_eq!(items.len(), 4); // user msg + function_call + function_call_output + orphan->assistant msg
    assert!(items[0].get("id").is_none());
    assert!(items[0].get("status").is_none());
    let hashed_cid = items[1]["call_id"].as_str().expect("hashed cid");
    assert_eq!(hashed_cid.len(), 64);
    assert_eq!(items[2]["call_id"].as_str(), Some(hashed_cid));
    assert_eq!(items[3]["role"], "assistant");
    assert!(
        items[3]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("stale output")
    );

    // Remaining role == system converted to developer even when top-level instructions already exist
    let with_instr = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "instructions": "Custom client prompt",
        "input": [
            {"role": "system", "content": "Extra system note"},
            {"role": "user", "content": "hello"}
        ]
    }))
    .expect("json");
    let prep2 =
        normalize_responses_body_with_instructions(&with_instr, Some("Official base instructions"))
            .expect("normalize with base");
    let out2: serde_json::Value = serde_json::from_slice(&prep2.body).expect("out2");
    assert_eq!(out2["instructions"], "Official base instructions");
    let items2 = out2["input"].as_array().expect("items2");
    assert_eq!(items2[0]["role"], "developer");
    assert_eq!(items2[0]["content"][0]["text"], "Custom client prompt");
    assert_eq!(items2[1]["role"], "developer");

    let headers = auth_headers_with_context(
        &json!([
            header("authorization", "Bearer gw-secret"),
            header("x-custom", "1")
        ]),
        &CodexHeaderCtx {
            access_token: "at_live",
            account_id: Some("acct-1"),
            client_version: DEFAULT_CLIENT_VERSION,
            expect_sse: true,
            prompt_cache_key: Some(cache_key),
            model: Some("gpt-5.4"),
            service_tier: Some("priority"),
            turn_state: None,
            cookie_header: None,
        },
    );
    let hval = serde_json::Value::Array(headers);
    assert_eq!(
        header_value(&hval, "authorization").as_deref(),
        Some("Bearer at_live")
    );
    assert_eq!(
        header_value(&hval, "chatgpt-account-id").as_deref(),
        Some("acct-1")
    );
    assert_eq!(
        header_value(&hval, "originator").as_deref(),
        Some("codex_cli_rs")
    );
    assert!(
        header_value(&hval, "user-agent")
            .unwrap()
            .starts_with("codex_cli_rs/0.179.0")
    );
    assert_eq!(header_value(&hval, "version").as_deref(), Some("0.179.0"));
    assert_eq!(
        header_value(&hval, "session-id").as_deref(),
        Some(cache_key)
    );
    assert_eq!(header_value(&hval, "thread-id").as_deref(), Some(cache_key));
    assert_eq!(
        header_value(&hval, "x-codex-routing-hint").as_deref(),
        Some("model=gpt-5.4;tier=priority")
    );
    assert_eq!(header_value(&hval, "x-custom").as_deref(), Some("1"));

    // SSE backfills empty completed.output from response.output_item.done
    let sse = concat!(
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello\"}]}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[]}}\n\n",
        "data: [DONE]\n\n"
    );
    let completed = extract_completed_response_from_sse(sse.as_bytes()).expect("completed");
    assert_eq!(completed["id"], "resp_1");
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["output"].as_array().expect("backfilled").len(), 1);
    assert_eq!(completed["output"][0]["content"][0]["text"], "Hello");
}

#[test]
fn catalog_and_quota_parsing() {
    let models = catalog_models(
        &json!({
            "models": [
                {
                    "slug": "gpt-5.4",
                    "display_name": "GPT-5.4",
                    "context_window": 1050000,
                    "default_reasoning_level": "high",
                    "supported_reasoning_levels": [
                        {"effort": "low"},
                        {"effort": "medium"},
                        {"effort": "high"},
                        {"effort": "xhigh"}
                    ],
                    "input_modalities": ["text", "image"],
                    "visibility": "list"
                },
                {
                    "slug": "internal-hidden",
                    "visibility": "hide"
                }
            ]
        }),
        None,
    );
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["id"], "gpt-5.4");
    assert_eq!(models[0]["protocols"], json!(["openai_responses"]));
    assert_eq!(models[0]["preferred_api"], "responses");
    assert_eq!(models[0]["default_reasoning_effort"], "high");
    assert_eq!(
        models[0]["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh"])
    );
    assert_eq!(models[0]["limit"]["context"], 1_050_000);

    let quota = parse_usage_response(&json!({
        "plan_type": "plus",
        "rate_limit": {
            "allowed": true,
            "limit_reached": false,
            "primary_window": {
                "used_percent": 25,
                "limit_window_seconds": 18000,
                "reset_at": 1784530149
            },
            "secondary_window": {
                "used_percent": 40,
                "limit_window_seconds": 604800,
                "reset_at": 1785130149
            }
        },
        "code_review_rate_limit": {
            "primary_window": {
                "used_percent": 10,
                "limit_window_seconds": 86400
            }
        }
    }))
    .expect("quota");
    assert_eq!(quota["tier"], "ChatGPT Plus");
    assert_eq!(quota["healthy"], true);
    assert_eq!(quota["windows"].as_array().expect("arr").len(), 3);
    assert_eq!(quota["windows"][0]["name"], "5 小时");
    assert_eq!(quota["windows"][1]["name"], "7 天");
    assert_eq!(quota["windows"][2]["aside"], true);
}

#[test]
fn jwt_exp_proactive_refresh_and_credential_serialization() {
    let jwt = make_jwt(&json!({
        "exp": 2_000_u64,
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct-exp-1",
            "chatgpt_plan_type": "pro"
        },
        "https://api.openai.com/profile": {
            "email": "exp@example.com"
        }
    }));
    let claims = decode_jwt_claims(&jwt);
    assert_eq!(claims.exp, Some(2_000));

    let cred = parse_credential(
        &json!({
            "access_token": jwt,
            "refresh_token": "rt_1",
            "last_refresh": "2026-01-01T00:00:00Z"
        })
        .to_string(),
    )
    .expect("parse cred");
    assert_eq!(cred.expires_at, Some(2_000));
    assert_eq!(cred.last_refresh, Some(1_767_225_600));
    // 提前 5 分钟（300s）主动刷新边界
    assert!(!cred.needs_proactive_refresh(0));
    assert!(!cred.needs_proactive_refresh(1_699));
    assert!(cred.needs_proactive_refresh(1_700));
    assert!(cred.needs_proactive_refresh(2_000));
    assert!(cred.needs_proactive_refresh(2_500));

    // 无 refresh_token 时不触发主动刷新
    let raw = parse_credential(&jwt).expect("raw jwt");
    assert!(!raw.needs_proactive_refresh(1_900));

    let serialized = cred.to_json();
    assert_eq!(serialized["expires_at"], 2_000);
    assert_eq!(serialized["last_refresh"], 1_767_225_600);
}

#[test]
fn refresh_payload_reason_permanent_classification_and_403_outcome() {
    let payload = build_refresh_payload(DEFAULT_CLIENT_ID, "rt_abc", REFRESH_REASON_PROACTIVE);
    assert_eq!(payload["client_id"], DEFAULT_CLIENT_ID);
    assert_eq!(payload["grant_type"], "refresh_token");
    assert_eq!(payload["refresh_token"], "rt_abc");
    assert_eq!(payload["refresh_reason"], "proactive_expiry");
    assert!(payload.get("scope").is_none());

    assert_eq!(resolve_refresh_reason(&json!({})), "forced");
    assert_eq!(
        resolve_refresh_reason(&json!({"reason": "scheduled"})),
        "scheduled"
    );
    assert_eq!(
        resolve_refresh_reason(&json!({"cred": {"reason": "proactive_expiry"}})),
        "proactive_expiry"
    );

    // 永久失效错误码 -> needs-reauth
    for (status, body) in [
        (401, json!({"error": {"code": "refresh_token_reused"}})),
        (401, json!({"error": "refresh_token_expired"})),
        (400, json!({"error": "refresh_token_invalidated"})),
        (400, json!({"error": "invalid_grant"})),
        (400, json!({"error": "invalid_token"})),
        (400, json!({"error": "access_denied"})),
        (401, json!({"code": "token_revoked"})),
    ] {
        assert!(
            is_permanent_token_error(status, &body),
            "status={status} body={body} should be permanent"
        );
        let err = interpret_token_exchange_with_now(status, &body, None, 10_000)
            .expect_err("permanent err");
        assert_eq!(err.code, "needs-reauth");
    }

    // 代理裸 401（无错误码）、403、429、5xx -> 非永久错误，不得返回 needs-reauth
    for (status, body) in [
        (401, json!("<html>Proxy Auth Required</html>")),
        (401, json!({})),
        (401, json!({"message": "Unauthorized"})),
        (403, json!("<html>Cloudflare 403</html>")),
        (429, json!({"error": "rate_limit_exceeded"})),
        (500, json!({"error": "invalid_grant"})),
        (502, json!("Bad Gateway")),
        (503, json!({"error": "service_unavailable"})),
    ] {
        assert!(
            !is_permanent_token_error(status, &body),
            "status={status} body={body} should be transient"
        );
        let err = interpret_token_exchange_with_now(status, &body, None, 10_000)
            .expect_err("transient err");
        assert_ne!(
            err.code, "needs-reauth",
            "status={status} body={body} must not trigger needs-reauth"
        );
    }

    // 上游 403 映射为 transient-error，不永久毒化 KeyPool
    assert_eq!(key_outcome(403, None), ("transient-error", None));
    assert_eq!(key_outcome(401, None), ("unauthorized", None));
    assert_eq!(key_outcome(502, None), ("transient-error", None));
    assert_eq!(
        key_outcome(429, None),
        ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
    );
}

#[test]
fn codex_headers_strip_reverse_proxy_and_cdn_headers() {
    use zenpie_plugins_kit::{header, header_value};

    let client_headers = json!([
        header("CDN-Loop", "cloudflare"),
        header("CF-Connecting-IP", "203.0.113.10"),
        header("CF-IPCountry", "CN"),
        header("CF-Ray", "a72b8b283bd42271-SJC"),
        header("CF-Visitor", r#"{"scheme":"https"}"#),
        header("X-Forwarded-For", "203.0.113.10"),
        header("X-Forwarded-Host", "zenpie.example.com"),
        header("X-Forwarded-Proto", "https"),
        header("X-Real-IP", "203.0.113.10"),
        header("Via", "1.1 Caddy"),
        header("x-request-id", "req_123"),
    ]);
    let out = Value::Array(auth_headers_with_context(
        &client_headers,
        &CodexHeaderCtx {
            access_token: "tok_test",
            account_id: Some("acct_1"),
            client_version: "0.179.0",
            expect_sse: true,
            prompt_cache_key: None,
            model: Some("gpt-6.2-sol"),
            service_tier: None,
            turn_state: None,
            cookie_header: None,
        },
    ));
    for forbidden in [
        "cdn-loop",
        "cf-connecting-ip",
        "cf-ipcountry",
        "cf-ray",
        "cf-visitor",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-real-ip",
        "via",
    ] {
        assert!(
            header_value(&out, forbidden).is_none(),
            "codex 上游请求不得透传反代/CDN 头 `{forbidden}`"
        );
    }
    assert_eq!(
        header_value(&out, "x-request-id").as_deref(),
        Some("req_123")
    );
    assert_eq!(
        header_value(&out, "authorization").as_deref(),
        Some("Bearer tok_test")
    );
}

#[test]
fn sticky_cookie_respects_http_expires_and_cf_bm_ttl() {
    use zenpie_plugins_kit::header;

    // 2026-12-31T18:51:20Z = 1798743080, 2026-12-31T19:21:20Z = 1798744880
    let now = 1_798_743_080;
    let resp_headers = json!([
        header(
            "set-cookie",
            "__cf_bm=abc123; HttpOnly; Secure; Path=/; Domain=chatgpt.com; Expires=Thu, 31 Dec 2026 19:21:20 GMT"
        ),
        header(
            "set-cookie",
            "__cflb=old_expired; Path=/; Expires=Thu, 31 Dec 2026 18:00:00 GMT"
        ),
    ]);
    let updates = extract_allowed_set_cookies(&resp_headers, now);
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0].name, "__cf_bm");
    assert_eq!(updates[0].value.as_deref(), Some("abc123"));
    assert_eq!(updates[0].expires_at, 1_798_744_880);
    // 已过期的 Expires 应触发删除而非继续缓存
    assert_eq!(updates[1].name, "__cflb");
    assert_eq!(updates[1].value, None);

    let jar = merge_cookie_jar(&json!({}), &updates, now);
    assert_eq!(
        render_cookie_header(&jar, 1_798_744_879).as_deref(),
        Some("__cf_bm=abc123")
    );
    assert_eq!(render_cookie_header(&jar, 1_798_744_880), None);
}

#[test]
fn cloudflare_detector_recognizes_openai_waf_block_page() {
    let html =
        br#"<html><body><div class="blocked-icon"></div><p>Unable to load site</p></body></html>"#;
    assert!(is_cloudflare_challenge(html));
    let msg = format_usage_http_error(403, html);
    assert!(msg.contains("Cloudflare"));
}
