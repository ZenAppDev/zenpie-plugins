//! `provider-xai` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_all_protocols_and_populates_web_search_quirk() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "xai");
    assert_eq!(listed[0]["quota_supported"], false);

    let fx = Fixture::new(&[("xai", "xai-test-key-1")]);

    // OpenAI Responses
    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let r = fx
        .inference(
            "xai",
            json!({}),
            "/v1/responses",
            &[("authorization", "Bearer local")],
            br#"{"model":"grok-4","input":"hi"}"#,
        )
        .await
        .expect("responses");
    assert_eq!(r.status, 200);
    assert_eq!(fx.http.sent()[0].url, "https://api.x.ai/v1/responses");
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer xai-test-key-1")
    );

    // Anthropic Messages
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let m = fx
        .inference("xai", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("messages");
    assert_eq!(m.status, 200);
    assert_eq!(fx.http.sent()[1].url, "https://api.x.ai/v1/messages");
    assert_eq!(
        fx.http.sent()[1].header("x-api-key"),
        Some("xai-test-key-1")
    );

    // Models with web_search metadata
    fx.http
        .push(Reply::json(200, &json!({"data": [{"id": "grok-4"}]})));
    let models = fx
        .provider("models", json!({"provider-id": "xai", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(
        models[0]["web_search"]["quirks"],
        json!(["omit_include_sources"])
    );
}
