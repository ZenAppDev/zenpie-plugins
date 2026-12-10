//! `observer-otel` 的真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_batches_events_and_exports_otlp_traces_and_metrics() {
    let idle = Fixture::new(&[]);
    let desc = idle
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("describe");
    assert_eq!(desc["status"]["tone"], "neutral");

    let fx = Fixture::with_settings(
        &[("observer-otel-auth", "otlp_secret_token")],
        json!({
            "endpoint": "https://otlp.example.com",
            "service_name": "zenpie-dev",
            "batch_size": 2,
            "export_traces": true,
            "export_metrics": true
        }),
    );
    fx.grant_hosts(&["otlp.example.com"]);

    // 1st event buffers in storage without HTTP export yet
    fx.observer(
        "on-event",
        json!({
            "event-type": "request.completed",
            "payload": {
                "request_id": "req_1",
                "surface": "inference",
                "agent_id": "claude",
                "model": "gpt-5",
                "status": 200,
                "latency_ms": 120,
                "timestamp_ms": 1_765_324_800_000u64,
                "usage": { "input_tokens": 500, "output_tokens": 200 }
            }
        }),
    )
    .await
    .expect("event 1");
    assert!(fx.http.sent().is_empty());

    // 2nd event hits batch_size=2 -> exports /v1/traces then /v1/metrics
    fx.http.push(Reply::json(200, &json!({})));
    fx.http.push(Reply::json(200, &json!({})));
    fx.observer(
        "on-event",
        json!({
            "event-type": "mcp.tool_called",
            "payload": {
                "request_id": "req_2",
                "agent_id": "claude",
                "tool_id": "github:search_code",
                "latency_ms": 45,
                "timestamp_ms": 1_765_324_800_500u64,
                "ok": true
            }
        }),
    )
    .await
    .expect("event 2");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].url, "https://otlp.example.com/v1/traces");
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer otlp_secret_token")
    );
    assert_eq!(
        sent[0].json()["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(sent[1].url, "https://otlp.example.com/v1/metrics");

    // 3rd event buffered, then flushed via `flush_now` action
    fx.observer(
        "on-event",
        json!({
            "event-type": "request.failed",
            "payload": {
                "request_id": "req_3",
                "error_code": "timeout",
                "latency_ms": 300,
                "timestamp_ms": 1_765_324_801_000u64
            }
        }),
    )
    .await
    .expect("event 3");
    fx.http.push(Reply::json(200, &json!({})));
    fx.http.push(Reply::json(200, &json!({})));
    let flushed = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "flush_now" } }),
        )
        .await
        .expect("flush_now");
    assert_eq!(flushed["exported"], 1);

    // test_export action sends synthetic healthcheck span
    fx.http.push(Reply::json(200, &json!({})));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_export" } }),
        )
        .await
        .expect("test_export");
    assert_eq!(tested["status"], 200);

    // render-view reports exported count
    let view = fx
        .call("ui-decl", "render-view", json!({}))
        .await
        .expect("render-view");
    assert_eq!(view["status"]["tone"], "ok");
    assert!(
        view["status"]["summary"]
            .as_str()
            .unwrap()
            .contains("Exported 3 spans")
    );
}
