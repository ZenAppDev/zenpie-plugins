//! `provider-azure` 真实 `wasmi` 端到端测试（合入 `zenpie-plugins` 后重命名为 `tests/wasm.rs`）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_normalizes_endpoint_uses_api_key_and_discovers_deployments() {
    let fx = Fixture::with_settings(&[("azure", "az-secret-1")], json!({ "endpoint": "my-res" }));
    fx.grant_hosts(&["my-res.openai.azure.com"]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "azure");
    assert_eq!(
        listed[0]["default_base_url"],
        "https://my-res.openai.azure.com/openai/v1"
    );

    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let resp = fx
        .inference(
            "azure",
            json!({}),
            "/v1/responses",
            &[("authorization", "Bearer must-strip")],
            br#"{"model":"gpt-5-deploy","input":"hi"}"#,
        )
        .await
        .expect("responses");
    assert_eq!(resp.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://my-res.openai.azure.com/openai/v1/responses"
    );
    assert_eq!(fx.http.sent()[0].header("api-key"), Some("az-secret-1"));
    assert_eq!(fx.http.sent()[0].header("authorization"), None);

    // deployments returns 404 -> falls back to /openai/v1/models
    fx.http
        .push(Reply::json(404, &json!({"error": "disabled"})));
    fx.http
        .push(Reply::json(200, &json!({"data": [{"id": "gpt-5-deploy"}]})));
    let models = fx
        .provider("models", json!({"provider-id": "azure", "cred": {}}))
        .await
        .expect("models fallback");
    assert_eq!(models[0]["id"], "gpt-5-deploy");
    assert_eq!(
        fx.http.sent()[1].url,
        "https://my-res.openai.azure.com/openai/deployments?api-version=2022-12-01"
    );
    assert_eq!(
        fx.http.sent()[2].url,
        "https://my-res.openai.azure.com/openai/v1/models"
    );
}
