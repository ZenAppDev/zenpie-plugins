use serde_json::json;
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, DeclNode, FieldKind, FieldSpec, PageLayout,
    PluginUiDescribe, StatusItem, StatusTone, StatusView,
};

use crate::ledger::{
    DEFAULT_MAX_PREVIEWS, DEFAULT_MAX_TRACES, DEFAULT_RETENTION_DAYS, MAX_PREVIEWS_CAP,
    MAX_RETENTION_DAYS, MAX_TRACES_CAP, TraceRing, UsageLedger, UsageSettings, format_usd,
    is_mcp_noise_target,
};

pub fn config_schema() -> ConfigSchema {
    ConfigSchema {
        title: Some("用量记录与上下文分析".into()),
        description: Some(
            "本地保存请求历史、用途归因、Token 细分与 8 分区上下文占比（绝不保存提示词原文到磁盘）。"
                .into(),
        ),
        module: Some("default".into()),
        fields: vec![
            FieldSpec {
                key: "capture_prompt_preview".into(),
                label: "在内存中暂存已脱敏上下文预览".into(),
                description: Some(
                    "开启后可在请求详情中点击具体工具/系统提示词查看已脱敏片段；仅存于进程内存，关闭开关或退出即自动清空。"
                        .into(),
                ),
                group: Some("隐私与预览".into()),
                kind: FieldKind::Bool,
                default: Some(json!(true)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "max_preview_entries".into(),
                label: "内存预览保留条数".into(),
                description: Some("内存中最多保留最近多少条请求的上下文预览（1 至 32 条）。".into()),
                group: Some("隐私与预览".into()),
                kind: FieldKind::Integer {
                    min: Some(1),
                    max: Some(MAX_PREVIEWS_CAP as i64),
                },
                default: Some(json!(DEFAULT_MAX_PREVIEWS)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "max_traces".into(),
                label: "本地请求历史上限".into(),
                description: Some("本地最多保留的请求追踪与上下文构成记录条数（50 至 2000 条）。".into()),
                group: Some("本地存储".into()),
                kind: FieldKind::Integer {
                    min: Some(50),
                    max: Some(MAX_TRACES_CAP as i64),
                },
                default: Some(json!(DEFAULT_MAX_TRACES)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "retention_days".into(),
                label: "统计保留天数".into(),
                description: Some("本地按小时聚合用量统计的保留天数（1 至 90 天）。".into()),
                group: Some("本地存储".into()),
                kind: FieldKind::Integer {
                    min: Some(1),
                    max: Some(MAX_RETENTION_DAYS as i64),
                },
                default: Some(json!(DEFAULT_RETENTION_DAYS)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "model_prices".into(),
                label: "自定义模型单价规则".into(),
                description: Some(
                    "JSON 对象：键为 供应商/模型、*/模型、供应商/* 或裸模型名（支持末尾 * 通配），值为 {\"input\":单价,\"output\":单价,\"cache_read\":缓存读,\"cache_write\":缓存写,\"cache_write_1h\":1小时缓存写}（美元/百万 Token）或 [输入, 输出] 简写。优先于默认兜底单价。"
                        .into(),
                ),
                group: Some("费用估算".into()),
                kind: FieldKind::JsonObject,
                default: Some(json!("{}")),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "default_input_per_1m".into(),
                label: "缺省输入单价（美元 / 百万 Token）".into(),
                description: Some("当模型目录未提供费率时的默认估算单价，填 0 表示不估算。".into()),
                group: Some("费用估算".into()),
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: None,
                },
                default: Some(json!(0.0)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "default_output_per_1m".into(),
                label: "缺省输出单价（美元 / 百万 Token）".into(),
                description: Some("当模型目录未提供费率时的默认估算单价，填 0 表示不估算。".into()),
                group: Some("费用估算".into()),
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: None,
                },
                default: Some(json!(0.0)),
                advanced: true,
                ..FieldSpec::default()
            },
        ],
        actions: Vec::new(),
    }
}

pub fn actions() -> Vec<ActionSpec> {
    vec![ActionSpec {
        id: "usage-clear".into(),
        label: "清空用量与上下文记录".into(),
        description: Some("清除本地统计账本、请求历史以及内存中的脱敏预览缓存。".into()),
        style: ActionStyle::Danger,
        confirm: Some("确定要清空所有本地用量统计与请求历史吗？清空后无法恢复。".into()),
        inputs: Vec::new(),
    }]
}

pub fn build_status_view(
    ledger: &UsageLedger,
    ring: &TraceRing,
    cfg: &UsageSettings,
) -> StatusView {
    let total_reqs = ledger.effective_total_requests();
    let failed_reqs = ledger.effective_total_failed_requests();
    let mcp_calls = ledger.effective_total_mcp_calls();
    let stored_traces = ring.valid_len();
    let total_tokens = ledger
        .total
        .input_tokens
        .saturating_add(ledger.total.output_tokens);
    let tone = if total_reqs == 0 {
        StatusTone::Neutral
    } else {
        StatusTone::Ok
    };
    let summary = if total_reqs == 0 {
        "暂未记录到任何请求".to_string()
    } else {
        format!(
            "累计 {} 次请求 · {} Token · 账单 {}",
            total_reqs,
            total_tokens,
            format_usd(ledger.total.billed_cost_usd)
        )
    };
    let preview_label = if cfg.capture_prompt_preview {
        format!("已开启（仅内存保留最近 {} 条）", cfg.max_preview_entries)
    } else {
        "已关闭（仅保存名称与 Token 占比）".to_string()
    };

    StatusView {
        summary: Some(summary),
        tone,
        items: vec![
            StatusItem {
                label: "累计请求（含异常）".into(),
                value: format!("{total_reqs}（异常 {failed_reqs} · MCP {mcp_calls}）"),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "已缓存请求明细".into(),
                value: format!("{stored_traces} / {} 条", cfg.max_traces),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Token 累计（输入 / 输出）".into(),
                value: format!(
                    "{} / {}",
                    ledger.total.input_tokens, ledger.total.output_tokens
                ),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "上下文预览缓存".into(),
                value: preview_label,
                tone: StatusTone::Neutral,
                mono: false,
            },
        ],
        notices: Vec::new(),
    }
}

pub fn build_ui_describe(
    ledger: &UsageLedger,
    ring: &TraceRing,
    cfg: &UsageSettings,
) -> PluginUiDescribe {
    let by_model = ledger.by_model_summary();
    let mut model_rows: Vec<Vec<String>> = by_model
        .iter()
        .filter_map(|(m, b)| {
            let eff_requests = if m == "unknown" || is_mcp_noise_target(m) {
                b.requests.saturating_sub(b.mcp_calls)
            } else {
                b.requests
            };
            (eff_requests > 0).then(|| {
                vec![
                    m.clone(),
                    eff_requests.to_string(),
                    b.input_tokens.to_string(),
                    b.output_tokens.to_string(),
                    format_usd(b.billed_cost_usd),
                ]
            })
        })
        .collect();
    model_rows.truncate(20);

    let mut nodes = Vec::new();
    if !model_rows.is_empty() {
        nodes.push(DeclNode::Section {
            title: "按模型用量统计".into(),
            children: vec![DeclNode::Table {
                columns: vec![
                    "模型".into(),
                    "请求数".into(),
                    "输入 Token".into(),
                    "输出 Token".into(),
                    "账单费用".into(),
                ],
                rows: model_rows,
            }],
        });
    }

    PluginUiDescribe {
        layout: Some(PageLayout::FormSettings),
        nodes,
        config_schema: Some(config_schema()),
        actions: actions(),
        status: Some(build_status_view(ledger, ring, cfg)),
    }
}
