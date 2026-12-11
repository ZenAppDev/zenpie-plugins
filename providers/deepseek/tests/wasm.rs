//! `provider-deepseek` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_openai_anthropic_models_quota_and_test_action() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "deepseek");

    let fx = Fixture::with_settings(&[("deepseek", "sk-ds-live-1")], json!({}));
    fx.http.push(Reply::json(
        200,
        &json!({"choices": [{"message": {"content": "hello"}}]}),
    ));
    let resp = fx
        .inference(
            "deepseek",
            json!({}),
            "/v1/chat/completions",
            &[
                ("authorization", "Bearer gateway"),
                ("user-agent", "codex/1.0"),
            ],
            br#"{"model":"deepseek-chat","messages":[]}"#,
        )
        .await
        .expect("chat");
    assert_eq!(resp.status, 200);
    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://api.deepseek.com/v1/chat/completions");
    assert_eq!(sent[0].header("authorization"), Some("Bearer sk-ds-live-1"));
    assert_eq!(sent[0].header("user-agent"), Some("codex/1.0"));

    // Responses & Anthropic Messages / count_tokens paths
    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let rresp = fx
        .inference("deepseek", json!({}), "/v1/responses", &[], br#"{}"#)
        .await
        .expect("responses");
    assert_eq!(rresp.status, 200);
    assert_eq!(
        fx.http.sent()[1].url,
        "https://api.deepseek.com/v1/responses"
    );
    assert_eq!(
        fx.http.sent()[1].header("authorization"),
        Some("Bearer sk-ds-live-1")
    );

    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let mresp = fx
        .inference("deepseek", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("messages");
    assert_eq!(mresp.status, 200);
    assert_eq!(
        fx.http.sent()[2].url,
        "https://api.deepseek.com/anthropic/v1/messages"
    );
    assert_eq!(fx.http.sent()[2].header("x-api-key"), Some("sk-ds-live-1"));

    fx.http.push(Reply::json(200, &json!({"input_tokens": 12})));
    let cresp = fx
        .inference(
            "deepseek",
            json!({}),
            "/v1/messages/count_tokens",
            &[],
            br#"{}"#,
        )
        .await
        .expect("count_tokens");
    assert_eq!(cresp.status, 200);
    assert_eq!(
        fx.http.sent()[3].url,
        "https://api.deepseek.com/anthropic/v1/messages/count_tokens"
    );
    assert_eq!(fx.http.sent()[3].header("x-api-key"), Some("sk-ds-live-1"));

    // test_connection action
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "deepseek-chat"}, {"id": "deepseek-reasoner"}]}),
    ));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_connection" } }),
        )
        .await
        .expect("test_connection");
    assert_eq!(tested["models_count"], 2);

    // quota
    fx.http.push(Reply::json(
        200,
        &json!({
            "is_available": true,
            "balance_infos": [{"currency": "USD", "total_balance": "12.34", "granted_balance": "0.00", "topped_up_balance": "12.34"}]
        }),
    ));
    let q = fx
        .provider("quota", json!({"provider-id": "deepseek", "cred": {}}))
        .await
        .expect("quota");
    assert_eq!(q["balance"], 12.34);
    assert_eq!(q["currency"], "USD");
    assert_eq!(q["top_up"], 12.34);
    assert_eq!(q["bonus"], 0.0);
    assert_eq!(q["display"], "$12.34");
    assert_eq!(q["healthy"], true);
}
