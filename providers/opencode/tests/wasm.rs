//! `provider-opencode` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn routes_go_and_payg_with_honest_ua_session_and_go_quota() {
    let fx = Fixture::with_settings(&[], json!({}));
    fx.set_pool("opencode-go", &["oc_sk_go_key"]);
    fx.set_pool("opencode", &["oc_sk_payg_key"]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list");
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(listed[0]["id"], "opencode-go");
    assert_eq!(listed[1]["id"], "opencode");

    fx.http.push(Reply::json(
        200,
        &json!({"choices": [{"message": {"content": "hi"}}]}),
    ));
    let r = fx
        .inference(
            "opencode-go",
            json!({}),
            "/v1/chat/completions",
            &[
                ("authorization", "Bearer gw"),
                ("user-agent", "OpenAI/JS 4.0"),
            ],
            br#"{"model":"kimi-k3","messages":[{"role":"user","content":"hi"}]}"#,
        )
        .await
        .expect("go chat");
    assert_eq!(r.status, 200);
    let sent = fx.http.sent();
    assert_eq!(
        sent[0].url,
        "https://opencode.ai/zen/go/v1/chat/completions"
    );
    assert_eq!(sent[0].header("authorization"), Some("Bearer oc_sk_go_key"));
    assert_eq!(
        sent[0].header("user-agent"),
        Some(concat!("zenpie-opencode/", env!("CARGO_PKG_VERSION")))
    );
    assert!(sent[0].header("x-opencode-client").is_none());
    assert!(sent[0].header("x-opencode-session").is_some());

    fx.http.push(Reply::json(
        200,
        &json!({"id": "msg_1", "content": [{"type": "text", "text": "ok"}]}),
    ));
    let m = fx
        .inference(
            "opencode",
            json!({}),
            "/v1/messages",
            &[("user-agent", "claude-cli/2.0")],
            br#"{"model":"claude-haiku-5-5","max_tokens":64,"messages":[]}"#,
        )
        .await
        .expect("payg messages");
    assert_eq!(m.status, 200);
    let s1 = &fx.http.sent()[1];
    assert_eq!(s1.url, "https://opencode.ai/zen/v1/messages");
    assert_eq!(s1.header("x-api-key"), Some("oc_sk_payg_key"));
    assert_eq!(s1.header("authorization"), Some("Bearer oc_sk_payg_key"));
    assert_eq!(s1.header("user-agent"), Some("claude-cli/2.0"));

    fx.http.push(Reply::json(
        200,
        &json!({
            "usage": {
                "rolling": {"status": "ok", "percent": 12, "resetsAt": "2026-11-21T15:00:00.000Z"},
                "weekly": {"status": "ok", "percent": 20, "resetsAt": "2026-11-23T00:00:00.000Z"},
                "monthly": {"status": "ok", "percent": 40, "resetsAt": "2026-12-01T00:00:00.000Z"}
            }
        }),
    ));
    let q = fx
        .provider("quota", json!({"provider-id": "opencode-go", "cred": {}}))
        .await
        .expect("go quota");
    assert_eq!(q["status"], "ok");
    assert_eq!(q["windows"].as_array().unwrap().len(), 3);

    let q_payg = fx
        .provider("quota", json!({"provider-id": "opencode", "cred": {}}))
        .await
        .expect("payg quota");
    assert_eq!(q_payg["status"], "unsupported");

    fx.http.push(Reply::json(
        200,
        &json!({"data": [
            {"id": "kimi-k3", "type": "chat", "recommended_api": "chat-completions", "api": {"chat-completions": {}}},
            {"id": "big-pickle", "type": "chat", "recommended_api": "chat-completions", "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}}, "api": {"chat-completions": {}}}
        ]}),
    ));
    let models = fx
        .provider("models", json!({"provider-id": "opencode-go", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(models.as_array().unwrap().len(), 1);
    assert_eq!(models[0]["id"], "kimi-k3");

    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "kimi-k3"}, {"id": "glm-5.3"}]}),
    ));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {"action": "test_connection", "provider_id": "opencode-go"}}),
        )
        .await
        .expect("test_connection");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["models_count"], 2);
}
