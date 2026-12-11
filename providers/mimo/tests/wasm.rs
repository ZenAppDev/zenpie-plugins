//! `provider-mimo` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_core::Health;
use zenpie_host::bus::ErrorCode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_mimo_plan_and_payg_models_quota_and_actions() {
    let fx = Fixture::new(&[
        ("mimo-plan-cn", "tp-test-cn"),
        ("mimo-plan-sgp", "ttp-test-sgp"),
        ("mimo", "sk-test-payg"),
    ]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().expect("arr").len(), 4);

    // 1. Token Plan CN Anthropic Messages + /v1/responses
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let r1 = fx
        .inference(
            "mimo-plan-cn",
            json!({}),
            "/v1/messages",
            &[("user-agent", "claude-cli/2.1")],
            br#"{"model":"mimo-v2.6-pro"}"#,
        )
        .await
        .expect("plan messages");
    assert_eq!(r1.status, 200);
    let r2 = fx
        .inference(
            "mimo-plan-sgp",
            json!({}),
            "/v1/responses",
            &[],
            br#"{"model":"mimo-v2.6-flash","input":"hi"}"#,
        )
        .await
        .expect("plan responses");
    assert_eq!(r2.status, 200);

    // 2. PAYG /v1/embeddings
    fx.http.push(Reply::json(200, &json!({"data": []})));
    let r3 = fx
        .inference("mimo", json!({}), "/v1/embeddings", &[], br#"{}"#)
        .await
        .expect("payg embeddings");
    assert_eq!(r3.status, 200);

    let sent = fx.http.sent();
    assert_eq!(
        sent[0].url,
        "https://token-plan-cn.xiaomimimo.com/anthropic/v1/messages"
    );
    assert_eq!(sent[0].header("x-api-key"), Some("tp-test-cn"));
    assert_eq!(sent[0].header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(sent[0].header("user-agent"), Some("claude-cli/2.1"));
    assert_eq!(
        sent[1].url,
        "https://token-plan-sgp.xiaomimimo.com/v1/responses"
    );
    assert_eq!(sent[1].header("authorization"), Some("Bearer ttp-test-sgp"));
    assert_eq!(sent[2].url, "https://api.xiaomimimo.com/v1/embeddings");
    assert_eq!(sent[2].header("authorization"), Some("Bearer sk-test-payg"));

    // 3. Token Plan /v1/models 404 回退到内置种子目录
    fx.http.push(Reply::raw(404, &[b"not found"]));
    let models = fx
        .provider("models", json!({"provider-id": "mimo-plan-cn"}))
        .await
        .expect("plan seed fallback");
    assert_eq!(models.as_array().expect("arr").len(), 3);
    assert_eq!(fx.health("mimo-plan-cn"), vec![Health::Healthy]);

    // 4. Token Plan quota & PAYG quota
    fx.http.push(Reply::json(
        200,
        &json!({
            "plan_code": "Pro",
            "period": {"start_at": "2026-12-01 00:00:00", "end_at": "2026-12-31 23:59:59"},
            "quota": {"total_credits": 500, "used_credits": 100, "remaining_credits": 400}
        }),
    ));
    let pq = fx
        .provider("quota", json!({"provider-id": "mimo-plan-cn"}))
        .await
        .expect("plan quota");
    assert_eq!(pq["windows"][0]["usage_percent"], 20.0);

    fx.http.push(Reply::json(
        200,
        &json!({
            "is_available": true,
            "balance_infos": [{"currency": "CNY", "total_available": 42.0, "cash_balance": 40.0, "gift_balance": 2.0}]
        }),
    ));
    let bq = fx
        .provider("quota", json!({"provider-id": "mimo"}))
        .await
        .expect("payg balance");
    assert_eq!(bq["balance"], 42.0);

    // 5. query_daily_usage action
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"request_count": 5, "input_tokens": 100, "output_tokens": 50}]}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"amount": 0.45, "currency": "CNY"}]}),
    ));
    let daily = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "query_daily_usage",
                    "inputs": {"start_date": "2026-12-01", "end_date": "2026-12-10"}
                }
            }),
        )
        .await
        .expect("daily usage");
    assert_eq!(daily["total_requests"], 5);
    assert_eq!(daily["total_cost"], 0.45);

    // 6. 前缀放错池在发请求前即拦截
    let fx_mismatch = Fixture::new(&[("mimo-plan-cn", "sk-wrong-prefix")]);
    let err = fx_mismatch
        .inference(
            "mimo-plan-cn",
            json!({}),
            "/v1/chat/completions",
            &[],
            b"{}",
        )
        .await
        .expect_err("mismatch");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert!(fx_mismatch.http.sent().is_empty());
}

