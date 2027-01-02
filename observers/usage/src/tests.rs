use serde_json::{Value, json};
use zenpie_decl::{
    StatusTone, validate_actions, validate_config_schema, validate_layout, validate_status_view,
    validate_tree,
};

use super::*;

pub(crate) fn ingest_for_test(
    event_type: &str,
    payload: &Value,
    cfg: &UsageSettings,
    ledger: &mut UsageLedger,
    ring: &mut TraceRing,
) -> bool {
    if let Some(rec) = UsageTraceRecord::from_observer_event(event_type, payload, cfg) {
        let (inserted, delta, merged) = ring.upsert_with_delta_merged(rec.clone(), cfg.max_traces);
        if inserted {
            ledger.record(&rec, cfg.retention_days);
        } else if !delta.is_zero() {
            let target = merged.unwrap_or(rec);
            ledger.apply_merge_delta(&target, &delta);
        }
        return true;
    }
    if let Some(patch) = UsageTraceRecord::mcp_completion_patch(event_type, payload, cfg) {
        let (matched, delta, merged) = ring.merge_existing_merged(patch.clone());
        if matched && !delta.is_zero() {
            let target = merged.unwrap_or(patch);
            ledger.apply_merge_delta(&target, &delta);
        }
        return matched;
    }
    false
}

fn sample_completed_event(req_id: &str, started_at_ms: u64, input: u64) -> Value {
    json!({
        "request_id": req_id,
        "instance_id": "inst_local",
        "started_at_ms": started_at_ms,
        "surface": "inference",
        "agent_id": "claude",
        "model": "claude-sonnet-4",
        "actual_model": "claude-sonnet-4-20260201",
        "provider": "anthropic",
        "inbound_protocol": "anthropic",
        "upstream_protocol": "anthropic",
        "status": 200,
        "ttft_ms": 420,
        "latency_ms": 2_420,
        "reasoning_observed": true,
        "stop_reason": "tool_use",
        "tools_offered": 12,
        "tool_calls": [
            { "name": "Read", "kind": "function", "count": 2 }
        ],
        "pricing": {
            "input_per_1m": 3.0,
            "output_per_1m": 15.0,
            "cache_read_per_1m": 0.3,
            "cache_write_per_1m": 3.75
        },
        "context_window": 200_000,
        "usage": {
            "input_tokens": input,
            "output_tokens": 500,
            "reasoning_tokens": 120,
            "cache_read_tokens": 6_000,
            "cache_write_tokens": 1_000
        },
        "context_breakdown": {
            "tokens": 8_000,
            "turns": 3,
            "parts": [
                {
                    "kind": "system",
                    "tokens": 2_000,
                    "items": [{ "name": "prompt", "tokens": 2_000 }]
                },
                {
                    "kind": "tools",
                    "tokens": 3_000,
                    "items": [
                        { "name": "github", "tag": "mcp", "n": 6, "tokens": 2_000 },
                        { "name": "Read", "tokens": 1_000 }
                    ]
                },
                {
                    "kind": "chat",
                    "tokens": 3_000,
                    "items": [{ "name": "1", "tag": "turn", "tokens": 3_000 }]
                }
            ]
        },
        "preview_sections": [
            {
                "kind": "tools",
                "item_name": "github",
                "tag": "mcp",
                "pieces": [{ "role": "tool", "name": "mcp__github__list_prs", "text": "{\"name\":\"mcp__github__list_prs\"}" }]
            }
        ]
    })
}

