//! `observer-usage`：本地请求追踪、Token/费用汇总与 8 分区上下文窗口构成分析插件（`observer` 多例槽位）。
//!
//! - 持久化存储（`ledger-v1.json`、`traces-v1.json`）通过乐观 CAS 更新，仅记录工具名、文件路径、
//!   标签与校准后 Token，绝不落盘提示词原文；
//! - 可选已脱敏预览内容仅存入宿主 `mem.*` 易失内存键，关闭开关或退出进程后自动清空；
//! - 通过 `ui-decl#invoke-action` 暴露 7 项标准查询与清理契约，供宿主代理至主界面实时流转图、
//!   请求详情抽屉与系统托盘小窗口。

pub mod calibrate;
pub mod ledger;
pub mod mcp;
pub mod queries;
pub mod scrub;
pub mod ui;

use serde_json::{Value, json};
use zenpie_plugins_kit::str_of;

pub use calibrate::{
    ContextBreakdown, ContextItem, ContextPart, ContextPreview, ContextPreviewSection,
    MAX_PART_ITEMS, PART_ORDER, PromptPiece,
};
pub use ledger::{
    DEFAULT_MAX_PREVIEWS, DEFAULT_MAX_TRACES, DEFAULT_RETENTION_DAYS, LEDGER_STORAGE_KEY,
    MAX_BUCKETS, MAX_PREVIEWS_CAP, MAX_RETENTION_DAYS, MAX_TRACES_CAP, MergeDelta,
    PREVIEW_INDEX_KEY, PREVIEW_KEY_PREFIX, PreviewIndex, TRACES_STORAGE_KEY, TraceRing,
    TraceToolCall, UsageBucket, UsageLedger, UsageSettings, UsageTraceRecord,
    extract_preview_sections, ingest_observer_event, is_legacy_mcp_noise_trace,
    is_mcp_control_method, is_mcp_noise_target, preview_storage_key,
};
pub use queries::{
    build_recorder_info, query_flow_metrics, query_list_traces, query_summary, query_trace_detail,
};
pub use ui::{actions, build_status_view, build_ui_describe, config_schema};

/// 纯函数构建 `usage-get-prompt-text` 响应（根据隐私配置、缓存状态与过滤条件返回脱敏片段）。
pub fn build_prompt_text_reply(
    cfg: &UsageSettings,
    preview: Option<&ContextPreview>,
    call: &Value,
) -> Value {
    if !cfg.capture_prompt_preview {
        return json!({
            "available": false,
            "reason": "hidden",
            "pieces": [],
        });
    }
    let Some(preview) = preview else {
        return json!({
            "available": false,
            "reason": "evicted",
            "pieces": [],
        });
    };
    let kind = str_of(call, "kind").trim();
    let item_name = str_of(call, "item_name").trim();
    let tag = str_of(call, "tag").trim();

    let mut matched_sections: Vec<&ContextPreviewSection> = preview
        .sections
        .iter()
        .filter(|sec| {
            let kind_ok = kind.is_empty() || sec.kind == kind;
            let name_ok = item_name.is_empty() || sec.item_name == item_name;
            let tag_ok = tag.is_empty() || sec.tag == tag;
            kind_ok && name_ok && tag_ok
        })
        .collect();
    if matched_sections.is_empty() && !item_name.is_empty() && !tag.is_empty() {
        // 若带 tag 精确匹配为空，退回到 (kind, item_name) 匹配
        matched_sections = preview
            .sections
            .iter()
            .filter(|sec| (kind.is_empty() || sec.kind == kind) && sec.item_name == item_name)
            .collect();
    }

    let pieces: Vec<PromptPiece> = matched_sections
        .iter()
        .flat_map(|s| s.pieces.iter())
        .map(|p| PromptPiece {
            role: p.role.clone(),
            name: p.name.clone(),
            text: if p.role == "sealed" {
                p.text.clone()
            } else {
                scrub::scrub_preview_secrets(&p.text)
            },
            size: p.size,
        })
        .collect();
    let scrubbed_sections: Vec<ContextPreviewSection> = matched_sections
        .iter()
        .map(|sec| ContextPreviewSection {
            kind: sec.kind.clone(),
            item_name: sec.item_name.clone(),
            tag: sec.tag.clone(),
            pieces: sec
                .pieces
                .iter()
                .map(|p| PromptPiece {
                    role: p.role.clone(),
                    name: p.name.clone(),
                    text: if p.role == "sealed" {
                        p.text.clone()
                    } else {
                        scrub::scrub_preview_secrets(&p.text)
                    },
                    size: p.size,
                })
                .collect(),
        })
        .collect();
    json!({
        "available": true,
        "request_id": preview.request_id,
        "kind": kind,
        "item_name": item_name,
        "sections": scrubbed_sections,
        "pieces": pieces,
    })
}