#[tokio::test]
async fn stage4_clamps_oversized_max_completion_tokens_and_maps_thinking() {
    let fx = Fixture::new(&[("mimo", "sk-test-clamp"), ("mimo-plan-cn", "tp-test-clamp")]);

    // 1. /v1/chat/completions: 232000 -> 131072, reasoning_effort: "high" -> thinking.type = "enabled"
    fx.http.push(Reply::json(200, &json!({"id": "chat_1"})));
    let r1 = fx
        .inference(
            "mimo",
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{"model":"mimo-v2.6-pro","max_completion_tokens":232000,"reasoning_effort":"high","messages":[]}"#,
        )
        .await
        .expect("clamped chat");
    assert_eq!(r1.status, 200);

    // 2. /v1/messages: max_tokens 232000 -> 131072, budget_tokens 200000 -> 131071
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let r2 = fx
        .inference(
            "mimo-plan-cn",
            json!({}),
            "/v1/messages",
            &[],
            br#"{"model":"mimo-v2.6-pro","max_tokens":232000,"thinking":{"type":"enabled","budget_tokens":200000}}"#,
        )
        .await
        .expect("clamped messages");
    assert_eq!(r2.status, 200);

    // 3. /v1/responses: max_output_tokens 232000 -> 131072, reasoning.effort "off" -> "none"
    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let r3 = fx
        .inference(
            "mimo",
            json!({}),
            "/v1/responses",
            &[],
            br#"{"model":"mimo-v2.6-flash","max_output_tokens":232000,"reasoning":{"effort":"off"}}"#,
        )
        .await
        .expect("clamped responses");
    assert_eq!(r3.status, 200);

    // 4. 原本小于 131072 的输出上限保持原值不被放大
    fx.http.push(Reply::json(200, &json!({"id": "chat_2"})));
    let r4 = fx
        .inference(
            "mimo",
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{"model":"mimo-v2.6-pro","max_completion_tokens":8192,"messages":[]}"#,
        )
        .await
        .expect("small cap kept");
    assert_eq!(r4.status, 200);

    let sent = fx.http.sent();
    let b0 = sent[0].json();
    assert_eq!(b0["max_completion_tokens"], 131_072);
    assert!(b0.get("reasoning_effort").is_none());
    assert_eq!(b0["thinking"], json!({"type": "enabled"}));

    let b1 = sent[1].json();
    assert_eq!(b1["max_tokens"], 131_072);
    assert_eq!(b1["thinking"]["budget_tokens"], 131_071);

    let b2 = sent[2].json();
    assert_eq!(b2["max_output_tokens"], 131_072);
    assert_eq!(b2["reasoning"]["effort"], "none");

    let b3 = sent[3].json();
    assert_eq!(b3["max_completion_tokens"], 8_192);

    // 5. /v1/models 404 回退种子目录也声明 131072 输出上限、["none","high"] 与显式 web_search
    fx.http.push(Reply::raw(404, &[b"not found"]));
    let models = fx
        .provider("models", json!({"provider-id": "mimo-plan-cn"}))
        .await
        .expect("plan seed");
    let arr = models.as_array().expect("arr");
    assert_eq!(
        arr[0]["limit"],
        json!({"context": 1_048_576, "output": 131_072})
    );
    assert_eq!(arr[0]["reasoning_efforts"], json!(["none", "high"]));
    assert_eq!(arr[0]["web_search"]["protocols"], json!([]));
}
