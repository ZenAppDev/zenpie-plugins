//! `provider-nvidia` 真实 `wasmi` 端到端测试（合入 `zenpie-plugins` 后重命名为 `tests/wasm.rs`）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_chat_and_models() {
    let fx = Fixture::with_settings(&[("nvidia", "nvapi-test-1")], json!({}));
    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "nvidia");

    fx.http.push(Reply::json(200, &json!({"choices": []})));
    let resp = fx
        .inference("nvidia", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect("chat");
    assert_eq!(resp.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://integrate.api.nvidia.com/v1/chat/completions"
    );

    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "deepseek-ai/deepseek-r1"}]}),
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
}
