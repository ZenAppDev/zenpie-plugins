//! `observer-usage` 的真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_kit::net::cas_pack;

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
    assert!(fx.storage.read_json("usage-v2.json").is_none());
    assert!(fx.storage.read_json("traces-v2.json").is_none());
}

#[tokio::test]
async fn preview_index_keeps_newest_requests_and_returns_all_sections_when_unfiltered() {
    let fx = Fixture::with_settings(
        &[],
        json!({
            "capture_prompt_preview": true,
            "max_preview_entries": 2,
            "max_traces": 50
        }),
    );
    let now_ms = 1_765_325_000_000u64;

    for (idx, req_id) in ["req_p1", "req_p2", "req_p3"].into_iter().enumerate() {
        fx.observer(
            "on-event",
            json!({
                "event-type": "request.completed",
                "payload": {
                    "schema_version": 1,
                    "request_id": req_id,
                    "instance_id": "inst_local",
                    "started_at_ms": now_ms + (idx as u64) * 1_000,
                    "surface": "inference",
                    "agent_id": "claude",
                    "model": "claude-sonnet-4",
                    "provider": "anthropic",
                    "status": 200,
                    "latency_ms": 500,
                    "preview_sections": [
                        {
                            "kind": "chat",
                            "item_name": "1",
                            "tag": "turn",
                            "pieces": [{ "role": "user", "text": format!("turn 1 of {req_id}") }]
                        },
                        {
                            "kind": "chat",
                            "item_name": "2",
                            "tag": "turn",
                            "pieces": [{ "role": "user", "text": format!("turn 2 of {req_id}") }]
                        }
                    ]
                }
            }),
        )
        .await
        .expect("on-event");
    }

    // max_preview_entries = 2：最旧 req_p1 已被淘汰，最新 req_p2 / req_p3 完整保留全部 section
    let old_reply = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "usage-get-prompt-text", "request_id": "req_p1" } }),
        )
        .await
        .expect("old preview");
    assert_eq!(old_reply["available"], false);
    assert_eq!(old_reply["reason"], "evicted");

    let newest_reply = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "usage-get-prompt-text", "request_id": "req_p3" } }),
        )
        .await
        .expect("newest preview");
    assert_eq!(newest_reply["available"], true);
    assert_eq!(newest_reply["sections"].as_array().unwrap().len(), 2);
    assert_eq!(newest_reply["pieces"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn ignores_mcp_handshake_merges_real_tool_calls_and_filters_legacy_storage() {
    let fx = Fixture::with_settings(&[], json!({ "max_traces": 50 }));
    let now_ms = 1_765_500_000_000u64;

    // Pre-seed 3 legacy persisted `MCPs · —` noise rows from older plugin/gateway versions
    let legacy_traces = serde_json::to_vec(&json!({
        "items": [
            { "request_id": "legacy_init", "instance_id": "inst_local", "started_at_ms": now_ms - 20_000, "kind": "mcp", "agent": "pi", "provider": "initialize", "status": 200, "total_ms": 2 },
            { "request_id": "legacy_notif", "instance_id": "inst_local", "started_at_ms": now_ms - 19_000, "kind": "mcp", "agent": "pi", "model": "—", "provider": "notifications/initialized", "status": 202, "total_ms": 1 },
            { "request_id": "legacy_list", "instance_id": "inst_local", "started_at_ms": now_ms - 18_000, "kind": "mcp", "agent": "pi", "model": "tools/list", "status": 200, "total_ms": 4 }
        ]
    }))
    .unwrap();
    let legacy_ledger = serde_json::to_vec(&json!({
        "total": { "requests": 3, "mcp_calls": 3 },
        "by_model": {
            "unknown": { "requests": 1, "mcp_calls": 1 },
            "—": { "requests": 1, "mcp_calls": 1 },
            "tools/list": { "requests": 1, "mcp_calls": 1 }
        }
    }))
    .unwrap();
    fx.storage
        .write_raw("traces-v2.json", &cas_pack(1, &legacy_traces));
    fx.storage
        .write_raw("usage-v2.json", &cas_pack(1, &legacy_ledger));

    // Emit live MCP handshake / discovery events: all must be ignored
    for (req_id, method, status) in [
        ("live_init", "initialize", 200u64),
        ("live_notif", "notifications/initialized", 202),
        ("live_ping", "ping", 200),
        ("live_tools_list", "tools/list", 200),
        ("live_res_list", "resources/list", 200),
        ("live_prompts_list", "prompts/list", 200),
    ] {
        fx.observer(
            "on-event",
            json!({
                "event-type": "request.completed",
                "payload": {
                    "request_id": req_id,
                    "instance_id": "inst_local",
                    "started_at_ms": now_ms - 5_000,
                    "surface": "mcp",
                    "agent_id": "pi",
                    "target_type": "mcp",
                    "target_id": method,
                    "status": status,
                    "latency_ms": 3
                }
            }),
        )
        .await
        .expect("handshake event");
    }

    // Emit a real MCP `tools/call`: `mcp.tool_called` followed by `request.completed` for the same request_id
    fx.observer(
        "on-event",
        json!({
            "event-type": "mcp.tool_called",
            "payload": {
                "request_id": "live_tool_1",
                "instance_id": "inst_local",
                "started_at_ms": now_ms - 2_000,
                "surface": "mcp",
                "agent_id": "pi",
                "tool_id": "tool:tools-web-search::web_search",
                "tool": "web_search",
                "status": 200,
                "latency_ms": 140,
                "ok": true
            }
        }),
    )
    .await
    .expect("mcp.tool_called");

    fx.observer(
        "on-event",
        json!({
            "event-type": "request.completed",
            "payload": {
                "request_id": "live_tool_1",
                "instance_id": "inst_local",
                "started_at_ms": now_ms - 2_000,
                "surface": "mcp",
                "agent_id": "pi",
                "target_type": "mcp",
                "target_id": "tools/call",
                "status": 200,
                "latency_ms": 165
            }
        }),
    )
    .await
    .expect("request.completed for tools/call");

    let list = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "usage-list-traces", "limit": 20 } }),
        )
        .await
        .expect("usage-list-traces");
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["request_id"], "live_tool_1");
    assert_eq!(list["items"][0]["kind"], "mcp");
    assert_eq!(list["items"][0]["model"], "web_search");
    assert_eq!(list["items"][0]["total_ms"], 165);

    let summary = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "usage-summary",
                    "range": "today",
                    "now_ms": now_ms,
                    "day_start_ms": now_ms - 3_600_000
                }
            }),
        )
        .await
        .expect("usage-summary");
    assert_eq!(summary["requests"], 1);
    assert_eq!(summary["today_requests"], 1);
    assert_eq!(summary["mcp_requests"], 1);
    assert_eq!(summary["lifetime_requests"], 1);
    assert_eq!(summary["by_tool"]["web_search"]["requests"], 1);
}

