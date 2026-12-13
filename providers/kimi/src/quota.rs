//! Kimi Coding `/coding/v1/usages` 与 Moonshot PAYG `/v1/users/me/balance` 配额解析。

use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow};
use zenpie_plugins_kit::{
    format_unix_secs_rfc3339, parse_json_f64 as parse_num, provider::non_empty_str,
};

use crate::ProviderSpec;

fn extract_reset_time(v: &Value) -> Option<String> {
    for key in [
        "resetTime",
        "resets_at",
        "reset_at",
        "reset_time",
        "expires_at",
    ] {
        if let Some(val) = v.get(key) {
            if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
            if let Some(ts) = val.as_i64().filter(|&n| n > 0) {
                let secs = if ts < 1_000_000_000_000 {
                    ts
                } else {
                    ts.div_euclid(1_000)
                };
                return Some(format_unix_secs_rfc3339(secs));
            }
        }
    }
    None
}

fn format_window_from_spec(win: &Value, fallback_idx: usize) -> String {
    if let Some(name) = non_empty_str(win, "name").or_else(|| non_empty_str(win, "label")) {
        return name.to_string();
    }
    let dur = win.get("duration").and_then(Value::as_u64).unwrap_or(0);
    let unit = non_empty_str(win, "timeUnit")
        .or_else(|| non_empty_str(win, "time_unit"))
        .unwrap_or_default()
        .to_ascii_uppercase();
    if dur > 0 {
        if unit.contains("MINUTE") {
            if dur.is_multiple_of(60) {
                return format!("{} 小时", dur / 60);
            }
            return format!("{dur} 分钟");
        }
        if unit.contains("HOUR") {
            return format!("{dur} 小时");
        }
        if unit.contains("DAY") {
            return format!("{dur} 天");
        }
    }
    format!("Window {}", fallback_idx + 1)
}

struct ParsedWindow {
    window: QuotaWindow,
    usage_percent: Option<f64>,
    used: Option<f64>,
    limit: Option<f64>,
    remaining: Option<f64>,
    resets_at: Option<String>,
}

fn build_window(name: &str, obj: &Value, aside: bool) -> Option<ParsedWindow> {
    let limit = parse_num(obj.get("limit"))
        .or_else(|| parse_num(obj.get("total")))
        .or_else(|| parse_num(obj.get("max")));
    let remaining = parse_num(obj.get("remaining")).or_else(|| parse_num(obj.get("available")));
    let used = parse_num(obj.get("used")).or_else(|| match (limit, remaining) {
        (Some(l), Some(r)) => Some((l - r).max(0.0)),
        _ => None,
    });
    let usage_percent = parse_num(obj.get("usage_percent"))
        .or_else(|| parse_num(obj.get("percent")))
        .or(match (used, limit) {
            (Some(u), Some(l)) if l > 0.0 => Some((u / l) * 100.0),
            _ => None,
        });

    if used.is_none() && limit.is_none() && usage_percent.is_none() {
        return None;
    }

    let resets_at = extract_reset_time(obj);
    let unit = non_empty_str(obj, "unit").map(str::to_string);
    let win = QuotaWindow::new(name)
        .used(used)
        .limit(limit)
        .remaining(remaining)
        .usage_percent(usage_percent)
        .resets_at(resets_at.clone())
        .unit(unit)
        .aside(aside);
    Some(ParsedWindow {
        window: win,
        usage_percent,
        used,
        limit,
        remaining,
        resets_at,
    })
}

