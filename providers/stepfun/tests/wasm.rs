//! `provider-stepfun` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_stepfun_plan_and_payg_across_cn_and_global() {
    let fx = Fixture::new(&[
        ("stepfun-plan-cn", "sk-step-plan-cn"),
        ("stepfun-cn", "sk-step-cn"),
        ("stepfun-plan-global", "sk-step-plan-global"),
        ("stepfun-global", "sk-step-global"),
    ]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().expect("arr").len(), 4);

    fx.http.push(Reply::json(200, &json!({"id": "c1"})));
    fx.http.push(Reply::json(200, &json!({"id": "m1"})));
    fx.http.push(Reply::json(200, &json!({"id": "c2"})));
    fx.http.push(Reply::json(200, &json!({"id": "m2"})));

    fx.inference(
        "stepfun-plan-cn",
        json!({}),
        "/v1/chat/completions",
        &[],
        b"{}",
    )
    .await
    .expect("plan cn chat");
    fx.inference("stepfun-cn", json!({}), "/v1/messages", &[], b"{}")
        .await
        .expect("payg cn messages");
    fx.inference("stepfun-plan-global", json!({}), "/v1/messages", &[], b"{}")
        .await
        .expect("plan global messages");
    fx.inference(
        "stepfun-global",
        json!({}),
        "/v1/chat/completions",
        &[],
        b"{}",
    )
    .await
    .expect("payg global chat");

    let sent = fx.http.sent();
    assert_eq!(
        sent[0].url,
        "https://api.stepfun.com/step_plan/v1/chat/completions"
    );
    assert_eq!(sent[1].url, "https://api.stepfun.com/v1/messages");
    assert_eq!(sent[1].header("x-api-key"), Some("sk-step-cn"));
    assert_eq!(sent[2].url, "https://api.stepfun.ai/step_plan/v1/messages");
    assert_eq!(sent[3].url, "https://api.stepfun.ai/v1/chat/completions");

    // Step Plan usage & PAYG accounts quota
    fx.http.push(Reply::json(
        200,
        &json!({
            "plan": {"name": "Step Plan", "subscription": {"expires_at_ms": 1798675200000_i64}},
            "quota": {
                "allowed": true,
                "windows": [{"name": "5h", "used": 10, "limit": 100}],
                "credit_buckets": [{"used": 5, "limit": 20}]
            }
        }),
    ));
    let pq = fx
        .provider("quota", json!({"provider-id": "stepfun-plan-global"}))
        .await
        .expect("plan quota");
    assert_eq!(pq["windows"][1]["name"], "Credits");
    assert_eq!(pq["windows"][1]["used"], 5.0);

    fx.http.push(Reply::json(
        200,
        &json!({"total_cash_balance": 20.0, "total_voucher_balance": 5.0}),
    ));
    let bq = fx
        .provider("quota", json!({"provider-id": "stepfun-cn"}))
        .await
        .expect("cn balance");
    assert_eq!(bq["balance"], 25.0);
    assert_eq!(bq["currency"], "CNY");
}
