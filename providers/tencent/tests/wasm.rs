//! `provider-tencent` 真实 `wasmi` 端到端测试（合入 `zenpie-plugins` 后重命名为 `tests/wasm.rs`）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_plan_cn_and_intl_channels() {
    let fx = Fixture::with_settings(
        &[("tencent-plan", "sk-tp-cn"), ("tencent-intl", "sk-intl-1")],
        json!({}),
    );

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().map(Vec::len), Some(4));

    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let r = fx
        .inference("tencent-plan", json!({}), "/v1/responses", &[], br#"{}"#)
        .await
        .expect("plan responses");
    assert_eq!(r.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://tokenhub.tencentmaas.com/plan/v3/responses"
    );

    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let m = fx
        .inference("tencent-intl", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("intl messages");
    assert_eq!(m.status, 200);
    assert_eq!(
        fx.http.sent()[1].url,
        "https://tokenhub-intl.tencentmaas.com/v1/messages"
    );

    // 404 on plan /models falls back to curated list
    fx.http
        .push(Reply::json(404, &json!({"error": "not found"})));
    let models = fx
        .provider("models", json!({"provider-id": "tencent-plan", "cred": {}}))
        .await
        .expect("fallback models");
    assert!(models.as_array().is_some_and(|a| !a.is_empty()));
}
