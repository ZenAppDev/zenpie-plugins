//! Open Design 控制面（`amr-api.open-design.ai`）Design Plan 额度、钱包余额与重置卡视图归一化。
//!
//! 与 Magpie `@magpie-community/opencode-opendesign-auth` 的 `usage` 逻辑及 ZenPie 统一
//! `provider.quota` JSON Schema 对齐：
//! 1. `GET /api/v1/workspaces/current` → 获取 `activeWorkspaceId` 与 `personalMembershipTier`；
//! 2. `GET /api/v1/workspaces/{id}/billing/preflight` → 获取 5 小时 / 7 天额度窗口与钱包余额；
//! 3. `GET /api/v1/billing/summary`（可选降级）→ 获取套餐等级、订阅续费状态与周期结束时间；
//! 4. `GET /api/v1/reset-cards?limit=100&tab=available`（可选降级）→ 统计当前可用重置卡张数与最早过期时间。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::PROVIDER_ID;
use crate::auth::{non_empty_str, said};

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;

/// 已完结的重置卡状态（不可再使用）。
const CARD_OVER: &[&str] = &[
    "used",
    "expired",
    "revoked",
    "canceled",
    "cancelled",
    "rejected",
    "failed",
];

/// 解析后的当前工作区信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfo {
    /// 用于额度查询的活动工作区 ID。
    pub active_id: String,
    /// 工作区附带的个人会员等级兜底值。
    pub tier: Option<String>,
}

/// 可用重置卡摘要（仅在控制面返回合法列表时存在）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetCardsSummary {
    /// 当前可用张数。
    pub available: usize,
    /// 最早到期张的 ISO 时间戳（若存在）。
    pub earliest_expires_at: Option<String>,
}

/// 解析 `GET /api/v1/workspaces/current`。
pub fn parse_workspace(status: u16, body: &Value) -> Result<WorkspaceInfo, PluginError> {
    if status == 401 || status == 403 {
        return Err(PluginError::new(
            "needs-reauth",
            "Open Design 拒绝了账号登录凭据，请重新通过 OAuth 设备码登录",
        ));
    }
    if !(200..300).contains(&status) {
        return Err(PluginError::internal(format!(
            "读取 Open Design 工作区失败：账号服务返回 {status}（{}）",
            said(body, "无响应内容")
        )));
    }
    let active_id = non_empty_str(body.get("activeWorkspaceId"))
        .or_else(|| non_empty_str(body.get("workspaceId")))
        .ok_or_else(|| PluginError::internal("该 Open Design 账号没有活动工作区"))?;
    let tier = non_empty_str(body.get("personalMembershipTier"));
    Ok(WorkspaceInfo { active_id, tier })
}

