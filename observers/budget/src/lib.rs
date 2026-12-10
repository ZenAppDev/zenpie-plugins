//! `observer-budget`：本地按模型与 Agent 聚合 Token / 估算费用账本与预算告警（`observer` 多例槽位）。
//!
//! 全部状态保存在插件隔离 KV 存储（`ledger-v1.json`），零热路径阻塞；支持按日 / 按月预算阈值告警与可选 HTTPS Webhook 推送。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{str_of, utc_date_from_secs};

mod ui;
pub use ui::{actions, build_status_view, build_ui_describe, config_schema};

/// 账本在插件存储中的键名。
pub const LEDGER_STORAGE_KEY: &str = "ledger-v1.json";
/// 可选 Webhook 鉴权密钥所在的 KeyPool 名。
pub const WEBHOOK_SECRET_POOL: &str = "observer-budget-webhook";
/// 最多保留的按模型 / 按 Agent 分桶数（防高基数撑爆存储）。
pub const MAX_BUCKETS: usize = 128;
/// 默认保留天数。
pub const DEFAULT_RETENTION_DAYS: usize = 30;
/// 最大保留天数。
pub const MAX_RETENTION_DAYS: usize = 90;

/// 单模型每百万 Token 单价（美元）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelRate {
    /// 输入 Token 每百万单价（USD）。
    pub input_per_1m: f64,
    /// 输出 Token 每百万单价（USD）。
    pub output_per_1m: f64,
}

/// 插件模块设置（`default`）。
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetSettings {
    /// 每日预算上限（USD，`0.0` 表示不限制）。
    pub daily_budget_usd: f64,
    /// 每月预算上限（USD，`0.0` 表示不限制）。
    pub monthly_budget_usd: f64,
    /// 触发预警的预算占比（`0.1..=1.0`，默认 `0.8`）。
    pub warn_ratio: f64,
    /// 缺省输入单价（USD / 1M tokens）。
    pub default_input_per_1m: f64,
    /// 缺省输出单价（USD / 1M tokens）。
    pub default_output_per_1m: f64,
    /// 模型前缀 → 单价覆盖表（最长前缀匹配）。
    pub model_rates: BTreeMap<String, ModelRate>,
    /// 保留天数（`1..=90`）。
    pub retention_days: usize,
    /// 可选 HTTPS 告警 Webhook URL。
    pub webhook_url: Option<String>,
}

impl Default for BudgetSettings {
    fn default() -> Self {
        Self {
            daily_budget_usd: 0.0,
            monthly_budget_usd: 0.0,
            warn_ratio: 0.8,
            default_input_per_1m: 1.0,
            default_output_per_1m: 3.0,
            model_rates: BTreeMap::new(),
            retention_days: DEFAULT_RETENTION_DAYS,
            webhook_url: None,
        }
    }
}

impl BudgetSettings {
    /// 从模块设置 JSON 解析，对越界或非法值做安全钳制。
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
        out
    }

    /// 估算一次调用的美元花费（按模型名最长前缀匹配自定义费率，未命中时走缺省费率）。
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

    /// 校验 Webhook URL 是否为合法 HTTPS 地址。
    pub fn valid_webhook_url(&self) -> Result<Option<&str>, String> {
        let Some(url) = self.webhook_url.as_deref() else {
            return Ok(None);
        };
        if !url.starts_with("https://") || url.len() <= "https://".len() {
            return Err("通知地址必须是以 https:// 开头的完整网址".into());
        }
        Ok(Some(url))
    }
}

/// 聚合分桶（按天、按模型或按 Agent 复用）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bucket {
    pub requests: u64,
    pub failed_requests: u64,
    pub mcp_calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub estimated_cost_usd: f64,
}

impl Bucket {
    fn from_json(v: &Value) -> Self {
        Self {
            requests: v.get("requests").and_then(Value::as_u64).unwrap_or(0),
            failed_requests: v
                .get("failed_requests")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            mcp_calls: v.get("mcp_calls").and_then(Value::as_u64).unwrap_or(0),
            input_tokens: v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
            estimated_cost_usd: v
                .get("estimated_cost_usd")
                .and_then(Value::as_f64)
                .filter(|x| x.is_finite() && *x >= 0.0)
                .unwrap_or(0.0),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "requests": self.requests,
            "failed_requests": self.failed_requests,
            "mcp_calls": self.mcp_calls,
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "estimated_cost_usd": round_usd(self.estimated_cost_usd),
        })
    }

    fn add_completed(&mut self, input_tokens: u64, output_tokens: u64, cost_usd: f64) {
        self.requests = self.requests.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(output_tokens);
        self.estimated_cost_usd += cost_usd;
    }
}

