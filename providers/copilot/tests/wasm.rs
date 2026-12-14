//! `provider-copilot` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_device_code_models_call_and_refresh() {
    let fx = Fixture::new(&[]);
    fx.set_settings("default", json!({ "client_id": "Iv1.test_client" }));

    // 1. list-providers metadata contract
    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "copilot");
    assert_eq!(
        listed[0]["default_base_url"],
        "https://api.githubcopilot.com"
    );
    assert!(listed[0].get("endpoint").is_none());
    assert_eq!(listed[0]["auth"], json!(["device_code"]));

    // 2. Device-code authorize -> pending -> approved
    fx.http.push(Reply::json(
        200,
        &json!({
            "device_code": "dc_gh_1",
            "user_code": "GHCP-1234",
            "verification_uri": "https://github.com/login/device",
            "interval": 5,
            "expires_in": 900
        }),
    ));
    let auth = fx
        .provider("authorize", json!({"provider-id": "copilot"}))
        .await
        .expect("authorize");
    assert_eq!(auth["auth_id"], "dc_gh_1");
    assert_eq!(auth["user_code"], "GHCP-1234");

    fx.http
        .push(Reply::json(200, &json!({"error": "authorization_pending"})));
    let pending = fx
        .provider("finish", json!({"auth-id": "dc_gh_1"}))
        .await
        .expect_err("pending");
    assert_eq!(pending.code.as_wit(), "refused");

    fx.http
        .push(Reply::json(200, &json!({"access_token": "gho_live_1"})));
    let cred = fx
        .provider("finish", json!({"auth-id": "dc_gh_1"}))
        .await
        .expect("finish");
    assert_eq!(cred["github_token"], "gho_live_1");

    // 3. models + call + 401 short-lived token refresh
    let stored = cred.to_string();
    let fx2 = Fixture::new(&[("copilot", stored.as_str())]);

    // First call fetches copilot token -> gets 401 -> refreshes copilot token -> succeeds
    fx2.http
        .push(Reply::json(200, &json!({"token": "cp_old_tok"})));
    fx2.http
        .push(Reply::json(401, &json!({"error": "expired"})));
    fx2.http
        .push(Reply::json(200, &json!({"token": "cp_new_tok"})));
    fx2.http
        .push(Reply::json(200, &json!({"id": "chatcmpl_1"})));

    let resp = fx2
        .inference(
            "copilot",
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{"model":"gpt-4.1","messages":[]}"#,
        )
        .await
        .expect("call ok");
    assert_eq!(resp.status, 200);

    // Subsequent models reuses cached cp_new_tok without re-fetching copilot_internal/v2/token
    fx2.http.push(Reply::json(
        200,
        &json!({
            "data": [
                {
                    "id": "gpt-4.1",
                    "name": "GPT-4.1",
                    "capabilities": { "type": "chat" }
                }
            ]
        }),
    ));
    let models = fx2
        .provider("models", json!({"provider-id": "copilot", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(models.as_array().expect("arr").len(), 1);
    assert_eq!(models[0]["id"], "gpt-4.1");

    // Path injection rejected
    let bad_path = fx2
        .inference(
            "copilot",
            json!({}),
            "/v1/chat/completions#evil",
            &[],
            b"{}",
        )
        .await
        .expect_err("bad path");
    assert_eq!(bad_path.code.as_wit(), "invalid-input");

    let sent = fx2.http.sent();
    assert_eq!(
        sent[0].url,
        "https://api.github.com/copilot_internal/v2/token"
    );
    assert_eq!(
        sent[1].url,
        "https://api.githubcopilot.com/chat/completions"
    );
    assert_eq!(sent[1].header("authorization"), Some("Bearer cp_old_tok"));
    assert_eq!(sent[3].header("authorization"), Some("Bearer cp_new_tok"));
    assert_eq!(sent[4].url, "https://api.githubcopilot.com/models");
    assert_eq!(sent[4].header("authorization"), Some("Bearer cp_new_tok"));
}
