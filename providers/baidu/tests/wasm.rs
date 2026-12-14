//! `provider-baidu` 真实 `wasmi` 端到端测试（合入 `zenpie-plugins` 后重命名为 `tests/wasm.rs`）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_personal_team_and_payg_plans() {
    let fx = Fixture::with_settings(
        &[
            ("baidu-qianfan-personal", "bce-v3-personal"),
            ("baidu-qianfan", "bce-v3-payg"),
        ],
        json!({}),
    );

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().map(Vec::len), Some(3));

    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let r = fx
        .inference(
            "baidu-qianfan-personal",
            json!({}),
            "/v1/responses",
            &[("user-agent", "codex/1.0")],
            br#"{"model":"qianfan-code-latest","input":"hi"}"#,
        )
        .await
        .expect("personal responses");
    assert_eq!(r.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://qianfan.baidubce.com/v2/tokenplan/personal/responses"
    );
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer bce-v3-personal")
    );

    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let m = fx
        .inference("baidu-qianfan", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("payg messages");
    assert_eq!(m.status, 200);
    assert_eq!(
        fx.http.sent()[1].url,
        "https://qianfan.baidubce.com/anthropic/v1/messages"
    );
    assert_eq!(fx.http.sent()[1].header("x-api-key"), Some("bce-v3-payg"));

    // Token Plan returns curated models without HTTP round-trip
    let plan_models = fx
        .provider(
            "models",
            json!({"provider-id": "baidu-qianfan-personal", "cred": {}}),
        )
        .await
        .expect("plan models");
    assert!(plan_models.as_array().is_some_and(|a| !a.is_empty()));

    // PAYG fetches /v2/models
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "deepseek-v4-pro"}]}),
    ));
    let payg_models = fx
        .provider(
            "models",
            json!({"provider-id": "baidu-qianfan", "cred": {}}),
        )
        .await
        .expect("payg models");
    assert_eq!(payg_models[0]["id"], "deepseek-v4-pro");
    assert_eq!(
        fx.http.sent()[2].url,
        "https://qianfan.baidubce.com/v2/models"
    );
}
