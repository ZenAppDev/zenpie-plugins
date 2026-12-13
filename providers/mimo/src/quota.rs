//! 小米 MiMo Token Plan 配额、PAYG 余额与按日用量汇总解析。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    days_from_civil, format_unix_secs_rfc3339, parse_json_f64 as parse_num, provider::non_empty_str,
};

use crate::ProviderSpec;

/// 将 UTC 时间字符串（`"YYYY-MM-DD HH:MM:SS"` 或 RFC3339）转为标准 RFC3339 UTC 字符串。
pub fn parse_utc_timestamp(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.len() >= 20 && (s.ends_with('Z') || s.contains('+')) && s.as_bytes()[10] == b'T' {
        return Some(s.to_string());
    }
    if s.len() < 19 || !matches!(s.as_bytes()[10], b' ' | b'T') {
        return None;
    }
    let mut dp = s[..10].split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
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
    let secs = days_from_civil(y, m, d) * 86_400 + hh * 3_600 + mm * 60 + ss;
    Some(format_unix_secs_rfc3339(secs))
}

fn format_money(amount: f64, currency: &str) -> String {
    let sign = if amount < 0.0 { "-" } else { "" };
    let abs = amount.abs();
    if currency.eq_ignore_ascii_case("USD") || currency == "$" {
        format!("{sign}${abs:.4}")
    } else if currency.eq_ignore_ascii_case("CNY")
        || currency.eq_ignore_ascii_case("RMB")
        || currency == "¥"
    {
        format!("{sign}¥{abs:.2}")
    } else {
        format!("{sign}{abs:.2} {}", currency.to_uppercase())
    }
}

/// 解析 MiMo Token Plan `/v1/platform/token_plan` 响应为 `ProviderQuotaSnapshot`。
pub fn parse_token_plan_quota(spec: &ProviderSpec, body: &Value) -> Result<Value, PluginError> {
    use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow};

    let root = body.get("data").unwrap_or(body);
    let quota_obj = root
        .get("quota")
        .ok_or_else(|| PluginError::internal("MiMo Token Plan 响应缺少 quota 字段"))?;

    let limit = parse_num(quota_obj.get("total_credits"))
        .ok_or_else(|| PluginError::internal("MiMo Token Plan 响应缺少 total_credits"))?;
    let remaining = parse_num(quota_obj.get("remaining_credits"));
    let used = parse_num(quota_obj.get("used_credits"))
        .or_else(|| remaining.map(|r| (limit - r).max(0.0)))
        .ok_or_else(|| PluginError::internal("MiMo Token Plan 响应缺少 used_credits"))?;
    let eff_remaining = remaining.unwrap_or_else(|| (limit - used).max(0.0));

    let usage_percent = if limit > 0.0 {
        (used / limit) * 100.0
    } else {
        0.0
    };
    let period = root.get("period").unwrap_or(&Value::Null);
    let resets_at = non_empty_str(period, "end_at").and_then(parse_utc_timestamp);
    let started_at = non_empty_str(period, "start_at").and_then(parse_utc_timestamp);
    let tier = non_empty_str(root, "plan_code").unwrap_or("Token Plan");
    let exhausted = limit > 0.0 && used >= limit;
    let warning =
        exhausted.then(|| "Xiaomi MiMo Token Plan 当前周期积分已用尽，请等待重置".to_string());

    let mut reply = QuotaReply::ok(spec.id, spec.label)
        .tier(Some(tier.to_string()))
        .unit(Some("credits".into()))
        .healthy(Some(!exhausted))
        .warning(warning)
        .expires_at(resets_at.clone())
        .used(Some(used))
        .limit(Some(limit))
        .remaining(Some(eff_remaining))
        .reset_at(resets_at.clone())
        .window(
            QuotaWindow::new("Credits")
                .used(Some(used))
                .limit(Some(limit))
                .remaining(remaining)
                .usage_percent(Some(usage_percent))
                .resets_at(resets_at)
                .unit(Some("credits".into()))
                .aside(false),
        );
    if let Some(s) = started_at {
        reply = reply.extra("period_start_at", json!(s));
    }
    Ok(reply.into_value())
}

