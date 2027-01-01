//! ChatGPT Codex `/backend-api/wham/usage` 多窗口配额、Credits、工作区消费限额与错误诊断解析。
//!
//! 对齐 `codex-rs` 与 ChatGPT 客户端的配额、Credits 与门控判定语义。

use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::non_empty_str;
use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow, format_window_duration_zh};
use zenpie_plugins_kit::{
    format_unix_secs_rfc3339, parse_json_f64 as parse_num, parse_unix_timestamp_secs,
};

use crate::{PROVIDER_ID, PROVIDER_LABEL};

/// 已知的 ChatGPT 工作区计划类型（对齐 `codex-rs` `PlanType`）。
const CODEX_WORKSPACE_PLANS: &[&str] = &[
    "free_workspace",
    "team",
    "self_serve_business_prolite",
    "self_serve_business_usage_based",
    "business",
    "ent26",
    "enterprise_cbp_automation",
    "enterprise_cbp_trial",
    "enterprise_cbp_usage_based",
    "enterprise_cbp_view_only",
    "enterprise",
    "hc",
    "finserv",
    "law",
    "sci",
    "education",
    "edu",
    "edu_plus",
    "edu_pro",
    "quorum",
    "k12",
];

/// 受 reserve 实验门控约束的工作区计划：无 credits 时无论 overage 均判定为受限。
const CODEX_RESERVE_PLANS: &[&str] = &["team", "self_serve_business_prolite"];

fn window_name(prefix: &str, secs: Option<u64>, fallback: &str) -> String {
    let dur = match secs {
        Some(s) if s > 0 => format_window_duration_zh(s, fallback),
        _ => fallback.to_string(),
    };
    if prefix.is_empty() {
        dur
    } else {
        format!("{prefix} · {dur}")
    }
}

fn resolve_reset_at(obj: &Value, now_unix_secs: u64) -> Option<String> {
    if let Some(ts) = parse_unix_timestamp_secs(
        obj.get("reset_at")
            .or_else(|| obj.get("resets_at"))
            .or_else(|| obj.get("reset_time")),
    ) {
        return Some(format_unix_secs_rfc3339(ts));
    }
    if now_unix_secs > 0
        && let Some(after) = parse_num(obj.get("reset_after_seconds"))
        && after > 0.0
    {
        let target = now_unix_secs.saturating_add(after.trunc() as u64);
        if let Ok(ts) = i64::try_from(target) {
            return Some(format_unix_secs_rfc3339(ts));
        }
    }
    None
}

fn parse_window(
    prefix: &str,
    obj: &Value,
    fallback_label: &str,
    aside: bool,
    now_unix_secs: u64,
) -> Option<(QuotaWindow, f64, Option<String>)> {
    if !obj.is_object() {
        return None;
    }
    let used_percent = parse_num(obj.get("used_percent"))
        .or_else(|| parse_num(obj.get("usage_percent")))
        .or_else(|| parse_num(obj.get("percent")))?;
    let limit_secs = obj.get("limit_window_seconds").and_then(Value::as_u64);
    let name = window_name(prefix, limit_secs, fallback_label);
    let resets_at = resolve_reset_at(obj, now_unix_secs);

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

/// 规范化工作区消费限额单位。
pub fn normalize_spend_unit(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "credit" | "credits") {
        return "credits".to_string();
    }
    if lower.len() == 3 && lower.bytes().all(|b| b.is_ascii_lowercase()) {
        return lower.to_ascii_uppercase();
    }
    trimmed.to_string()
}

struct ParsedSpendWindow {
    window: QuotaWindow,
    used: f64,
    limit: f64,
    remaining: f64,
    unit: String,
    resets_at: Option<String>,
}

