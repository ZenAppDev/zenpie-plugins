//! `observer-otel` OTLP 序列化、队列上限与声明式 UI 单元测试。

use super::*;
use zenpie_decl::{
    validate_actions, validate_config_schema, validate_layout, validate_status_view,
};

#[test]
fn otlp_traces_and_metrics_serialize_standard_envelopes() {
    let cfg = OtelSettings::from_json(&json!({
        "endpoint": "https://otlp.example.com",
        "service_name": "my-zenpie",
        "resource_attributes": { "deployment.environment": "dev" }
    }));
    let batch = vec![
        QueuedEvent {
            event_type: "request.completed".into(),
            payload: json!({
                "request_id": "req_42",
                "surface": "inference",
                "agent_id": "claude",
                "model": "claude-sonnet-4-5",
                "status": 200,
                "latency_ms": 250,
                "timestamp_ms": 1_765_324_800_250u64,
                "usage": { "input_tokens": 1200, "output_tokens": 300 }
            }),
        },
        QueuedEvent {
            event_type: "request.failed".into(),
            payload: json!({
                "request_id": "req_43",
                "surface": "inference",
                "agent_id": "codex",
                "error_code": "timeout",
                "latency_ms": 500,
                "timestamp_ms": 1_765_324_801_000u64,
            }),
        },
    ];

    let traces = build_otlp_traces(&cfg, &batch);
    let spans = traces["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .expect("spans");
    assert_eq!(spans.len(), 2);
    assert_eq!(spans[0]["traceId"].as_str().unwrap().len(), 32);
    assert_eq!(spans[0]["spanId"].as_str().unwrap().len(), 16);
    assert_eq!(spans[0]["name"], "chat claude-sonnet-4-5");
    assert_eq!(spans[0]["status"]["code"], 1);
    assert_eq!(spans[1]["status"]["code"], 2);

    let metrics = build_otlp_metrics(&cfg, &batch);
    let list = metrics["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
        .as_array()
        .expect("metrics");
    assert_eq!(list.len(), 5);
    assert_eq!(list[2]["sum"]["dataPoints"][0]["asInt"], "1200");
    assert_eq!(list[3]["sum"]["dataPoints"][0]["asInt"], "300");
}

#[test]
fn bounded_queue_drops_oldest_and_ui_decl_is_valid() {
    let mut q = Vec::new();
    for i in 0..20 {
        let _ = enqueue_bounded(
            &mut q,
            QueuedEvent {
                event_type: "request.completed".into(),
                payload: json!({"seq": i}),
            },
            16,
        );
    }
    assert_eq!(q.len(), 16);
    assert_eq!(q[0].payload["seq"], 4);

    let cfg = OtelSettings::default();
    let desc = build_ui_describe(&cfg, q.len(), &ExportStats::default());
    validate_layout(desc.layout.as_ref().expect("layout")).expect("layout");
    validate_config_schema(desc.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&desc.actions).expect("actions");
    validate_status_view(desc.status.as_ref().expect("status")).expect("status");
}

#[test]
fn otlp_exports_cache_reasoning_cost_and_clamps_timeout() {
    let cfg = OtelSettings::from_json(&json!({
        "endpoint": "https://otlp.example.com",
        "timeout_ms": 25_000
    }));
    assert_eq!(cfg.timeout_ms, MAX_TIMEOUT_MS);

    let batch = vec![QueuedEvent {
        event_type: "request.completed".into(),
        payload: json!({
            "request_id": "req_99",
            "model": "claude-opus-4-6",
            "timestamp_ms": 1_765_324_800_250u64,
            "latency_ms": 300,
            "cost_usd": 0.125,
            "usage": {
                "input_tokens": 1000,
                "output_tokens": 400,
                "cached_tokens": 5000,
                "cache_write_tokens": 800,
                "reasoning_tokens": 250
            }
        }),
    }];
    let traces = build_otlp_traces(&cfg, &batch);
    assert_eq!(
        traces["resourceSpans"][0]["scopeSpans"][0]["scope"]["version"],
        PLUGIN_VERSION
    );
    let attrs = traces["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["attributes"]
        .as_array()
        .expect("attrs");
    assert!(
        attrs
            .iter()
            .any(|a| a["key"] == "gen_ai.usage.cache_read_tokens"
                && a["value"]["intValue"] == "5000")
    );
    assert!(attrs.iter().any(
        |a| a["key"] == "gen_ai.usage.cache_creation_tokens" && a["value"]["intValue"] == "800"
    ));
    assert!(attrs.iter().any(
        |a| a["key"] == "gen_ai.usage.reasoning_tokens" && a["value"]["intValue"] == "250"
    ));
    assert!(
        attrs
            .iter()
            .any(|a| a["key"] == "gen_ai.usage.cost_usd" && a["value"]["doubleValue"] == 0.125)
    );

    let metrics = build_otlp_metrics(&cfg, &batch);
    let list = metrics["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
        .as_array()
        .expect("metrics");
    assert!(list.iter().any(|m| m["name"] == "zenpie.tokens.cached"));
    assert!(
        list.iter()
            .any(|m| m["name"] == "zenpie.tokens.cache_write")
    );
    assert!(list.iter().any(|m| m["name"] == "zenpie.tokens.reasoning"));
    assert!(list.iter().any(|m| m["name"] == "zenpie.cost.usd"));
}

#[test]
fn otel_endpoint_allows_http_intranet_and_blocks_metadata_urls() {
    for ok in [
        "http://otel-collector:4318",
        "http://10.0.0.5:4318",
        "http://localhost:4318",
        "https://otlp.example.com",
    ] {
        let cfg = OtelSettings::from_json(&json!({ "endpoint": ok }));
        assert_eq!(cfg.valid_endpoint().expect("valid"), Some(ok));
        assert!(cfg.traces_url().is_some());
        assert!(cfg.metrics_url().is_some());
    }
    for bad in [
        "http://169.254.169.254:4318",
        "http://0.0.0.0:4318",
        "ftp://otel.example.com:4318",
        "http://user:pass@otel-collector:4318",
    ] {
        let cfg = OtelSettings::from_json(&json!({ "endpoint": bad }));
        assert!(cfg.valid_endpoint().is_err(), "should reject {bad}");
    }
}