#[test]
fn observer_event_calibrates_context_computes_cost_and_queries_all_actions() {
    let cfg = UsageSettings::default();
    let mut ledger = UsageLedger::default();
    let mut ring = TraceRing::default();
    let mut previews = PreviewIndex::default();

    let now_ms = 1_765_325_000_000u64;
    let ev1 = sample_completed_event("req_1", now_ms - 5_000, 10_000);
    let rec1 = UsageTraceRecord::from_observer_event("request.completed", &ev1, &cfg)
        .expect("parsed rec1");
    let bd = rec1.context_breakdown.as_ref().expect("breakdown");
    assert!(bd.counted);
    assert_eq!(bd.window, Some(200_000));
    assert_eq!(bd.tokens, 10_000);
    assert_eq!(bd.parts.iter().map(|p| p.tokens).sum::<u64>(), 10_000);
    assert!(rec1.billed_cost_usd > 0.0);

    let sec = extract_preview_sections(&ev1, &cfg).expect("preview");
    let pv = ContextPreview {
        request_id: rec1.request_id.clone(),
        sections: sec,
    };
    assert!(
        previews
            .push(&rec1.request_id, cfg.max_preview_entries)
            .is_empty()
    );

    ledger.record(&rec1, cfg.retention_days);
    ring.upsert_with_delta_merged(rec1, cfg.max_traces);

    let info = build_recorder_info(&cfg, &ledger, &ring);
    assert_eq!(info["capability"], "usage-recorder");
    assert_eq!(info["schema_version"], 2);
    assert_eq!(info["stored_traces"], 1);

    let summary = query_summary(
        &ledger,
        &ring,
        &json!({ "range": "today", "now_ms": now_ms, "day_start_ms": now_ms - 3_600_000 }),
    );
    assert_eq!(summary["requests"], 1);
    assert_eq!(summary["input_tokens"], 10_000);
    assert_eq!(summary["output_tokens"], 500);
    assert_eq!(summary["cache_read_tokens"], 6_000);
    assert_eq!(summary["cache_hit_rate_pct"], 60.0);
    assert_eq!(summary["by_tool"]["Read"]["requests"], 2);
    assert_eq!(summary["by_purpose"]["tool_use"]["requests"], 1);
    assert_eq!(summary["by_context_part"]["tools"]["requests"], 1);

    let list = query_list_traces(&ring, &previews, &json!({ "limit": 10 }));
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["has_preview"], true);
    assert!(
        list["items"][0]["context_breakdown"]["parts"][1]["items"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );

    let detail = query_trace_detail(&ring, &previews, &json!({ "request_id": "req_1" }));
    assert_eq!(detail["found"], true);
    assert_eq!(
        detail["trace"]["context_breakdown"]["parts"][1]["items"][0]["name"],
        "github"
    );

    let pt = build_prompt_text_reply(
        &cfg,
        Some(&pv),
        &json!({ "request_id": "req_1", "kind": "tools", "item_name": "github", "tag": "mcp" }),
    );
    assert_eq!(pt["available"], true);
    assert_eq!(pt["pieces"].as_array().unwrap().len(), 1);

    let hidden_cfg = UsageSettings {
        capture_prompt_preview: false,
        ..cfg.clone()
    };
    let hidden = build_prompt_text_reply(&hidden_cfg, Some(&pv), &json!({ "request_id": "req_1" }));
    assert_eq!(hidden["available"], false);
    assert_eq!(hidden["reason"], "hidden");

    let flow = query_flow_metrics(
        &ring,
        &json!({ "now_ms": now_ms, "window_ms": 90_000, "day_start_ms": now_ms - 3_600_000 }),
    );
    assert_eq!(flow["requests_last_min"], 1);
    assert_eq!(flow["p50_ttft_ms"], 420);
    assert_eq!(flow["by_agent"]["claude"]["today_requests"], 1);
    assert_eq!(flow["by_provider"]["anthropic"]["today_requests"], 1);
}

