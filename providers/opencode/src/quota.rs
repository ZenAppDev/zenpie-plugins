//! Go 订阅用量窗口（`/inference/go/v1/usage`）解析。

use serde_json::Value;
use zenpie_plugins_kit::parse_utc_datetime_to_rfc3339;
use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow};

pub fn parse_go_usage(body: &Value) -> Option<Vec<QuotaWindow>> {
    let usage = body.get("usage")?.as_object()?;
    let mut out = Vec::new();
    for (key, label) in [
        ("rolling", "5 小时滚动额度"),
        ("weekly", "每周额度"),
        ("monthly", "每月额度"),
    ] {
        if let Some(w) = parse_window(key, label, usage.get(key)) {
            out.push(w);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn parse_window(key: &str, label: &str, val: Option<&Value>) -> Option<QuotaWindow> {
    let obj = val?.as_object()?;
    let percent = obj
        .get("percent")
        .and_then(Value::as_f64)
        .filter(|p| p.is_finite());
    let resets_at = obj
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(|r| parse_utc_datetime_to_rfc3339(r).or_else(|| Some(r.to_string())));
    let status = obj.get("status").and_then(Value::as_str).unwrap_or("ok");
    Some(
        QuotaWindow::new(label)
            .usage_percent(percent)
            .resets_at(resets_at)
            .unit(Some("percent".into()))
            .extra("key", Value::String(key.into()))
            .extra("status", Value::String(status.into())),
    )
}

pub fn go_quota_view(body: &Value) -> Value {
    let Some(windows) = parse_go_usage(body) else {
        return QuotaReply::error("OpenCode Go 用量响应缺少 usage 字段").into_value();
    };
    let mut rate_limited = false;
    let mut display_parts = Vec::new();
    for (key, short) in [("rolling", "5h"), ("weekly", "周"), ("monthly", "月")] {
        if let Some(obj) = body
            .get("usage")
            .and_then(|u| u.get(key))
            .and_then(Value::as_object)
        {
            if obj.get("status").and_then(Value::as_str) == Some("rate-limited") {
                rate_limited = true;
            }
            if let Some(p) = obj.get("percent").and_then(Value::as_u64) {
                display_parts.push(format!("{short} 已用 {p}%"));
            }
        }
    }
    let display = if display_parts.is_empty() {
        "OpenCode Go 用量已同步".to_string()
    } else {
        display_parts.join(" · ")
    };
    QuotaReply::ok("subscription", "OpenCode Go")
        .unit(Some("percent".into()))
        .healthy(Some(true))
        .account_status(Some(
            if rate_limited {
                "rate-limited"
            } else {
                "active"
            }
            .into(),
        ))
        .warning(rate_limited.then(|| "OpenCode Go 额度已达上限，可稍后重试或使用免费模型".into()))
        .display(Some(display))
        .windows(windows)
        .into_value()
}
