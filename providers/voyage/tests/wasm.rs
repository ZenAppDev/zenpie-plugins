//! `provider-voyage` 真实 `wasmi` 端到端测试（合入 `zenpie-plugins` 后重命名为 `tests/wasm.rs`）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_embeddings_rerank_and_probe() {
    let fx = Fixture::with_settings(&[("voyage", "pa-test-1")], json!({}));
    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "voyage");

    fx.http
        .push(Reply::json(200, &json!({"data": [{"embedding": [0.1]}]})));
    let emb = fx
        .inference(
            "voyage",
            json!({}),
            "/v1/embeddings",
            &[],
            br#"{"model":"voyage-4","input":"hello"}"#,
        )
        .await
        .expect("embeddings");
    assert_eq!(emb.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://api.voyageai.com/v1/embeddings"
    );

    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"index": 0, "relevance_score": 0.9}]}),
    ));
    let rr = fx
        .inference(
            "voyage",
            json!({}),
            "/v1/rerank",
            &[],
            br#"{"model":"rerank-3","query":"q","documents":["a"]}"#,
        )
        .await
        .expect("rerank");
    assert_eq!(rr.status, 200);
    assert_eq!(fx.http.sent()[1].url, "https://api.voyageai.com/v1/rerank");

    fx.http
        .push(Reply::json(200, &json!({"data": [{"embedding": [0.1]}]})));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_connection" } }),
        )
        .await
        .expect("test_connection wrapped");
    assert_eq!(tested["ok"], true);

    fx.http
        .push(Reply::json(200, &json!({"data": [{"embedding": [0.2]}]})));
    let tested_flat = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "action": "test_connection" }),
        )
        .await
        .expect("test_connection flat");
    assert_eq!(tested_flat["ok"], true);
}
