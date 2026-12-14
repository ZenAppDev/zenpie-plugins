//! 标准化供应商配额与余额响应构建器（规范 schema，消除网关猜测逻辑）。
//!
//! 所有支持 `provider#quota` 的插件均通过 [`QuotaReply`] 返回统一结构：
//! - `status`：`"ok" | "unconfigured" | "unsupported" | "error"`；
//! - `plan` / `label` / `tier` / `unit` / `account_status` / `healthy` / `warning` / `message` / `quota_pool`；
//! - `currency` / `balance` / `used` / `limit` / `remaining` / `reset_at` / `expires_at` / `display` / `top_up` / `bonus`；
//! - `windows`（[`QuotaWindow`] 列表）；
//! - 可选附加只读元数据通过 [`QuotaReply::extra`] 合并至响应对象（绝不包含任何明文凭据）。

use serde_json::{Map, Value};

/// 供应商配额查询的规范状态枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaStatus {
    /// 查询成功，已附带配额窗口或余额快照。
    Ok,
    /// 尚未配置查询所需的 API Key、管理 Key 或 OAuth 凭据。
    Unconfigured,
    /// 当前供应商或当前套餐不支持配额查询。
    Unsupported,
    /// 查询失败（上游异常、超限等）。
    Error,
}

impl QuotaStatus {
    /// 返回规范字符串状态值（`"ok" | "unconfigured" | "unsupported" | "error"`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unconfigured => "unconfigured",
            Self::Unsupported => "unsupported",
            Self::Error => "error",
        }
    }
}

/// 单个订阅 / 滚动配额周期窗口。
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    name: String,
    used: Option<f64>,
    limit: Option<f64>,
    remaining: Option<f64>,
    usage_percent: Option<f64>,
    resets_at: Option<String>,
    remaining_resets: Option<u64>,
    unit: Option<String>,
    aside: bool,
    extra: Map<String, Value>,
}

impl QuotaWindow {
    /// 构造指定窗口名称的配额窗口。
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            used: None,
            limit: None,
            remaining: None,
            usage_percent: None,
            resets_at: None,
            remaining_resets: None,
            unit: None,
            aside: false,
            extra: Map::new(),
        }
    }

    pub fn used(mut self, v: Option<f64>) -> Self {
        self.used = v.filter(|n| n.is_finite());
        self
    }

    pub fn limit(mut self, v: Option<f64>) -> Self {
        self.limit = v.filter(|n| n.is_finite());
        self
    }

    pub fn remaining(mut self, v: Option<f64>) -> Self {
        self.remaining = v.filter(|n| n.is_finite());
        self
    }

    pub fn usage_percent(mut self, v: Option<f64>) -> Self {
        self.usage_percent = v.filter(|n| n.is_finite());
        self
    }

    pub fn resets_at(mut self, v: Option<String>) -> Self {
        self.resets_at = clean_opt_string(v);
        self
    }

    pub fn remaining_resets(mut self, v: Option<u64>) -> Self {
        self.remaining_resets = v;
        self
    }

    pub fn unit(mut self, v: Option<String>) -> Self {
        self.unit = clean_opt_string(v);
        self
    }

    pub fn aside(mut self, v: bool) -> Self {
        self.aside = v;
        self
    }

    /// 写入窗口级扩展字段（如 `display`）。
    pub fn extra(mut self, key: impl Into<String>, value: Value) -> Self {
        self.extra.insert(key.into(), value);
        self
    }

    /// 转为规范 JSON 对象。
    pub fn into_value(self) -> Value {
        let mut obj = self.extra;
        obj.insert("name".into(), Value::String(self.name));
        insert_opt_num(&mut obj, "used", self.used);
        insert_opt_num(&mut obj, "limit", self.limit);
        insert_opt_num(&mut obj, "remaining", self.remaining);
        insert_opt_num(&mut obj, "usage_percent", self.usage_percent);
        insert_opt_str(&mut obj, "resets_at", self.resets_at);
        if let Some(r) = self.remaining_resets {
            obj.insert("remaining_resets".into(), Value::from(r));
        }
        insert_opt_str(&mut obj, "unit", self.unit);
        obj.insert("aside".into(), Value::Bool(self.aside));
        Value::Object(obj)
    }
}

