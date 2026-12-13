//! ChatGPT Codex `/backend-api/wham/usage` 多窗口配额解析。

use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::non_empty_str;
use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow};
use zenpie_plugins_kit::{
    format_unix_secs_rfc3339, parse_json_f64 as parse_num, parse_unix_timestamp_secs,
};

use crate::{PROVIDER_ID, PROVIDER_LABEL};

fn window_name(prefix: &str, secs: Option<u64>, fallback: &str) -> String {
    let dur = match secs {
        Some(s) if s > 0 && s.is_multiple_of(86_400) => format!("{} 天", s / 86_400),
        Some(s) if s > 0 && s.is_multiple_of(3_600) => format!("{} 小时", s / 3_600),
        Some(s) if s > 0 && s.is_multiple_of(60) => format!("{} 分钟", s / 60),
        _ => fallback.to_string(),
    };
    if prefix.is_empty() {
        dur
    } else {
        format!("{prefix} · {dur}")
    }
}

fn parse_window(
    prefix: &str,
    obj: &Value,
    fallback_label: &str,
    aside: bool,
) -> Option<(QuotaWindow, f64, Option<String>)> {
    if !obj.is_object() {
        return None;
    }
    let used_percent = parse_num(obj.get("used_percent"))
        .or_else(|| parse_num(obj.get("usage_percent")))
        .or_else(|| parse_num(obj.get("percent")))?;
    let limit_secs = obj.get("limit_window_seconds").and_then(Value::as_u64);
    let name = window_name(prefix, limit_secs, fallback_label);
    let resets_at = parse_unix_timestamp_secs(
        obj.get("reset_at")
            .or_else(|| obj.get("resets_at"))
            .or_else(|| obj.get("reset_time")),
    )
    .map(format_unix_secs_rfc3339);

    let win = QuotaWindow::new(name)
        .used(Some(used_percent))
        .limit(Some(100.0))
        .remaining(Some((100.0 - used_percent).max(0.0)))
        .usage_percent(Some(used_percent))
        .unit(Some("%".into()))
        .resets_at(resets_at.clone())
        .aside(aside);
    Some((win, used_percent, resets_at))
}

fn format_plan_tier(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "ChatGPT Codex".to_string();
    };
    match s.to_ascii_lowercase().as_str() {
        "plus" => "ChatGPT Plus".to_string(),
        "pro" => "ChatGPT Pro".to_string(),
        "team" => "ChatGPT Team".to_string(),
        "enterprise" => "ChatGPT Enterprise".to_string(),
        "free" => "ChatGPT Free".to_string(),
        other => format!("ChatGPT {other}"),
    }
}

/// 解析 `/backend-api/wham/usage` 响应为 ZenPie `ProviderQuotaSnapshot`。
pub fn parse_usage_response(body: &Value) -> Result<Value, PluginError> {
    if !body.is_object() {
        return Err(PluginError::internal(
            "ChatGPT Codex 配额响应不是合法 JSON 对象",
        ));
    }

    let mut windows = Vec::new();
    let mut primary_exhausted = false;
    let mut top_used = None;
    let mut top_limit = None;
    let mut top_remaining = None;
    let mut top_reset = None;

    if let Some(rl) = body.get("rate_limit").filter(|v| v.is_object()) {
        if rl.get("limit_reached") == Some(&Value::Bool(true))
            || rl.get("allowed") == Some(&Value::Bool(false))
        {
            primary_exhausted = true;
        }
        if let Some(primary) = rl.get("primary_window")
            && let Some((win, pct, reset)) = parse_window("", primary, "5 小时", false)
        {
            if pct >= 100.0 {
                primary_exhausted = true;
            }
            top_used = Some(pct);
            top_limit = Some(100.0);
            top_remaining = Some((100.0 - pct).max(0.0));
            top_reset = reset;
            windows.push(win);
        }
        if let Some(secondary) = rl.get("secondary_window")
            && let Some((win, pct, _)) = parse_window("", secondary, "7 天", false)
        {
            if pct >= 100.0 {
                primary_exhausted = true;
            }
            windows.push(win);
        }
    }

    if let Some(cr) = body.get("code_review_rate_limit").filter(|v| v.is_object()) {
        if let Some(primary) = cr.get("primary_window")
            && let Some((win, _, _)) = parse_window("代码评审", primary, "主窗口", true)
        {
            windows.push(win);
        }
        if let Some(secondary) = cr.get("secondary_window")
            && let Some((win, _, _)) = parse_window("代码评审", secondary, "次窗口", true)
        {
            windows.push(win);
        }
    }

    let tier = format_plan_tier(non_empty_str(body, "plan_type"));
    let mut reply = QuotaReply::ok(PROVIDER_ID, PROVIDER_LABEL)
        .tier(Some(tier))
        .healthy(Some(!primary_exhausted))
        .used(top_used)
        .limit(top_limit)
        .remaining(top_remaining)
        .reset_at(top_reset)
        .windows(windows);

    if let Some(credits) = body.get("credits").filter(|c| c.is_object()) {
        if credits.get("unlimited") == Some(&Value::Bool(true)) {
            reply = reply.display(Some("无限额度".into()));
        } else if let Some(bal) = parse_num(credits.get("balance")) {
            reply = reply.balance(Some(bal)).currency(Some("USD".into()));
        }
    }
    if primary_exhausted {
        reply = reply.warning(Some(
            "ChatGPT Codex 当前周期额度已达上限，请等待重置".into(),
        ));
    }
    Ok(reply.into_value())
}