#[tokio::test]
async fn legacy_history_migrates_and_trace_clear_preserves_daily_totals() {
    use observer_usage::{UsageLedger, UsageTraceRecord};
    let fx = Fixture::new(&[]);
    let mut ledger = UsageLedger::default();
    let now = 20_000 * 86_400_000u64 + 3_600_000;
    // 大样本在优化的解释器上跑，普通调试构建也覆盖相同的迁移和清理路径。
    let full = std::env::var_os("ZENPIE_USAGE_STRESS").is_some();
    let hours = if full { 600 } else { 12 };
    for hour in 0..hours {
        for model in 0..4 {
            ledger.record(
                &UsageTraceRecord {
                    request_id: format!("req-{hour}-{model}"),
                    kind: "inference".into(),
                    model: Some(format!("model-{model}")),
                    started_at_ms: now - hour * 3_600_000,
                    input_tokens: Some(100),
                    output_tokens: Some(20),
                    ..Default::default()
                },
                30,
            );
        }
    }
    let old = serde_json::to_vec(&ledger.to_json()).unwrap();
    let count = if full { 500 } else { 4 };
    let items = (0..count)
        .map(|i| {
            json!({
                "request_id":format!("old-{i}"),"started_at_ms":now,"kind":"inference",
                "model":"model-0","status":200,"input_tokens":100,"output_tokens":20,
                "hops":[{"target":"test","detail":"x".repeat(900)}]
            })
        })
        .collect::<Vec<_>>();
    let traces = serde_json::to_vec(&json!({"items":items})).unwrap();
    if full {
        assert!(old.len() < 2 << 20 && old.len() + traces.len() > 2 << 20);
    }
    fx.storage.write_raw("usage-v2.json", &cas_pack(1, &old));
    fx.storage
        .write_raw("traces-v2.json", &cas_pack(1, &traces));
    let event = json!({"event-type":"request.completed","payload":{
        "request_id":"new","started_at_ms":now,"surface":"inference",
        "model":"model-0","usage":{"input_tokens":100,"output_tokens":20}
    }});
    fx.observer("on-event", event.clone()).await.unwrap();
    fx.observer("on-event", event).await.unwrap();
    let action = |call| fx.call("ui-decl", "invoke-action", json!({"call":call}));
    let before = action(json!({"action":"usage-recorder-info"}))
        .await
        .unwrap();
    assert_eq!(before["stored_traces"], (count + 1).min(500));
    let all = action(json!({"action":"usage-summary","range":"all"}))
        .await
        .unwrap();
    assert_eq!(all["requests"], hours * 4 + 1);
    let flow = action(json!({"action":"usage-flow-metrics","now_ms":now,"tz_offset_mins":0}))
        .await
        .unwrap();
    assert_eq!(flow["by_agent"]["direct"]["today_requests"], 9);
    let clear = action(json!({"action":"usage-clear","scope":"traces"}))
        .await
        .unwrap();
    assert_eq!(clear["ok"], true);
    let info = action(json!({"action":"usage-recorder-info"}))
        .await
        .unwrap();
    assert_eq!(info["stored_traces"], 0);
    assert_eq!(info["total_requests"], hours * 4 + 1);
}

#[tokio::test]
async fn clear_does_not_report_success_if_the_preview_index_cannot_be_read() {
    let fx = Fixture::new(&[]);
    fx.storage.write_raw("mem.preview_index", b"invalid");
    let reply = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call":{"action":"usage-clear"}}),
        )
        .await;
    assert!(reply.is_err());
}