#[test]
fn preview_index_evicts_fifo_and_generates_valid_volatile_keys() {
    let mut idx = PreviewIndex::default();
    assert!(idx.push("req_a", 2).is_empty());
    assert!(idx.push("req_b", 2).is_empty());
    assert_eq!(idx.push("req_c", 2), vec!["req_a".to_string()]);
    assert!(!idx.contains("req_a"));
    assert!(idx.contains("req_b"));
    assert!(idx.contains("req_c"));

    let k = preview_storage_key("req/weird:id?123");
    assert!(k.starts_with(PREVIEW_KEY_PREFIX));
    assert!(k.len() <= 128);
    assert!(k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'));
}

#[test]
fn ui_decl_schema_actions_and_status_pass_validators() {
    let cfg = UsageSettings::default();
    let ledger = UsageLedger::default();
    let ring = TraceRing::default();
    let desc: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(build_ui_describe(&ledger, &ring, &cfg)).expect("decl");
    validate_layout(desc.layout.as_ref().expect("layout")).expect("layout");
    for node in &desc.nodes {
        validate_tree(node).expect("node");
    }
    validate_config_schema(desc.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&desc.actions).expect("actions");
    let status = desc.status.as_ref().expect("status");
    validate_status_view(status).expect("status");
    assert_eq!(status.tone, StatusTone::Neutral);
}

#[test]
fn preview_storage_and_prompt_reply_scrub_secrets_standalone() {
    let cfg = UsageSettings {
        capture_prompt_preview: true,
        ..UsageSettings::default()
    };
    let payload = json!({
        "request_id": "req_sec",
        "preview_sections": [
            {
                "kind": "chat",
                "item_name": "1",
                "tag": "turn",
                "pieces": [
                    {
                        "role": "user",
                        "text": "Authorization: Bearer my_secret_token_8888 sk-ant-1234567890abcdef x-api-key: raw_header_secret_11"
                    }
                ]
            }
        ]
    });
    let pv = extract_preview_sections(&payload, &cfg).expect("preview extracted");
    let stored_dump =
        Value::Array(pv.iter().map(ContextPreviewSection::to_json).collect()).to_string();
    for leaked in [
        "my_secret_token_8888",
        "1234567890abcdef",
        "raw_header_secret_11",
    ] {
        assert!(
            !stored_dump.contains(leaked),
            "secret persisted into preview: {leaked} -> {stored_dump}"
        );
    }
    assert!(stored_dump.contains("[REDACTED]"));

    let legacy = ContextPreview {
        request_id: "req_legacy".into(),
        sections: vec![ContextPreviewSection {
            kind: "system".into(),
            item_name: "prompt".into(),
            tag: String::new(),
            pieces: vec![PromptPiece {
                role: "system".into(),
                name: String::new(),
                text: "ghp_1234567890abcdef api_key=legacy_secret_9999".into(),
                size: 0,
            }],
        }],
    };
    let reply = build_prompt_text_reply(&cfg, Some(&legacy), &json!({ "kind": "system" }));
    let reply_dump = reply.to_string();
    assert!(!reply_dump.contains("1234567890abcdef"));
    assert!(!reply_dump.contains("legacy_secret_9999"));
    assert!(reply_dump.contains("[REDACTED]"));
}

#[test]
fn federation_via_and_cross_zone_fallback_preserve_in_list_and_detail() {
    let cfg = UsageSettings::default();
    let mut ring = TraceRing::default();
    let previews = PreviewIndex::default();

    let fed_payload = json!({
        "request_id": "req_fed_1",
        "started_at_ms": 1_776_000_000_000u64,
        "model": "gpt-5.4",
        "provider": "peer:edge-1",
        "status": 200,
        "via": ["node-a", "node-b"],
        "cross_zone_fallback": true
    });
    let fed_rec = UsageTraceRecord::from_observer_event("request.completed", &fed_payload, &cfg)
        .expect("fed record");
    assert_eq!(fed_rec.via, vec!["node-a", "node-b"]);
    assert!(fed_rec.cross_zone_fallback);
    ring.upsert_with_delta_merged(fed_rec, cfg.max_traces);

    let local_payload = json!({
        "request_id": "req_local_1",
        "started_at_ms": 1_776_000_001_000u64,
        "model": "gpt-5.4",
        "provider": "openai",
        "status": 200
    });
    let local_rec =
        UsageTraceRecord::from_observer_event("request.completed", &local_payload, &cfg)
            .expect("local record");
    assert!(local_rec.via.is_empty());
    assert!(!local_rec.cross_zone_fallback);
    ring.upsert_with_delta_merged(local_rec, cfg.max_traces);

    let list = query_list_traces(&ring, &previews, &json!({ "limit": 10 }));
    let items = list["items"].as_array().unwrap();
    assert_eq!(items[0]["request_id"], "req_local_1");
    assert_eq!(items[0]["cross_zone_fallback"], false);
    assert!(items[0].get("via").is_none());
    assert_eq!(items[1]["request_id"], "req_fed_1");
    assert_eq!(items[1]["via"], json!(["node-a", "node-b"]));
    assert_eq!(items[1]["cross_zone_fallback"], true);

    let detail = query_trace_detail(&ring, &previews, &json!({ "request_id": "req_fed_1" }));
    assert_eq!(detail["found"], true);
    assert_eq!(detail["trace"]["via"], json!(["node-a", "node-b"]));
    assert_eq!(detail["trace"]["cross_zone_fallback"], true);
}

#[test]
fn mcp_handshake_events_ignored_and_tool_call_pair_deduplicates_with_real_name() {
    let cfg = UsageSettings::default();
    let mut ledger = UsageLedger::default();
    let mut ring = TraceRing::default();
    let previews = PreviewIndex::default();
    let now_ms = 1_765_400_000_000u64;

    for (req_id, method, status) in [
        ("mcp_init", "initialize", 200u64),
        ("mcp_notif", "notifications/initialized", 202),
        ("mcp_ping", "ping", 200),
        ("mcp_list", "tools/list", 200),
        ("mcp_res", "resources/list", 200),
        ("mcp_prompts", "prompts/list", 200),
        ("mcp_empty_call", "tools/call", 200),
    ] {
        let ev = json!({
            "request_id": req_id,
            "instance_id": "inst_local",
            "started_at_ms": now_ms - 8_000,
            "surface": "mcp",
            "agent_id": "pi",
            "target_type": "mcp",
            "target_id": method,
            "status": status,
            "latency_ms": 4
        });
        assert!(
            !ingest_for_test("request.completed", &ev, &cfg, &mut ledger, &mut ring),
            "MCP control/nameless event should be ignored: {method}"
        );
    }
    assert!(ring.items.is_empty());
    assert_eq!(ledger.total.requests, 0);
    assert_eq!(ledger.total.mcp_calls, 0);

    let tool_called = json!({
        "request_id": "req_mcp_call_1",
        "instance_id": "inst_local",
        "started_at_ms": now_ms - 3_000,
        "surface": "mcp",
        "agent_id": "pi",
        "tool_id": "tool:tools-web-search::web_search",
        "tool": "web_search",
        "provider": "openai",
        "actual_model": "gpt-4o-search",
        "protocol": "openai_responses",
        "status": 200,
        "latency_ms": 210,
        "ok": true,
        "hops": [
            { "target": "tools", "plugin": "tools-web-search", "model": "tool:tools-web-search::web_search", "latency_ms": 210, "outcome": "ok" }
        ]
    });
    let completed = json!({
        "request_id": "req_mcp_call_1",
        "instance_id": "inst_local",
        "started_at_ms": now_ms - 3_000,
        "surface": "mcp",
        "agent_id": "pi",
        "target_type": "mcp",
        "target_id": "tools/call",
        "status": 200,
        "latency_ms": 235,
        "via": ["peer-a"]
    });
    assert!(ingest_for_test(
        "mcp.tool_called",
        &tool_called,
        &cfg,
        &mut ledger,
        &mut ring,
    ));
    assert!(ingest_for_test(
        "request.completed",
        &completed,
        &cfg,
        &mut ledger,
        &mut ring,
    ));

    assert_eq!(ring.items.len(), 1);
    let tr = &ring.items[0];
    assert_eq!(tr.kind, "mcp");
    assert_eq!(tr.model.as_deref(), Some("web_search"));
    assert_eq!(tr.actual_model.as_deref(), Some("gpt-4o-search"));
    assert_eq!(tr.provider.as_deref(), Some("openai"));
    assert_eq!(tr.protocol.as_deref(), Some("openai_responses"));
    assert_eq!(tr.total_ms, 235);
    assert_eq!(tr.via, vec!["peer-a"]);
    assert_eq!(ledger.total.requests, 1);
    assert_eq!(ledger.total.mcp_calls, 1);

    let from_tool_id = UsageTraceRecord::from_observer_event(
        "mcp.tool_called",
        &json!({
            "request_id": "req_mcp_2",
            "surface": "mcp",
            "tool_id": "tool:tools-media::generate_image",
            "status": 200
        }),
        &cfg,
    )
    .expect("resolved from tool_id");
    assert_eq!(from_tool_id.model.as_deref(), Some("generate_image"));

    let from_target_id = UsageTraceRecord::from_observer_event(
        "request.completed",
        &json!({
            "request_id": "req_mcp_3",
            "surface": "mcp",
            "target_type": "mcp",
            "target_id": "github_list_prs",
            "status": 200
        }),
        &cfg,
    )
    .expect("resolved from non-generic target_id");
    assert_eq!(from_target_id.model.as_deref(), Some("github_list_prs"));

    let list = query_list_traces(&ring, &previews, &json!({ "limit": 10 }));
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["model"], "web_search");

    let summary = query_summary(
        &ledger,
        &ring,
        &json!({ "range": "today", "now_ms": now_ms, "day_start_ms": now_ms - 3_600_000 }),
    );
    assert_eq!(summary["requests"], 1);
    assert_eq!(summary["today_requests"], 1);
    assert_eq!(summary["mcp_requests"], 1);
    assert_eq!(summary["by_tool"]["web_search"]["requests"], 1);
}

