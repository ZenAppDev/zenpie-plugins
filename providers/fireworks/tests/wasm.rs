//! `provider-fireworks` 真实 `wasmi` 端到端测试（合入 `zenpie-plugins` 后重命名为 `tests/wasm.rs`）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_payg_and_nexus() {
    let fx = Fixture::with_settings(
        &[("fireworks", "fw_payg"), ("fireworks-nexus", "fw_nexus")],
        json!({}),
    );

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().map(Vec::len), Some(2));

    fx.http.push(Reply::json(200, &json!({"choices": []})));
    let r = fx
        .inference(
            "fireworks",
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{}"#,
        )
        .await
        .expect("payg chat");
    assert_eq!(r.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://api.fireworks.ai/inference/v1/chat/completions"
    );

    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let m = fx
        .inference("fireworks-nexus", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("nexus messages");
    assert_eq!(m.status, 200);
    assert_eq!(
        fx.http.sent()[1].url,
        "https://api.fireworks.ai/inference/v1/messages"
    );
    assert_eq!(fx.http.sent()[1].header("x-api-key"), Some("fw_nexus"));

    let nexus_models = fx
        .provider(
            "models",
            json!({"provider-id": "fireworks-nexus", "cred": {}}),
        )
        .await
        .expect("nexus models");
    assert_eq!(nexus_models[0]["id"], "auto");
}