/// 持久化在插件存储中的本地预算账本。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ledger {
    pub total: Bucket,
    pub daily: BTreeMap<String, Bucket>,
    pub by_model: BTreeMap<String, Bucket>,
    pub by_agent: BTreeMap<String, Bucket>,
    pub last_day: String,
    pub last_alert_key: String,
    pub last_alert_status: String,
    pub last_alert_error: Option<String>,
}

/// 需要发出的预算阈值告警事件。
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetAlert {
    /// 去重键（例如 `"day:2026-12-10:exceeded"`）。
    pub dedup_key: String,
    /// 周期（`"daily"` 或 `"monthly"`）。
    pub period: &'static str,
    /// 级别（`"warn"` 或 `"exceeded"`）。
    pub severity: &'static str,
    /// 周期标识（`YYYY-MM-DD` 或 `YYYY-MM`）。
    pub period_key: String,
    /// 当前估算支出（USD）。
    pub spend_usd: f64,
    /// 预算上限（USD）。
    pub budget_usd: f64,
}

impl BudgetAlert {
    /// 序列化为 Webhook JSON 载荷。
    pub fn to_webhook_payload(&self, ledger: &Ledger) -> Value {
        json!({
            "source": "observer-budget",
            "event": "budget.threshold_crossed",
            "period": self.period,
            "period_key": self.period_key,
            "severity": self.severity,
            "estimated_spend_usd": round_usd(self.spend_usd),
            "budget_usd": round_usd(self.budget_usd),
            "ratio": if self.budget_usd > 0.0 {
                (self.spend_usd / self.budget_usd * 1000.0).round() / 1000.0
            } else {
                0.0
            },
            "total_requests": ledger.total.requests,
            "total_tokens": ledger.total.input_tokens.saturating_add(ledger.total.output_tokens),
        })
    }
}