#[test]
fn persisted_legacy_mcp_noise_rows_are_filtered_out_across_all_queries() {
    let cfg = UsageSettings::default();
    let previews = PreviewIndex::default();
    let now_ms = 1_765_450_000_000u64;

    let ring = TraceRing::from_json(&json!({
        "items": [
            { "request_id": "old_1", "started_at_ms": now_ms - 9_000, "kind": "mcp", "agent": "pi", "provider": "initialize", "status": 200, "total_ms": 2 },
            { "request_id": "old_2", "started_at_ms": now_ms - 8_000, "kind": "mcp", "agent": "pi", "model": "—", "provider": "notifications/initialized", "status": 202, "total_ms": 1 },
            { "request_id": "old_3", "started_at_ms": now_ms - 7_000, "kind": "mcp", "agent": "pi", "model": "tools/list", "status": 200, "total_ms": 3 },
            { "request_id": "old_4", "started_at_ms": now_ms - 6_000, "kind": "mcp", "agent": "pi", "model": "ping", "status": 200, "total_ms": 1 },
            { "request_id": "old_5", "started_at_ms": now_ms - 5_000, "kind": "mcp", "agent": "pi", "model": "notifications/cancelled", "status": 202, "total_ms": 1 },
            { "request_id": "real_mcp", "started_at_ms": now_ms - 3_000, "kind": "mcp", "agent": "pi", "model": "fetch", "status": 200, "total_ms": 110 },
            { "request_id": "real_inf", "started_at_ms": now_ms - 1_000, "kind": "inference", "agent": "pi", "model": "claude-sonnet-4", "provider": "anthropic", "status": 200, "total_ms": 900, "input_tokens": 500, "output_tokens": 120 }
        ]
    }));
    let mut ledger = UsageLedger::default();
    for tr in &ring.items {
        ledger.record(tr, cfg.retention_days);
    }

    let list = query_list_traces(&ring, &previews, &json!({ "limit": 20 }));
    assert_eq!(list["total"], 2);
    let ids: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["request_id"].as_str())
        .collect();
    assert_eq!(ids, vec!["real_inf", "real_mcp"]);

    assert_eq!(
        query_trace_detail(&ring, &previews, &json!({ "request_id": "old_1" }))["found"],
        false
    );
    assert_eq!(
        query_trace_detail(&ring, &previews, &json!({ "request_id": "real_mcp" }))["found"],
        true
    );

    let summary = query_summary(
        &ledger,
        &ring,
        &json!({ "range": "today", "now_ms": now_ms, "day_start_ms": now_ms - 3_600_000 }),
    );
    assert_eq!(summary["requests"], 2);
    assert_eq!(summary["today_requests"], 2);
    assert_eq!(summary["inference_requests"], 1);
    assert_eq!(summary["mcp_requests"], 1);
    assert_eq!(summary["lifetime_requests"], 2);
    assert!(summary["by_model"].get("unknown").is_none());
    assert!(summary["by_model"].get("tools/list").is_none());
    assert_eq!(summary["by_agent"]["pi"]["requests"], 2);

    let flow = query_flow_metrics(
        &ring,
        &json!({ "now_ms": now_ms, "day_start_ms": now_ms - 3_600_000 }),
    );
    assert_eq!(flow["requests_last_min"], 2);
    assert_eq!(flow["by_agent"]["pi"]["today_requests"], 2);
    assert!(flow["by_provider"].get("initialize").is_none());
    assert!(flow["by_provider"].get("unknown").is_none());

    let info = build_recorder_info(&cfg, &ledger, &ring);
    assert_eq!(info["total_requests"], 2);
    assert_eq!(info["stored_traces"], 2);

    let desc: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(build_ui_describe(&ledger, &ring, &cfg)).expect("decl");
    let dump = serde_json::to_string(&desc).unwrap();
    assert!(!dump.contains("tools/list"));
    assert!(dump.contains("累计 2 次请求"));
}

