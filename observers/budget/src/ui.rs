//! `observer-budget` 声明式设置页、动作与状态视图（`zenpie-decl 1.1`）。

use std::collections::BTreeMap;

use serde_json::json;
use zenpie_decl::{
    ActionSpec, ActionStyle, ConfigSchema, DeclNode, FieldKind, FieldSpec, PageLayout,
    PluginUiDescribe, StatusItem, StatusTone, StatusView,
};

use crate::{
    Bucket, BudgetSettings, DEFAULT_RETENTION_DAYS, Ledger, MAX_RETENTION_DAYS,
    WEBHOOK_SECRET_POOL, format_usd,
};

fn top_bucket(map: &BTreeMap<String, Bucket>) -> Option<(&str, &Bucket)> {
    map.iter()
        .max_by(|a, b| {
            a.1.estimated_cost_usd
                .total_cmp(&b.1.estimated_cost_usd)
                .then_with(|| a.1.requests.cmp(&b.1.requests))
        })
        .map(|(k, v)| (k.as_str(), v))
}

/// 构造 `zenpie-decl 1.1` 配置表单 Schema。
pub fn config_schema() -> ConfigSchema {
    ConfigSchema {
        title: Some("费用与用量预算".into()),
        description: Some(
            "在本地按模型和 AI 工具统计 Token 用量与估算花费，超限时发出提醒。".into(),
        ),
        module: Some("default".into()),
        fields: vec![
            FieldSpec {
                key: "daily_budget_usd".into(),
                label: "每日预算上限（美元）".into(),
                description: Some("每日估算花费上限，填 0 表示不限制。".into()),
                group: Some("预算提醒".into()),
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: None,
                },
                default: Some(json!(0.0)),
                placeholder: Some("10.0".into()),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "monthly_budget_usd".into(),
                label: "每月预算上限（美元）".into(),
                description: Some("每月估算花费上限，填 0 表示不限制。".into()),
                group: Some("预算提醒".into()),
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: None,
                },
                default: Some(json!(0.0)),
                placeholder: Some("100.0".into()),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "warn_ratio".into(),
                label: "预警比例".into(),
                description: Some(
                    "花费达到预算的该比例时提前预警（0.1 至 1.0，默认 0.8）。".into(),
                ),
                group: Some("预算提醒".into()),
                kind: FieldKind::Number {
                    min: Some(0.1),
                    max: Some(1.0),
                },
                default: Some(json!(0.8)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "include_subscription_list_cost".into(),
                label: "计入订阅参考费用".into(),
                description: Some(
                    "默认仅统计按量付费账单费用；开启后将订阅套餐的参考目录费用也纳入预算统计。"
                        .into(),
                ),
                group: Some("预算提醒".into()),
                kind: FieldKind::Bool,
                default: Some(json!(false)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "default_input_per_1m".into(),
                label: "默认输入单价（美元 / 百万 Token）".into(),
                group: Some("费率估算".into()),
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
                label: "默认输出单价（美元 / 百万 Token）".into(),
                group: Some("费率估算".into()),
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: None,
                },
                default: Some(json!(0.0)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "model_rates".into(),
                label: "按模型自定义单价".into(),
                description: Some(
                    "JSON 对象，按模型名前缀配置 {\"input_per_1m\": ..., \"output_per_1m\": ...}。"
                        .into(),
                ),
                group: Some("费率估算".into()),
                kind: FieldKind::JsonObject,
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "retention_days".into(),
                label: "账单保留天数".into(),
                description: Some("本地按天保存用量明细的天数（1 至 90 天）。".into()),
                group: Some("本地记录".into()),
                kind: FieldKind::Integer {
                    min: Some(1),
                    max: Some(MAX_RETENTION_DAYS as i64),
                },
                default: Some(json!(DEFAULT_RETENTION_DAYS)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "webhook_url".into(),
                label: "告警通知地址（Webhook）".into(),
                description: Some("可选的 HTTP / HTTPS 通知地址（支持内网与本机），超出预算时自动推送 JSON 提醒。".into()),
                group: Some("告警通知".into()),
                kind: FieldKind::Text,
                placeholder: Some("https://hooks.example.com/zenpie-budget 或 http://alertmanager.internal:9093/hook".into()),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "webhook_secret".into(),
                label: "通知鉴权令牌".into(),
                description: Some("可选的 Bearer 访问令牌，将加密保存在本机密钥库中。".into()),
                group: Some("告警通知".into()),
                kind: FieldKind::Secret {
                    pool: WEBHOOK_SECRET_POOL.into(),
                },
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "granted_hosts".into(),
                label: "允许访问的通知域名".into(),
                description: Some("放行告警通知地址所在的域名或主机（支持 HTTP / HTTPS）。".into()),
                group: Some("告警通知".into()),
                kind: FieldKind::AllowHosts,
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
            id: "test_alert".into(),
            label: "发送测试告警".into(),
            description: Some("向已配置的 HTTP / HTTPS 通知地址发送一条模拟预算提醒。".into()),
            style: ActionStyle::Default,
            ..ActionSpec::default()
        },
        ActionSpec {
            id: "export_ledger".into(),
            label: "导出账单 JSON".into(),
            description: Some("导出当前本地累计的 Token 与估算费用明细。".into()),
            style: ActionStyle::Default,
            ..ActionSpec::default()
        },
        ActionSpec {
            id: "reset_ledger".into(),
            label: "清空本地账单".into(),
            description: Some("删除本地保存的所有花费与 Token 统计记录。".into()),
            style: ActionStyle::Danger,
            confirm: Some("确定要清空本地记录的所有 Token 与费用统计吗？清空后无法恢复。".into()),
            inputs: Vec::new(),
        },
    ]
}

/// 构造 `zenpie-decl 1.1` 紧凑只读状态视图。
pub fn build_status_view(ledger: &Ledger, cfg: &BudgetSettings) -> StatusView {
    let (active_day, day_spend) = ledger.active_day_spend();
    let month_key = active_day.get(..7).unwrap_or("");
    let month_spend = ledger.month_spend(month_key);

    let mut notices = Vec::new();
    let mut tone = if ledger.total.requests == 0 && ledger.total.mcp_calls == 0 {
        StatusTone::Neutral
    } else {
        StatusTone::Ok
    };

    if let Err(err) = cfg.valid_webhook_url() {
        notices.push(err);
        tone = StatusTone::Warn;
    }
    if cfg.daily_budget_usd > 0.0 {
        if day_spend >= cfg.daily_budget_usd {
            tone = StatusTone::Error;
            notices.push(format!(
                "单日花费已超出预算（{active_day}）：{} / {}",
                format_usd(day_spend),
                format_usd(cfg.daily_budget_usd)
            ));
        } else if day_spend >= cfg.daily_budget_usd * cfg.warn_ratio {
            if tone != StatusTone::Error {
                tone = StatusTone::Warn;
            }
            notices.push(format!(
                "单日花费接近预算（{active_day}）：{} / {}",
                format_usd(day_spend),
                format_usd(cfg.daily_budget_usd)
            ));
        }
    }
    if cfg.monthly_budget_usd > 0.0 {
        if month_spend >= cfg.monthly_budget_usd {
            tone = StatusTone::Error;
            notices.push(format!(
                "本月花费已超出预算（{month_key}）：{} / {}",
                format_usd(month_spend),
                format_usd(cfg.monthly_budget_usd)
            ));
        } else if month_spend >= cfg.monthly_budget_usd * cfg.warn_ratio {
            if tone != StatusTone::Error {
                tone = StatusTone::Warn;
            }
            notices.push(format!(
                "本月花费接近预算（{month_key}）：{} / {}",
                format_usd(month_spend),
                format_usd(cfg.monthly_budget_usd)
            ));
        }
    }
    if let Some(err) = &ledger.last_alert_error {
        notices.push(format!("上次告警发送失败：{err}"));
    }

    let total_tokens = ledger
        .total
        .input_tokens
        .saturating_add(ledger.total.output_tokens);
    let summary = if ledger.total.requests == 0 && ledger.total.failed_requests == 0 {
        "暂未记录到任何用量".to_string()
    } else if cfg.daily_budget_usd > 0.0 {
        format!(
            "今日 {} / {} · {} 次请求 · {} Token",
            format_usd(day_spend),
            format_usd(cfg.daily_budget_usd),
            ledger.total.requests,
            total_tokens
        )
    } else {
        format!(
            "累计 {} · {} 次请求 · {} Token",
            format_usd(ledger.total.estimated_cost_usd),
            ledger.total.requests,
            total_tokens
        )
    };

    let top_model = top_bucket(&ledger.by_model)
        .map(|(m, b)| format!("{m} ({})", format_usd(b.estimated_cost_usd)))
        .unwrap_or_else(|| "—".into());
    let top_agent = top_bucket(&ledger.by_agent)
        .map(|(a, b)| format!("{a}（{} 次请求）", b.requests))
        .unwrap_or_else(|| "—".into());
    let webhook_status = match cfg.webhook_url.as_deref() {
        None => "未开启".to_string(),
        Some(_) if !ledger.last_alert_status.is_empty() => ledger.last_alert_status.clone(),
        Some(_) => "已配置（等待触发）".to_string(),
    };

    StatusView {
        summary: Some(summary),
        tone,
        items: vec![
            StatusItem {
                label: "最近单日花费".into(),
                value: if active_day.is_empty() {
                    "$0.0000".into()
                } else {
                    format!("{} ({active_day})", format_usd(day_spend))
                },
                tone,
                mono: true,
            },
            StatusItem {
                label: "本月累计花费".into(),
                value: if month_key.is_empty() {
                    "$0.0000".into()
                } else {
                    format!("{} ({month_key})", format_usd(month_spend))
                },
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "请求数（成功 / 失败）".into(),
                value: format!(
                    "{} / {}（工具调用 {} 次）",
                    ledger.total.requests, ledger.total.failed_requests, ledger.total.mcp_calls
                ),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Token 用量（输入 / 输出）".into(),
                value: format!(
                    "{} / {}",
                    ledger.total.input_tokens, ledger.total.output_tokens
                ),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "花费最高模型".into(),
                value: top_model,
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "使用最多 AI 工具".into(),
                value: top_agent,
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "告警通知".into(),
                value: webhook_status,
                tone: if ledger.last_alert_error.is_some() {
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

/// 构造完整 `ui-decl` 描述（向后兼容 1.0 `layout`/`nodes` + 1.1 `config_schema`/`actions`/`status`）。
pub fn build_ui_describe(ledger: &Ledger, cfg: &BudgetSettings) -> PluginUiDescribe {
    let mut model_rows: Vec<Vec<String>> = ledger
        .by_model
        .iter()
        .map(|(m, b)| {
            vec![
                m.clone(),
                b.requests.to_string(),
                b.input_tokens.to_string(),
                b.output_tokens.to_string(),
                format_usd(b.estimated_cost_usd),
            ]
        })
        .collect();
    model_rows.truncate(20);

    let mut nodes = Vec::new();
    if !model_rows.is_empty() {
        nodes.push(DeclNode::Section {
            title: "按模型用量明细（估算）".into(),
            children: vec![DeclNode::Table {
                columns: vec![
                    "模型".into(),
                    "请求次数".into(),
                    "输入 Token".into(),
                    "输出 Token".into(),
                    "估算花费".into(),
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
        status: Some(build_status_view(ledger, cfg)),
    }
}
