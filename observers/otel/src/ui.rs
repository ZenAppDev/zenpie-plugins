//! `observer-otel` 声明式设置页、动作与状态视图（`zenpie-decl 1.1`）。

use serde_json::json;
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, FieldKind, FieldSpec, PageLayout, PluginUiDescribe,
    StatusItem, StatusTone, StatusView,
};

use crate::{
    AUTH_SECRET_POOL, DEFAULT_BATCH_SIZE, DEFAULT_MAX_QUEUE, DEFAULT_TIMEOUT_MS, ExportStats,
    MAX_TIMEOUT_MS, OtelSettings,
};

/// 构造 `zenpie-decl 1.1` 配置表单 Schema。
pub fn config_schema() -> ConfigSchema {
    ConfigSchema {
        title: Some("OpenTelemetry 监控上报".into()),
        description: Some(
            "批量汇总对话链路与性能指标，按 OTLP/HTTP JSON 格式推送到监控平台。".into(),
        ),
        module: Some("default".into()),
        fields: vec![
            FieldSpec {
                key: "endpoint".into(),
                label: "接收端根地址".into(),
                description: Some(
                    "监控服务的 HTTP / HTTPS 根地址（支持内网与本机，插件会自动拼接 /v1/traces 与 /v1/metrics）。"
                        .into(),
                ),
                group: Some("接收端设置".into()),
                kind: FieldKind::Text,
                placeholder: Some("https://otlp.example.com 或 http://otel-collector:4318".into()),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "service_name".into(),
                label: "服务名称".into(),
                description: Some("上报到监控平台时用于标识本服务的名称（service.name）。".into()),
                group: Some("接收端设置".into()),
                kind: FieldKind::Text,
                default: Some(json!("zenpie-gateway")),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "auth_token".into(),
                label: "鉴权令牌".into(),
                description: Some(
                    "可选的接口密钥或 Bearer 令牌，将加密保存在本机密钥库中。".into(),
                ),
                group: Some("接收端设置".into()),
                kind: FieldKind::Secret {
                    pool: AUTH_SECRET_POOL.into(),
                },
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "granted_hosts".into(),
                label: "允许访问的接收域名".into(),
                description: Some("放行监控接收地址所在的域名或主机（支持 HTTP / HTTPS）。".into()),
                group: Some("接收端设置".into()),
                kind: FieldKind::AllowHosts,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "auth_header".into(),
                label: "鉴权请求头名称".into(),
                group: Some("接收端设置".into()),
                kind: FieldKind::Text,
                default: Some(json!("authorization")),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "auth_bearer_prefix".into(),
                label: "自动附加 Bearer 前缀".into(),
                group: Some("接收端设置".into()),
                kind: FieldKind::Bool,
                default: Some(json!(true)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "export_traces".into(),
                label: "上报调用链路（/v1/traces）".into(),
                group: Some("上报内容".into()),
                kind: FieldKind::Bool,
                default: Some(json!(true)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "export_metrics".into(),
                label: "上报统计指标（/v1/metrics）".into(),
                group: Some("上报内容".into()),
                kind: FieldKind::Bool,
                default: Some(json!(true)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "batch_size".into(),
                label: "批量发送条数".into(),
                description: Some("本地缓存达到该条数时自动上报（1 至 200）。".into()),
                group: Some("批量与缓存".into()),
                kind: FieldKind::Integer {
                    min: Some(1),
                    max: Some(200),
                },
                default: Some(json!(DEFAULT_BATCH_SIZE)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "max_queue_size".into(),
                label: "最大缓存条数".into(),
                description: Some(
                    "本地最多缓存的事件数，超出后自动丢弃最早的记录（16 至 2048）。".into(),
                ),
                group: Some("批量与缓存".into()),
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
                label: "上报超时（毫秒）".into(),
                group: Some("批量与缓存".into()),
                kind: FieldKind::Integer {
                    min: Some(500),
                    max: Some(MAX_TIMEOUT_MS as i64),
                },
                default: Some(json!(DEFAULT_TIMEOUT_MS)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "resource_attributes".into(),
                label: "附加资源属性".into(),
                description: Some("可选的 JSON 键值对，将附加到上报数据的资源属性中。".into()),
                group: Some("批量与缓存".into()),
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
            label: "立即上报缓存".into(),
            description: Some("马上把当前缓存在本地的链路和指标全部发送出去。".into()),
            style: ActionStyle::Primary,
            ..ActionSpec::default()
        },
        ActionSpec {
            id: "test_export".into(),
            label: "发送测试数据".into(),
            description: Some("发送一条健康检查链路记录，验证接收端是否连通。".into()),
            style: ActionStyle::Default,
            ..ActionSpec::default()
        },
        ActionSpec {
            id: "clear_queue".into(),
            label: "清空待上报队列".into(),
            description: Some("丢弃当前尚未上报的本地缓存事件。".into()),
            style: ActionStyle::Danger,
            confirm: Some("确定要清空本地等待上报的所有监控事件吗？".into()),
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
            notices.push("请先填写 HTTPS 接收端地址并放行对应域名，以开启监控上报。".into());
        }
        Err(err) => {
            tone = StatusTone::Warn;
            notices.push(err);
        }
        Ok(Some(_)) => {}
    }

    if let Some(err) = &stats.last_error {
        tone = StatusTone::Warn;
        notices.push(format!("上次上报出错：{err}"));
    }
    if stats.dropped_events > 0 {
        notices.push(format!(
            "缓存队列已满，共丢弃了 {} 条较早的事件。",
            stats.dropped_events
        ));
    }

    let summary = if cfg.endpoint.is_none() {
        format!("未配置接收端 · 待上报 {queued_len} 条")
    } else {
        format!(
            "已上报 {} 条链路（{} 批）· 待上报 {queued_len} 条",
            stats.exported_spans, stats.exported_batches
        )
    };

    StatusView {
        summary: Some(summary),
        tone,
        items: vec![
            StatusItem {
                label: "接收端地址".into(),
                value: cfg.endpoint.clone().unwrap_or_else(|| "未配置".into()),
                tone: if cfg.endpoint.is_some() {
                    StatusTone::Ok
                } else {
                    StatusTone::Neutral
                },
                mono: true,
            },
            StatusItem {
                label: "服务名称".into(),
                value: cfg.service_name.clone(),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "待上报缓存".into(),
                value: format!("{queued_len} / {}", cfg.max_queue_size),
                tone: if queued_len >= cfg.batch_size {
                    StatusTone::Warn
                } else {
                    StatusTone::Neutral
                },
                mono: true,
            },
            StatusItem {
                label: "已上报（条数 / 批次）".into(),
                value: format!("{} / {}", stats.exported_spans, stats.exported_batches),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "失败 / 丢弃".into(),
                value: format!("{} / {}", stats.export_errors, stats.dropped_events),
                tone: if stats.export_errors > 0 || stats.dropped_events > 0 {
                    StatusTone::Warn
                } else {
                    StatusTone::Neutral
                },
                mono: true,
            },
            StatusItem {
                label: "最近一次上报".into(),
                value: if stats.last_export_status.is_empty() {
                    "空闲".into()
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
