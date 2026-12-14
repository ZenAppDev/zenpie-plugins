//! `provider-codex` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_kit::b64url_encode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

fn fake_jwt(account_id: &str, email: &str, plan_type: &str) -> String {
    let header = b64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = b64url_encode(
        &serde_json::to_vec(&json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": account_id,
                "chatgpt_plan_type": plan_type
            },
            "https://api.openai.com/profile": {
                "email": email
            }
        }))
        .expect("jwt json"),
    );
    format!("{header}.{payload}.signature")
}

#[tokio::test]
async fn stage4_device_code_and_pkce_oauth_flows() {
    let fx = Fixture::new(&[]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "codex");
    assert_eq!(listed[0]["protocols"], json!(["openai_responses"]));
    assert_eq!(listed[0]["auth"], json!(["device_code", "oauth"]));

    // 1. Device-code authorize -> pending -> approved -> token exchange
    fx.http.push(Reply::json(
        200,
        &json!({
            "device_auth_id": "da_100",
            "user_code": "CODX-2026",
            "interval": "5"
        }),
    ));
    let auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "codex", "method": "device_code"}),
        )
        .await
        .expect("authorize device");
    assert_eq!(auth["auth_id"], "da_100");
    assert_eq!(auth["user_code"], "CODX-2026");
    assert_eq!(
        auth["verification_uri"],
        "https://auth.openai.com/codex/device"
    );

    fx.http.push(Reply::json(403, &json!({"error": "pending"})));
    let pending_err = fx
        .provider(
            "finish",
            json!({"provider-id": "codex", "auth-id": "da_100", "input": ""}),
        )
        .await
        .expect_err("pending");
    assert_eq!(pending_err.code.as_wit(), "refused");

    let jwt = fake_jwt("acct-device-1", "alice@example.com", "plus");
    fx.http.push(Reply::json(
        200,
        &json!({
            "authorization_code": "ac_dev_1",
            "code_verifier": "cv_dev_1"
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": jwt,
            "refresh_token": "rt_dev_1",
            "id_token": jwt
        }),
    ));
    let cred = fx
        .provider(
            "finish",
            json!({"provider-id": "codex", "auth-id": "da_100", "input": ""}),
        )
        .await
        .expect("finish device");
    assert_eq!(cred["auth_type"], "oauth");
    assert_eq!(cred["account_id"], "acct-device-1");
    assert_eq!(cred["refresh_token"], "rt_dev_1");
    assert_eq!(cred["email"], "alice@example.com");

    // 2. PKCE browser OAuth flow with state check and callback URL paste
    let pkce_auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "codex", "method": "oauth"}),
        )
        .await
        .expect("authorize pkce");
    let state = pkce_auth["auth_id"].as_str().expect("state").to_string();
    assert_eq!(
        pkce_auth["redirect_uri"],
        "http://localhost:1455/auth/callback"
    );
    assert!(
        pkce_auth["verification_uri"]
            .as_str()
            .expect("uri")
            .contains("code_challenge_method=S256")
    );

    let pkce_jwt = fake_jwt("acct-pkce-2", "bob@example.com", "pro");
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": pkce_jwt,
            "refresh_token": "rt_pkce_2"
        }),
    ));
    let cb = format!("http://localhost:1455/auth/callback?code=code_ok&state={state}");
    let pkce_cred = fx
        .provider(
            "finish",
            json!({"provider-id": "codex", "auth-id": state, "input": cb}),
        )
        .await
        .expect("finish pkce");
    assert_eq!(pkce_cred["account_id"], "acct-pkce-2");
    assert_eq!(pkce_cred["plan_type"], "pro");
}

