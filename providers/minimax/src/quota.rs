//! MiniMax 编程 / Token 套餐（Coding Plan）额度响应归一化（与 Magpie `readMiniMaxPlan` / `miniMaxCount`
//! 以及 ZenPie 统一 `provider.quota` Schema 对齐）。
//!
//! 端点：`GET https://{host}/v1/token_plan/remains`（`Authorization: Bearer <key>`）。
//!
//! 语义细节（与 `yetone/magpie` `internal/provider/planquota.go` 一致）：
//! - MiniMax 对被拒的 Key（含按量付费 Key）仍可能返回 HTTP 200，并在 `base_resp.status_code` 里给错误码（如 `2049` / `1004`）；
//! - `status == 3` 表示无限额，跳过；两个窗口均为 `status == 3` 且总量均为 `0` 的桶说明套餐不包含该项，整桶跳过；
//! - `status == 2` 表示已耗尽，无论剩余百分比字段写什么都记为 `100%` 已用；
//! - `general` 是对话模型共用主额度；`video` / `image` / `music` 等单独计量的桶记为 `aside: true`；
//! - 计数型桶（如 `video`）的 `usage_count` 有时表示已用、有时表示剩余：按与 `remaining_percent` 偏差 ≤ 1 个百分点的解释取值，
//!   两者都不吻合时不输出计数。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::Site;

/// 窗口状态：已耗尽。
const STATUS_EXHAUSTED: i64 = 2;
/// 窗口状态：无限制。
const STATUS_UNLIMITED: i64 = 3;
/// 7 天对应的秒数。
const SEVEN_DAYS_SECS: i64 = 7 * 24 * 3600;
/// 1 天对应的秒数。
const ONE_DAY_SECS: i64 = 24 * 3600;
/// 1 小时对应的秒数。
const ONE_HOUR_SECS: i64 = 3600;