/// 解析 MiMo PAYG `/v1/platform/balance` 响应为 `ProviderQuotaSnapshot`（`balance` 必为 `f64`）。
pub fn parse_payg_balance(spec: &ProviderSpec, body: &Value) -> Result<Value, PluginError> {
    use zenpie_plugins_kit::quota::QuotaReply;

    let root = body.get("data").unwrap_or(body);
    let is_available = root
        .get("is_available")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let infos = root
        .get("balance_infos")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::internal("MiMo 余额响应缺少 balance_infos 数组"))?;
    let first = infos
        .first()
        .ok_or_else(|| PluginError::internal("MiMo 余额响应 balance_infos 为空"))?;

    let currency = non_empty_str(first, "currency").unwrap_or("CNY");
    let total_available = parse_num(first.get("total_available"))
        .or_else(|| parse_num(first.get("total_balance")))
        .ok_or_else(|| PluginError::internal("MiMo 余额响应缺少 total_available"))?;
    let cash_balance =
        parse_num(first.get("cash_balance")).or_else(|| parse_num(first.get("topped_up_balance")));
    let gift_balance =
        parse_num(first.get("gift_balance")).or_else(|| parse_num(first.get("granted_balance")));

    let healthy = is_available && total_available >= 0.0;
    let display = format_money(total_available, currency);
    let warning =
        (!healthy).then(|| "Xiaomi MiMo 账户余额不足或不可用，请前往控制台充值".to_string());

    Ok(QuotaReply::ok(spec.id, spec.label)
        .currency(Some(currency.into()))
        .balance(Some(total_available))
        .top_up(cash_balance)
        .bonus(gift_balance)
        .display(Some(display))
        .healthy(Some(healthy))
        .warning(warning)
        .into_value())
}

fn extract_items(body: &Value) -> Vec<&Value> {
    if let Some(arr) = body.as_array() {
        return arr.iter().collect();
    }
    for key in ["data", "list", "items", "daily_usage", "bills"] {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            return arr.iter().collect();
        }
        if let Some(arr) = body
            .get("data")
            .and_then(|d| d.get(key))
            .and_then(Value::as_array)
        {
            return arr.iter().collect();
        }
    }
    Vec::new()
}

fn pick_f64(item: &Value, keys: &[&str]) -> f64 {
    for k in keys {
        if let Some(v) = parse_num(item.get(*k)) {
            return v;
        }
    }
    0.0
}

fn pick_u64(item: &Value, keys: &[&str]) -> u64 {
    for k in keys {
        if let Some(v) = item.get(*k) {
            if let Some(n) = v.as_u64() {
                return n;
            }
            if let Some(s) = v.as_str()
                && let Ok(n) = s.trim().parse::<u64>()
            {
                return n;
            }
        }
    }
    0
}

/// 汇总 `/v1/platform/usage/daily` 与可选 `/v1/platform/bill/daily` 响应，生成易读的中文用量报告。
pub fn parse_daily_usage_summary(
    usage_body: Option<&Value>,
    bill_body: Option<&Value>,
    start_date: Option<&str>,
    end_date: Option<&str>,
) -> Value {
    let usage_items = usage_body.map(extract_items).unwrap_or_default();
    let bill_items = bill_body.map(extract_items).unwrap_or_default();

    let mut total_requests: u64 = 0;
    let mut input_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut cached_tokens: u64 = 0;
    let mut total_tokens: u64 = 0;
    let mut total_cost: f64 = 0.0;
    let mut currency: Option<String> = None;

    for item in &usage_items {
        total_requests += pick_u64(item, &["request_count", "requests", "total_requests"]);
        let inp = pick_u64(item, &["input_tokens", "prompt_tokens"]);
        let outp = pick_u64(item, &["output_tokens", "completion_tokens"]);
        let cached = pick_u64(item, &["cached_tokens", "cache_read_tokens"]);
        let tot = pick_u64(item, &["total_tokens"]);
        input_tokens += inp;
        output_tokens += outp;
        cached_tokens += cached;
        total_tokens += if tot > 0 { tot } else { inp + outp };
        total_cost += pick_f64(item, &["cost", "amount", "total_cost", "fee"]);
        if currency.is_none() {
            currency = non_empty_str(item, "currency").map(str::to_string);
        }
    }

    let mut bill_cost: f64 = 0.0;
    for item in &bill_items {
        bill_cost += pick_f64(
            item,
            &[
                "amount",
                "total_amount",
                "cost",
                "total_cost",
                "cash_amount",
                "fee",
            ],
        );
        if currency.is_none() {
            currency = non_empty_str(item, "currency").map(str::to_string);
        }
    }
    if bill_cost > 0.0 {
        total_cost = bill_cost;
    }

    let days = usage_items.len().max(bill_items.len());
    let range = match (start_date, end_date) {
        (Some(s), Some(e)) => format!("{s} 至 {e}"),
        (Some(s), None) => format!("自 {s} 起"),
        (None, Some(e)) => format!("截至 {e}"),
        (None, None) => "近期".to_string(),
    };
    let cur = currency.unwrap_or_else(|| "CNY".to_string());
    let cost_text = format_money(total_cost, &cur);

    let message = if days == 0 {
        format!("{range}暂无 MiMo 用量或账单记录。")
    } else {
        format!(
            "{range}（共 {days} 条按日记录）：请求 {total_requests} 次，总 Token {total_tokens}（输入 {input_tokens} / 输出 {output_tokens} / 缓存 {cached_tokens}），账单合计 {cost_text}。"
        )
    };

    json!({
        "ok": true,
        "days": days,
        "total_requests": total_requests,
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "cached_tokens": cached_tokens,
        "total_tokens": total_tokens,
        "total_cost": total_cost,
        "currency": cur,
        "message": message,
    })
}
