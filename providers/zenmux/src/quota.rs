//! ZenMux 管理接口额度 / 余额响应归一化（与 ZenMux 官方 Management API 文档及 `magpie-zenmux/src/usage.mjs` 对齐）。
//!
//! 端点（均需个人 Management API Key，`Authorization: Bearer <sk-mg-v1-... | sk-mgmt-...>`）：
//! - Builder Plan：`GET https://zenmux.ai/api/v1/management/subscription/detail`
//! - Pay As You Go：`GET https://zenmux.ai/api/v1/management/payg/balance`

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::non_empty_str;
use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow};

use crate::{PAYG, Plan};

fn finite_number(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn non_negative_number(v: &Value, key: &str) -> Option<f64> {
    finite_number(v, key).filter(|n| *n >= 0.0)
}

/// 校验并归一化单个 Builder 额度窗口（5 小时 / 7 天）。
fn normalize_window(
    window: &Value,
    name: &str,
) -> Result<(QuotaWindow, f64, f64, Option<String>), PluginError> {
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
    let resets_at = non_empty_str(window, "resets_at").map(str::to_string);
    let win = QuotaWindow::new(name)
        .used(Some(used))
        .limit(Some(limit))
        .remaining(Some((limit - used).max(0.0)))
        .usage_percent(Some(usage_percent))
        .resets_at(resets_at.clone());
    Ok((win, used, limit, resets_at))
}

/// 管理接口的 `data` → ZenPie 归一化额度视图（`ProviderQuotaSnapshot` 契约）。
///
/// - Builder：`{status: "ok", plan, label, tier, account_status, healthy, warning?, expires_at, effective_usd_per_flow, unit: "Flows", windows: [...]}`
/// - PAYG：`{status: "ok", plan, label, currency: "usd", balance, display, top_up, bonus, healthy?, warning?, windows: []}`
pub fn quota_view(plan: &Plan, data: &Value) -> Result<Value, PluginError> {
    if plan.id == PAYG.id {
        let incomplete = || PluginError::internal("ZenMux 余额响应不完整");
        if !non_empty_str(data, "currency").is_some_and(|c| c.eq_ignore_ascii_case("usd")) {
            return Err(incomplete());
        }
        let total = finite_number(data, "total_credits").ok_or_else(incomplete)?;
        let display = if total < 0.0 {
            format!("-${:.4}", -total)
        } else {
            format!("${total:.4}")
        };
        let mut reply = QuotaReply::ok(plan.id, plan.label)
            .currency(Some("usd".into()))
            .balance(Some(total))
            .display(Some(display))
            .top_up(finite_number(data, "top_up_credits"))
            .bonus(finite_number(data, "bonus_credits"));
        if total < 0.0 {
            reply = reply.healthy(Some(false)).warning(Some(
                "ZenMux Pay As You Go 账户余额已透支，请前往控制台充值".into(),
            ));
        }
        return Ok(reply.into_value());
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
    let (mut five_hour, top_used, top_limit, top_reset) = normalize_window(q5, "5 小时")?;
    if let Some(n) = q5.get("remaining_resets").and_then(Value::as_u64) {
        five_hour = five_hour.remaining_resets(Some(n));
    }
    let (seven_day, _, _, _) = normalize_window(q7, "7 天")?;

    let mut windows = vec![five_hour, seven_day];
    if let Some(limit) = non_negative_number(
        data.pointer("/quota_monthly").unwrap_or(&Value::Null),
        "max_flows",
    )
    .filter(|n| *n > 0.0)
    {
        windows.push(QuotaWindow::new("本月").limit(Some(limit)));
    }

    let account_status = non_empty_str(data, "account_status").map(str::to_string);
    let unhealthy = account_status
        .as_deref()
        .is_some_and(|s| !s.eq_ignore_ascii_case("healthy"));
    let warning =
        unhealthy.then(|| "ZenMux 账户状态异常，请在 ZenMux 控制台检查账户状态".to_string());
    let expires_at = data
        .pointer("/plan/expires_at")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut reply = QuotaReply::ok(plan.id, plan.label)
        .tier(Some(tier.to_string()))
        .account_status(account_status)
        .healthy(Some(!unhealthy))
        .warning(warning)
        .expires_at(expires_at)
        .unit(Some("Flows".into()))
        .used(Some(top_used))
        .limit(Some(top_limit))
        .remaining(Some((top_limit - top_used).max(0.0)))
        .reset_at(top_reset)
        .windows(windows);
    if let Some(eff) = finite_number(data, "effective_usd_per_flow") {
        reply = reply.extra("effective_usd_per_flow", json!(eff));
    }
    Ok(reply.into_value())
}