fn finite_f64(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn int_i64(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// 将秒级或毫秒级 Unix 时间戳转为 Unix 秒数（`< 1e12` 视为秒，否则视为毫秒）。
fn to_unix_secs(ts: i64) -> Option<i64> {
    if ts <= 0 {
        return None;
    }
    if ts < 1_000_000_000_000 {
        Some(ts)
    } else {
        Some(ts / 1000)
    }
}

/// 纯整数 RFC 3339 UTC 格式化（Howard Hinnant `civil_from_days`，零时间库依赖，Wasm 安全）。
pub fn format_unix_secs_rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

/// 判别 `usage_count` 是已用还是剩余（与 Magpie `miniMaxCount` 保持一致）。
///
/// 返回 `Some((used, total))`；`total <= 0` 或计数与剩余百分比偏差超过 1 个百分点时返回 `None`。
pub fn resolve_item_count(
    count: Option<f64>,
    total: Option<f64>,
    remaining_percent: Option<f64>,
) -> Option<(f64, f64)> {
    let (c, t, left) = (count?, total?, remaining_percent?);
    if t <= 0.0 || c < 0.0 || c > t {
        return None;
    }
    let as_used = (((t - c) / t) * 100.0 - left).abs();
    let as_left = ((c / t) * 100.0 - left).abs();
    if as_used.min(as_left) > 1.0 {
        return None;
    }
    if as_used < as_left {
        Some((c, t))
    } else {
        Some((t - c, t))
    }
}

fn capitalize_ascii(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
    }
}

fn window_name(is_week: bool, span_secs: Option<i64>) -> String {
    if is_week {
        return "7 days".to_string();
    }
    match span_secs {
        Some(s) if s > ONE_DAY_SECS && s % ONE_DAY_SECS == 0 => {
            format!("{} days", s / ONE_DAY_SECS)
        }
        Some(s) if s >= ONE_HOUR_SECS && s % ONE_HOUR_SECS == 0 => {
            format!("{} hours", s / ONE_HOUR_SECS)
        }
        Some(s) if s > 0 => format!("{} minutes", s / 60),
        _ => "Allowance".to_string(),
    }
}

/// 解析 MiniMax `/v1/token_plan/remains` 响应体为 ZenPie 统一额度视图。
///
/// 输出结构对齐 `provider-zenmux` 及主仓 `ProviderQuotaSnapshot`：
/// `{plan, label, region, tier, healthy, warning?, windows: [{name, used, limit, usage_percent, resets_at, ...}]}`。
pub fn quota_view(site: &Site, body: &Value) -> Result<Value, PluginError> {
    let base = body
        .get("base_resp")
        .and_then(Value::as_object)
        .ok_or_else(|| PluginError::internal("MiniMax 额度响应缺少 base_resp"))?;
    let status_code = base
        .get("status_code")
        .and_then(Value::as_i64)
        .ok_or_else(|| PluginError::internal("MiniMax 额度响应缺少 base_resp.status_code"))?;
    if status_code != 0 {
        let msg = base
            .get("status_msg")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        return Err(PluginError::internal(match msg {
            Some(m) => format!("查询 MiniMax 额度失败（{status_code}）：{m}"),
            None => format!("查询 MiniMax 额度失败（{status_code}）"),
        }));
    }

    let mut windows = Vec::new();
    let mut primary_exhausted = false;
    let remains = body
        .get("model_remains")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    for bucket in remains {
        let Some(name) = bucket
            .get("model_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let interval_status = int_i64(bucket, "current_interval_status");
        let weekly_status = int_i64(bucket, "current_weekly_status");
        let interval_total = finite_f64(bucket, "current_interval_total_count");
        let weekly_total = finite_f64(bucket, "current_weekly_total_count");
        let is_zero = |f: Option<f64>| f == Some(0.0);
        if interval_status == STATUS_UNLIMITED
            && weekly_status == STATUS_UNLIMITED
            && is_zero(interval_total)
            && is_zero(weekly_total)
        {
            continue;
        }

        let general = name.eq_ignore_ascii_case("general");
        let specs = [
            (
                false,
                finite_f64(bucket, "current_interval_remaining_percent"),
                interval_status,
                int_i64(bucket, "start_time"),
                int_i64(bucket, "end_time"),
                finite_f64(bucket, "current_interval_usage_count"),
                interval_total,
            ),
            (
                true,
                finite_f64(bucket, "current_weekly_remaining_percent"),
                weekly_status,
                int_i64(bucket, "weekly_start_time"),
                int_i64(bucket, "weekly_end_time"),
                finite_f64(bucket, "current_weekly_usage_count"),
                weekly_total,
            ),
        ];

        for (is_week, left, status, start, end, count, total) in specs {
            if status == STATUS_UNLIMITED || (left.is_none() && status != STATUS_EXHAUSTED) {
                continue;
            }
            let usage_percent = if status == STATUS_EXHAUSTED {
                100.0
            } else {
                (100.0 - left.unwrap_or(0.0)).clamp(0.0, 100.0)
            };
            let remaining_percent = (100.0 - usage_percent).clamp(0.0, 100.0);
            if general && (status == STATUS_EXHAUSTED || usage_percent >= 100.0) {
                primary_exhausted = true;
            }

            let start_s = to_unix_secs(start);
            let end_s = to_unix_secs(end);
            let span_secs = match (start_s, end_s) {
                (Some(s), Some(e)) if e > s => Some(e - s),
                _ if is_week => Some(SEVEN_DAYS_SECS),
                _ => None,
            };

            let base_name = window_name(is_week, span_secs);
            let display_name = if general {
                base_name
            } else {
                format!("{} · {base_name}", capitalize_ascii(name))
            };

            let mut row = Map::new();
            row.insert("name".into(), json!(display_name));
            row.insert("bucket".into(), json!(name));
            row.insert("usage_percent".into(), json!(usage_percent));
            row.insert("remaining_percent".into(), json!(remaining_percent));
            row.insert("status".into(), json!(status));
            row.insert("aside".into(), json!(!general));
            if let Some(span) = span_secs {
                row.insert("span_secs".into(), json!(span));
            }
            row.insert(
                "resets_at".into(),
                match end_s {
                    Some(secs) => json!(format_unix_secs_rfc3339(secs)),
                    None => Value::Null,
                },
            );

            if let Some((mut used, limit)) = resolve_item_count(count, total, left) {
                if status == STATUS_EXHAUSTED {
                    used = limit;
                }
                row.insert("used".into(), json!(used));
                row.insert("limit".into(), json!(limit));
                row.insert("remaining".into(), json!((limit - used).max(0.0)));
                if name.eq_ignore_ascii_case("video") {
                    row.insert("unit".into(), json!("videos"));
                }
            } else {
                row.insert("used".into(), Value::Null);
                row.insert("limit".into(), Value::Null);
            }

            windows.push(Value::Object(row));
        }
    }

    let mut out = json!({
        "plan": site.id,
        "label": site.label,
        "region": site.region.as_str(),
        "tier": "coding_plan",
        "healthy": !primary_exhausted,
        "windows": windows,
    });
    if primary_exhausted {
        out["warning"] = json!("MiniMax 编程套餐当前周期额度已用尽，等待窗口重置");
    }
    Ok(out)
}