/// 解析 Kimi Coding `/coding/v1/usages` 响应为 `ProviderQuotaSnapshot`。
pub fn parse_coding_usages(spec: &ProviderSpec, body: &Value) -> Result<Value, PluginError> {
    let root = body.get("data").unwrap_or(body);
    let mut windows = Vec::new();
    let mut primary_exhausted = false;
    let mut top_used = None;
    let mut top_limit = None;
    let mut top_remaining = None;
    let mut top_reset = None;

    let mut push_window = |pw: ParsedWindow, aside: bool| {
        if !aside && pw.usage_percent.is_some_and(|p| p >= 100.0) {
            primary_exhausted = true;
        }
        if !aside && top_limit.is_none() && (pw.limit.is_some() || pw.used.is_some()) {
            top_used = pw.used;
            top_limit = pw.limit;
            top_remaining = pw.remaining.or_else(|| match (pw.limit, pw.used) {
                (Some(l), Some(u)) => Some((l - u).max(0.0)),
                _ => None,
            });
            top_reset = pw.resets_at;
        }
        windows.push(pw.window);
    };

    // 1. 解析 usages.{limit_5h, limit_7d, limit_month_total, limit_month_code}
    if let Some(usages) = root.get("usages").and_then(Value::as_object) {
        let named = [
            ("limit_5h", "5 小时", false),
            ("limit_7d", "7 天", false),
            ("limit_month_total", "本月总额", false),
            ("limit_month_code", "本月编程", false),
        ];
        for (key, label, aside) in named {
            if let Some(sub) = usages.get(key)
                && let Some(pw) = build_window(label, sub, aside)
            {
                push_window(pw, aside);
            }
        }
    }

    // 2. 解析 limits[] 数组（支持嵌套 detail + window 或扁平结构）
    if let Some(limits) = root.get("limits").and_then(Value::as_array) {
        for (idx, item) in limits.iter().enumerate() {
            let name = item
                .get("window")
                .map(|w| format_window_from_spec(w, idx))
                .unwrap_or_else(|| format_window_from_spec(item, idx));
            let detail = item.get("detail").unwrap_or(item);
            if let Some(pw) = build_window(&name, detail, false) {
                push_window(pw, false);
            }
        }
    }

    // 3. 解析顶层 usage 摘要窗口（当 limits[]/usages 未单独包含主窗口或作为补充时）
    if let Some(usage) = root.get("usage").filter(|u| u.is_object())
        && let Some(pw) = build_window("周用量", usage, false)
    {
        push_window(pw, false);
    }

    // 4. 解析 booster_wallet / boosterWallet 加油包额度（标记 aside: true）
    let mut booster_balance: Option<f64> = None;
    let mut booster_currency: Option<String> = None;
    if let Some(wallet) = root
        .get("booster_wallet")
        .or_else(|| root.get("boosterWallet"))
        .filter(|w| w.is_object())
    {
        booster_balance = parse_num(wallet.get("balance"))
            .or_else(|| parse_num(wallet.get("remaining")))
            .or_else(|| parse_num(wallet.get("available")));
        booster_currency = non_empty_str(wallet, "currency").map(str::to_string);

        if let Some(pw) = build_window("Booster 加油包", wallet, true) {
            windows.push(pw.window);
        } else if let Some(bal) = booster_balance {
            windows.push(
                QuotaWindow::new("Booster 加油包")
                    .used(Some(0.0))
                    .limit(Some(bal))
                    .usage_percent(Some(0.0))
                    .resets_at(extract_reset_time(wallet))
                    .unit(booster_currency.clone())
                    .aside(true),
            );
        }
    }

    let tier = root
        .pointer("/user/membership/level")
        .and_then(Value::as_str)
        .or_else(|| non_empty_str(root, "plan"))
        .or_else(|| non_empty_str(root, "tier"))
        .unwrap_or("Kimi Coding");

    let warning = primary_exhausted
        .then(|| "Kimi Coding 当前周期额度已用尽，请等待重置或使用加油包".to_string());
    Ok(QuotaReply::ok(spec.id, spec.label)
        .tier(Some(tier.to_string()))
        .healthy(Some(!primary_exhausted))
        .warning(warning)
        .balance(booster_balance)
        .currency(booster_currency)
        .used(top_used)
        .limit(top_limit)
        .remaining(top_remaining)
        .reset_at(top_reset)
        .windows(windows)
        .into_value())
}

/// 解析 Moonshot PAYG `/v1/users/me/balance` 响应为 `ProviderQuotaSnapshot`（`balance` 必为 `f64`）。
pub fn parse_moonshot_balance(spec: &ProviderSpec, body: &Value) -> Result<Value, PluginError> {
    if body.get("status") == Some(&Value::Bool(false)) {
        let msg = non_empty_str(body, "message")
            .or_else(|| non_empty_str(body, "error"))
            .unwrap_or("Moonshot 余额查询失败");
        return Err(PluginError::internal(msg));
    }
    let data = body.get("data").unwrap_or(body);
    let balance = parse_num(data.get("available_balance"))
        .or_else(|| parse_num(data.get("balance")))
        .ok_or_else(|| PluginError::internal("Moonshot 余额响应缺少 available_balance"))?;
    let top_up = parse_num(data.get("cash_balance"));
    let bonus = parse_num(data.get("voucher_balance"));

    let (currency, display) = if spec.region == "cn" {
        let sign = if balance < 0.0 { "-" } else { "" };
        ("CNY", format!("{sign}¥{:.2}", balance.abs()))
    } else {
        let sign = if balance < 0.0 { "-" } else { "" };
        ("USD", format!("{sign}${:.4}", balance.abs()))
    };
    let healthy = balance >= 0.0;
    let warning = (!healthy).then(|| "Moonshot 账户余额已透支，请前往控制台充值".to_string());

    Ok(QuotaReply::ok(spec.id, spec.label)
        .currency(Some(currency.into()))
        .balance(Some(balance))
        .top_up(top_up)
        .bonus(bonus)
        .display(Some(display))
        .healthy(Some(healthy))
        .warning(warning)
        .into_value())
}
