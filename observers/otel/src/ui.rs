//! `observer-otel` 声明式设置页、动作与状态视图（`zenpie-decl 1.1`）。

use serde_json::json;
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, FieldKind, FieldSpec, PageLayout, PluginUiDescribe,
    StatusItem, StatusTone, StatusView,
};

use crate::{
    AUTH_SECRET_POOL, DEFAULT_BATCH_SIZE, DEFAULT_MAX_QUEUE, DEFAULT_TIMEOUT_MS, ExportStats,
    OtelSettings,
};

/// 构造 `zenpie-decl 1.1` 配置表单 Schema。
pub fn config_schema() -> ConfigSchema {
    ConfigSchema {
        title: Some("OpenTelemetry (OTLP/HTTP JSON)".into()),
        description: Some(
            "Batch and export ZenPie gateway traces and metrics to any OTLP/HTTP collector."
                .into(),
        ),
        module: Some("default".into()),
        fields: vec![
            FieldSpec {
                key: "endpoint".into(),
                label: "OTLP Endpoint Base URL".into(),
                description: Some(
                    "HTTPS base URL of your OTLP/HTTP collector (plugin appends /v1/traces and /v1/metrics)."
                        .into(),
                ),
                group: Some("Collector".into()),
                kind: FieldKind::Text,
                placeholder: Some("https://otlp.example.com".into()),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "service_name".into(),
                label: "Service Name".into(),
                description: Some("Value for OTLP resource attribute `service.name`.".into()),
                group: Some("Collector".into()),
                kind: FieldKind::Text,
                default: Some(json!("zenpie-gateway")),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "auth_token".into(),
                label: "Collector Auth Token".into(),
                description: Some(
                    "Optional API key or bearer token stored encrypted in KeyPool `observer-otel-auth`."
                        .into(),
                ),
                group: Some("Collector".into()),
                kind: FieldKind::Secret {
                    pool: AUTH_SECRET_POOL.into(),
                },
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "granted_hosts".into(),
                label: "Allowed Collector Hosts".into(),
                description: Some(
                    "Grant outbound HTTPS access to your OTLP collector hostname.".into(),
                ),
                group: Some("Collector".into()),
                kind: FieldKind::AllowHosts,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "auth_header".into(),
                label: "Auth Header Name".into(),
                group: Some("Collector".into()),
                kind: FieldKind::Text,
                default: Some(json!("authorization")),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "auth_bearer_prefix".into(),
                label: "Prefix Token with `Bearer `".into(),
                group: Some("Collector".into()),
                kind: FieldKind::Bool,
                default: Some(json!(true)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "export_traces".into(),
                label: "Export Traces (/v1/traces)".into(),
                group: Some("Pipelines".into()),
                kind: FieldKind::Bool,
                default: Some(json!(true)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "export_metrics".into(),
                label: "Export Metrics (/v1/metrics)".into(),
                group: Some("Pipelines".into()),
                kind: FieldKind::Bool,
                default: Some(json!(true)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "batch_size".into(),
                label: "Batch Size".into(),
                description: Some("Auto-export once buffered events reach this count (1–200).".into()),
                group: Some("Batching".into()),
                kind: FieldKind::Integer {
                    min: Some(1),
                    max: Some(200),
                },
                default: Some(json!(DEFAULT_BATCH_SIZE)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "max_queue_size".into(),
                label: "Max Queue Size".into(),
                description: Some(
                    "Maximum buffered events in local storage before oldest entries are dropped."
                        .into(),
                ),
                group: Some("Batching".into()),
                kind: FieldKind::Integer {
                    min: Some(16),
                    max: Some(2048),
                },
                default: Some(json!(DEFAULT_MAX_QUEUE)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "timeout_ms".into(),
                label: "Export Timeout (ms)".into(),
                group: Some("Batching".into()),
                kind: FieldKind::Integer {
                    min: Some(500),
                    max: Some(30_000),
                },
                default: Some(json!(DEFAULT_TIMEOUT_MS)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "resource_attributes".into(),
                label: "Extra Resource Attributes".into(),
                description: Some(
                    "Optional JSON key-value pairs attached to OTLP resource.attributes.".into(),
                ),
                group: Some("Batching".into()),
                kind: FieldKind::JsonObject,
                advanced: true,
                ..FieldSpec::default()
            },
        ],
        actions: Vec::new(),
    }
}

/// 构造 `zenpie-decl 1.1` 操作列表。
pub fn actions() -> Vec<ActionSpec> {
    vec![
        ActionSpec {
            id: "flush_now".into(),
            label: "Flush Queue Now".into(),
            description: Some(
                "Export all currently buffered spans and metrics immediately.".into(),
            ),
            style: ActionStyle::Primary,
            ..ActionSpec::default()
        },
        ActionSpec {
            id: "test_export".into(),
            label: "Send Test Span".into(),
            description: Some(
                "Send a synthetic `zenpie.otel.healthcheck` span to verify collector connectivity."
                    .into(),
            ),
            style: ActionStyle::Default,
            ..ActionSpec::default()
        },
        ActionSpec {
            id: "clear_queue".into(),
            label: "Clear Buffered Queue".into(),
            description: Some("Discard buffered events that have not yet been exported.".into()),
            style: ActionStyle::Danger,
            confirm: Some("Discard all buffered telemetry events waiting in local storage?".into()),
            inputs: Vec::new(),
        },
    ]
}

/// 构造 `zenpie-decl 1.1` 状态视图。
pub fn build_status_view(cfg: &OtelSettings, queued_len: usize, stats: &ExportStats) -> StatusView {
    let mut notices = Vec::new();
    let mut tone = StatusTone::Ok;

    match cfg.valid_endpoint() {
        Ok(None) => {
            tone = StatusTone::Neutral;
            notices.push(
                "Configure an HTTPS OTLP collector endpoint and grant its host to enable exports."
                    .into(),
            );
        }
        Err(err) => {
            tone = StatusTone::Warn;
            notices.push(err);
        }
        Ok(Some(_)) => {}
    }

    if let Some(err) = &stats.last_error {
        tone = StatusTone::Warn;
        notices.push(format!("Last export error: {err}"));
    }
    if stats.dropped_events > 0 {
        notices.push(format!(
            "{} buffered events were dropped due to queue overflow.",
            stats.dropped_events
        ));
    }

    let summary = if cfg.endpoint.is_none() {
        format!("Collector not configured · {queued_len} queued")
    } else {
        format!(
            "Exported {} spans ({} batches) · {} queued",
            stats.exported_spans, stats.exported_batches, queued_len
        )
    };

    StatusView {
        summary: Some(summary),
        tone,
        items: vec![
            StatusItem {
                label: "Collector Endpoint".into(),
                value: cfg
                    .endpoint
                    .clone()
                    .unwrap_or_else(|| "Not configured".into()),
                tone: if cfg.endpoint.is_some() {
                    StatusTone::Ok
                } else {
                    StatusTone::Neutral
                },
                mono: true,
            },
            StatusItem {
                label: "Service Name".into(),
                value: cfg.service_name.clone(),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Queued Events".into(),
                value: format!("{queued_len} / {}", cfg.max_queue_size),
                tone: if queued_len >= cfg.batch_size {
                    StatusTone::Warn
                } else {
                    StatusTone::Neutral
                },
                mono: true,
            },
            StatusItem {
                label: "Exported (Spans / Batches)".into(),
                value: format!("{} / {}", stats.exported_spans, stats.exported_batches),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Errors / Dropped".into(),
                value: format!("{} / {}", stats.export_errors, stats.dropped_events),
                tone: if stats.export_errors > 0 || stats.dropped_events > 0 {
                    StatusTone::Warn
                } else {
                    StatusTone::Neutral
                },
                mono: true,
            },
            StatusItem {
                label: "Last Export".into(),
                value: if stats.last_export_status.is_empty() {
                    "Idle".into()
                } else {
                    stats.last_export_status.clone()
                },
                tone: if stats.last_error.is_some() {
                    StatusTone::Warn
                } else {
                    StatusTone::Neutral
                },
                mono: false,
            },
        ],
        notices,
    }
}

/// 构造完整 `ui-decl` 描述。
pub fn build_ui_describe(
    cfg: &OtelSettings,
    queued_len: usize,
    stats: &ExportStats,
) -> PluginUiDescribe {
    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        nodes: Vec::new(),
        config_schema: Some(config_schema()),
        actions: actions(),
        status: Some(build_status_view(cfg, queued_len, stats)),
    }
}
