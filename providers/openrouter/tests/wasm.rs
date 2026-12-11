//! `provider-openrouter` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_with_attribution_and_fetches_models_and_credits() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "openrouter");

    let fx = Fixture::with_settings(
        &[("openrouter", "sk-or-v1-test")],
        json!({
            "app_name": "ZenPieStudio",
            "site_url": "https://zenpie.dev"
        }),
    );

    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let resp = fx
        .inference(
            "openrouter",
            json!({}),
            "/v1/responses",
            &[("authorization", "Bearer local")],
            br#"{"model":"openai/gpt-5","input":"hi"}"#,
        )
        .await
        .expect("responses");
    assert_eq!(resp.status, 200);
    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://openrouter.ai/api/v1/responses");
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer sk-or-v1-test")
    );
    assert_eq!(sent[0].header("x-title"), Some("ZenPieStudio"));
    assert_eq!(sent[0].header("http-referer"), Some("https://zenpie.dev"));

    // systemone passthrough
    fx.http
        .push(Reply::json(200, &json!({"decision": "allow"})));
    let sys_resp = fx
        .inference(
            "openrouter",
            json!({}),
            "/v1/systemone",
            &[],
            br#"{"model":"systemone-v1","input":{}}"#,
        )
        .await
        .expect("systemone");
    assert_eq!(sys_resp.status, 200);
    assert_eq!(
        fx.http.sent()[1].url,
        "https://openrouter.ai/api/v1/systemone"
    );

    // test_connection action
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "openai/gpt-5", "context_length": 400_000}]}),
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

    // credits quota + optional /api/v1/key free-model daily window
    fx.http.push(Reply::json(
        200,
        &json!({"data": {"total_credits": 25.0, "total_usage": 4.25}}),
    ));
    fx.http
        .push(Reply::json(200, &json!({"data": {"is_free_tier": true}})));
    let q = fx
        .provider("quota", json!({"provider-id": "openrouter", "cred": {}}))
        .await
        .expect("quota");
    assert_eq!(q["balance"], 20.75);
    assert_eq!(q["currency"], "USD");
    assert_eq!(q["top_up"], 25.0);
    assert_eq!(q["display"], "$20.75");
    assert_eq!(q["healthy"], true);
    assert_eq!(q["windows"][0]["limit"], 50.0);
    assert_eq!(q["windows"][0]["aside"], true);
}
