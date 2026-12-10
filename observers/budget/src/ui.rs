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
        title: Some("Budget & Spend Ledger".into()),
        description: Some(
            "Track local estimated LLM spend and token usage per model/agent with optional budget alerts."
                .into(),
        ),
        module: Some("default".into()),
        fields: vec![
            FieldSpec {
                key: "daily_budget_usd".into(),
                label: "Daily Budget (USD)".into(),
                description: Some("Daily spend threshold in USD (0 disables daily alerts).".into()),
                group: Some("Budgets".into()),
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
                label: "Monthly Budget (USD)".into(),
                description: Some(
                    "Monthly spend threshold in USD (0 disables monthly alerts).".into(),
                ),
                group: Some("Budgets".into()),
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
                label: "Warning Ratio".into(),
                description: Some(
                    "Emit a warning alert once spend reaches this fraction of the budget (0.1–1.0)."
                        .into(),
                ),
                group: Some("Budgets".into()),
                kind: FieldKind::Number {
                    min: Some(0.1),
                    max: Some(1.0),
                },
                default: Some(json!(0.8)),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "default_input_per_1m".into(),
                label: "Default Input Price ($ / 1M tokens)".into(),
                group: Some("Pricing Estimates".into()),
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: None,
                },
                default: Some(json!(1.0)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "default_output_per_1m".into(),
                label: "Default Output Price ($ / 1M tokens)".into(),
                group: Some("Pricing Estimates".into()),
                kind: FieldKind::Number {
                    min: Some(0.0),
                    max: None,
                },
                default: Some(json!(3.0)),
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "model_rates".into(),
                label: "Per-Model Rate Overrides".into(),
                description: Some(
                    "JSON object mapping model prefixes to {\"input_per_1m\": ..., \"output_per_1m\": ...}."
                        .into(),
                ),
                group: Some("Pricing Estimates".into()),
                kind: FieldKind::JsonObject,
                advanced: true,
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "retention_days".into(),
                label: "Retention Days".into(),
                description: Some("Number of daily buckets retained locally (1–90).".into()),
                group: Some("Storage".into()),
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
                label: "Alert Webhook URL".into(),
                description: Some(
                    "Optional HTTPS endpoint receiving JSON budget threshold alerts.".into(),
                ),
                group: Some("Alert Webhook".into()),
                kind: FieldKind::Text,
                placeholder: Some("https://hooks.example.com/zenpie-budget".into()),
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "webhook_secret".into(),
                label: "Webhook Bearer Token".into(),
                description: Some(
                    "Optional bearer token stored encrypted in host KeyPool `observer-budget-webhook`."
                        .into(),
                ),
                group: Some("Alert Webhook".into()),
                kind: FieldKind::Secret {
                    pool: WEBHOOK_SECRET_POOL.into(),
                },
                ..FieldSpec::default()
            },
            FieldSpec {
                key: "granted_hosts".into(),
                label: "Allowed Webhook Hosts".into(),
                description: Some(
                    "Grant outbound HTTPS access to your alert webhook hostname.".into(),
                ),
                group: Some("Alert Webhook".into()),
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
            label: "Send Test Alert".into(),
            description: Some(
                "Send a synthetic budget alert to the configured HTTPS webhook.".into(),
            ),
            style: ActionStyle::Default,
            ..ActionSpec::default()
        },
        ActionSpec {
            id: "export_ledger".into(),
            label: "Export Ledger JSON".into(),
            description: Some("Return the current local token and spend ledger summary.".into()),
            style: ActionStyle::Default,
            ..ActionSpec::default()
        },
        ActionSpec {
            id: "reset_ledger".into(),
            label: "Reset Ledger".into(),
            description: Some("Delete all local spend and token counters from storage.".into()),
            style: ActionStyle::Danger,
            confirm: Some(
                "Clear all locally recorded token and spend counters? This action cannot be undone."
                    .into(),
            ),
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
                "Daily budget exceeded ({active_day}): {} / {}",
                format_usd(day_spend),
                format_usd(cfg.daily_budget_usd)
            ));
        } else if day_spend >= cfg.daily_budget_usd * cfg.warn_ratio {
            if tone != StatusTone::Error {
                tone = StatusTone::Warn;
            }
            notices.push(format!(
                "Daily budget warning ({active_day}): {} / {}",
                format_usd(day_spend),
                format_usd(cfg.daily_budget_usd)
            ));
        }
    }
    if cfg.monthly_budget_usd > 0.0 {
        if month_spend >= cfg.monthly_budget_usd {
            tone = StatusTone::Error;
            notices.push(format!(
                "Monthly budget exceeded ({month_key}): {} / {}",
                format_usd(month_spend),
                format_usd(cfg.monthly_budget_usd)
            ));
        } else if month_spend >= cfg.monthly_budget_usd * cfg.warn_ratio {
            if tone != StatusTone::Error {
                tone = StatusTone::Warn;
            }
            notices.push(format!(
                "Monthly budget warning ({month_key}): {} / {}",
                format_usd(month_spend),
                format_usd(cfg.monthly_budget_usd)
            ));
        }
    }
    if let Some(err) = &ledger.last_alert_error {
        notices.push(format!("Last webhook error: {err}"));
    }

    let total_tokens = ledger
        .total
        .input_tokens
        .saturating_add(ledger.total.output_tokens);
    let summary = if ledger.total.requests == 0 && ledger.total.failed_requests == 0 {
        "No usage events recorded yet".to_string()
    } else if cfg.daily_budget_usd > 0.0 {
        format!(
            "Day {} / {} · {} reqs · {} tokens",
            format_usd(day_spend),
            format_usd(cfg.daily_budget_usd),
            ledger.total.requests,
            total_tokens
        )
    } else {
        format!(
            "Total {} · {} reqs · {} tokens",
            format_usd(ledger.total.estimated_cost_usd),
            ledger.total.requests,
            total_tokens
        )
    };

    let top_model = top_bucket(&ledger.by_model)
        .map(|(m, b)| format!("{m} ({})", format_usd(b.estimated_cost_usd)))
        .unwrap_or_else(|| "—".into());
    let top_agent = top_bucket(&ledger.by_agent)
        .map(|(a, b)| format!("{a} ({} reqs)", b.requests))
        .unwrap_or_else(|| "—".into());
    let webhook_status = match cfg.webhook_url.as_deref() {
        None => "Disabled".to_string(),
        Some(_) if !ledger.last_alert_status.is_empty() => ledger.last_alert_status.clone(),
        Some(_) => "Configured (idle)".to_string(),
    };

    StatusView {
        summary: Some(summary),
        tone,
        items: vec![
            StatusItem {
                label: "Latest Day Spend".into(),
                value: if active_day.is_empty() {
                    "$0.0000".into()
                } else {
                    format!("{} ({active_day})", format_usd(day_spend))
                },
                tone,
                mono: true,
            },
            StatusItem {
                label: "Month Spend".into(),
                value: if month_key.is_empty() {
                    "$0.0000".into()
                } else {
                    format!("{} ({month_key})", format_usd(month_spend))
                },
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Requests (OK / Failed)".into(),
                value: format!(
                    "{} / {} (MCP: {})",
                    ledger.total.requests, ledger.total.failed_requests, ledger.total.mcp_calls
                ),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Tokens (In / Out)".into(),
                value: format!(
                    "{} / {}",
                    ledger.total.input_tokens, ledger.total.output_tokens
                ),
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Top Model".into(),
                value: top_model,
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Top Agent".into(),
                value: top_agent,
                tone: StatusTone::Neutral,
                mono: true,
            },
            StatusItem {
                label: "Alert Webhook".into(),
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
            title: "Per-Model Breakdown (Estimated)".into(),
            children: vec![DeclNode::Table {
                columns: vec![
                    "Model".into(),
                    "Requests".into(),
                    "Input Tokens".into(),
                    "Output Tokens".into(),
                    "Est. USD".into(),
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
