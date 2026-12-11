//! `provider-groq` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_openai_prefix_and_fetches_models() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "groq");
    assert_eq!(
        listed[0]["protocols"],
        json!(["openai", "openai_responses"])
    );
    assert_eq!(listed[0]["quota_supported"], false);

    let fx = Fixture::new(&[("groq", "gsk_test_1")]);

    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let resp = fx
        .inference(
            "groq",
            json!({}),
            "/v1/responses",
            &[("authorization", "Bearer local")],
            br#"{"model":"openai/gpt-oss-120b","input":"hi"}"#,
        )
        .await
        .expect("responses");
    assert_eq!(resp.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://api.groq.com/openai/v1/responses"
    );
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer gsk_test_1")
    );

    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "llama-3.3-70b-versatile", "context_window": 131_072}]}),
    ));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_connection" } }),
        )
        .await
        .expect("test_connection");
    assert_eq!(tested["models_count"], 1);
    assert_eq!(
        fx.http.sent()[1].url,
        "https://api.groq.com/openai/v1/models"
    );
}
