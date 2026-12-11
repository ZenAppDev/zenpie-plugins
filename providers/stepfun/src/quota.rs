//! StepFun Step Plan `/step_plan/v1/usage` 与 PAYG `/v1/accounts` 额度归一化。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::format_unix_secs_rfc3339;

use crate::ProviderSpec;

fn parse_num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn ts_ms_to_rfc3339(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    let secs = if ms < 1_000_000_000_000 {
        ms
    } else {
        ms.div_euclid(1_000)
    };
    Some(format_unix_secs_rfc3339(secs))
}

fn extract_resets_at(v: &Value) -> Option<String> {
    for key in ["resets_at", "reset_at", "expires_at"] {
        if let Some(s) = non_empty_str(v, key) {
            return Some(s.to_string());
        }
    }
    for key in [
        "resets_at_ms",
        "reset_at_ms",
        "expires_at_ms",
        "next_reset_at_ms",
    ] {
        if let Some(ms) = v.get(key).and_then(Value::as_i64)
            && let Some(ts) = ts_ms_to_rfc3339(ms)
        {
            return Some(ts);
        }
    }
    None
}

fn window_name(win: &Value, idx: usize) -> String {
    for key in ["name", "label", "window", "type"] {
        if let Some(s) = non_empty_str(win, key) {
            return s.to_string();
        }
    }
    if let Some(secs) = win
        .get("duration_secs")
        .or_else(|| win.get("window_secs"))
        .and_then(Value::as_u64)
    {
        if secs >= 86_400 && secs.is_multiple_of(86_400) {
            return format!("{} 天", secs / 86_400);
        }
        if secs >= 3_600 && secs.is_multiple_of(3_600) {
            return format!("{} 小时", secs / 3_600);
        }
        if secs >= 60 {
            return format!("{} 分钟", secs / 60);
        }
    }
    format!("Window {}", idx + 1)
}