fn parse_spend_limit_window(body: &Value, now_unix_secs: u64) -> Option<ParsedSpendWindow> {
    let indiv = body
        .get("spend_control")
        .and_then(|sc| sc.get("individual_limit"))
        .filter(|v| v.is_object())?;
    let limit = parse_num(indiv.get("limit")).filter(|&n| n > 0.0)?;
    let used = parse_num(indiv.get("used")).filter(|&n| n >= 0.0)?;
    let remaining = (limit - used).max(0.0);
    let usage_percent = (used / limit * 100.0).min(100.0);
    let unit = normalize_spend_unit(non_empty_str(indiv, "unit").unwrap_or_default());
    let resets_at = resolve_reset_at(indiv, now_unix_secs);

    let win = QuotaWindow::new("消费限额")
        .used(Some(used))
        .limit(Some(limit))
        .remaining(Some(remaining))
        .usage_percent(Some(usage_percent))
        .unit((!unit.is_empty()).then(|| unit.clone()))
        .resets_at(resets_at.clone())
        .aside(false);

    Some(ParsedSpendWindow {
        window: win,
        used,
        limit,
        remaining,
        unit,
        resets_at,
    })
}

/// 判断账号是否能凭借 Credits 继续消耗：
/// - `unlimited == true` 视为可用；
/// - `has_credits == true` 且 `balance` 未给出/非数值或 `> 0` 视为可用；明确为 `0` 或负数则视为已耗尽。
pub fn codex_goes_on_credits(credits: &Value) -> bool {
    let Some(obj) = credits.as_object() else {
        return false;
    };
    if obj.get("unlimited") == Some(&Value::Bool(true)) {
        return true;
    }
    if obj.get("has_credits") != Some(&Value::Bool(true)) {
        return false;
    }
    match parse_num(obj.get("balance")) {
        Some(n) => n > 0.0,
        None => true,
    }
}

