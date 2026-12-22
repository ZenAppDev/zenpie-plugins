use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::str_of;

mod ledger;
#[cfg(test)]
mod tests;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

pub use ledger::{Bucket, BudgetAlert, HourSpend, Ledger, TokenUsage};
pub use ui::{actions, build_status_view, build_ui_describe, config_schema};

pub const LEDGER_STORAGE_KEY: &str = "ledger-v1.json";
pub const WEBHOOK_SECRET_POOL: &str = "observer-budget-webhook";
pub const MAX_BUCKETS: usize = 128;
pub const MAX_HOUR_BUCKETS: usize = 2_160;
pub const MAX_SCOPE_PER_HOUR: usize = 64;
pub const MAX_RECENT_MCP_IDS: usize = 64;
pub const DEFAULT_RETENTION_DAYS: usize = 30;
pub const MAX_RETENTION_DAYS: usize = 90;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelRate {
    pub input_per_1m: f64,
    pub output_per_1m: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BudgetRuleConfig {
    pub scope: String,
    pub target: String,
    pub period: String,
    pub limit_usd: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BudgetSettings {
    pub daily_budget_usd: f64,
    pub monthly_budget_usd: f64,
    pub warn_ratio: f64,
    pub include_subscription_list_cost: bool,
    pub default_input_per_1m: f64,
    pub default_output_per_1m: f64,
    pub model_rates: BTreeMap<String, ModelRate>,
    pub rules: Vec<BudgetRuleConfig>,
    pub retention_days: usize,
    pub webhook_url: Option<String>,
}

impl Default for BudgetSettings {
    fn default() -> Self {
        Self {
            daily_budget_usd: 0.0,
            monthly_budget_usd: 0.0,
            warn_ratio: 0.8,
            include_subscription_list_cost: false,
            default_input_per_1m: 0.0,
            default_output_per_1m: 0.0,
            model_rates: BTreeMap::new(),
            rules: Vec::new(),
            retention_days: DEFAULT_RETENTION_DAYS,
            webhook_url: None,
        }
    }
}

impl BudgetSettings {
    pub fn from_json(v: &Value) -> Self {
        let mut out = Self::default();
        if let Some(d) = v.get("daily_budget_usd").and_then(Value::as_f64)
            && d.is_finite()
            && d >= 0.0
        {
            out.daily_budget_usd = d;
        }
        if let Some(m) = v.get("monthly_budget_usd").and_then(Value::as_f64)
            && m.is_finite()
            && m >= 0.0
        {
            out.monthly_budget_usd = m;
        }
        if let Some(r) = v.get("warn_ratio").and_then(Value::as_f64)
            && r.is_finite()
        {
            out.warn_ratio = r.clamp(0.1, 1.0);
        }
        if let Some(b) = v
            .get("include_subscription_list_cost")
            .and_then(Value::as_bool)
        {
            out.include_subscription_list_cost = b;
        }
        if let Some(i) = v.get("default_input_per_1m").and_then(Value::as_f64)
            && i.is_finite()
            && i >= 0.0
        {
            out.default_input_per_1m = i;
        }
        if let Some(o) = v.get("default_output_per_1m").and_then(Value::as_f64)
            && o.is_finite()
            && o >= 0.0
        {
            out.default_output_per_1m = o;
        }
        if let Some(days) = v.get("retention_days").and_then(Value::as_u64) {
            out.retention_days = (days as usize).clamp(1, MAX_RETENTION_DAYS);
        }
        if let Some(url) = v.get("webhook_url").and_then(Value::as_str) {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                out.webhook_url = Some(trimmed.to_string());
            }
        }
        if let Some(map) = v.get("model_rates").and_then(Value::as_object) {
            for (prefix, spec) in map {
                let key = prefix.trim().to_ascii_lowercase();
                if key.is_empty() {
                    continue;
                }
                let input = spec
                    .get("input_per_1m")
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .unwrap_or(out.default_input_per_1m);
                let output = spec
                    .get("output_per_1m")
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .unwrap_or(out.default_output_per_1m);
                out.model_rates.insert(
                    key,
                    ModelRate {
                        input_per_1m: input,
                        output_per_1m: output,
                    },
                );
            }
        }
        if let Some(arr) = v.get("rules").and_then(Value::as_array) {
            for item in arr {
                let scope = str_of(item, "scope").trim().to_ascii_lowercase();
                if !matches!(
                    scope.as_str(),
                    "global" | "agent" | "provider" | "model" | "purpose" | "key"
                ) {
                    continue;
                }
                let period = str_of(item, "period").trim().to_ascii_lowercase();
                if !matches!(period.as_str(), "daily" | "monthly") {
                    continue;
                }
                let Some(limit_usd) = item
                    .get("limit_usd")
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite() && *n > 0.0)
                else {
                    continue;
                };
                let target = str_of(item, "target").trim();
                let target = if target.is_empty() {
                    "all".to_string()
                } else {
                    target.chars().take(96).collect()
                };
                out.rules.push(BudgetRuleConfig {
                    scope,
                    target,
                    period,
                    limit_usd,
                });
            }
        }
        out
    }

    pub fn estimate_cost(&self, model: &str, input_tokens: u64, output_tokens: u64) -> f64 {
        let lower = model.trim().to_ascii_lowercase();
        let rate = self
            .model_rates
            .iter()
            .filter(|(prefix, _)| lower.starts_with(prefix.as_str()))
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(_, r)| *r)
            .unwrap_or(ModelRate {
                input_per_1m: self.default_input_per_1m,
                output_per_1m: self.default_output_per_1m,
            });
        (input_tokens as f64 * rate.input_per_1m + output_tokens as f64 * rate.output_per_1m)
            / 1_000_000.0
    }

    pub fn valid_webhook_url(&self) -> Result<Option<&str>, String> {
        let Some(url) = self.webhook_url.as_deref() else {
            return Ok(None);
        };
        let _ = zenpie_plugins_kit::net::validate_user_http_url(url, 2048, "通知地址")?;
        Ok(Some(url))
    }
}