/// 解析 StepFun Step Plan `/step_plan/v1/usage` 响应为 `ProviderQuotaSnapshot`。
pub fn parse_plan_usage(spec: &ProviderSpec, body: &Value) -> Result<Value, PluginError> {
    let root = body.get("data").unwrap_or(body);
    let plan_obj = root.get("plan").unwrap_or(&Value::Null);
    let quota_obj = root
        .get("quota")
        .ok_or_else(|| PluginError::internal("StepFun Step Plan 响应缺少 quota 字段"))?;

    let tier = non_empty_str(plan_obj, "name").unwrap_or("Step Plan");
    let expires_at = plan_obj
        .pointer("/subscription/expires_at_ms")
        .and_then(Value::as_i64)
        .and_then(ts_ms_to_rfc3339);

    let allowed = quota_obj
        .get("allowed")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let mut windows = Vec::new();
    let mut primary_exhausted = !allowed;

    if let Some(arr) = quota_obj.get("windows").and_then(Value::as_array) {
        for (idx, w) in arr.iter().enumerate() {
            let name = window_name(w, idx);
            let limit = parse_num(w.get("limit")).or_else(|| parse_num(w.get("total")));
            let remaining = parse_num(w.get("remaining"));
            let used = parse_num(w.get("used")).or_else(|| match (limit, remaining) {
                (Some(l), Some(r)) => Some((l - r).max(0.0)),
                _ => None,
            });
            let usage_percent = parse_num(w.get("usage_percent"))
                .or_else(|| parse_num(w.get("percent")))
                .or_else(|| match (used, limit) {
                    (Some(u), Some(l)) if l > 0.0 => Some((u / l) * 100.0),
                    _ => None,
                });
            let aside = w.get("aside").and_then(Value::as_bool).unwrap_or(false);
            if !aside && usage_percent.is_some_and(|p| p >= 100.0) {
                primary_exhausted = true;
            }
            let mut row = Map::new();
            row.insert("name".into(), json!(name));
            if let Some(u) = used {
                row.insert("used".into(), json!(u));
            }
            if let Some(l) = limit {
                row.insert("limit".into(), json!(l));
            }
            if let Some(p) = usage_percent {
                row.insert("usage_percent".into(), json!(p));
            }
            if let Some(r) = extract_resets_at(w) {
                row.insert("resets_at".into(), json!(r));
            }
            if let Some(u) = non_empty_str(w, "unit") {
                row.insert("unit".into(), json!(u));
            }
            row.insert("aside".into(), json!(aside));
            windows.push(Value::Object(row));
        }
    }

    if let Some(buckets) = quota_obj.get("credit_buckets").and_then(Value::as_array)
        && !buckets.is_empty()
    {
        let mut total_used = 0.0_f64;
        let mut total_limit = 0.0_f64;
        let mut latest_reset: Option<i64> = None;
        let mut reset_str: Option<String> = None;

        for b in buckets {
            let b_limit = parse_num(b.get("limit"))
                .or_else(|| parse_num(b.get("total")))
                .or_else(|| parse_num(b.get("amount")));
            let b_rem = parse_num(b.get("remaining"));
            let b_used = parse_num(b.get("used"));

            let (u, l) = match (b_used, b_limit, b_rem) {
                (Some(u), Some(l), _) => (u, l),
                (None, Some(l), Some(r)) => ((l - r).max(0.0), l),
                (Some(u), None, Some(r)) => (u, u + r),
                (None, None, Some(r)) => (0.0, r),
                _ => (0.0, 0.0),
            };
            total_used += u;
            total_limit += l;

            if let Some(ms) = b
                .get("resets_at_ms")
                .or_else(|| b.get("expires_at_ms"))
                .and_then(Value::as_i64)
                && latest_reset.is_none_or(|cur| ms > cur)
            {
                latest_reset = Some(ms);
            }
            if reset_str.is_none() {
                reset_str = extract_resets_at(b);
            }
        }

        let usage_percent = if total_limit > 0.0 {
            (total_used / total_limit) * 100.0
        } else {
            0.0
        };
        if total_limit > 0.0 && total_used >= total_limit {
            primary_exhausted = true;
        }
        let resets_at = latest_reset.and_then(ts_ms_to_rfc3339).or(reset_str);
        windows.push(json!({
            "name": "Credits",
            "used": total_used,
            "limit": total_limit,
            "usage_percent": usage_percent,
            "resets_at": resets_at,
            "unit": "Credits",
            "aside": false,
        }));
    }

    let healthy = allowed && !primary_exhausted;
    let mut out = json!({
        "plan": spec.id,
        "label": spec.label,
        "tier": tier,
        "unit": "Credits",
        "healthy": healthy,
        "expires_at": expires_at,
        "windows": windows,
    });
    if !healthy {
        out["warning"] = json!("StepFun Step Plan 额度已耗尽或受限，请等待窗口重置");
    }
    Ok(out)
}

/// 解析 StepFun PAYG `/v1/accounts` 响应为 `ProviderQuotaSnapshot`（`balance` 必为 `f64`）。
pub fn parse_accounts_balance(spec: &ProviderSpec, body: &Value) -> Result<Value, PluginError> {
    let root = body.get("data").unwrap_or(body);
    let top_up =
        parse_num(root.get("total_cash_balance")).or_else(|| parse_num(root.get("cash_balance")));
    let bonus = parse_num(root.get("total_voucher_balance"))
        .or_else(|| parse_num(root.get("voucher_balance")));
    let balance = parse_num(root.get("total_balance"))
        .or_else(|| parse_num(root.get("balance")))
        .or_else(|| parse_num(root.get("available_balance")))
        .or(match (top_up, bonus) {
            (Some(c), Some(v)) => Some(c + v),
            (Some(c), None) => Some(c),
            (None, Some(v)) => Some(v),
            (None, None) => None,
        })
        .ok_or_else(|| PluginError::internal("StepFun 账户余额响应缺少余额数值字段"))?;

    let (currency, display) = if spec.region == "cn" {
        let sign = if balance < 0.0 { "-" } else { "" };
        ("CNY", format!("{sign}¥{:.2}", balance.abs()))
    } else {
        let sign = if balance < 0.0 { "-" } else { "" };
        ("USD", format!("{sign}${:.4}", balance.abs()))
    };
    let healthy = balance >= 0.0;

    let mut out = json!({
        "plan": spec.id,
        "label": spec.label,
        "currency": currency,
        "balance": balance,
        "top_up": top_up,
        "bonus": bonus,
        "display": display,
        "healthy": healthy,
        "windows": [],
    });
    if !healthy {
        out["warning"] = json!("StepFun 账户余额已透支，请前往控制台充值");
    }
    Ok(out)
}