#[tokio::test]
async fn stage4_call_refresh_models_and_quota_end_to_end() {
    let old_jwt = fake_jwt("acct-live-1", "live@example.com", "plus");
    let new_jwt = fake_jwt("acct-live-1", "live@example.com", "plus");
    let stored = json!({
        "auth_type": "oauth",
        "access_token": old_jwt,
        "refresh_token": "rt_initial",
        "account_id": "acct-live-1"
    })
    .to_string();

    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 1. Non-stream call hits 401 -> refreshes token -> retries -> aggregates SSE to JSON
    fx.http.push(Reply::json(401, &json!({"error": "expired"})));
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": new_jwt,
            "refresh_token": "rt_rotated"
        }),
    ));
    let sse_body = concat!(
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ok\",\"status\":\"completed\",\"output\":[]}}\n\n"
    );
    fx.http.push(Reply::sse(&[sse_body]));

    let req_body = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "stream": false,
        "store": true,
        "max_output_tokens": 1000,
        "service_tier": "fast",
        "input": "hello"
    }))
    .expect("req json");
    let resp = fx
        .inference("codex", json!({}), "/v1/responses", &[], &req_body)
        .await
        .expect("call ok");
    assert_eq!(resp.status, 200);
    let parsed_resp: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(parsed_resp["id"], "resp_ok");
    assert_eq!(parsed_resp["output"][0]["content"][0]["text"], "done");

    // 2. Subsequent models call reuses cached refreshed token directly (no extra refresh)
    fx.http.push(Reply::json(
        200,
        &json!({
            "models": [
                {
                    "slug": "gpt-5.4",
                    "display_name": "GPT-5.4",
                    "context_window": 1050000,
                    "default_reasoning_level": "high",
                    "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]
                }
            ]
        }),
    ));
    let models = fx
        .provider("models", json!({"provider-id": "codex", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(models.as_array().expect("arr").len(), 1);
    assert_eq!(models[0]["id"], "gpt-5.4");

    // 3. Quota call reads /backend-api/wham/usage
    fx.http.push(Reply::json(
        200,
        &json!({
            "plan_type": "plus",
            "rate_limit": {
                "allowed": true,
                "limit_reached": false,
                "primary_window": {"used_percent": 30, "limit_window_seconds": 18000, "reset_at": 1784530149}
            }
        }),
    ));
    let quota = fx
        .provider("quota", json!({"provider-id": "codex", "cred": {}}))
        .await
        .expect("quota");
    assert_eq!(quota["tier"], "ChatGPT Plus");
    assert_eq!(quota["windows"][0]["used"], 30.0);

    let sent = fx.http.sent();
    assert_eq!(
        sent[0].url,
        "https://chatgpt.com/backend-api/codex/responses"
    );
    assert_eq!(sent[0].header("chatgpt-account-id"), Some("acct-live-1"));
    assert_eq!(sent[1].url, "https://auth.openai.com/oauth/token");
    assert_eq!(
        sent[2].url,
        "https://chatgpt.com/backend-api/codex/responses"
    );
    assert_eq!(
        sent[2].header("authorization"),
        Some(format!("Bearer {new_jwt}").as_str())
    );
    assert_eq!(sent[2].header("version"), Some("0.169.1"));
    assert!(
        sent[2]
            .header("user-agent")
            .unwrap()
            .starts_with("codex_cli_rs/0.169.1")
    );
    assert!(sent[2].header("session-id").is_some());
    assert_eq!(sent[2].header("session-id"), sent[2].header("thread-id"));
    assert_eq!(
        sent[2].header("x-codex-routing-hint"),
        Some("model=gpt-5.4;tier=priority")
    );
    let sent_payload = sent[2].json();
    assert_eq!(sent_payload["stream"], true);
    assert_eq!(sent_payload["store"], false);
    assert_eq!(sent_payload["service_tier"], "priority");
    assert_eq!(sent_payload["tool_choice"], "auto");
    assert!(sent_payload.get("max_output_tokens").is_none());
    assert_eq!(
        sent[3].url,
        "https://chatgpt.com/backend-api/codex/models?client_version=0.169.1"
    );
    assert_eq!(
        sent[3].header("authorization"),
        Some(format!("Bearer {new_jwt}").as_str())
    );
    assert_eq!(sent[4].url, "https://chatgpt.com/backend-api/wham/usage");
}
