//! GLM Coding Plan 额度窗口与 PAYG 账户余额归一化
//! （与 `magpie-community/plugins/packages/zcode/index.mjs` 及 `yetone/magpie` `balance.go` 对齐）。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::{ProviderSpec, Site};

fn finite_num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn compact_num(n: f64) -> String {
    if (n - n.trunc()).abs() < 1e-9 {
        format!("{}", n.trunc() as i64)
    } else {
        let s = format!("{n:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 智谱 / Z.ai 额度窗口时间单位（`unit` 1=分钟、3=小时、4=天、5=月、6=周）→ 秒数。
pub fn span_secs(unit: i64, number: i64) -> u64 {
    let mut n = number;
    if unit == 3 && n <= 0 {
        n = 5;
    }
    let n = n.max(1) as u64;
    let base: u64 = match unit {
        1 => 60,
        3 => 3_600,
        4 => 86_400,
        5 => 30 * 86_400,
        6 => 7 * 86_400,
        _ => return 0,
    };
    base.saturating_mul(n)
}

fn window_name(span: u64) -> String {
    if span == 0 {
        "Credits".to_string()
    } else if span < 3_600 {
        format!("{} 分钟", (span / 60).max(1))
    } else if span < 86_400 {
        format!("{} 小时", span / 3_600)
    } else if span == 7 * 86_400 {
        "7 天".to_string()
    } else if span >= 28 * 86_400 {
        "本月".to_string()
    } else {
        format!("{} 天", span / 86_400)
    }
}

/// Unix 毫秒时间戳 → RFC 3339 UTC 字符串（无外部时间库，适用于 Core Wasm）。
pub fn unix_ms_to_rfc3339(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    Some(zenpie_plugins_kit::format_unix_secs_rfc3339(
        ms.div_euclid(1_000),
    ))
}

fn unix_secs_to_rfc3339(secs: i64) -> String {
    zenpie_plugins_kit::format_unix_secs_rfc3339(secs)
}

use zenpie_plugins_kit::days_from_civil;

/// 解析智谱/Z.ai 订阅接口的北京时间字符串（`YYYY-MM-DD` 或 `YYYY-MM-DD HH:MM:SS`）→ RFC 3339 UTC。
pub fn parse_beijing_timestamp(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let date_part = &s[..10];
    let mut dp = date_part.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (hh, mm, ss) = if s.len() == 10 {
        (0i64, 0i64, 0i64)
    } else if s.len() == 19 && matches!(s.as_bytes()[10], b' ' | b'T') {
        let mut tp = s[11..19].split(':');
        let hh: i64 = tp.next()?.parse().ok()?;
        let mm: i64 = tp.next()?.parse().ok()?;
        let ss: i64 = tp.next()?.parse().ok()?;
        if tp.next().is_some()
            || !(0..=23).contains(&hh)
            || !(0..=59).contains(&mm)
            || !(0..=59).contains(&ss)
        {
            return None;
        }
        (hh, mm, ss)
    } else {
        return None;
    };
    let beijing_secs = days_from_civil(y, m, d) * 86_400 + hh * 3_600 + mm * 60 + ss;
    // 北京时间 UTC+8 → 减 8 小时得 UTC
    Some(unix_secs_to_rfc3339(beijing_secs - 8 * 3_600))
}

fn is_ascii_date(b: &[u8]) -> bool {
    b.len() >= 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn is_ascii_time_suffix(b: &[u8]) -> bool {
    b.len() >= 19
        && matches!(b[10], b' ' | b'T')
        && b[11..13].iter().all(u8::is_ascii_digit)
        && b[13] == b':'
        && b[14..16].iter().all(u8::is_ascii_digit)
        && b[16] == b':'
        && b[17..19].iter().all(u8::is_ascii_digit)
}

/// 在任意 UTF-8 字符串中安全扫描最后一段 `YYYY-MM-DD([ T]HH:MM:SS)?` 北京时间并转为 RFC 3339 UTC。
///
/// 仅在全 ASCII 日期/时间字节范围上切片，绝不因多字节中文分隔符（如 `至`）越过字符边界而 panic。
pub fn find_last_beijing_timestamp(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut last = None;
    let mut i = 0;
    while i + 10 <= bytes.len() {
        if is_ascii_date(&bytes[i..]) {
            if is_ascii_time_suffix(&bytes[i..])
                && let Some(ts) = parse_beijing_timestamp(&raw[i..i + 19])
            {
                last = Some(ts);
                i += 19;
                continue;
            }
            if let Some(ts) = parse_beijing_timestamp(&raw[i..i + 10]) {
                last = Some(ts);
                i += 10;
                continue;
            }
        }
        i += 1;
    }
    last
}

fn extract_subscription_term(
    subs: Option<&Value>,
) -> (Option<String>, Option<String>, Option<&'static str>) {
    let Some(items) = subs.and_then(Value::as_array) else {
        return (None, None, None);
    };
    for sub in items {
        let is_valid = sub
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("VALID"));
        if !is_valid {
            continue;
        }
        let product = sub
            .get("productName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let auto_renew = matches!(sub.get("autoRenew"), Some(Value::Bool(true)))
            || sub.get("autoRenew").and_then(Value::as_i64) == Some(1);
        if let Some(next_renew) = sub
            .get("nextRenewTime")
            .and_then(Value::as_str)
            .and_then(parse_beijing_timestamp)
        {
            return (
                product,
                Some(next_renew),
                Some(if auto_renew { "auto" } else { "off" }),
            );
        }
        if !auto_renew
            && let Some(until) = sub
                .get("valid")
                .and_then(Value::as_str)
                .and_then(find_last_beijing_timestamp)
        {
            return (product, Some(until), Some("off"));
        }
        return (product, None, None);
    }
    (None, None, None)
}

/// 归一化 GLM Coding Plan 额度视图（`/api/monitor/usage/quota/limit` + 可选 `/api/biz/subscription/list`）。
pub fn coding_quota_view(
    spec: &ProviderSpec,
    limit_data: &Value,
    subs_data: Option<&Value>,
) -> Value {
    let mut windows: Vec<zenpie_plugins_kit::quota::QuotaWindow> = Vec::new();
    let mut mcp_windows: Vec<zenpie_plugins_kit::quota::QuotaWindow> = Vec::new();
    let mut primary_exhausted = false;
    let mut top_used = None;
    let mut top_limit = None;
    let mut top_remaining = None;
    let mut top_reset = None;

    for item in limit_data
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let unit = item.get("unit").and_then(Value::as_i64).unwrap_or(0);
        let number = item.get("number").and_then(Value::as_i64).unwrap_or(0);
        let span = span_secs(unit, number);
        let is_time_limit = item
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("TIME_LIMIT"));
        let name = if is_time_limit {
            "MCP · 本月".to_string()
        } else {
            window_name(span)
        };
        let mut aside = is_time_limit;
        let mut usage_percent = finite_num(item.get("percentage")).unwrap_or(0.0);
        let mut used_val: Option<f64> = None;
        let mut limit_val: Option<f64> = None;
        let mut rem_val: Option<f64> = None;
        let mut display: Option<String> = None;

        if let Some(total) = finite_num(item.get("usage")) {
            if total == 0.0 {
                usage_percent = 0.0;
                aside = true;
            } else if total > 0.0 {
                if let Some(remaining) = finite_num(item.get("remaining")) {
                    let used = (total - remaining).max(0.0);
                    usage_percent = (100.0 * used) / total;
                    used_val = Some(used);
                    limit_val = Some(total);
                    rem_val = Some(remaining);
                    display = Some(format!("{} / {}", compact_num(used), compact_num(total)));
                } else if let Some(current) = finite_num(item.get("currentValue")) {
                    if finite_num(item.get("percentage")).is_none() {
                        usage_percent = (100.0 * current) / total;
                    }
                    used_val = Some(current);
                    limit_val = Some(total);
                    rem_val = Some((total - current).max(0.0));
                    display = Some(format!("{} / {}", compact_num(current), compact_num(total)));
                }
            }
        }

        let resets_at = item
            .get("nextResetTime")
            .and_then(Value::as_i64)
            .and_then(unix_ms_to_rfc3339);

        if !aside && usage_percent >= 100.0 {
            primary_exhausted = true;
        }
        if !aside && top_limit.is_none() && limit_val.is_some() {
            top_used = used_val;
            top_limit = limit_val;
            top_remaining = rem_val;
            top_reset = resets_at.clone();
        }

        let mut win = zenpie_plugins_kit::quota::QuotaWindow::new(name)
            .used(used_val)
            .limit(limit_val)
            .remaining(rem_val)
            .usage_percent(Some(usage_percent))
            .resets_at(resets_at)
            .aside(aside);
        if span > 0 {
            win = win.extra("span_secs", json!(span));
        }
        if let Some(d) = display {
            win = win.extra("display", json!(d));
        }

        if is_time_limit {
            mcp_windows.push(win);
        } else {
            windows.push(win);
        }
    }
    windows.extend(mcp_windows);

    let level = limit_data
        .get("level")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (sub_name, until, renew) = extract_subscription_term(subs_data);
    let tier = sub_name.or_else(|| {
        level.map(|l| {
            let mut chars = l.chars();
            match chars.next() {
                Some(first) => format!(
                    "GLM Coding {}{}",
                    first.to_ascii_uppercase(),
                    chars.as_str()
                ),
                None => "GLM Coding".to_string(),
            }
        })
    });

    let warning = primary_exhausted
        .then(|| "GLM Coding Plan 主额度窗口已用尽，请等待重置或升级套餐".to_string());
    let mut reply = zenpie_plugins_kit::quota::QuotaReply::ok(spec.id, spec.label)
        .tier(tier)
        .unit(Some("Credits".into()))
        .healthy(Some(!primary_exhausted))
        .warning(warning)
        .expires_at(until)
        .used(top_used)
        .limit(top_limit)
        .remaining(top_remaining)
        .reset_at(top_reset)
        .windows(windows)
        .extra("site", json!(spec.site.as_str()));
    if let Some(r) = renew {
        reply = reply.extra("renew", json!(r));
    }
    reply.into_value()
}

/// 归一化 PAYG 账户余额视图（`/api/biz/account/query-customer-account-report`）。
pub fn payg_balance_view(spec: &ProviderSpec, data: &Value) -> Result<Value, PluginError> {
    let incomplete = || PluginError::internal("GLM 账户余额响应缺少 availableBalance");
    let available = finite_num(data.get("availableBalance")).ok_or_else(incomplete)?;
    let (currency, sign) = match spec.site {
        Site::BigModel => ("CNY", "¥"),
        Site::Zai => ("USD", "$"),
    };
    let display = if available < 0.0 {
        format!("-{sign}{:.2}", -available)
    } else {
        format!("{sign}{available:.2}")
    };
    let healthy = available >= 0.0;
    let warning = (!healthy).then(|| "GLM 账户已欠费，请前往控制台充值".to_string());
    let mut reply = zenpie_plugins_kit::quota::QuotaReply::ok(spec.id, spec.label)
        .healthy(Some(healthy))
        .warning(warning)
        .currency(Some(currency.into()))
        .balance(Some(available))
        .display(Some(display))
        .extra("site", json!(spec.site.as_str()))
        .extra("available_balance", json!(available));
    if let Some(tb) = finite_num(data.get("balance")) {
        reply = reply.extra("total_balance", json!(tb));
    }
    if let Some(fb) = finite_num(data.get("frozenBalance")) {
        reply = reply.extra("frozen_balance", json!(fb));
    }
    if let Some(ts) = finite_num(data.get("totalSpendAmount")) {
        reply = reply.extra("total_spend", json!(ts));
    }
    Ok(reply.into_value())
}
