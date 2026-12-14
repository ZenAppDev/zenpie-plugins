//! `provider-aihubmix` 真实 `wasmi` 端到端测试（合入 `zenpie-plugins` 后重命名为 `tests/wasm.rs`）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_openai_anthropic_and_models() {
    let fx = Fixture::with_settings(&[("aihubmix", "sk-ahm-1")], json!({}));
    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "aihubmix");

    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let m = fx
        .inference("aihubmix", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("messages");
    assert_eq!(m.status, 200);
    assert_eq!(fx.http.sent()[0].url, "https://aihubmix.com/v1/messages");
    assert_eq!(fx.http.sent()[0].header("x-api-key"), Some("sk-ahm-1"));

    fx.http
        .push(Reply::json(200, &json!({"data": [{"id": "gpt-5"}]})));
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