fn alert_level_for(spent: f64, limit: f64, warn_ratio: f64) -> &'static str {
    if limit <= 0.0 {
        return "ok";
    }
    if spent >= limit {
        "exceeded"
    } else if spent >= limit * warn_ratio {
        "warn"
    } else {
        "ok"
    }
}

fn worse_alert(a: &'static str, b: &'static str) -> &'static str {
    match (a, b) {
        ("exceeded", _) | (_, "exceeded") => "exceeded",
        ("warn", _) | (_, "warn") => "warn",
        _ => "ok",
    }
}

pub fn build_budget_status(ledger: &Ledger, cfg: &BudgetSettings, call: &Value) -> Value {
    let now_ms = call.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let tz_offset_mins = call
        .get("tz_offset_mins")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(-840, 840) as i32;

    let today_spent = ledger.spend_for_window(now_ms, tz_offset_mins, "daily", "global", "all");
    let month_spent = ledger.spend_for_window(now_ms, tz_offset_mins, "monthly", "global", "all");

    let mut rules_out = Vec::new();
    let mut overall = "ok";

    let mut push_rule = |scope: &str, target: &str, period: &str, spent: f64, limit: f64| {
        let level = alert_level_for(spent, limit, cfg.warn_ratio);
        overall = worse_alert(overall, level);
        let usage_percent = if limit > 0.0 {
            ((spent / limit) * 1000.0).round() / 10.0
        } else {
            0.0
        };
        rules_out.push(json!({
            "scope": scope,
            "target": target,
            "period": period,
            "spent_usd": round_usd(spent),
            "limit_usd": round_usd(limit),
            "usage_percent": usage_percent,
            "alert_level": level,
        }));
    };

    if cfg.daily_budget_usd > 0.0 {
        push_rule("global", "all", "daily", today_spent, cfg.daily_budget_usd);
    }
    if cfg.monthly_budget_usd > 0.0 {
        push_rule(
            "global",
            "all",
            "monthly",
            month_spent,
            cfg.monthly_budget_usd,
        );
    }
    for r in &cfg.rules {
        let spent = ledger.spend_for_window(now_ms, tz_offset_mins, &r.period, &r.scope, &r.target);
        push_rule(&r.scope, &r.target, &r.period, spent, r.limit_usd);
    }

    json!({
        "capability": "budget-tracker",
        "include_subscription_list_cost": cfg.include_subscription_list_cost,
        "today_spent_usd": round_usd(today_spent),
        "month_spent_usd": round_usd(month_spent),
        "daily_limit_usd": round_usd(cfg.daily_budget_usd),
        "monthly_limit_usd": round_usd(cfg.monthly_budget_usd),
        "alert_level": overall,
        "rules": rules_out,
        "updated_at_ms": ledger.updated_at_ms,
    })
}

pub(crate) fn round_usd(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else {
        (v * 10_000.0).round() / 10_000.0
    }
}

pub(crate) fn format_usd(v: f64) -> String {
    format!("${v:.4}")
}

zenpie_plugin::abi_section!("observer-plugin");
zenpie_plugin::export!("observer", "on-event", on_event);
zenpie_plugin::export!("observer", "flush", flush);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_render_view);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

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