impl Ledger {
    /// 从存储 JSON 恢复；损坏或为空时返回干净空账本。
    pub fn from_json(v: &Value) -> Self {
        let Some(obj) = v.as_object() else {
            return Self::default();
        };
        let parse_map = |name: &str| -> BTreeMap<String, Bucket> {
            obj.get(name)
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .map(|(k, val)| (k.clone(), Bucket::from_json(val)))
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            total: obj.get("total").map(Bucket::from_json).unwrap_or_default(),
            daily: parse_map("daily"),
            by_model: parse_map("by_model"),
            by_agent: parse_map("by_agent"),
            last_day: str_of(v, "last_day").to_string(),
            last_alert_key: str_of(v, "last_alert_key").to_string(),
            last_alert_status: str_of(v, "last_alert_status").to_string(),
            last_alert_error: v
                .get("last_alert_error")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }

    /// 序列化为存储 JSON。
    pub fn to_json(&self) -> Value {
        let map_json = |m: &BTreeMap<String, Bucket>| -> Value {
            let mut out = serde_json::Map::new();
            for (k, b) in m {
                out.insert(k.clone(), b.to_json());
            }
            Value::Object(out)
        };
        json!({
            "schema_version": 1,
            "total": self.total.to_json(),
            "daily": map_json(&self.daily),
            "by_model": map_json(&self.by_model),
            "by_agent": map_json(&self.by_agent),
            "last_day": self.last_day,
            "last_alert_key": self.last_alert_key,
            "last_alert_status": self.last_alert_status,
            "last_alert_error": self.last_alert_error,
        })
    }

    /// 吸收一条标准观察者事件，返回是否产生新的预算告警。
    pub fn apply_event(
        &mut self,
        event_type: &str,
        payload: &Value,
        cfg: &BudgetSettings,
    ) -> Option<BudgetAlert> {
        let day = day_from_payload(payload);
        if day > self.last_day {
            self.last_day = day.clone();
        }
        match event_type {
            "request.completed" => {
                let model = normalize_label(str_of(payload, "model"), "unknown");
                let agent = normalize_label(str_of(payload, "agent_id"), "anonymous");
                let usage = payload.get("usage").unwrap_or(&Value::Null);
                let input_tokens = usage
                    .get("input_tokens")
                    .or_else(|| usage.get("prompt_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let output_tokens = usage
                    .get("output_tokens")
                    .or_else(|| usage.get("completion_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cost = cfg.estimate_cost(&model, input_tokens, output_tokens);
                self.total.add_completed(input_tokens, output_tokens, cost);
                self.daily.entry(day.clone()).or_default().add_completed(
                    input_tokens,
                    output_tokens,
                    cost,
                );
                upsert_bucket(&mut self.by_model, &model).add_completed(
                    input_tokens,
                    output_tokens,
                    cost,
                );
                upsert_bucket(&mut self.by_agent, &agent).add_completed(
                    input_tokens,
                    output_tokens,
                    cost,
                );
                self.prune_days(cfg.retention_days);
                self.check_alert(&day, cfg)
            }
            "request.failed" => {
                let model = normalize_label(str_of(payload, "model"), "unknown");
                let agent = normalize_label(str_of(payload, "agent_id"), "anonymous");
                self.total.failed_requests = self.total.failed_requests.saturating_add(1);
                let d = self.daily.entry(day).or_default();
                d.failed_requests = d.failed_requests.saturating_add(1);
                upsert_bucket(&mut self.by_model, &model).failed_requests += 1;
                upsert_bucket(&mut self.by_agent, &agent).failed_requests += 1;
                self.prune_days(cfg.retention_days);
                None
            }
            "mcp.tool_called" => {
                let agent = normalize_label(str_of(payload, "agent_id"), "anonymous");
                self.total.mcp_calls = self.total.mcp_calls.saturating_add(1);
                let d = self.daily.entry(day).or_default();
                d.mcp_calls = d.mcp_calls.saturating_add(1);
                upsert_bucket(&mut self.by_agent, &agent).mcp_calls += 1;
                self.prune_days(cfg.retention_days);
                None
            }
            _ => None,
        }
    }

    fn prune_days(&mut self, retention_days: usize) {
        while self.daily.len() > retention_days {
            if let Some(oldest) = self.daily.keys().next().cloned() {
                self.daily.remove(&oldest);
            } else {
                break;
            }
        }
    }

    /// 当前最近记录日的花费。
    pub fn active_day_spend(&self) -> (String, f64) {
        if let Some((day, bucket)) = self.daily.iter().next_back() {
            (day.clone(), bucket.estimated_cost_usd)
        } else {
            (String::new(), 0.0)
        }
    }

    /// 指定月份（`YYYY-MM`）的累计估算花费。
    pub fn month_spend(&self, month_prefix: &str) -> f64 {
        if month_prefix.is_empty() {
            return 0.0;
        }
        self.daily
            .iter()
            .filter(|(day, _)| day.starts_with(month_prefix))
            .map(|(_, b)| b.estimated_cost_usd)
            .sum()
    }

    fn check_alert(&self, day: &str, cfg: &BudgetSettings) -> Option<BudgetAlert> {
        let day_spend = self.daily.get(day).map_or(0.0, |b| b.estimated_cost_usd);
        let month_key = day.get(..7).unwrap_or(day);
        let month_spend = self.month_spend(month_key);

        let candidates = [
            (
                "daily",
                day.to_string(),
                day_spend,
                cfg.daily_budget_usd,
                "exceeded",
                1.0,
            ),
            (
                "monthly",
                month_key.to_string(),
                month_spend,
                cfg.monthly_budget_usd,
                "exceeded",
                1.0,
            ),
            (
                "daily",
                day.to_string(),
                day_spend,
                cfg.daily_budget_usd,
                "warn",
                cfg.warn_ratio,
            ),
            (
                "monthly",
                month_key.to_string(),
                month_spend,
                cfg.monthly_budget_usd,
                "warn",
                cfg.warn_ratio,
            ),
        ];

        for (period, period_key, spend, budget, severity, ratio) in candidates {
            if budget > 0.0 && spend >= budget * ratio {
                let dedup_key = format!("{period}:{period_key}:{severity}");
                if self.last_alert_key == dedup_key {
                    return None;
                }
                return Some(BudgetAlert {
                    dedup_key,
                    period,
                    severity,
                    period_key,
                    spend_usd: spend,
                    budget_usd: budget,
                });
            }
        }
        None
    }
}

fn upsert_bucket<'a>(map: &'a mut BTreeMap<String, Bucket>, key: &str) -> &'a mut Bucket {
    if !map.contains_key(key) && map.len() >= MAX_BUCKETS {
        return map.entry("(other)".to_string()).or_default();
    }
    map.entry(key.to_string()).or_default()
}

fn normalize_label(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(96).collect()
    }
}

fn day_from_payload(payload: &Value) -> String {
    let ts_ms = payload
        .get("timestamp_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if ts_ms == 0 {
        "1970-01-01".to_string()
    } else {
        utc_date_from_secs((ts_ms / 1_000) as i64)
    }
}

fn round_usd(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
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
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugin::{PluginError, result};
    use zenpie_plugins_kit::header;
    use zenpie_plugins_kit::wasm::{http_json, load_json, save_json, settings};

    const WEBHOOK_TIMEOUT_MS: u32 = 5_000;

    fn current_settings() -> BudgetSettings {
        BudgetSettings::from_json(&settings("default"))
    }

    fn load_ledger() -> Ledger {
        Ledger::from_json(&load_json(LEDGER_STORAGE_KEY))
    }

    fn send_webhook(cfg: &BudgetSettings, payload: &Value) -> Result<u16, String> {
        let Some(url) = cfg.valid_webhook_url()? else {
            return Err("未配置告警通知地址".into());
        };
        let mut headers = Vec::new();
        if let Ok((key_id, token)) = host::keypool_acquire(WEBHOOK_SECRET_POOL) {
            headers.push(header("authorization", &format!("Bearer {}", token.trim())));
            let res = http_json("POST", url, headers, Some(payload), WEBHOOK_TIMEOUT_MS);
            match res {
                Ok((status, _, _)) => {
                    let outcome = match status {
                        401 | 403 => "unauthorized",
                        429 => "rate-limited",
                        500..=599 => "transient-error",
                        _ => "ok",
                    };
                    host::keypool_report(WEBHOOK_SECRET_POOL, &key_id, outcome, None);
                    if (200..300).contains(&status) {
                        Ok(status)
                    } else {
                        Err(format!("HTTP {status}"))
                    }
                }
                Err(e) => {
                    host::keypool_report(WEBHOOK_SECRET_POOL, &key_id, "transient-error", None);
                    Err(e.message)
                }
            }
        } else {
            let (status, _, _) = http_json("POST", url, headers, Some(payload), WEBHOOK_TIMEOUT_MS)
                .map_err(|e| e.message)?;
            if (200..300).contains(&status) {
                Ok(status)
            } else {
                Err(format!("HTTP {status}"))
            }
        }
    }

    pub fn on_event(args: Value) -> Option<Value> {
        result((|| {
            let event_type = str_of(&args, "event-type");
            let payload = args.get("payload").unwrap_or(&Value::Null);
            let cfg = current_settings();
            let mut ledger = load_ledger();
            let alert = ledger.apply_event(event_type, payload, &cfg);
            if let Some(alert) = alert {
                ledger.last_alert_key = alert.dedup_key.clone();
                if cfg.webhook_url.is_some() {
                    let sev = if alert.severity == "exceeded" {
                        "超限"
                    } else {
                        "预警"
                    };
                    match send_webhook(&cfg, &alert.to_webhook_payload(&ledger)) {
                        Ok(status) => {
                            ledger.last_alert_status = format!("已发送{sev}告警（HTTP {status}）");
                            ledger.last_alert_error = None;
                        }
                        Err(err) => {
                            ledger.last_alert_status = "告警推送失败".into();
                            ledger.last_alert_error = Some(err);
                        }
                    }
                } else {
                    let sev = if alert.severity == "exceeded" {
                        "超限"
                    } else {
                        "预警"
                    };
                    ledger.last_alert_status = format!("已触发{sev}（未配置通知地址）");
                }
            }
            save_json(LEDGER_STORAGE_KEY, &ledger.to_json())?;
            Ok(Value::Null)
        })())
    }

    pub fn flush(_: Value) -> Option<Value> {
        // 账本每次事件已持久化到隔离存储；flush 保持幂等成功
        result(Ok(Value::Null))
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        let cfg = current_settings();
        let ledger = load_ledger();
        result(
            serde_json::to_value(build_ui_describe(&ledger, &cfg))
                .map_err(|e| PluginError::internal(e.to_string())),
        )
    }

    pub fn ui_render_view(_: Value) -> Option<Value> {
        ui_describe(Value::Null)
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        let action = str_of(call, "action");
        result(match action {
            "reset_ledger" => {
                let _ = host::storage_delete(LEDGER_STORAGE_KEY);
                Ok(json!({
                    "ok": true,
                    "message": "已清空本地费用与用量账单。",
                }))
            }
            "export_ledger" => {
                let ledger = load_ledger();
                Ok(json!({
                    "ok": true,
                    "ledger": ledger.to_json(),
                }))
            }
            "test_alert" => {
                let cfg = current_settings();
                let mut ledger = load_ledger();
                let sample = json!({
                    "source": "observer-budget",
                    "event": "budget.test_alert",
                    "severity": "test",
                    "estimated_spend_usd": round_usd(ledger.total.estimated_cost_usd),
                    "total_requests": ledger.total.requests,
                });
                match send_webhook(&cfg, &sample) {
                    Ok(status) => {
                        ledger.last_alert_status = format!("测试告警已送达（HTTP {status}）");
                        ledger.last_alert_error = None;
                        let _ = save_json(LEDGER_STORAGE_KEY, &ledger.to_json());
                        Ok(json!({
                            "ok": true,
                            "status": status,
                            "message": format!("测试告警已成功发送（HTTP {status}）。"),
                        }))
                    }
                    Err(err) => {
                        ledger.last_alert_status = "测试告警失败".into();
                        ledger.last_alert_error = Some(err.clone());
                        let _ = save_json(LEDGER_STORAGE_KEY, &ledger.to_json());
                        Err(PluginError::internal(format!("测试告警发送失败：{err}")))
                    }
                }
            }
            other => Err(PluginError::invalid_input(format!(
                "费用预算插件不支持操作 `{other}`"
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

    #[test]
    fn ledger_aggregates_tokens_spend_and_triggers_deduped_alerts() {
        let cfg = BudgetSettings::from_json(&json!({
            "daily_budget_usd": 1.0,
            "warn_ratio": 0.5,
            "model_rates": {
                "claude-opus": { "input_per_1m": 15.0, "output_per_1m": 75.0 }
            }
        }));
        let mut ledger = Ledger::default();

        // 10k input ($0.15) + 5k output ($0.375) = $0.525 -> crosses 50% warn
        let ev1 = json!({
            "timestamp_ms": 1_765_324_800_000u64, // 2025-12-10
            "model": "claude-opus-4-6",
            "agent_id": "claude",
            "usage": { "input_tokens": 10_000, "output_tokens": 5_000 }
        });
        let alert1 = ledger
            .apply_event("request.completed", &ev1, &cfg)
            .expect("warn alert");
        assert_eq!(alert1.severity, "warn");
        assert_eq!(alert1.period, "daily");
        ledger.last_alert_key = alert1.dedup_key;

        // Second small call still below 100% -> deduped, no repeat warn
        let ev2 = json!({
            "timestamp_ms": 1_765_324_900_000u64,
            "model": "claude-opus-4-6",
            "agent_id": "claude",
            "usage": { "input_tokens": 1_000, "output_tokens": 1_000 }
        });
        assert!(
            ledger
                .apply_event("request.completed", &ev2, &cfg)
                .is_none()
        );

        // Third call pushes total > $1.00 -> exceeded alert
        let ev3 = json!({
            "timestamp_ms": 1_765_325_000_000u64,
            "model": "claude-opus-4-6",
            "agent_id": "codex",
            "usage": { "input_tokens": 10_000, "output_tokens": 6_000 }
        });
        let alert3 = ledger
            .apply_event("request.completed", &ev3, &cfg)
            .expect("exceeded alert");
        assert_eq!(alert3.severity, "exceeded");

        // Round-trip persistence
        let restored = Ledger::from_json(&ledger.to_json());
        assert_eq!(restored.total.requests, 3);
        assert_eq!(restored.by_agent.len(), 2);
        assert_eq!(restored.by_model["claude-opus-4-6"].requests, 3);
    }

    #[test]
    fn ui_decl_schema_actions_and_status_pass_zenpie_decl_validators() {
        let cfg = BudgetSettings::from_json(&json!({
            "daily_budget_usd": 5.0,
            "webhook_url": "http://insecure.example.com"
        }));
        let ledger = Ledger::default();
        let desc = build_ui_describe(&ledger, &cfg);
        validate_layout(desc.layout.as_ref().expect("layout")).expect("layout");
        for node in &desc.nodes {
            validate_tree(node).expect("node");
        }
        validate_config_schema(desc.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&desc.actions).expect("actions");
        let status = desc.status.as_ref().expect("status");
        validate_status_view(status).expect("status");
        assert_eq!(status.tone, StatusTone::Warn);
        assert!(!status.notices.is_empty());
    }
}
