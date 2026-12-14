//! `provider-kiro` 真实 `wasmi` 端到端测试（合入主插件仓后改名为 `tests/wasm.rs` 启用）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_kiro_device_oauth_models_quota_and_eventstream_call() {
    let fx = Fixture::new(&[]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "kiro");
    assert_eq!(listed[0]["protocols"], json!(["anthropic"]));

    // 1. OIDC register + device_authorization + token poll
    fx.http.push(Reply::json(
        200,
        &json!({ "clientId": "cid_wasm", "clientSecret": "csec_wasm" }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "deviceCode": "dc_wasm_1",
            "userCode": "KIRO-2026",
            "verificationUriComplete": "https://device.sso.us-east-1.amazonaws.com/?user_code=KIRO-2026",
            "interval": 5,
            "expiresIn": 600
        }),
    ));
    let auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "kiro", "method": "device_code"}),
        )
        .await
        .expect("authorize");
    assert_eq!(auth["auth_id"], "dc_wasm_1");
    assert_eq!(auth["user_code"], "KIRO-2026");

    fx.http.push(Reply::json(
        400,
        &json!({ "error": "authorization_pending" }),
    ));
    let pending = fx
        .provider(
            "finish",
            json!({"provider-id": "kiro", "auth-id": "dc_wasm_1", "input": ""}),
        )
        .await
        .expect_err("pending");
    assert_eq!(pending.code.as_wit(), "refused");

    fx.http.push(Reply::json(
        200,
        &json!({
            "accessToken": "at_kiro_1",
            "refreshToken": "rt_kiro_1",
            "expiresIn": 3600
        }),
    ));
    let cred = fx
        .provider(
            "finish",
            json!({
                "provider-id": "kiro",
                "auth-id": "dc_wasm_1",
                "input": "",
                "now-unix-secs": 1_000
            }),
        )
        .await
        .expect("finish");
    assert_eq!(cred["auth_type"], "sso_oidc");
    assert_eq!(cred["access_token"], "at_kiro_1");
    // 新版宿主会用真实时钟覆盖 `now-unix-secs`，所以只断言下界：夹具时钟 + expiresIn。
    assert!(cred["expires_at"].as_i64().is_some_and(|at| at >= 4_600));

    // 2. Live API-key fixture: models + quota + non-stream EventStream call
    let fx2 = Fixture::new(&[("kiro", "ksk_test_key_1")]);
    fx2.http.push(Reply::json(
        200,
        &json!({
            "models": [
                {
                    "modelId": "claude-sonnet-4.5",
                    "modelName": "Claude Sonnet 4.5",
                    "tokenLimits": { "maxInputTokens": 200000, "maxOutputTokens": 64000 }
                }
            ]
        }),
    ));
    let models = fx2
        .provider("models", json!({"provider-id": "kiro", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(models[0]["id"], "claude-sonnet-4.5");

    let mut frame_bytes = provider_kiro::encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "assistantResponseEvent"),
        ],
        br#"{"content":"Hello from Kiro"}"#,
    );
    frame_bytes.extend_from_slice(&provider_kiro::encode_event_frame(
        &[(":message-type", "event"), (":event-type", "metadataEvent")],
        br#"{"stopReason":"end_turn","tokenUsage":{"inputTokens":12,"outputTokens":4}}"#,
    ));
    fx2.http.push(
        Reply::raw(200, &[&frame_bytes])
            .with_header("content-type", "application/vnd.amazon.eventstream"),
    );

    let req_body = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4.5",
        "stream": false,
        "messages": [{ "role": "user", "content": "hi" }]
    }))
    .expect("req");
    let resp = fx2
        .inference("kiro", json!({}), "/v1/messages", &[], &req_body)
        .await
        .expect("call");
    assert_eq!(resp.status, 200);
    let parsed: serde_json::Value = serde_json::from_slice(&resp.body).expect("json");
    assert_eq!(parsed["content"][0]["text"], "Hello from Kiro");
    assert_eq!(parsed["usage"]["input_tokens"], 12);

    // Streaming truncated mid-frame emits SSE `event: error` instead of clean `message_stop`
    let mut truncated_stream = provider_kiro::encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "assistantResponseEvent"),
        ],
        br#"{"content":"Half"}"#,
    );
    truncated_stream.extend_from_slice(&frame_bytes[..10]);
    fx2.http.push(
        Reply::raw(200, &[&truncated_stream])
            .with_header("content-type", "application/vnd.amazon.eventstream"),
    );
    let stream_req = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4.5",
        "stream": true,
        "messages": [{ "role": "user", "content": "hi" }]
    }))
    .expect("stream req");
    let stream_resp = fx2
        .inference("kiro", json!({}), "/v1/messages", &[], &stream_req)
        .await
        .expect("sse error stream");
    let sse = String::from_utf8_lossy(&stream_resp.body);
    assert!(
        sse.contains("event: error"),
        "expected SSE error, got: {sse}"
    );
    assert!(
        sse.contains("truncated mid-frame"),
        "expected truncated message, got: {sse}"
    );
    assert!(
        !sse.contains("event: message_stop"),
        "truncated stream must not emit message_stop"
    );
}

