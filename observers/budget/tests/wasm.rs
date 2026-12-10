//! `observer-budget` 的真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_tracks_spend_fires_webhook_and_supports_actions() {
    let default_fx = Fixture::new(&[]);
    let initial = default_fx
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("describe");
    assert_eq!(initial["status"]["tone"], "neutral");

    let fx = Fixture::with_settings(
        &[("observer-budget-webhook", "whsec_live_123")],
        json!({
            "daily_budget_usd": 1.0,
            "warn_ratio": 0.5,
            "webhook_url": "https://hooks.example.com/budget",
            "model_rates": {
                "gpt-5": { "input_per_1m": 10.0, "output_per_1m": 40.0 }
            }
        }),
    );
    fx.grant_hosts(&["hooks.example.com"]);
    fx.http.push(Reply::json(200, &json!({"ok": true})));

    // 20k input ($0.20) + 10k output ($0.40) = $0.60 -> crosses warn threshold
    fx.observer(
        "on-event",
        json!({
            "event-type": "request.completed",
            "payload": {
                "schema_version": 1,
                "timestamp_ms": 1_765_324_800_000u64,
                "request_id": "req_1",
                "agent_id": "claude",
                "model": "gpt-5",
                "usage": { "input_tokens": 20_000, "output_tokens": 10_000 }
            }
        }),
    )
    .await
    .expect("on-event");
    fx.observer("flush", json!({})).await.expect("flush");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://hooks.example.com/budget");
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer whsec_live_123")
    );
    assert_eq!(sent[0].json()["severity"], "warn");

    let view = fx
        .call("ui-decl", "render-view", json!({}))
        .await
        .expect("render-view");
    assert_eq!(view["status"]["tone"], "warn");
    assert!(!view["status"]["notices"].as_array().unwrap().is_empty());

    // test_alert action
    fx.http.push(Reply::json(202, &json!({"accepted": true})));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_alert" } }),
        )
        .await
        .expect("test_alert");
    assert_eq!(tested["status"], 202);

    // export_ledger action
    let exported = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "export_ledger" } }),
        )
        .await
        .expect("export_ledger");
    assert_eq!(exported["ledger"]["total"]["requests"], 1);

    // reset_ledger action clears storage
    fx.call(
        "ui-decl",
        "invoke-action",
        json!({ "call": { "action": "reset_ledger" } }),
    )
    .await
    .expect("reset_ledger");
    assert!(fx.storage.read_json("ledger-v1.json").is_none());
}
