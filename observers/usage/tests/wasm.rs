//! `observer-usage` 的真实 `wasmi` 端到端测试。

use serde_json::json;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn records_calibrated_usage_traces_volatile_preview_and_clears_cleanly() {
    let fx = Fixture::with_settings(
        &[],
        json!({
            "capture_prompt_preview": true,
            "max_preview_entries": 2,
            "max_traces": 50
        }),
    );

    let info = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "usage-recorder-info" } }),
        )
        .await
        .expect("usage-recorder-info");
    assert_eq!(info["capability"], "usage-recorder");

    let now_ms = 1_765_325_000_000u64;
    fx.observer(
        "on-event",
        json!({
            "event-type": "request.completed",
            "payload": {
                "schema_version": 1,
                "request_id": "req_wasm_1",
                "instance_id": "inst_local",
                "started_at_ms": now_ms - 2_000,
                "surface": "inference",
                "agent_id": "claude",
                "model": "claude-sonnet-4",
                "provider": "anthropic",
                "status": 200,
                "ttft_ms": 350,
                "latency_ms": 1_850,
                "context_window": 200_000,
                "usage": {
                    "input_tokens": 12_000,
                    "output_tokens": 400,
                    "cache_read_tokens": 9_000
                },
                "context_breakdown": {
                    "tokens": 10_000,
                    "turns": 2,
                    "parts": [
                        { "kind": "system", "tokens": 4_000, "items": [{ "name": "prompt", "tokens": 4_000 }] },
                        { "kind": "tools", "tokens": 6_000, "items": [{ "name": "Read", "tokens": 6_000 }] }
                    ]
                },
                "preview_sections": [
                    {
                        "kind": "tools",
                        "item_name": "Read",
                        "pieces": [{ "role": "tool", "name": "Read", "text": "{\"name\":\"Read\"}" }]
                    }
                ]
            }
        }),
    )
    .await
    .expect("on-event");

    let detail = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "usage-get-trace-detail", "request_id": "req_wasm_1" } }),
        )
        .await
        .expect("detail");
    assert_eq!(detail["found"], true);
    assert_eq!(detail["has_preview"], true);
    assert_eq!(detail["trace"]["context_breakdown"]["counted"], true);
    assert_eq!(detail["trace"]["context_breakdown"]["tokens"], 12_000);

    let prompt_text = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "usage-get-prompt-text",
                    "request_id": "req_wasm_1",
                    "kind": "tools",
                    "item_name": "Read"
                }
            }),
        )
        .await
        .expect("prompt text");
    assert_eq!(prompt_text["available"], true);
    assert_eq!(prompt_text["pieces"][0]["name"], "Read");

    let cleared = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "usage-clear", "scope": "all" } }),
        )
        .await
        .expect("clear");
    assert_eq!(cleared["ok"], true);
    assert!(fx.storage.read_json("ledger-v1.json").is_none());
    assert!(fx.storage.read_json("traces-v1.json").is_none());
}