#[tokio::test]
async fn stage5_expired_oidc_token_refreshes_before_inference() {
    let credential = json!({
        "auth_type": "sso_oidc",
        "access_token": "expired_at",
        "refresh_token": "refresh_rt",
        "client_id": "cid_runtime",
        "client_secret": "sec_runtime",
        "expires_at": 900,
        "region": "us-east-1"
    })
    .to_string();
    let fx = Fixture::new(&[("kiro", credential.as_str())]);
    fx.http.push(Reply::json(
        200,
        &json!({
            "accessToken": "fresh_at",
            "refreshToken": "fresh_rt",
            "expiresIn": 3600
        }),
    ));
    let frame = provider_kiro::encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "assistantResponseEvent"),
        ],
        br#"{"content":"recovered"}"#,
    );
    fx.http.push(
        Reply::raw(200, &[&frame])
            .with_header("content-type", "application/vnd.amazon.eventstream"),
    );
    let body = serde_json::to_vec(&json!({
        "model":"claude-sonnet-4.5",
        "stream":false,
        "messages":[{"role":"user","content":"hi"}]
    }))
    .expect("request");
    let response = fx
        .inference("kiro", json!({}), "/v1/messages", &[], &body)
        .await
        .expect("expired 403 refresh");
    assert_eq!(response.status, 200);
    let sent = fx.http.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].url.ends_with("/token"));
    assert_eq!(sent[1].header("authorization"), Some("Bearer fresh_at"));
}

#[tokio::test]
async fn stage4_models_and_quota_refresh_expired_credentials_before_request() {
    let credential = json!({
        "auth_type": "sso_oidc",
        "access_token": "expired_at",
        "refresh_token": "refresh_rt",
        "client_id": "cid_control",
        "client_secret": "sec_control",
        "expires_at": 900,
        "region": "us-east-1"
    })
    .to_string();

    let models_fx = Fixture::new(&[("kiro", credential.as_str())]);
    models_fx.http.push(Reply::json(
        200,
        &json!({
            "accessToken":"models_at", "refreshToken":"models_rt", "expiresIn":3600
        }),
    ));
    models_fx.http.push(Reply::json(
        200,
        &json!({
            "models":[{"modelId":"claude-sonnet-4.5","modelName":"Claude Sonnet 4.5"}]
        }),
    ));
    let models = models_fx
        .provider(
            "models",
            json!({
                "provider-id":"kiro", "cred":{"pool":"kiro"}, "now-unix-secs":1000
            }),
        )
        .await
        .expect("models refresh");
    assert_eq!(models[0]["id"], "claude-sonnet-4.5");
    let models_sent = models_fx.http.sent();
    assert_eq!(models_sent.len(), 2);
    assert_eq!(
        models_sent[1].header("authorization"),
        Some("Bearer models_at")
    );

    let quota_fx = Fixture::new(&[("kiro", credential.as_str())]);
    quota_fx.http.push(Reply::json(
        200,
        &json!({
            "access_token":"quota_at", "refresh_token":"quota_rt", "expires_in":3600
        }),
    ));
    quota_fx.http.push(Reply::json(
        200,
        &json!({
            "subscriptionInfo":{"subscriptionTitle":"KIRO PRO"},
            "usageBreakdownList":[]
        }),
    ));
    let quota = quota_fx
        .provider(
            "quota",
            json!({
                "provider-id":"kiro", "cred":{"pool":"kiro"}, "now-unix-secs":1000
            }),
        )
        .await
        .expect("quota refresh");
    assert_eq!(quota["tier"], "KIRO PRO");
    let quota_sent = quota_fx.http.sent();
    assert_eq!(quota_sent.len(), 2);
    assert_eq!(
        quota_sent[1].header("authorization"),
        Some("Bearer quota_at")
    );
}