/// 标准化供应商配额响应构建器。
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaReply {
    status: QuotaStatus,
    plan: Option<String>,
    label: Option<String>,
    tier: Option<String>,
    unit: Option<String>,
    account_status: Option<String>,
    healthy: Option<bool>,
    warning: Option<String>,
    message: Option<String>,
    quota_pool: Option<String>,
    expires_at: Option<String>,
    currency: Option<String>,
    balance: Option<f64>,
    used: Option<f64>,
    limit: Option<f64>,
    remaining: Option<f64>,
    reset_at: Option<String>,
    display: Option<String>,
    top_up: Option<f64>,
    bonus: Option<f64>,
    windows: Option<Vec<QuotaWindow>>,
    extra: Map<String, Value>,
}

impl QuotaReply {
    /// 构造成功配额/余额快照（`status = "ok"`）。
    pub fn ok(plan: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            status: QuotaStatus::Ok,
            plan: clean_opt_str_val(plan.into()),
            label: clean_opt_str_val(label.into()),
            tier: None,
            unit: None,
            account_status: None,
            healthy: None,
            warning: None,
            message: None,
            quota_pool: None,
            expires_at: None,
            currency: None,
            balance: None,
            used: None,
            limit: None,
            remaining: None,
            reset_at: None,
            display: None,
            top_up: None,
            bonus: None,
            windows: Some(Vec::new()),
            extra: Map::new(),
        }
    }

    /// 构造未配置凭据响应（`status = "unconfigured"`）。
    pub fn unconfigured(message: impl Into<String>) -> Self {
        Self::status_only(QuotaStatus::Unconfigured, message)
    }

    /// 构造不支持配额查询响应（`status = "unsupported"`）。
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::status_only(QuotaStatus::Unsupported, message)
    }

    /// 构造错误响应（`status = "error"`）。
    pub fn error(message: impl Into<String>) -> Self {
        Self::status_only(QuotaStatus::Error, message)
    }

    fn status_only(status: QuotaStatus, message: impl Into<String>) -> Self {
        Self {
            status,
            plan: None,
            label: None,
            tier: None,
            unit: None,
            account_status: None,
            healthy: None,
            warning: None,
            message: clean_opt_str_val(message.into()),
            quota_pool: None,
            expires_at: None,
            currency: None,
            balance: None,
            used: None,
            limit: None,
            remaining: None,
            reset_at: None,
            display: None,
            top_up: None,
            bonus: None,
            windows: None,
            extra: Map::new(),
        }
    }

    pub fn plan(mut self, v: impl Into<String>) -> Self {
        self.plan = clean_opt_str_val(v.into());
        self
    }

    pub fn label(mut self, v: impl Into<String>) -> Self {
        self.label = clean_opt_str_val(v.into());
        self
    }

    pub fn tier(mut self, v: Option<String>) -> Self {
        self.tier = clean_opt_string(v);
        self
    }

    pub fn unit(mut self, v: Option<String>) -> Self {
        self.unit = clean_opt_string(v);
        self
    }

    pub fn account_status(mut self, v: Option<String>) -> Self {
        self.account_status = clean_opt_string(v);
        self
    }

    pub fn healthy(mut self, v: Option<bool>) -> Self {
        self.healthy = v;
        self
    }

    pub fn warning(mut self, v: Option<String>) -> Self {
        self.warning = clean_opt_string(v);
        self
    }

    pub fn message(mut self, v: Option<String>) -> Self {
        self.message = clean_opt_string(v);
        self
    }

    pub fn quota_pool(mut self, v: Option<String>) -> Self {
        self.quota_pool = clean_opt_string(v);
        self
    }

    pub fn expires_at(mut self, v: Option<String>) -> Self {
        self.expires_at = clean_opt_string(v);
        self
    }

    pub fn currency(mut self, v: Option<String>) -> Self {
        self.currency = clean_opt_string(v);
        self
    }

    pub fn balance(mut self, v: Option<f64>) -> Self {
        self.balance = v.filter(|n| n.is_finite());
        self
    }

    pub fn used(mut self, v: Option<f64>) -> Self {
        self.used = v.filter(|n| n.is_finite());
        self
    }

    pub fn limit(mut self, v: Option<f64>) -> Self {
        self.limit = v.filter(|n| n.is_finite());
        self
    }

    pub fn remaining(mut self, v: Option<f64>) -> Self {
        self.remaining = v.filter(|n| n.is_finite());
        self
    }

    pub fn reset_at(mut self, v: Option<String>) -> Self {
        self.reset_at = clean_opt_string(v);
        self
    }

    pub fn display(mut self, v: Option<String>) -> Self {
        self.display = clean_opt_string(v);
        self
    }

    pub fn top_up(mut self, v: Option<f64>) -> Self {
        self.top_up = v.filter(|n| n.is_finite());
        self
    }

    pub fn bonus(mut self, v: Option<f64>) -> Self {
        self.bonus = v.filter(|n| n.is_finite());
        self
    }

    pub fn windows(mut self, windows: Vec<QuotaWindow>) -> Self {
        self.windows = Some(windows);
        self
    }

    pub fn window(mut self, window: QuotaWindow) -> Self {
        self.windows.get_or_insert_with(Vec::new).push(window);
        self
    }

    /// 合并供应商特定只读扩展字段（不覆盖规范核心键）。
    pub fn extra(mut self, key: impl Into<String>, value: Value) -> Self {
        self.extra.insert(key.into(), value);
        self
    }

    /// 序列化为规范 JSON 对象。
    pub fn into_value(self) -> Value {
        let mut obj = self.extra;
        obj.insert(
            "status".into(),
            Value::String(self.status.as_str().to_string()),
        );
        insert_opt_str(&mut obj, "plan", self.plan);
        insert_opt_str(&mut obj, "label", self.label);
        insert_opt_str(&mut obj, "tier", self.tier);
        insert_opt_str(&mut obj, "unit", self.unit);
        insert_opt_str(&mut obj, "account_status", self.account_status);
        if let Some(h) = self.healthy {
            obj.insert("healthy".into(), Value::Bool(h));
        }
        insert_opt_str(&mut obj, "warning", self.warning);
        insert_opt_str(&mut obj, "message", self.message);
        insert_opt_str(&mut obj, "quota_pool", self.quota_pool);
        insert_opt_str(&mut obj, "expires_at", self.expires_at);
        insert_opt_str(&mut obj, "currency", self.currency);
        insert_opt_num(&mut obj, "balance", self.balance);
        insert_opt_num(&mut obj, "used", self.used);
        insert_opt_num(&mut obj, "limit", self.limit);
        insert_opt_num(&mut obj, "remaining", self.remaining);
        insert_opt_str(&mut obj, "reset_at", self.reset_at);
        insert_opt_str(&mut obj, "display", self.display);
        insert_opt_num(&mut obj, "top_up", self.top_up);
        insert_opt_num(&mut obj, "bonus", self.bonus);
        if let Some(windows) = self.windows {
            obj.insert(
                "windows".into(),
                Value::Array(windows.into_iter().map(QuotaWindow::into_value).collect()),
            );
        }
        Value::Object(obj)
    }
}

