//! `provider-kimi` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_kimi_coding_and_moonshot_with_quota() {
    let fx = Fixture::new(&[
        ("kimi-code-cn", "sk-kimi-code-cn"),
        ("kimi-code-global", "sk-kimi-code-global"),
        ("kimi-cn", "sk-moonshot-cn"),
        ("kimi-global", "sk-moonshot-global"),
    ]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().expect("arr").len(), 4);

    fx.http.push(Reply::json(200, &json!({"id": "m1"})));
    fx.http.push(Reply::json(200, &json!({"id": "c1"})));
    fx.http.push(Reply::json(200, &json!({"id": "m2"})));

    fx.inference("kimi-code-cn", json!({}), "/v1/messages", &[], b"{}")
        .await
        .expect("code cn messages");
    fx.inference(
        "kimi-code-global",
        json!({}),
        "/v1/chat/completions",
        &[],
        b"{}",
    )
    .await
    .expect("code global chat");
    fx.inference("kimi-cn", json!({}), "/v1/messages", &[], b"{}")
        .await
        .expect("payg cn messages");

    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://api.kimi.com/coding/v1/messages");
    assert_eq!(sent[0].header("x-api-key"), Some("sk-kimi-code-cn"));
    assert_eq!(
        sent[1].url,
        "https://api.kimi.ai/coding/v1/chat/completions"
    );
    assert_eq!(sent[2].url, "https://api.moonshot.cn/anthropic/v1/messages");

    // Coding usages & Moonshot balance
    fx.http.push(Reply::json(
        200,
        &json!({
            "usages": {
                "limit_5h": {"used": 10, "limit": 100},
                "limit_7d": {"used": 40, "limit": 500}
            },
            "boosterWallet": {"used": 2, "limit": 20}
        }),
    ));
    let cq = fx
        .provider("quota", json!({"provider-id": "kimi-code-cn"}))
        .await
        .expect("coding quota");
    assert_eq!(cq["windows"][0]["name"], "5 小时");
    assert_eq!(cq["windows"][2]["aside"], true);

    fx.http.push(Reply::json(
        200,
        &json!({
            "status": true,
            "data": {"available_balance": 99.5, "cash_balance": 90.0, "voucher_balance": 9.5}
        }),
    ));
    let bq = fx
        .provider("quota", json!({"provider-id": "kimi-global"}))
        .await
        .expect("payg balance");
    assert_eq!(bq["balance"], 99.5);
    assert_eq!(bq["currency"], "USD");
}