#[tokio::test]
async fn stage4_kiro_local_import_and_browser_pkce_flows() {
    let fx = Fixture::new(&[]);

    // 1. local_import: Kiro CLI SQLite OIDC token with expired accessToken refreshes & resolves email
    let imp_auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "kiro", "method": "local_import"}),
        )
        .await
        .expect("authorize local_import");
    let imp_id = imp_auth["auth_id"].as_str().expect("auth_id").to_string();
    assert_eq!(imp_auth["local_import"]["sources"][0]["id"], "kiro_cli");
    assert_eq!(imp_auth["local_import"]["sources"][1]["id"], "kiro_ide");

    // First probe with old access token returns 401 -> refreshes via AWS OIDC -> second probe returns email
    fx.http
        .push(Reply::json(401, &json!({ "message": "expired" })));
    fx.http.push(Reply::json(
        200,
        &json!({ "accessToken": "at_refreshed_cli", "refreshToken": "rt_refreshed_cli" }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({ "userInfo": { "email": "alice@example.com" } }),
    ));

    let cli_input = json!({
        "local_import": {
            "source_id": "kiro_cli",
            "kind": "sqlite_kv",
            "kv": {
                "kirocli:odic:token": json!({
                    "access_token": "at_expired_cli",
                    "refresh_token": "rt_old_cli",
                    "region": "us-east-1",
                    "start_url": "https://view.awsapps.com/start"
                }).to_string(),
                "kirocli:odic:device-registration": json!({
                    "client_id": "cid_cli",
                    "client_secret": "csec_cli"
                }).to_string()
            }
        }
    })
    .to_string();

    let cli_cred = fx
        .provider(
            "finish",
            json!({"provider-id": "kiro", "auth-id": imp_id, "input": cli_input}),
        )
        .await
        .expect("finish local_import cli");
    assert_eq!(cli_cred["auth_type"], "sso_oidc");
    assert_eq!(cli_cred["access_token"], "at_refreshed_cli");
    assert_eq!(cli_cred["refresh_token"], "rt_refreshed_cli");
    assert_eq!(cli_cred["email"], "alice@example.com");
    assert_eq!(cli_cred["account_label"], "alice@example.com (Builder ID)");

    // 2. local_import: Kiro IDE live Social token keeps accessToken without burning refreshToken
    let imp_auth2 = fx
        .provider(
            "authorize",
            json!({"provider-id": "kiro", "method": "local_import"}),
        )
        .await
        .expect("authorize local_import 2");
    let imp_id2 = imp_auth2["auth_id"]
        .as_str()
        .expect("auth_id 2")
        .to_string();
    fx.http.push(Reply::json(
        200,
        &json!({ "userInfo": { "email": "ide@gmail.com" } }),
    ));
    let ide_input = json!({
        "local_import": {
            "source_id": "kiro_ide",
            "kind": "json_file",
            "content": json!({
                "accessToken": "ide_live_at",
                "refreshToken": "ide_live_rt",
                "authMethod": "social",
                "provider": "Google",
                "profileArn": "arn:aws:codewhisperer:us-east-1:111111111111:profile/IDE"
            }).to_string(),
            "companion": null
        }
    })
    .to_string();
    let ide_cred = fx
        .provider(
            "finish",
            json!({"provider-id": "kiro", "auth-id": imp_id2, "input": ide_input.clone()}),
        )
        .await
        .expect("finish local_import ide");
    assert_eq!(ide_cred["auth_type"], "social");
    assert_eq!(ide_cred["access_token"], "ide_live_at");
    assert_eq!(ide_cred["refresh_token"], "ide_live_rt");
    assert_eq!(ide_cred["account_label"], "ide@gmail.com (Google)");

    // 2b. A live access token receiving 403 must not rotate its refresh token.
    let forbidden_auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "kiro", "method": "local_import"}),
        )
        .await
        .expect("authorize 403 import");
    let forbidden_id = forbidden_auth["auth_id"]
        .as_str()
        .expect("403 id")
        .to_string();
    fx.http
        .push(Reply::json(403, &json!({"message":"Invalid token"})));
    let forbidden = fx
        .provider(
            "finish",
            json!({
                "provider-id": "kiro",
                "auth-id": forbidden_id,
                "input": ide_input,
            }),
        )
        .await
        .expect("403 does not force refresh");
    assert_eq!(forbidden["access_token"], "ide_live_at");
    assert_eq!(forbidden["refresh_token"], "ide_live_rt");

    // 3. Kiro Portal browser PKCE OAuth flow (Google)
    let pkce_auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "kiro", "method": "oauth"}),
        )
        .await
        .expect("authorize oauth");
    assert_eq!(pkce_auth["auth_id"], "host-pkce");
    let state = "host_generated_state".to_string();
    assert_eq!(
        pkce_auth["host_pkce"]["authorization_url"],
        "https://app.kiro.dev/signin?redirect_from=KiroIDE"
    );
    assert_eq!(pkce_auth["redirect_uri"], "http://localhost:49153");
    assert_eq!(
        pkce_auth["callback_paths"],
        json!(["/oauth/callback", "/signin/callback"])
    );

    fx.http.push(Reply::json(
        200,
        &json!({
            "accessToken": "pkce_at",
            "refreshToken": "pkce_rt",
            "expiresIn": 3600,
            "profileArn": "arn:aws:codewhisperer:us-east-1:111111111111:profile/PKCE"
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({ "userInfo": { "email": "bob@gmail.com" } }),
    ));
    let cb = format!(
        "http://localhost:49153/oauth/callback?code=code_g&state={state}&login_option=google"
    );
    let host_input = json!({
        "callback_url": cb,
        "code_verifier": "host_generated_verifier_43_chars_minimum________",
        "redirect_origin": "http://localhost:49153",
    })
    .to_string();
    let pkce_cred = fx
        .provider(
            "finish",
            json!({
                "provider-id": "kiro",
                "auth-id": state,
                "input": host_input,
                "now-unix-secs": 1_000
            }),
        )
        .await
        .expect("finish pkce");
    assert_eq!(pkce_cred["auth_type"], "social");
    assert_eq!(pkce_cred["access_token"], "pkce_at");
    assert_eq!(pkce_cred["account_label"], "bob@gmail.com (Google)");
    assert!(
        pkce_cred["expires_at"]
            .as_i64()
            .is_some_and(|at| at >= 4_600)
    );

    // 4. External IdP import refreshes through its own form endpoint, not AWS OIDC.
    let ext_auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "kiro", "method": "local_import"}),
        )
        .await
        .expect("authorize external");
    let ext_id = ext_auth["auth_id"]
        .as_str()
        .expect("external id")
        .to_string();
    fx.grant_hosts(&["idp.corp.example"]);
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": "ext_refreshed_at",
            "refresh_token": "ext_refreshed_rt"
        }),
    ));
    fx.http
        .push(Reply::json(403, &json!({"message":"email not available"})));
    let ext_input = json!({
        "local_import": {
            "source_id": "kiro_cli",
            "kind": "sqlite_kv",
            "kv": {
                "kirocli:external-idp:token": json!({
                    "access_token": "ext_expired_at",
                    "refresh_token": "ext_old_rt",
                    "client_id": "corp-client",
                    "token_endpoint": "https://idp.corp.example/oauth/token",
                    "scopes": ["openid"],
                    "expires_at": 1
                }).to_string()
            }
        }
    })
    .to_string();
    let ext_cred = fx
        .provider(
            "finish",
            json!({
                "provider-id": "kiro",
                "auth-id": ext_id,
                "input": ext_input,
                "now-unix-secs": 100,
            }),
        )
        .await
        .expect("external import");
    assert_eq!(ext_cred["auth_type"], "external_idp");
    assert_eq!(ext_cred["access_token"], "ext_refreshed_at");
    assert_eq!(
        ext_cred["token_endpoint"],
        "https://idp.corp.example/oauth/token"
    );
}