#[test]
fn effective_gen_ms_and_queries_guard_collapsed_ttft_and_hidden_reasoning() {
    use crate::queries::effective_gen_ms;

    assert_eq!(effective_gen_ms(None, 4_810, 107), 4_810);
    assert_eq!(effective_gen_ms(Some(400), 520, 1), 520);
    assert_eq!(effective_gen_ms(Some(10), 0, 100), 0);
    assert_eq!(effective_gen_ms(Some(4_801), 4_810, 107), 4_810);
    assert_eq!(effective_gen_ms(Some(720), 730, 64), 730);
    assert_eq!(effective_gen_ms(Some(4_660), 4_810, 600), 4_810);
    assert_eq!(effective_gen_ms(Some(150), 1_150, 1_800), 1_000);
    assert_eq!(effective_gen_ms(Some(14_500), 15_000, 25), 500);

    let now_ms = 1_765_500_000_000u64;
    let ring = TraceRing::from_json(&json!({
        "items": [
            {
                "request_id": "req_collapsed",
                "started_at_ms": now_ms - 6_000,
                "kind": "inference",
                "agent": "claude",
                "model": "claude-sonnet-4",
                "provider": "anthropic",
                "status": 200,
                "total_ms": 4_810,
                "ttft_ms": 4_801,
                "output_tokens": 107
            },
            {
                "request_id": "req_hidden_reason",
                "started_at_ms": now_ms - 12_000,
                "kind": "inference",
                "agent": "codex",
                "model": "gpt-5",
                "provider": "openai",
                "status": 200,
                "total_ms": 4_810,
                "ttft_ms": 4_660,
                "output_tokens": 600
            }
        ]
    }));
    let ledger = UsageLedger::default();
    let expected_tps = 707.0 / (9_620.0 / 1000.0);

    let summary = query_summary(
        &ledger,
        &ring,
        &json!({ "range": "today", "now_ms": now_ms, "day_start_ms": now_ms - 3_600_000 }),
    );
    let summary_tps = summary["output_tps"].as_f64().expect("summary output_tps");
    assert!(
        (summary_tps - expected_tps).abs() < 1e-4,
        "unexpected summary output_tps={summary_tps}"
    );

    let flow = query_flow_metrics(
        &ring,
        &json!({ "now_ms": now_ms, "window_ms": 90_000, "day_start_ms": now_ms - 3_600_000 }),
    );
    let flow_tps = flow["tok_per_sec"].as_f64().expect("flow tok_per_sec");
    assert!(
        (flow_tps - (expected_tps * 10.0).round() / 10.0).abs() < 1e-4,
        "unexpected flow tok_per_sec={flow_tps}"
    );
}

