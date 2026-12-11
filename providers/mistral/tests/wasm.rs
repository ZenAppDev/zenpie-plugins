//! `provider-mistral` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_chat_responses_embeddings_and_models() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "mistral");
    assert_eq!(
        listed[0]["protocols"],
        json!(["openai", "openai_responses"])
    );
    assert_eq!(listed[0]["quota_supported"], false);

    let fx = Fixture::new(&[("mistral", "mistral-test-key-1")]);

    // Embeddings
    fx.http.push(Reply::json(200, &json!({"data": []})));
    let emb = fx
        .inference(
            "mistral",
            json!({}),
            "/v1/embeddings",
            &[("authorization", "Bearer local")],
            br#"{"model":"mistral-embed","input":"hi"}"#,
        )
        .await
        .expect("embeddings");
    assert_eq!(emb.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://api.mistral.ai/v1/embeddings"
    );
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer mistral-test-key-1")
    );

    // Models
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "mistral-large-latest"}, {"id": "mistral-embed"}]}),
    ));
    let models = fx
        .provider("models", json!({"provider-id": "mistral", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(models.as_array().expect("arr").len(), 2);
    assert_eq!(models[1]["protocols"], json!(["embeddings"]));
}
