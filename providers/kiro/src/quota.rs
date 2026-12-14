//! AWS Kiro `getUsageLimits` 积分与免费试用配额解析。

use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::non_empty_str;
use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow};
use zenpie_plugins_kit::{
    format_unix_secs_rfc3339, parse_json_f64 as parse_num, parse_unix_timestamp_secs,
};

use crate::{PROVIDER_ID, PROVIDER_LABEL};

fn parse_reset(v: Option<&Value>) -> Option<String> {
    let val = v?;
    if let Some(secs) = parse_unix_timestamp_secs(Some(val)) {
        return Some(format_unix_secs_rfc3339(secs));
    }
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 解析 Kiro `getUsageLimits` / `GetUsageLimits` 响应为标准 ZenPie 配额快照。
pub fn parse_usage_response(body: &Value) -> Result<Value, PluginError> {
    if !body.is_object() {
        return Err(PluginError::internal("Kiro 配额响应不是合法 JSON 对象"));
    }

    let tier = body
        .get("subscriptionInfo")
        .and_then(|s| non_empty_str(s, "subscriptionTitle").or_else(|| non_empty_str(s, "type")))
        .map(str::to_string)
        .unwrap_or_else(|| PROVIDER_LABEL.to_string());

    let top_reset = parse_reset(body.get("nextDateReset"));
    let mut windows = Vec::new();
    let mut primary_used = None;
    let mut primary_limit = None;
    let mut primary_remaining = None;
    let mut primary_reset = top_reset.clone();
    let mut exhausted = false;

    if let Some(list) = body.get("usageBreakdownList").and_then(Value::as_array) {
        for item in list {
            if !item.is_object() {
                continue;
            }
            let display = non_empty_str(item, "displayName")
                .or_else(|| non_empty_str(item, "resourceType"))
                .unwrap_or("Kiro Credits");
            let unit = non_empty_str(item, "unit").unwrap_or("credits");
            let used = parse_num(item.get("currentUsageWithPrecision"))
                .or_else(|| parse_num(item.get("currentUsage")));
            let limit = parse_num(item.get("usageLimitWithPrecision"))
                .or_else(|| parse_num(item.get("usageLimit")));
            let reset = parse_reset(item.get("nextDateReset")).or_else(|| top_reset.clone());

            if let (Some(u), Some(l)) = (used, limit) {
                let rem = (l - u).max(0.0);
                let pct = if l > 0.0 {
                    Some(((u / l) * 100.0).clamp(0.0, 100.0))
                } else {
                    None
                };
                if primary_limit.is_none() {
                    primary_used = Some(u);
                    primary_limit = Some(l);
                    primary_remaining = Some(rem);
                    if reset.is_some() {
                        primary_reset = reset.clone();
                    }
                    if l > 0.0 && u >= l {
                        exhausted = true;
                    }
                }
                windows.push(
                    QuotaWindow::new(display)
                        .used(Some(u))
                        .limit(Some(l))
                        .remaining(Some(rem))
                        .usage_percent(pct)
                        .unit(Some(unit.to_string()))
                        .resets_at(reset),
                );
            }

            if let Some(trial) = item.get("freeTrialInfo").filter(|t| t.is_object()) {
                let active = non_empty_str(trial, "freeTrialStatus")
                    .is_none_or(|s| s.eq_ignore_ascii_case("ACTIVE"));
                if active {
                    let t_used = parse_num(trial.get("currentUsageWithPrecision"))
                        .or_else(|| parse_num(trial.get("currentUsage")));
                    let t_limit = parse_num(trial.get("usageLimitWithPrecision"))
                        .or_else(|| parse_num(trial.get("usageLimit")));
                    if let (Some(u), Some(l)) = (t_used, t_limit) {
                        let rem = (l - u).max(0.0);
                        let pct = if l > 0.0 {
                            Some(((u / l) * 100.0).clamp(0.0, 100.0))
                        } else {
                            None
                        };
                        let t_reset = parse_reset(trial.get("freeTrialExpiry"));
                        if rem > 0.0 {
                            exhausted = false;
                        }
                        windows.push(
                            QuotaWindow::new("免费试用额度")
                                .used(Some(u))
                                .limit(Some(l))
                                .remaining(Some(rem))
                                .usage_percent(pct)
                                .unit(Some(unit.to_string()))
                                .resets_at(t_reset)
                                .aside(true),
                        );
                    }
                }
            }
        }
    }

    let mut reply = QuotaReply::ok(PROVIDER_ID, PROVIDER_LABEL)
        .tier(Some(tier))
        .healthy(Some(!exhausted))
        .used(primary_used)
        .limit(primary_limit)
        .remaining(primary_remaining)
        .reset_at(primary_reset)
        .windows(windows);

    if exhausted {
        reply = reply.warning(Some("Kiro 当前周期积分已用尽，请等待重置或升级套餐".into()));
    }
    Ok(reply.into_value())
}