#[test]
fn mcp_tool_calls_populate_flow_metrics_without_noise_or_tps_pollution() {
    let cfg = UsageSettings::default();
    let mut ledger = UsageLedger::default();
    let mut ring = TraceRing::default();
    let now_ms = 1_765_550_000_000u64;

    for (req_id, tool_name) in [
        ("noise_find_bare", "zenpie_find_tools"),
        ("noise_find_prefixed", "tool:tools-meta::zenpie_find_tools"),
    ] {
        let ev = json!({
            "request_id": req_id,
            "started_at_ms": now_ms - 10_000,
            "surface": "mcp",
            "agent_id": "claude",
            "tool": tool_name,
            "status": 200,
            "latency_ms": 8
        });
        assert!(!ingest_for_test(
            "mcp.tool_called",
            &ev,
            &cfg,
            &mut ledger,
            &mut ring
        ));
    }
    assert!(ring.items.is_empty());

    let ring = TraceRing::from_json(&json!({
        "items": [
            { "request_id": "n_init", "started_at_ms": now_ms - 9_000, "kind": "mcp", "agent": "ghost", "provider": "initialize", "status": 200, "total_ms": 2 },
            { "request_id": "n_blank", "started_at_ms": now_ms - 8_000, "kind": "mcp", "agent": "ghost", "model": "—", "status": 200, "total_ms": 2 },
            { "request_id": "n_find", "started_at_ms": now_ms - 7_000, "kind": "mcp", "agent": "ghost", "model": "zenpie_find_tools", "status": 200, "total_ms": 3 },
            { "request_id": "n_find_p", "started_at_ms": now_ms - 6_500, "kind": "mcp", "agent": "ghost", "model": "tool:tools-meta::zenpie_find_tools", "status": 200, "total_ms": 3 },
            { "request_id": "mcp_local", "started_at_ms": now_ms - 5_000, "kind": "mcp", "agent": "claude", "model": "tool:tools-fetch::fetch_url", "status": 200, "total_ms": 120, "output_tokens": 9999 },
            { "request_id": "mcp_backed", "started_at_ms": now_ms - 4_000, "kind": "mcp", "agent": "codex", "provider": "openai", "model": "tool:tools-web-search::web_search", "actual_model": "gpt-4o-search", "status": 200, "total_ms": 260 },
            { "request_id": "inf_ref", "started_at_ms": now_ms - 2_000, "kind": "inference", "agent": "claude", "provider": "anthropic", "model": "claude-sonnet-4", "status": 200, "total_ms": 1_200, "ttft_ms": 200, "output_tokens": 100 }
        ]
    }));

    let flow = query_flow_metrics(
        &ring,
        &json!({ "now_ms": now_ms, "window_ms": 90_000, "day_start_ms": now_ms - 3_600_000 }),
    );
    assert!(flow["by_agent"].get("ghost").is_none());
    assert!(flow["by_provider"].get("initialize").is_none());
    assert_eq!(flow["by_provider"]["mcp"]["today_requests"], 1);
    assert_eq!(flow["by_provider"]["mcp"]["latest_model"], "fetch_url");
    assert_eq!(flow["by_provider"]["openai"]["today_requests"], 1);
    assert_eq!(flow["by_provider"]["openai"]["latest_model"], "web_search");
    assert_eq!(flow["tok_per_sec"], 100.0);
}

