//! `provider-vercel` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_decisions_anthropic_and_parses_credits_with_token_pass() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "vercel");
    assert_eq!(listed[0]["quota_supported"], true);

    let fx = Fixture::new(&[("vercel", "vck_test_1")]);

    // /v1/systemone -> /v1/decisions
    fx.http
        .push(Reply::json(200, &json!({"decision": "allow"})));
    let d = fx
        .inference(
            "vercel",
            json!({}),
            "/v1/systemone",
            &[("authorization", "Bearer local")],
            br#"{"model":"systemone","input":"test"}"#,
        )
        .await
        .expect("systemone");
    assert_eq!(d.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://ai-gateway.vercel.sh/v1/decisions"
    );
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer vck_test_1")
    );

    // /v1/messages -> Anthropic
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let m = fx
        .inference("vercel", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("messages");
    assert_eq!(m.status, 200);
    assert_eq!(
        fx.http.sent()[1].url,
        "https://ai-gateway.vercel.sh/v1/messages"
    );
    assert_eq!(fx.http.sent()[1].header("x-api-key"), Some("vck_test_1"));

    // /v1/credits -> balance + Token Pass aside window
    fx.http.push(Reply::json(
        200,
        &json!({
            "balance": "19.75",
            "token_pass": {
                "remaining": 3.5,
                "resets_at": "2027-01-01T00:00:00Z"
            }
        }),
    ));
    let q = fx
        .provider("quota", json!({"provider-id": "vercel", "cred": {}}))
        .await
        .expect("quota");
    assert_eq!(q["currency"], "USD");
    assert_eq!(q["balance"], 19.75);
    assert_eq!(q["display"], "$19.75");
    assert_eq!(q["windows"][0]["name"], "Token Pass");
    assert_eq!(q["windows"][0]["aside"], true);
    assert_eq!(q["windows"][0]["resets_at"], "2027-01-01T00:00:00Z");
    assert_eq!(q["windows"][0]["remaining"], 3.5);
}
