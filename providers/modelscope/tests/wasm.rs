//! `provider-modelscope` 真实 `wasmi` 端到端测试（合入 `zenpie-plugins` 后重命名为 `tests/wasm.rs`）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_chat_responses_and_models() {
    let fx = Fixture::with_settings(&[("modelscope", "ms-token-1")], json!({}));
    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "modelscope");

    fx.http.push(Reply::json(200, &json!({"choices": []})));
    let resp = fx
        .inference(
            "modelscope",
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{}"#,
        )
        .await
        .expect("chat");
    assert_eq!(resp.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://api-inference.modelscope.cn/v1/chat/completions"
    );

    let unsup = fx
        .inference("modelscope", json!({}), "/v1/responses", &[], br#"{}"#)
        .await
        .expect_err("responses unsupported");
    assert_eq!(format!("{:?}", unsup.code), "InvalidInput");

    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "Qwen/Qwen3-Coder-480B-A35B-Instruct"}]}),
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