#[test]
fn calendar_ranges_include_today_and_agree_with_trace_cutoffs() {
    let day = 86_400_000u64;
    let midnight = 20_000 * day - 8 * 3_600_000;
    for days in [1u64, 7, 30, 90] {
        let range = if days == 1 {
            "today".to_owned()
        } else {
            format!("{days}d")
        };
        let mut ledger = UsageLedger::default();
        let mut ring = TraceRing::default();
        let cfg = UsageSettings {
            retention_days: 90,
            ..Default::default()
        };
        for i in 0..=days {
            let at = if i == days {
                midnight - (days - 1) * day - 1
            } else {
                midnight - i * day
            };
            let ev = sample_completed_event(&format!("req_{i}"), at, 10_000);
            assert!(ingest_for_test(
                "request.completed",
                &ev,
                &cfg,
                &mut ledger,
                &mut ring
            ));
        }
        let call = json!({"now_ms": midnight+45_000_000, "tz_offset_mins":480, "range":range});
        let s = query_summary(&ledger, &ring, &call);
        assert_eq!(s["requests"], days);
        assert_eq!(s["timeseries"].as_array().unwrap().len() as u64, days);
        assert_eq!(s["total_tokens"], 10_500 * days);
        assert_eq!(
            query_list_traces(&ring, &PreviewIndex::default(), &call)["total"],
            days
        );
    }
}