/// 判定账号当前是否被 ChatGPT 门控拦截：
/// - 仅当 `rate_limit.allowed == false` 时进入门控判定；
/// - 若存在可用 Credits（`has_credits` 且未耗尽，或 `unlimited`），账号仍可继续发送请求；
/// - 若属于非 reserve 的工作区计划且 `overage_limit_reached == false`、`spend_control.reached != true`
///   且未触发非普通限流原因（如 `workspace_owner_usage_limit_reached`），同样不拦截。
pub fn is_codex_held(body: &Value) -> bool {
    let allowed = body
        .get("rate_limit")
        .and_then(|rl| rl.get("allowed"))
        .and_then(Value::as_bool);
    if allowed != Some(false) {
        return false;
    }
    if let Some(credits) = body.get("credits")
        && codex_goes_on_credits(credits)
    {
        return false;
    }
    let spent = body
        .get("spend_control")
        .and_then(|sc| sc.get("reached"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let non_default_reason = body
        .get("rate_limit_reached_type")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|t| !t.is_empty() && t != "rate_limit_reached");
    let plan = non_empty_str(body, "plan_type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_overage_workspace = CODEX_WORKSPACE_PLANS.contains(&plan.as_str())
        && !CODEX_RESERVE_PLANS.contains(&plan.as_str());
    let overage_open = body
        .get("credits")
        .and_then(|c| c.get("overage_limit_reached"))
        .and_then(Value::as_bool)
        == Some(false);
    !(is_overage_workspace && overage_open && !spent && !non_default_reason)
}

/// 使用纯整数拆分格式化 Credits 余额（保留最多 2 位小数并去掉尾零），避免引入 `core::fmt::float` 膨胀 Wasm 体积。
fn format_compact_credits(v: f64) -> String {
    let cents = (v.max(0.0) * 100.0).round() as u64;
    let whole = cents / 100;
    let frac = cents % 100;
    if frac == 0 {
        whole.to_string()
    } else if frac.is_multiple_of(10) {
        format!("{whole}.{}", frac / 10)
    } else {
        format!("{whole}.{frac:02}")
    }
}

fn format_plan_tier(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "ChatGPT Codex".to_string();
    };
    match s.to_ascii_lowercase().as_str() {
        "plus" => "ChatGPT Plus".to_string(),
        "pro" => "ChatGPT Pro".to_string(),
        "prolite" => "ChatGPT Pro Lite".to_string(),
        "promax" => "ChatGPT Pro Max".to_string(),
        "go" => "ChatGPT Go".to_string(),
        "team" => "ChatGPT Team".to_string(),
        "business" | "self_serve_business_prolite" | "self_serve_business_usage_based" => {
            "ChatGPT Business".to_string()
        }
        "enterprise"
        | "ent26"
        | "enterprise_cbp_automation"
        | "enterprise_cbp_trial"
        | "enterprise_cbp_usage_based"
        | "enterprise_cbp_view_only" => "ChatGPT Enterprise".to_string(),
        "edu" | "education" | "edu_plus" | "edu_pro" => "ChatGPT Edu".to_string(),
        "free" | "free_workspace" => "ChatGPT Free".to_string(),
        other => format!("ChatGPT {other}"),
    }
}

/// 判断响应体是否属于 Cloudflare / OpenAI 边缘风控拦截页。
pub fn is_cloudflare_challenge(raw_body: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(raw_body).to_ascii_lowercase();
    lower.contains("<html")
        && (lower.contains("just a moment")
            || lower.contains("challenge-platform")
            || lower.contains("cf_chl")
            || lower.contains("cf-chl")
            || lower.contains("attention required")
            || lower.contains("blocked-icon")
            || lower.contains("unable to load site"))
}

/// 从 ChatGPT 错误响应体提取简短错误详情（兼容 `detail` 字符串/对象与 `error` 字符串/对象，截断至 200 字符）。
pub fn extract_codex_error_detail(raw_body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(raw_body).ok()?;
    let pick_field = |val: Option<&Value>| -> Option<String> {
        let item = val?;
        if let Some(s) = item.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(obj) = item.as_object() {
            for key in ["message", "code"] {
                if let Some(s) = obj
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(s.to_string());
                }
            }
        }
        None
    };
    let raw = pick_field(v.get("detail")).or_else(|| pick_field(v.get("error")))?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let truncated: String = chars.by_ref().take(200).collect();
    if chars.next().is_some() {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

/// 格式化 `/wham/usage` 非 2xx 响应的友好中文报错（识别 Cloudflare 挑战页并提取上游 `detail`/`error`）。
pub fn format_usage_http_error(status: u16, raw_body: &[u8]) -> String {
    if is_cloudflare_challenge(raw_body) {
        return format!(
            "ChatGPT Cloudflare 校验拦截了配额查询（HTTP {status}）：当前网络节点（常见于代理或 VPN IP）被要求浏览器验证"
        );
    }
    match extract_codex_error_detail(raw_body) {
        Some(detail) => format!("查询 ChatGPT Codex 配额失败：HTTP {status}（{detail}）"),
        None => format!("查询 ChatGPT Codex 配额失败：HTTP {status}"),
    }
}

/// 解析 `/backend-api/wham/usage` 响应为 ZenPie `ProviderQuotaSnapshot`（支持宿主时钟回退 `reset_after_seconds`）。
pub fn parse_usage_response_with_now(
    body: &Value,
    now_unix_secs: u64,
) -> Result<Value, PluginError> {
    if !body.is_object() {
        return Err(PluginError::internal(
            "ChatGPT Codex 配额响应不是合法 JSON 对象",
        ));
    }

    let mut windows = Vec::new();
    let mut has_rate_limit_window = false;
    let mut top_used = None;
    let mut top_limit = None;
    let mut top_remaining = None;
    let mut top_reset = None;
    let mut top_unit: Option<String> = None;

    let credits_obj = body.get("credits").filter(|c| c.is_object());
    let goes_on_credits = credits_obj.is_some_and(codex_goes_on_credits);

    if let Some(rl) = body.get("rate_limit").filter(|v| v.is_object()) {
        if let Some(primary) = rl.get("primary_window")
            && let Some((mut win, pct, reset)) =
                parse_window("", primary, "5 小时", false, now_unix_secs)
        {
            if goes_on_credits {
                win = win.extra("credits", Value::Bool(true));
            }
            has_rate_limit_window = true;
            top_used = Some(pct);
            top_limit = Some(100.0);
            top_remaining = Some((100.0 - pct).max(0.0));
            top_reset = reset;
            windows.push(win);
        }
        if let Some(secondary) = rl.get("secondary_window")
            && let Some((mut win, _, _)) = parse_window("", secondary, "7 天", false, now_unix_secs)
        {
            if goes_on_credits {
                win = win.extra("credits", Value::Bool(true));
            }
            has_rate_limit_window = true;
            windows.push(win);
        }
    }

    let mut spend_exhausted = false;
    if !has_rate_limit_window && let Some(spend) = parse_spend_limit_window(body, now_unix_secs) {
        let spend_reached = body
            .get("spend_control")
            .and_then(|sc| sc.get("reached"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if spend_reached || spend.used >= spend.limit {
            spend_exhausted = true;
        }
        top_used = Some(spend.used);
        top_limit = Some(spend.limit);
        top_remaining = Some(spend.remaining);
        top_reset = spend.resets_at;
        if !spend.unit.is_empty() {
            top_unit = Some(spend.unit);
        }
        windows.push(spend.window);
    }

    if let Some(cr) = body.get("code_review_rate_limit").filter(|v| v.is_object()) {
        if let Some(primary) = cr.get("primary_window")
            && let Some((win, _, _)) =
                parse_window("代码评审", primary, "主窗口", true, now_unix_secs)
        {
            windows.push(win);
        }
        if let Some(secondary) = cr.get("secondary_window")
            && let Some((win, _, _)) =
                parse_window("代码评审", secondary, "次窗口", true, now_unix_secs)
        {
            windows.push(win);
        }
    }

    let held = is_codex_held(body);
    let healthy = !held && !spend_exhausted;
    let tier = format_plan_tier(non_empty_str(body, "plan_type"));

    let mut reply = QuotaReply::ok(PROVIDER_ID, PROVIDER_LABEL)
        .tier(Some(tier))
        .healthy(Some(healthy))
        .used(top_used)
        .limit(top_limit)
        .remaining(top_remaining)
        .reset_at(top_reset)
        .unit(top_unit)
        .windows(windows);

    if let Some(credits) = credits_obj {
        if credits.get("unlimited") == Some(&Value::Bool(true)) {
            reply = reply
                .display(Some("无限额度".into()))
                .extra("on_credits", Value::Bool(true));
        } else if credits.get("has_credits") == Some(&Value::Bool(true)) {
            if let Some(bal) = parse_num(credits.get("balance")) {
                if bal > 0.0 {
                    reply = reply
                        .balance(Some(bal))
                        .unit(Some("credits".into()))
                        .display(Some(format!("{} credits", format_compact_credits(bal))))
                        .extra("on_credits", Value::Bool(true));
                }
            } else if goes_on_credits {
                reply = reply.extra("on_credits", Value::Bool(true));
            }
        }
    }

    if held {
        reply = reply.warning(Some(
            "ChatGPT Codex 当前周期额度已达上限，请等待重置".into(),
        ));
    } else if spend_exhausted {
        reply = reply.warning(Some(
            "ChatGPT Codex 工作区消费额度已达上限，请等待重置或调整限额".into(),
        ));
    }
    Ok(reply.into_value())
}

/// 解析 `/backend-api/wham/usage` 响应为 ZenPie `ProviderQuotaSnapshot`（无宿主时钟快捷入口）。
pub fn parse_usage_response(body: &Value) -> Result<Value, PluginError> {
    parse_usage_response_with_now(body, 0)
}
