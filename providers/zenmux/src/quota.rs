//! ZenMux 管理接口额度 / 余额响应归一化（与 `magpie-zenmux/src/usage.mjs` 对齐）。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::{PAYG, Plan};

fn finite_number(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn non_negative_number(v: &Value, key: &str) -> Option<f64> {
    finite_number(v, key).filter(|n| *n >= 0.0)
}

fn non_empty_timestamp(v: &Value, key: &str) -> Value {
    match v.get(key).and_then(Value::as_str).map(str::trim) {
        Some(ts) if !ts.is_empty() => json!(ts),
        _ => Value::Null,
    }
}

/// 校验并归一化单个 Builder 额度窗口（5 小时 / 7 天）。
fn normalize_window(window: &Value, name: &str) -> Result<Value, PluginError> {
    let invalid = || PluginError::internal("ZenMux 订阅额度响应不完整");
    let used = non_negative_number(window, "used_flows").ok_or_else(invalid)?;
    let limit = non_negative_number(window, "max_flows").ok_or_else(invalid)?;
    let usage_percent = match window.get("usage_percentage") {
        None | Some(Value::Null) => {
            if limit > 0.0 {
                (used / limit) * 100.0
            } else {
                100.0
            }
        }
        Some(v) => {
            let ratio = v
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or_else(invalid)?;
            ratio * 100.0
        }
    };
    Ok(json!({
        "name": name,
        "used": window["used_flows"],
        "limit": window["max_flows"],
        "usage_percent": usage_percent,
        "resets_at": non_empty_timestamp(window, "resets_at"),
    }))
}

/// 管理接口的 `data` → 归一化额度视图。
///
/// - Builder：`{plan, label, tier, account_status, healthy, warning?, expires_at, effective_usd_per_flow, unit: "Flows", windows: [...]}`
/// - PAYG：`{plan, label, currency: "usd", balance, display, top_up, bonus, windows: []}`
pub fn quota_view(plan: &Plan, data: &Value) -> Result<Value, PluginError> {
    if plan.id == PAYG.id {
        let incomplete = || PluginError::internal("ZenMux 余额响应不完整");
        if data.get("currency").and_then(Value::as_str) != Some("usd") {
            return Err(incomplete());
        }
        let total = finite_number(data, "total_credits").ok_or_else(incomplete)?;
        let display = if total < 0.0 {
            format!("-${:.4}", -total)
        } else {
            format!("${total:.4}")
        };
        return Ok(json!({
            "plan": plan.id,
            "label": plan.label,
            "currency": "usd",
            "balance": data["total_credits"],
            "display": display,
            "top_up": data.get("top_up_credits"),
            "bonus": data.get("bonus_credits"),
            "windows": [],
        }));
    }

    let incomplete = || PluginError::internal("ZenMux 订阅额度响应不完整");
    let tier = data
        .pointer("/plan/tier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(incomplete)?;

    let q5 = data.get("quota_5_hour").ok_or_else(incomplete)?;
    let q7 = data.get("quota_7_day").ok_or_else(incomplete)?;
    let mut five_hour = normalize_window(q5, "5 小时")?;
    if let Some(n) = q5.get("remaining_resets").and_then(Value::as_u64) {
        five_hour["remaining_resets"] = json!(n);
    }
    let seven_day = normalize_window(q7, "7 天")?;

    let mut windows = vec![five_hour, seven_day];
    if let Some(limit) = non_negative_number(
        data.pointer("/quota_monthly").unwrap_or(&Value::Null),
        "max_flows",
    ) {
        windows.push(
            json!({"name": "本月", "used": Value::Null, "limit": limit, "resets_at": Value::Null}),
        );
    }

    let account_status = data.get("account_status");
    let unhealthy = account_status
        .and_then(Value::as_str)
        .is_some_and(|s| s != "healthy");
    let mut out = json!({
        "plan": plan.id,
        "label": plan.label,
        "tier": tier,
        "account_status": account_status,
        "healthy": !unhealthy,
        "expires_at": data.pointer("/plan/expires_at").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()),
        "effective_usd_per_flow": data.get("effective_usd_per_flow"),
        "unit": "Flows",
        "windows": windows,
    });
    if unhealthy {
        out["warning"] = json!("ZenMux 账户状态异常，请在 ZenMux 控制台检查账户状态");
    }
    Ok(out)
}