#[test]
fn daily_flow_uses_ledger_even_when_the_ring_rolls_over() {
    let midnight = 20_000u64 * 86_400_000;
    let mut ledger = UsageLedger::default();
    let mut ring = TraceRing::default();
    let cfg = UsageSettings::default();
    for i in 0..=502 {
        let ev = sample_completed_event(&format!("req_{i}"), midnight + i * 1000 - 1000, 10_000);
        assert!(ingest_for_test(
            "request.completed",
            &ev,
            &cfg,
            &mut ledger,
            &mut ring
        ));
    }
    let call = json!({"range":"today","now_ms":midnight+510_000,"day_start_ms":midnight});
    let summary = query_summary(&ledger, &ring, &call);
    let flow = queries::query_flow_with_ledger(&ledger, &ring, &call);
    assert_eq!(ring.items.len(), 500);
    assert_eq!(flow["by_agent"]["claude"]["today_requests"], 502);
    assert_eq!(
        flow["by_provider"]["anthropic"]["today_tokens"],
        summary["total_tokens"]
    );
    assert_eq!(
        flow["by_provider"]["anthropic"]["cost_usd"],
        summary["billed_cost_usd"]
    );
    assert_eq!(flow["tok_per_sec"], 250.0);
    assert_eq!(summary["output_tps"], 250.0);
}

#[test]
fn byte_budget_evicts_old_traces_without_discarding_usage_or_latest_id() {
    let cfg = UsageSettings::default();
    let mut h = crate::store::History::default();
    for i in 0..500 {
        let mut event = sample_completed_event(&format!("r{i}"), (10_000 + i) * 3_600_000, 10_000);
        event["hops"] = json!([{"target":"test","detail":"x".repeat(4000)}]);
        let tr = UsageTraceRecord::from_observer_event("request.completed", &event, &cfg).unwrap();
        h.record(&tr, &cfg, false);
    }
    assert!(serde_json::to_vec(&h.ring.to_json()).unwrap().len() > 2 << 20);
    let mut bytes = vec![];
    crate::store::History::update(
        |_| Ok(None),
        |_, data| {
            bytes = data.to_vec();
            Ok(())
        },
        |state| {
            state.ledger = h.ledger.clone();
            state.ring = h.ring.clone();
        },
    )
    .unwrap();
    assert!(bytes.len() <= (2 << 20) + 16);
    let (_, saved) = crate::store::History::load(|_| Ok(Some(bytes.clone()))).unwrap();
    assert_eq!(saved.ledger, h.ledger);
    assert!(saved.ring.items.len() < 500);
    assert_eq!(saved.ring.items.last().unwrap().request_id, "r499");
}

#[test]
fn original_quota_boundary_commits_request_1569_and_retry_once() {
    use crate::store::History;
    let cfg = UsageSettings::default();
    let mut history = History::default();
    let mut sample = UsageTraceRecord::from_observer_event(
        "request.completed",
        &sample_completed_event("r", 1_798_864_200_000, 10_000),
        &cfg,
    )
    .unwrap();
    for i in 0..1569u64 {
        sample.started_at_ms = 1_798_864_200_000 - (522 - i / 3) * 3_600_000;
        sample.request_id = format!("req-{}-{}", i / 3, i % 3);
        sample.actual_model = Some(format!("model-{}", i % 3));
        if i < 1568 {
            history.record(&sample, &cfg, false);
        }
    }
    let old_ledger = serde_json::to_vec(&history.ledger.to_json()).unwrap();
    let old_traces = serde_json::to_vec(&history.ring.to_json()).unwrap();
    assert!(old_ledger.len() <= 2 << 20);
    history.record(&sample, &cfg, false);
    assert!(serde_json::to_vec(&history.ledger.to_json()).unwrap().len() > 2 << 20);
    let mut bytes = Vec::new();
    History::update(
        |key| {
            Ok(Some(if key == USAGE_STORAGE_KEY {
                old_ledger.clone()
            } else {
                old_traces.clone()
            }))
        },
        |_, v| {
            bytes = v.to_vec();
            Ok(())
        },
        |state| state.record(&sample, &cfg, false),
    )
    .unwrap();
    assert!(bytes.len() <= (2 << 20) + 16);
    let (_, mut saved) = History::load(|_| Ok(Some(bytes.clone()))).unwrap();
    saved.record(&sample, &cfg, false);
    assert_eq!(saved.ledger.total.requests, 1569);
    assert_eq!(saved.ledger.hours.len(), 523);
    let sum = query_summary(&saved.ledger, &saved.ring, &json!({"range":"all"}));
    assert_eq!(sum["requests"], 1569);
    assert_eq!(sum["total_tokens"], 1569 * 10_500);
}