zenpie_plugin::abi_section!("observer-plugin");
zenpie_plugin::export!("observer", "on-event", on_event);
zenpie_plugin::export!("observer", "flush", flush);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_render_view);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugin::{PluginError, result};
    use zenpie_plugins_kit::action_call;
    use zenpie_plugins_kit::net::{cas_pack, cas_unpack};
    use zenpie_plugins_kit::wasm::settings;

    const CAS_MAX_RETRIES: usize = 8;

    fn current_settings() -> UsageSettings {
        UsageSettings::from_json(&settings("default"))
    }

    fn read_cas_json(key: &str) -> (u64, Value) {
        let Ok(Some(raw)) = host::storage_read(key) else {
            return (0, Value::Null);
        };
        let (ver, body) = cas_unpack(&raw);
        let parsed = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
        (ver, parsed)
    }

    fn load_ledger() -> UsageLedger {
        UsageLedger::from_json(&read_cas_json(LEDGER_STORAGE_KEY).1)
    }

    fn load_ring() -> TraceRing {
        TraceRing::from_json(&read_cas_json(TRACES_STORAGE_KEY).1)
    }

    fn load_preview_index() -> PreviewIndex {
        PreviewIndex::from_json(&read_cas_json(PREVIEW_INDEX_KEY).1)
    }

    fn update_cas<T, R>(
        key: &str,
        decode: impl Fn(&Value) -> T,
        encode: impl Fn(&T) -> Value,
        mut mutate: impl FnMut(&mut T) -> R,
    ) -> Result<R, PluginError> {
        for attempt in 0..CAS_MAX_RETRIES {
            let (ver, raw_val) = read_cas_json(key);
            let mut state = decode(&raw_val);
            let out = mutate(&mut state);
            let payload = serde_json::to_vec(&encode(&state)).unwrap_or_default();
            match host::storage_write(key, &cas_pack(ver, &payload)) {
                Ok(()) => return Ok(out),
                Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
                Err(e) => return Err(e),
            }
        }
        Err(PluginError::internal("用量存储并发写入冲突次数过多"))
    }

    fn clear_all_previews() {
        let idx = load_preview_index();
        for id in &idx.ids {
            let _ = host::storage_delete(&preview_storage_key(id));
        }
        let _ = host::storage_delete(PREVIEW_INDEX_KEY);
    }

    pub fn on_event(args: Value) -> Option<Value> {
        result((|| {
            let event_type = str_of(&args, "event-type");
            let payload = args.get("payload").unwrap_or(&Value::Null);
            let cfg = current_settings();
            let Some(rec) = UsageTraceRecord::from_observer_event(event_type, payload, &cfg) else {
                if let Some(patch) =
                    UsageTraceRecord::mcp_completion_patch(event_type, payload, &cfg)
                    && load_ring().find(&patch.request_id).is_some()
                {
                    let req_id = patch.request_id.clone();
                    let (matched, delta) = update_cas(
                        TRACES_STORAGE_KEY,
                        TraceRing::from_json,
                        TraceRing::to_json,
                        |ring| ring.merge_existing(patch.clone()),
                    )?;
                    if matched && !delta.is_zero() {
                        let merged = load_ring().find(&req_id).cloned().unwrap_or(patch);
                        update_cas(
                            LEDGER_STORAGE_KEY,
                            UsageLedger::from_json,
                            UsageLedger::to_json,
                            |ledger| ledger.apply_merge_delta(&merged, &delta),
                        )?;
                    }
                }
                return Ok(Value::Null);
            };
            let req_id = rec.request_id.clone();

            let (inserted, delta) = update_cas(
                TRACES_STORAGE_KEY,
                TraceRing::from_json,
                TraceRing::to_json,
                |ring| ring.upsert_with_delta(rec.clone(), cfg.max_traces),
            )?;
            if inserted {
                update_cas(
                    LEDGER_STORAGE_KEY,
                    UsageLedger::from_json,
                    UsageLedger::to_json,
                    |ledger| ledger.record(&rec, cfg.retention_days),
                )?;
            } else if !delta.is_zero() {
                let merged = load_ring()
                    .find(&req_id)
                    .cloned()
                    .unwrap_or_else(|| rec.clone());
                update_cas(
                    LEDGER_STORAGE_KEY,
                    UsageLedger::from_json,
                    UsageLedger::to_json,
                    |ledger| ledger.apply_merge_delta(&merged, &delta),
                )?;
            }

            if !cfg.capture_prompt_preview {
                clear_all_previews();
            } else if let Some(sections) = extract_preview_sections(payload, &cfg) {
                let preview = ContextPreview {
                    request_id: req_id.clone(),
                    sections,
                };
                if let Ok(bytes) = serde_json::to_vec(&preview) {
                    let _ = host::storage_write(&preview_storage_key(&req_id), &bytes);
                    let evicted = update_cas(
                        PREVIEW_INDEX_KEY,
                        PreviewIndex::from_json,
                        PreviewIndex::to_json,
                        |idx| idx.push(&req_id, cfg.max_preview_entries),
                    )
                    .unwrap_or_default();
                    for old_id in evicted {
                        let _ = host::storage_delete(&preview_storage_key(&old_id));
                    }
                }
            }
            Ok(Value::Null)
        })())
    }

    pub fn flush(_: Value) -> Option<Value> {
        result(Ok(Value::Null))
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        let cfg = current_settings();
        let ledger = load_ledger();
        let ring = load_ring();
        result(
            serde_json::to_value(build_ui_describe(&ledger, &ring, &cfg))
                .map_err(|e| PluginError::internal(e.to_string())),
        )
    }

    pub fn ui_render_view(_: Value) -> Option<Value> {
        ui_describe(Value::Null)
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let (call, action) = action_call(&args);
        let cfg = current_settings();
        result(match action {
            "usage-recorder-info" => {
                let ledger = load_ledger();
                let ring = load_ring();
                Ok(build_recorder_info(&cfg, &ledger, &ring))
            }
            "usage-summary" => {
                let ledger = load_ledger();
                let ring = load_ring();
                Ok(query_summary(&ledger, &ring, call))
            }
            "usage-list-traces" => {
                let ring = load_ring();
                let previews = load_preview_index();
                Ok(query_list_traces(&ring, &previews, call))
            }
            "usage-get-trace-detail" => {
                let ring = load_ring();
                let previews = load_preview_index();
                Ok(query_trace_detail(&ring, &previews, call))
            }
            "usage-get-prompt-text" => {
                if !cfg.capture_prompt_preview {
                    clear_all_previews();
                    return result(Ok(build_prompt_text_reply(&cfg, None, call)));
                }
                let req_id = str_of(call, "request_id").trim();
                let preview = if req_id.is_empty() {
                    None
                } else {
                    host::storage_read(&preview_storage_key(req_id))
                        .ok()
                        .flatten()
                        .and_then(|raw| serde_json::from_slice::<ContextPreview>(&raw).ok())
                };
                Ok(build_prompt_text_reply(&cfg, preview.as_ref(), call))
            }
            "usage-flow-metrics" => {
                let ring = load_ring();
                Ok(query_flow_metrics(&ring, call))
            }
            "usage-clear" => {
                let scope = str_of(call, "scope");
                match scope {
                    "previews" => {
                        clear_all_previews();
                        Ok(
                            json!({ "ok": true, "scope": "previews", "message": "已清空内存上下文预览缓存。" }),
                        )
                    }
                    "traces" => {
                        let _ = host::storage_delete(TRACES_STORAGE_KEY);
                        clear_all_previews();
                        Ok(
                            json!({ "ok": true, "scope": "traces", "message": "已清空请求历史与预览缓存。" }),
                        )
                    }
                    _ => {
                        let _ = host::storage_delete(LEDGER_STORAGE_KEY);
                        let _ = host::storage_delete(TRACES_STORAGE_KEY);
                        clear_all_previews();
                        Ok(
                            json!({ "ok": true, "scope": "all", "message": "已清空全部本地用量统计、请求历史与预览缓存。" }),
                        )
                    }
                }
            }
            other => Err(PluginError::invalid_input(format!(
                "用量记录插件不支持操作 `{other}`"
            ))),
        })
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{flush, on_event, ui_describe, ui_invoke_action, ui_render_view};

#[cfg(not(target_arch = "wasm32"))]
fn on_event(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn flush(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_render_view(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{
        StatusTone, validate_actions, validate_config_schema, validate_layout,
        validate_status_view, validate_tree,
    };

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
        assert!(rec1.estimated_cost_usd > 0.0);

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
        ring.push_or_replace(rec1, cfg.max_traces);

        // 1. usage-recorder-info
        let info = build_recorder_info(&cfg, &ledger, &ring);
        assert_eq!(info["capability"], "usage-recorder");
        assert_eq!(info["stored_traces"], 1);

        // 2. usage-summary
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

        // 3. usage-list-traces (collapses part items for lean list payload)
        let list = query_list_traces(&ring, &previews, &json!({ "limit": 10 }));
        assert_eq!(list["total"], 1);
        assert_eq!(list["items"][0]["has_preview"], true);
        assert!(
            list["items"][0]["context_breakdown"]["parts"][1]["items"]
                .as_array()
                .is_none_or(Vec::is_empty)
        );

        // 4. usage-get-trace-detail (keeps full items)
        let detail = query_trace_detail(&ring, &previews, &json!({ "request_id": "req_1" }));
        assert_eq!(detail["found"], true);
        assert_eq!(
            detail["trace"]["context_breakdown"]["parts"][1]["items"][0]["name"],
            "github"
        );

        // 5. usage-get-prompt-text (honors privacy flag)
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
        let hidden =
            build_prompt_text_reply(&hidden_cfg, Some(&pv), &json!({ "request_id": "req_1" }));
        assert_eq!(hidden["available"], false);
        assert_eq!(hidden["reason"], "hidden");

        // 6. usage-flow-metrics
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
        let desc = build_ui_describe(&ledger, &ring, &cfg);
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
        let stored_dump = serde_json::to_string(&pv).unwrap();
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

        // Defense-in-depth: even pre-existing unredacted ContextPreview is scrubbed on read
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
        let fed_rec =
            UsageTraceRecord::from_observer_event("request.completed", &fed_payload, &cfg)
                .expect("fed record");
        assert_eq!(fed_rec.via, vec!["node-a", "node-b"]);
        assert!(fed_rec.cross_zone_fallback);
        ring.push_or_replace(fed_rec, cfg.max_traces);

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
        ring.push_or_replace(local_rec, cfg.max_traces);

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

        // 1. MCP protocol handshake & discovery noise must all be skipped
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
                !ingest_observer_event("request.completed", &ev, &cfg, &mut ledger, &mut ring),
                "MCP control/nameless event should be ignored: {method}"
            );
        }
        assert!(ring.items.is_empty());
        assert_eq!(ledger.total.requests, 0);
        assert_eq!(ledger.total.mcp_calls, 0);

        // 2. Real MCP tool call emits `mcp.tool_called` + `request.completed` for the same request_id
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
        assert!(ingest_observer_event(
            "mcp.tool_called",
            &tool_called,
            &cfg,
            &mut ledger,
            &mut ring,
        ));
        assert!(ingest_observer_event(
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

        // 3. Fallback tool name resolution from `tool_id` and non-generic `target_id`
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
        let ledger = UsageLedger::from_json(&json!({
            "total": { "requests": 7, "mcp_calls": 6, "input_tokens": 500, "output_tokens": 120 },
            "by_model": {
                "unknown": { "requests": 1, "mcp_calls": 1 },
                "—": { "requests": 1, "mcp_calls": 1 },
                "tools/list": { "requests": 1, "mcp_calls": 1 },
                "ping": { "requests": 1, "mcp_calls": 1 },
                "notifications/cancelled": { "requests": 1, "mcp_calls": 1 },
                "fetch": { "requests": 1, "mcp_calls": 1 },
                "claude-sonnet-4": { "requests": 1, "mcp_calls": 0, "input_tokens": 500, "output_tokens": 120 }
            }
        }));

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

        let desc = build_ui_describe(&ledger, &ring, &cfg);
        let dump = serde_json::to_string(&desc).unwrap();
        assert!(!dump.contains("tools/list"));
        assert!(dump.contains("累计 2 次请求"));
    }

    #[test]
    fn effective_gen_ms_and_queries_guard_collapsed_ttft_and_hidden_reasoning() {
        use crate::queries::effective_gen_ms;

        // 1) 非流式、单 Token 与零耗时回退 total_ms
        assert_eq!(effective_gen_ms(None, 4_810, 107), 4_810);
        assert_eq!(effective_gen_ms(Some(400), 520, 1), 520);
        assert_eq!(effective_gen_ms(Some(10), 0, 100), 0);

        // 2) 整包缓冲 / 历史非流式遗留记录（total - ttft < 100ms）回退 total_ms，避免 11889 tok/s 虚高
        assert_eq!(effective_gen_ms(Some(4_801), 4_810, 107), 4_810);
        assert_eq!(effective_gen_ms(Some(720), 730, 64), 730);

        // 3) 隐藏服务端思考（TTFT >= 75% 总耗时且瞬时解码速率 > 2000 tok/s）回退 total_ms
        assert_eq!(effective_gen_ms(Some(4_660), 4_810, 600), 4_810);

        // 4) 高速真实流式与长预填后正常流式均保留真实 decode_ms
        assert_eq!(effective_gen_ms(Some(150), 1_150, 1_800), 1_000);
        assert_eq!(effective_gen_ms(Some(14_500), 15_000, 25), 500);

        // 5) 汇总与实时流转图查询同步生效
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

        // 1) zenpie_find_tools（含带插件前缀形式）作为发现噪声被事件入口直接丢弃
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
            assert!(!ingest_observer_event(
                "mcp.tool_called",
                &ev,
                &cfg,
                &mut ledger,
                &mut ring
            ));
        }
        assert!(ring.items.is_empty());

        // 2) 实时流转图查询：真实 MCP 工具入驻 by_provider["mcp"] / 真实上游 provider 及 recent_edges，噪声与 tok/s 互不污染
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
        assert_eq!(flow["requests_last_min"], 3);
        assert!(flow["by_agent"].get("ghost").is_none());
        assert_eq!(flow["by_provider"]["mcp"]["today_requests"], 1);
        assert_eq!(flow["by_provider"]["mcp"]["latest_model"], "fetch_url");
        assert_eq!(flow["by_provider"]["openai"]["today_requests"], 1);
        assert_eq!(flow["by_provider"]["openai"]["latest_model"], "web_search");
        assert_eq!(flow["by_provider"]["anthropic"]["today_requests"], 1);
        assert_eq!(
            flow["recent_edges"],
            json!([
                ["claude", "anthropic"],
                ["codex", "openai"],
                ["claude", "mcp"]
            ])
        );
        // MCP 即使带 output_tokens 也不计入 tok_per_sec，速率仅由 inf_ref (100 tok / 1.0s = 100.0) 决定
        assert_eq!(flow["tok_per_sec"], json!(100.0));
    }
}