/// 计算使用率百分比（四舍五入至 1 位小数）；分母非正或非有限值时返回 `None`。
pub fn calc_usage_percent(used: f64, limit: f64) -> Option<f64> {
    if !used.is_finite() || !limit.is_finite() || limit <= 0.0 {
        return None;
    }
    Some(((used.max(0.0) / limit) * 1000.0).round() / 10.0)
}

/// 将数值百分比四舍五入至 1 位小数。
pub fn round_1dp(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// 按货币代码格式化金额展示字符串（2 位小数），如 `¥12.50`、`-$2.50`。
pub fn format_currency_display(currency: &str, amount: f64) -> String {
    crate::format_money(amount, currency)
}

/// 按货币代码与自定义小数位格式化金额展示字符串（如 4 位小数的 `$12.3456`）。
pub fn format_currency_display_dp(currency: &str, amount: f64, decimals: usize) -> String {
    if !amount.is_finite() {
        return String::new();
    }
    let abs_fmt = format!("{:.*}", decimals, amount.abs());
    let zero_fmt = format!("{:.*}", decimals, 0.0f64);
    let sign = if amount < 0.0 && abs_fmt != zero_fmt {
        "-"
    } else {
        ""
    };
    let sym = crate::currency_symbol(currency);
    if !sym.is_empty() {
        format!("{sign}{sym}{abs_fmt}")
    } else {
        let code = currency.trim().to_ascii_uppercase();
        if code.is_empty() {
            format!("{sign}{abs_fmt}")
        } else {
            format!("{sign}{abs_fmt} {code}")
        }
    }
}

/// 将额度窗口秒数格式化为标准中文周期名称（如 `"5 小时"`、`"7 天"`、`"30 分钟"`）。
pub fn format_window_duration_zh(seconds: u64, fallback: &str) -> String {
    if seconds == 0 {
        return fallback.to_string();
    }
    if seconds.is_multiple_of(86_400) {
        format!("{} 天", seconds / 86_400)
    } else if seconds.is_multiple_of(3_600) {
        format!("{} 小时", seconds / 3_600)
    } else if seconds.is_multiple_of(60) {
        format!("{} 分钟", (seconds / 60).max(1))
    } else {
        let mins = (seconds as f64 / 60.0).round().max(1.0) as u64;
        format!("{mins} 分钟")
    }
}

fn clean_opt_string(v: Option<String>) -> Option<String> {
    v.and_then(clean_opt_str_val)
}

fn clean_opt_str_val(v: String) -> Option<String> {
    let trimmed = v.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn insert_opt_str(obj: &mut Map<String, Value>, key: &str, value: Option<String>) {
    if let Some(v) = value {
        obj.insert(key.into(), Value::String(v));
    }
}

fn insert_opt_num(obj: &mut Map<String, Value>, key: &str, value: Option<f64>) {
    if let Some(v) = value.filter(|n| n.is_finite()) {
        obj.insert(key.into(), Value::from(v));
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn canonical_quota_reply_emits_expected_fields_for_all_statuses() {
        let ok = QuotaReply::ok("demo-pro", "Demo Pro")
            .tier(Some("pro".into()))
            .unit(Some("Credits".into()))
            .currency(Some("USD".into()))
            .balance(Some(12.5))
            .used(Some(25.0))
            .limit(Some(100.0))
            .remaining(Some(75.0))
            .reset_at(Some("2026-10-18T00:00:00Z".into()))
            .display(Some(format_currency_display("USD", 12.5)))
            .healthy(Some(true))
            .window(
                QuotaWindow::new("5 小时")
                    .used(Some(25.0))
                    .limit(Some(100.0))
                    .remaining(Some(75.0))
                    .usage_percent(calc_usage_percent(25.0, 100.0))
                    .resets_at(Some("2026-10-18T00:00:00Z".into())),
            )
            .extra("custom_note", json!("ok"))
            .into_value();
        assert_eq!(ok["status"], "ok");
        assert_eq!(ok["plan"], "demo-pro");
        assert_eq!(ok["label"], "Demo Pro");
        assert_eq!(ok["display"], "$12.50");
        assert_eq!(ok["used"], 25.0);
        assert_eq!(ok["limit"], 100.0);
        assert_eq!(ok["remaining"], 75.0);
        assert_eq!(ok["reset_at"], "2026-10-18T00:00:00Z");
        assert_eq!(ok["windows"][0]["usage_percent"], 25.0);
        assert_eq!(ok["windows"][0]["aside"], false);
        assert_eq!(ok["custom_note"], "ok");

        let unconf = QuotaReply::unconfigured("请配置管理 Key")
            .plan("demo-pro")
            .quota_pool(Some("demo-mgmt".into()))
            .into_value();
        assert_eq!(unconf["status"], "unconfigured");
        assert_eq!(unconf["quota_pool"], "demo-mgmt");
        assert_eq!(unconf["message"], "请配置管理 Key");
        assert!(unconf.get("windows").is_none());

        let unsup = QuotaReply::unsupported("不支持配额查询")
            .plan("demo-payg")
            .into_value();
        assert_eq!(unsup["status"], "unsupported");

        let err = QuotaReply::error("上游返回 500").into_value();
        assert_eq!(err["status"], "error");
        assert_eq!(format_currency_display("CNY", -2.5), "-¥2.50");
    }
}