/// 解析 `GET /api/v1/reset-cards?limit=100&tab=available`（只读统计，失败或格式不符返回 `None`）。
pub fn parse_reset_cards(body: &Value) -> Option<ResetCardsSummary> {
    let items = body.get("items").and_then(Value::as_array)?;
    let mut available = 0usize;
    let mut earliest: Option<String> = None;
    for card in items {
        let Some(_id) = non_empty_str(card.get("id")) else {
            continue;
        };
        let state = non_empty_str(card.get("state"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if CARD_OVER.contains(&state.as_str()) {
            continue;
        }
        available += 1;
        if let Some(exp) = non_empty_str(card.get("expiresAt")) {
            let replace = earliest.as_ref().is_none_or(|cur| exp < *cur);
            if replace {
                earliest = Some(exp);
            }
        }
    }
    Some(ResetCardsSummary {
        available,
        earliest_expires_at: earliest,
    })
}

/// 从数字或数字字符串解析有限浮点数（`amr-api` 经常把金额和 credits 以字符串返回，如 `"1.5000"`、`"16251"`）。
pub fn parse_number(v: Option<&Value>) -> Option<f64> {
    zenpie_plugins_kit::parse_json_f64(v)
}

/// 将 credits 格式化为紧凑展示形式（与 Magpie `credits()` 一致）。
pub fn format_credits(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    let whole = v.round() as i64;
    let abs = whole.unsigned_abs();
    if abs < 10_000 {
        return whole.to_string();
    }
    if abs < 1_000_000 {
        let k = whole as f64 / 1000.0;
        let rounded = if k.abs() >= 100.0 {
            k.round()
        } else {
            (k * 10.0).round() / 10.0
        };
        return format!("{rounded}k");
    }
    let m = ((whole as f64 / 1_000_000.0) * 10.0).round() / 10.0;
    format!("{m}M")
}

/// 将窗口秒数转为可读窗口名（与 ZenPie 桌面端中文窗口命名对齐，如 `"5 小时"` / `"7 天"`）。
pub fn window_name(seconds: u64) -> String {
    if seconds == 0 {
        return "套餐额度".to_string();
    }
    if seconds.is_multiple_of(WEEK) {
        return format!("{} 天", (seconds / WEEK) * 7);
    }
    if seconds.is_multiple_of(DAY) {
        return format!("{} 天", seconds / DAY);
    }
    if seconds.is_multiple_of(HOUR) {
        return format!("{} 小时", seconds / HOUR);
    }
    let mins = (seconds as f64 / 60.0).round() as u64;
    format!("{mins} 分钟")
}

/// 格式化订阅展示名（如 `"go"` → `"Design Plan Go"`）。
pub fn format_plan_name(tier: Option<&str>) -> String {
    let Some(t) = tier.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Open Design".to_string();
    };
    let mut chars = t.chars();
    let Some(first) = chars.next() else {
        return "Open Design".to_string();
    };
    format!("Design Plan {}{}", first.to_uppercase(), chars.as_str())
}

/// 格式化美元余额（如 `1.5` → `"$1.50"`）。
pub fn format_usd(amount: f64) -> String {
    if amount < 0.0 {
        format!("-${:.2}", -amount)
    } else {
        format!("${amount:.2}")
    }
}

/// 合并 `preflight`、`summary` 与可选 `reset_cards`，输出符合 ZenPie 统一规范的归一化额度视图：
/// `{plan, label, tier?, unit, account_status, healthy, warning?, expires_at?, currency?, balance?, display?, windows: [...]}`。
pub fn quota_view(
    preflight: &Value,
    summary: Option<&Value>,
    reset_cards: Option<&ResetCardsSummary>,
    workspace_tier: Option<&str>,
    user: Option<&str>,
) -> Value {
    let coding_plan = preflight.get("codingPlan").unwrap_or(&Value::Null);
    let tier = summary
        .and_then(|s| non_empty_str(s.get("membershipTier")))
        .or_else(|| non_empty_str(coding_plan.get("tier")))
        .or_else(|| {
            workspace_tier
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });

    let balance = parse_number(preflight.get("balanceUsd"))
        .or_else(|| summary.and_then(|s| parse_number(s.get("balanceUsd"))));

    let mut windows_with_span: Vec<(u64, zenpie_plugins_kit::quota::QuotaWindow)> = Vec::new();
    let mut top_used = None;
    let mut top_limit = None;
    let mut top_remaining = None;
    let mut top_reset = None;
    if let Some(arr) = coding_plan.get("windows").and_then(Value::as_array) {
        for w in arr {
            let Some(used) = parse_number(w.get("usedCredits")) else {
                continue;
            };
            let Some(limit) = parse_number(w.get("limitCredits")).filter(|&l| l > 0.0) else {
                continue;
            };
            let span = parse_number(w.get("durationSeconds"))
                .filter(|&s| s >= 0.0)
                .map_or(0, |s| s as u64);
            let usage_percent = (((used / limit) * 100.0).max(0.0) * 10.0).round() / 10.0;
            let resets_at = non_empty_str(w.get("resetsAt"));
            let display = format!(
                "{} / {} credits",
                format_credits(used),
                format_credits(limit)
            );
            let win = zenpie_plugins_kit::quota::QuotaWindow::new(window_name(span))
                .used(Some(used))
                .limit(Some(limit))
                .remaining(Some((limit - used).max(0.0)))
                .usage_percent(Some(usage_percent))
                .resets_at(resets_at.clone())
                .extra("duration_seconds", json!(span))
                .extra("display", json!(display));
            windows_with_span.push((span, win));
        }
    }
    windows_with_span.sort_by_key(|(span, _)| *span);
    if let Some(arr) = coding_plan.get("windows").and_then(Value::as_array)
        && let Some((min_span, _)) = windows_with_span.first()
        && let Some(first_src) = arr.iter().find(|w| {
            parse_number(w.get("durationSeconds"))
                .filter(|&s| s >= 0.0)
                .map_or(0, |s| s as u64)
                == *min_span
                && parse_number(w.get("limitCredits")).is_some_and(|l| l > 0.0)
        })
    {
        top_used = parse_number(first_src.get("usedCredits"));
        top_limit = parse_number(first_src.get("limitCredits"));
        top_remaining = match (top_limit, top_used) {
            (Some(l), Some(u)) => Some((l - u).max(0.0)),
            _ => None,
        };
        top_reset = non_empty_str(first_src.get("resetsAt"));
    }
    let mut windows: Vec<zenpie_plugins_kit::quota::QuotaWindow> =
        windows_with_span.into_iter().map(|(_, v)| v).collect();
    if let (Some(first), Some(rc)) = (windows.first_mut(), reset_cards) {
        *first = std::mem::replace(first, zenpie_plugins_kit::quota::QuotaWindow::new(""))
            .remaining_resets(Some(rc.available as u64));
    }

    let eligible = coding_plan
        .get("eligible")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let sub_status = summary.and_then(|s| non_empty_str(s.get("subscriptionStatus")));
    let sub_unhealthy = sub_status.as_deref().is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "inactive" | "canceled" | "cancelled" | "expired" | "past_due" | "unpaid"
        )
    });
    let healthy = eligible && !sub_unhealthy;
    let account_status = sub_status.unwrap_or_else(|| {
        if eligible {
            "healthy".to_string()
        } else {
            "wallet_only".to_string()
        }
    });

    let mut reply =
        zenpie_plugins_kit::quota::QuotaReply::ok(PROVIDER_ID, format_plan_name(tier.as_deref()))
            .tier(tier)
            .unit(Some("Credits".into()))
            .account_status(Some(account_status))
            .healthy(Some(healthy))
            .used(top_used)
            .limit(top_limit)
            .remaining(top_remaining)
            .reset_at(top_reset)
            .windows(windows)
            .extra("eligible", json!(eligible));
    if let Some(u) = user.map(str::trim).filter(|s| !s.is_empty()) {
        reply = reply.extra("user", json!(u));
    }
    if let Some(b) = balance {
        reply = reply
            .currency(Some("usd".into()))
            .balance(Some(b))
            .display(Some(format_usd(b)));
    }
    if let Some(s) = summary {
        if let Some(until) = non_empty_str(s.get("subscriptionCurrentPeriodEnd")) {
            reply = reply.expires_at(Some(until));
        }
        if non_empty_str(s.get("subscriptionStatus")).is_some() {
            let cancel = s
                .get("subscriptionCancelAtPeriodEnd")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            reply = reply.extra("renew", json!(if cancel { "off" } else { "auto" }));
        }
    }
    if !eligible {
        reply = reply.warning(Some(
            "当前 Open Design 账号没有 Design Plan 额度，推理请求将消耗钱包余额".into(),
        ));
    } else if sub_unhealthy {
        reply = reply.warning(Some(
            "Open Design 订阅状态异常，请在控制台检查订阅与余额".into(),
        ));
    }
    if let Some(rc) = reset_cards {
        let mut obj = json!({ "available": rc.available });
        if let Some(until) = &rc.earliest_expires_at {
            obj["earliest_expires_at"] = json!(until);
        }
        reply = reply.extra("reset_cards", obj);
    }
    reply.into_value()
}
