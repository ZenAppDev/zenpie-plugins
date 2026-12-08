//! `provider-zenmux`：ZenMux 模型供应商（`provider` 多例槽位）。
//!
//! 一个插件导出两个互不串账的 provider，各自使用同名 KeyPool：
//!
//! | provider id | 计费方式 | 推理 Key 前缀 |
//! | --- | --- | --- |
//! | `zenmux-builder` | Builder Plan（订阅额度，按 Flows 计） | `sk-subs-`、`sk-ss-v1-` |
//! | `zenmux-payg` | Pay As You Go（按 token 计费） | `sk-payg-`、`sk-ai-v1-` |
//!
//! 两套前缀互不重叠：放错池的 Key 在发出任何请求之前就被拒绝并标记失效，插件从不替用户切换计费方式。
//!
//! - `call`：网关同协议直通。`/v1/chat/completions` → `https://zenmux.ai/api/v1/chat/completions`，
//!   `/v1/messages` → `https://zenmux.ai/api/anthropic/v1/messages`。请求体与响应体句柄原样直通
//!   （字节不进 Wasm 内存），流式 SSE 与工具调用不受影响；上游状态码按 ZenMux 错误码表回报 KeyPool，
//!   见 [`key_outcome`]。
//! - `models`：`GET /api/v1/models`，只保留网关能代理的对话模型（输出模态含 `text`）。
//! - `quota`：用管理 Key（`sk-mgmt-`，放在 KeyPool `zenmux-management`）查订阅额度或 PAYG 余额；
//!   不配管理 Key 不影响推理。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, header_value, without_headers};

/// OpenAI 兼容接口的根地址（模型列表与管理接口也在它下面）。
pub const API_BASE: &str = "https://zenmux.ai/api/v1";

/// 网关的 OpenAI 兼容入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关的 Anthropic 兼容入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// `/v1/chat/completions` 对应的 ZenMux 上游。
pub const CHAT_URL: &str = "https://zenmux.ai/api/v1/chat/completions";
/// `/v1/messages` 对应的 ZenMux 上游。
pub const MESSAGES_URL: &str = "https://zenmux.ai/api/anthropic/v1/messages";
/// 模型列表。
pub const MODELS_URL: &str = "https://zenmux.ai/api/v1/models";

/// 一套计费方式（一个 provider id）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// provider id，也是缺省 KeyPool 名。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 该计费方式签发的推理 Key 前缀，任一匹配即可。
    pub key_prefixes: &'static [&'static str],
    /// 额度端点（相对 [`API_BASE`]）。
    pub usage_path: &'static str,
}

/// Builder Plan：订阅额度，按 Flows 计。
pub const BUILDER: Plan = Plan {
    id: "zenmux-builder",
    label: "ZenMux Builder Plan",
    key_prefixes: &["sk-subs-", "sk-ss-v1-"],
    usage_path: "management/subscription/detail",
};

/// Pay As You Go：按 token 计费。
pub const PAYG: Plan = Plan {
    id: "zenmux-payg",
    label: "ZenMux Pay As You Go",
    key_prefixes: &["sk-payg-", "sk-ai-v1-"],
    usage_path: "management/payg/balance",
};

/// 本插件导出的全部 provider。
pub const PLANS: [Plan; 2] = [BUILDER, PAYG];

/// 存放管理 Key 的 KeyPool，两套计费方式共用，只用于 `quota`。
pub const MANAGEMENT_POOL: &str = "zenmux-management";
/// 管理 Key 的前缀。
pub const MANAGEMENT_KEY_PREFIX: &str = "sk-mgmt-";

/// 不转发给上游的请求头：客户端自带的凭据，以及宿主保留头（`http-send` 遇到会直接拒绝）。
pub const STRIPPED_HEADERS: &[&str] = &[
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "cookie",
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "proxy-authorization",
    "te",
    "trailer",
    "keep-alive",
];

/// 客户端没带 `anthropic-version` 时使用的版本。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 需要读响应体才能判定 Key 是否失效的状态码（`403` 有两种含义，见 [`key_outcome`]）。
pub const BODY_INSPECTED_STATUS: u16 = 403;
/// 读上游错误体的上限；只为了看 `error.type`，超出部分丢弃。
pub const ERROR_BODY_CAP: usize = 64 * 1024;

/// `429` 没带 `Retry-After` 时的冷却时长。
///
/// Builder Plan 的限速只有 10–15 RPM，超出是常态且很快恢复；若套用宿主缺省的指数退避
/// （15 s → 300 s），一次突发就会把 Key 锁住几分钟。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;

/// 按 provider id 查计费方式。
pub fn plan(id: &str) -> Option<&'static Plan> {
    PLANS.iter().find(|p| p.id == id)
}

/// Key 以 `prefixes` 之一开头，且前缀之后还有内容。
///
/// 只看前缀：前缀足以判断 Key 放错了池，而误报会让宿主把 Key 永久摘除；
/// 前缀之后的字符是否合法交给 ZenMux 判断（不合法时上游返回 `401` / `403`）。
fn has_prefix(key: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| {
        key.strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty())
    })
}

/// 校验推理 Key 属于该计费方式，返回去掉首尾空白后的 Key。
pub fn check_key(plan: &Plan, secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if has_prefix(key, plan.key_prefixes) {
        Ok(key.to_string())
    } else {
        Err(PluginError::new(
            "unauthorized",
            format!(
                "{} 需要 {} 开头的 API Key",
                plan.label,
                plan.key_prefixes.join(" 或 ")
            ),
        ))
    }
}

/// 校验管理 Key，返回去掉首尾空白后的 Key。
pub fn check_management_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if has_prefix(key, &[MANAGEMENT_KEY_PREFIX]) {
        Ok(key.to_string())
    } else {
        Err(PluginError::new(
            "unauthorized",
            format!("ZenMux 管理 Key 需要以 {MANAGEMENT_KEY_PREFIX} 开头"),
        ))
    }
}

/// 网关路径 → ZenMux 上游地址。
///
/// 网关只有这两个推理入口；其它路径一律拒绝，Key 不会被发往未知端点。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    match gateway_path {
        CHAT_PATH => Some(CHAT_URL),
        MESSAGES_PATH => Some(MESSAGES_URL),
        _ => None,
    }
}

/// 转发给上游的请求头：去掉客户端带来的凭据与宿主保留头，再挂上 ZenMux 的 Bearer Key。
///
/// Messages 请求缺 `anthropic-version` 时补上；网关 Key 绝不会透传上游。
pub fn auth_headers(client_headers: &Value, key: &str, gateway_path: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    if gateway_path == MESSAGES_PATH && header_value(client_headers, "anthropic-version").is_none()
    {
        headers.push(header("anthropic-version", ANTHROPIC_VERSION));
    }
    headers.push(header("authorization", &format!("Bearer {key}")));
    headers
}

/// 上游错误体里的 `error.type`；不是 JSON 或没有该字段时为 `None`。
pub fn error_type(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    v.get("error")?.get("type")?.as_str().map(str::to_string)
}

/// ZenMux 上游状态 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// 按 ZenMux 错误码表：
/// - `429 rate_limit`：限流，按 `Retry-After` 冷却，没有则用 [`RATE_LIMIT_RETRY_MS`]；
/// - `402`（`quote_exceeded` 订阅额度用完、`reject_no_credit` / `insufficient_credit` 余额不足）：
///   Key 本身有效，冷却让池里下一把 Key 接手，退避交给宿主；
/// - `403 access_denied`：Key 无效或被吊销，立即摘除。同为 `403` 的 `safety_check_failed` 只是内容被
///   安全策略拦截，与 Key 无关，所以必须看 `error.type`；看不出类型时不惩罚 Key（宁可多试一次，也不误摘）；
/// - `401` 凭证失效、`5xx` 暂时性错误；
/// - 其余（`400`、`404 model_not_available`、`422`）是请求本身的问题，Key 照常视为健康。
pub fn key_outcome(
    status: u16,
    error_type: Option<&str>,
    retry_after_ms: Option<u64>,
) -> (&'static str, Option<u64>) {
    match status {
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
        ),
        402 => ("rate-limited", retry_after_ms),
        401 => ("unauthorized", None),
        403 if error_type == Some("access_denied") => ("unauthorized", None),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}

/// 模型是否输出文本——网关只代理对话协议。
fn is_chat_model(model: &Value) -> bool {
    model
        .get("output_modalities")
        .and_then(Value::as_array)
        .is_some_and(|modalities| modalities.iter().any(|m| m.as_str() == Some("text")))
}

/// `/api/v1/models` 的响应 → 网关能代理的对话模型（模型字段原样保留）。
pub fn chat_models(body: &Value) -> Vec<Value> {
    body.get("data")
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter(|m| is_chat_model(m))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn non_negative_number(v: &Value, key: &str) -> Option<f64> {
    v.get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n >= 0.0)
}

/// 管理接口的 `data` → 额度视图。
///
/// - Builder：`{plan, label, tier, account_status, expires_at, unit: "Flows", windows: [{name, used, limit, resets_at}]}`
/// - PAYG：`{plan, label, currency, balance, top_up, bonus, windows: []}`
pub fn quota_view(plan: &Plan, data: &Value) -> Result<Value, PluginError> {
    if plan.id == PAYG.id {
        if non_negative_number(data, "total_credits").is_none() {
            return Err(PluginError::internal("ZenMux 余额响应不完整"));
        }
        return Ok(json!({
            "plan": plan.id,
            "label": plan.label,
            "currency": data.get("currency"),
            "balance": data.get("total_credits"),
            "top_up": data.get("top_up_credits"),
            "bonus": data.get("bonus_credits"),
            "windows": [],
        }));
    }

    let incomplete = || PluginError::internal("ZenMux 订阅额度响应不完整");
    let tier = data
        .pointer("/plan/tier")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(incomplete)?;
    for field in ["quota_5_hour", "quota_7_day"] {
        let Some(window) = data.get(field) else {
            return Err(incomplete());
        };
        if non_negative_number(window, "used_flows").is_none()
            || non_negative_number(window, "max_flows").is_none()
        {
            return Err(incomplete());
        }
    }

    let window = |field: &str, name: &str| {
        json!({
            "name": name,
            "used": data[field]["used_flows"],
            "limit": data[field]["max_flows"],
            "resets_at": data[field]["resets_at"],
        })
    };
    let mut five_hour = window("quota_5_hour", "5 小时");
    if let Some(n) = data
        .pointer("/quota_5_hour/remaining_resets")
        .and_then(Value::as_u64)
    {
        five_hour["remaining_resets"] = json!(n);
    }
    let mut windows = vec![five_hour, window("quota_7_day", "7 天")];
    if let Some(limit) = non_negative_number(
        data.pointer("/quota_monthly").unwrap_or(&Value::Null),
        "max_flows",
    ) {
        windows.push(
            json!({"name": "本月", "used": Value::Null, "limit": limit, "resets_at": Value::Null}),
        );
    }

    Ok(json!({
        "plan": plan.id,
        "label": plan.label,
        "tier": tier,
        "account_status": data.get("account_status"),
        "expires_at": data.pointer("/plan/expires_at"),
        "effective_usd_per_flow": data.get("effective_usd_per_flow"),
        "unit": "Flows",
        "windows": windows,
    }))
}

/// 设置页声明（FormSettings 模板）：只读说明，凭据一律在宿主的 KeyPool 界面管理。
pub fn describe() -> Value {
    let key_pool = |id: &str| format!("provider-zenmux/{id}");
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "计费方式与 KeyPool", "children": [
                {"type": "table",
                 "columns": ["Provider", "计费方式", "推理 Key 前缀", "KeyPool"],
                 "rows": [
                    [BUILDER.id, "Builder Plan（订阅额度，按 Flows 计）", BUILDER.key_prefixes.join(" / "), key_pool(BUILDER.id)],
                    [PAYG.id, "Pay As You Go（按 token 计费）", PAYG.key_prefixes.join(" / "), key_pool(PAYG.id)]
                 ]}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "ZenMux 上游"], "rows": [
                    [CHAT_PATH, "openai", CHAT_URL],
                    [MESSAGES_PATH, "anthropic", MESSAGES_URL]
                ]}
            ]},
            {"type": "section", "title": "额度查询（可选）", "children": [
                {"type": "key_value", "label": "管理 Key",
                 "value": format!("{MANAGEMENT_KEY_PREFIX} 开头，加进 KeyPool {}；只用于查额度，不参与推理", key_pool(MANAGEMENT_POOL))}
            ]}
        ]
    })
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", api_key_only);
zenpie_plugin::export!("provider", "finish", api_key_only);
zenpie_plugin::export!("provider", "refresh", api_key_only);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", quota);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", api_key_only);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "provider-zenmux 使用 API Key，经 KeyPool 管理凭据",
    )))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{retry_after_ms, str_of, wasm::http};

    /// 元数据请求（模型列表、额度）的超时。
    const METADATA_TIMEOUT_MS: u32 = 15_000;
    /// 推理请求超时，与网关给单次请求的预算一致。
    const CALL_TIMEOUT_MS: u64 = 600_000;
    /// 读错误体的块大小。
    const CHUNK: usize = 8 * 1024;

    /// 请求要用哪个 KeyPool：网关在 `cred.pool` 里指定了就用它，否则用 provider 同名的池。
    fn pool_of(args: &Value) -> String {
        let pool = str_of(&args["cred"], "pool");
        if pool.is_empty() {
            str_of(args, "provider-id").to_string()
        } else {
            pool.to_string()
        }
    }

    /// 请求对应的计费方式；不认识的 provider id 是入参错误。
    fn plan_of(args: &Value) -> Result<&'static Plan, PluginError> {
        let id = str_of(args, "provider-id");
        plan(id).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-zenmux 没有 `{id}` 这个 provider（可用：{}）",
                PLANS.iter().map(|p| p.id).collect::<Vec<_>>().join("、")
            ))
        })
    }

    /// 从池里领一把 Key，保留宿主的错误码并注明池名。
    fn acquire(pool: &str) -> Result<(String, String), PluginError> {
        host::keypool_acquire(pool)
            .map_err(|e| PluginError::new(&e.code, format!("KeyPool `{pool}`：{}", e.message)))
    }

    /// 领一把该计费方式的推理 Key；前缀不符就标记失效，不发任何请求。
    fn acquire_plan_key(plan: &Plan, pool: &str) -> Result<(String, String), PluginError> {
        let (key_id, secret) = acquire(pool)?;
        match check_key(plan, &secret) {
            Ok(key) => Ok((key_id, key)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    /// 元数据请求（模型列表、额度）的请求头。
    fn bearer(key: &str) -> Vec<Value> {
        vec![
            header("accept", "application/json"),
            header("authorization", &format!("Bearer {key}")),
        ]
    }

    /// `http-send` 失败时回报 Key：只有传输层失败（超时、连不上）才让 Key 冷却，
    /// 权限或入参错误与 Key 无关。
    fn report_send_failure(pool: &str, key_id: &str, e: &PluginError) {
        if matches!(
            e.code.as_str(),
            "timeout" | "device-unavailable" | "internal"
        ) {
            host::keypool_report(pool, key_id, "transient-error", None);
        }
    }

    pub fn list_providers(_: Value) -> Option<Value> {
        result(Ok(Value::Array(
            PLANS
                .iter()
                .map(|p| {
                    json!({
                        "id": p.id,
                        "name": p.label,
                        "kind": "zenmux",
                        "protocols": ["openai", "anthropic"],
                        "auth": ["api_key"],
                    })
                })
                .collect(),
        )))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let plan = plan_of(&args)?;
            let pool = pool_of(&args);
            let (key_id, key) = acquire_plan_key(plan, &pool)?;
            let (status, headers, body) =
                match http("GET", MODELS_URL, bearer(&key), None, METADATA_TIMEOUT_MS) {
                    Ok(resp) => resp,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
            let (outcome, retry) = key_outcome(
                status,
                error_type(&body).as_deref(),
                retry_after_ms(&headers),
            );
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let message = format!("获取 ZenMux 模型列表失败：上游返回 {status}");
                return Err(match outcome {
                    "unauthorized" => PluginError::new("unauthorized", message),
                    "rate-limited" => PluginError::quota_exhausted(message, retry),
                    _ => PluginError::internal(message),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("ZenMux 模型列表不是合法 JSON"))?;
            Ok(Value::Array(chat_models(&v)))
        })())
    }

    /// 读完 `403` 的响应体（最多 [`ERROR_BODY_CAP`] 字节）再装回响应，取出 `error.type`。
    /// ZenMux 的错误体是短 JSON，不必走流式改写路径。
    fn inspect_body(mut resp: Value) -> Result<(Value, Option<String>), PluginError> {
        let Some(handle) = resp.get("body").and_then(Value::as_u64) else {
            return Ok((resp, None));
        };
        let handle = handle as u32;
        let mut bytes = Vec::new();
        let mut buf = [0u8; CHUNK];
        while let Some(n) = host::body_read_chunk(handle, &mut buf)? {
            let keep = n.min(ERROR_BODY_CAP.saturating_sub(bytes.len()));
            bytes.extend_from_slice(&buf[..keep]);
        }
        host::body_drop(handle);
        let rebuilt = host::body_from_bytes(&bytes);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("body".into(), json!(rebuilt));
        }
        Ok((resp, error_type(&bytes)))
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let plan = plan_of(&args)?;
            let req = &args["req"];
            let gateway_path = str_of(req, "url");
            let url = upstream_url(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-zenmux 只代理 {CHAT_PATH} 与 {MESSAGES_PATH}，收到 `{gateway_path}`"
                ))
            })?;
            let pool = pool_of(&args);
            let (key_id, key) = acquire_plan_key(plan, &pool)?;
            let resp = match host::http_send(&json!({
                "method": req.get("method").and_then(Value::as_str).unwrap_or("POST"),
                "url": url,
                "headers": auth_headers(&req["headers"], &key, gateway_path),
                // 句柄直通：客户端请求体不进 Wasm 内存
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": req.get("timeout-ms").and_then(Value::as_u64).unwrap_or(CALL_TIMEOUT_MS),
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            let (resp, error_type) = if status == BODY_INSPECTED_STATUS {
                inspect_body(resp)?
            } else {
                (resp, None)
            };
            let (outcome, retry) = key_outcome(
                status,
                error_type.as_deref(),
                retry_after_ms(&resp["headers"]),
            );
            host::keypool_report(&pool, &key_id, outcome, retry);
            // 响应句柄原样交回网关（流式 SSE 直通）；状态码由网关决定是否跨源回退
            Ok(resp)
        })())
    }

    pub fn quota(args: Value) -> Option<Value> {
        result((|| {
            let plan = plan_of(&args)?;
            let (key_id, secret) = acquire(MANAGEMENT_POOL).map_err(|e| {
                if e.code == "invalid-input" {
                    PluginError::invalid_input(format!(
                        "查看额度需要 ZenMux 管理 Key（{MANAGEMENT_KEY_PREFIX} 开头）：请把它加进 KeyPool `{MANAGEMENT_POOL}`；它不参与推理，可以不配"
                    ))
                } else {
                    e
                }
            })?;
            let key = match check_management_key(&secret) {
                Ok(key) => key,
                Err(e) => {
                    host::keypool_report(MANAGEMENT_POOL, &key_id, "unauthorized", None);
                    return Err(e);
                }
            };
            let (status, headers, body) = match http(
                "GET",
                &format!("{API_BASE}/{}", plan.usage_path),
                bearer(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(resp) => resp,
                Err(e) => {
                    report_send_failure(MANAGEMENT_POOL, &key_id, &e);
                    return Err(e);
                }
            };
            // 管理接口的 422 是限流（推理接口的 422 是请求本身处理不了），同样让 Key 冷却
            let (outcome, retry) = if status == 422 {
                ("rate-limited", None)
            } else {
                key_outcome(
                    status,
                    error_type(&body).as_deref(),
                    retry_after_ms(&headers),
                )
            };
            host::keypool_report(MANAGEMENT_POOL, &key_id, outcome, retry);
            if status >= 400 {
                return Err(match outcome {
                    "unauthorized" => {
                        PluginError::new("unauthorized", "ZenMux 管理 Key 无效或已被吊销")
                    }
                    "rate-limited" => {
                        PluginError::quota_exhausted("ZenMux 管理接口限流，请稍后再试", retry)
                    }
                    _ => PluginError::internal(format!("查询 ZenMux 额度失败：上游返回 {status}")),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("ZenMux 额度响应不是合法 JSON"))?;
            if v.get("success") == Some(&Value::Bool(false)) {
                let message = str_of(&v, "message");
                return Err(PluginError::internal(if message.is_empty() {
                    "查询 ZenMux 额度失败".to_string()
                } else {
                    format!("查询 ZenMux 额度失败：{message}")
                }));
            }
            quota_view(plan, v.get("data").unwrap_or(&Value::Null))
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, list_providers, models, quota, ui_describe};

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn quota(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};

    #[test]
    fn plans_are_found_by_id_and_never_share_key_prefixes() {
        assert_eq!(plan("zenmux-builder"), Some(&BUILDER));
        assert_eq!(plan("zenmux-payg"), Some(&PAYG));
        assert_eq!(plan("openai"), None);
        // 任一把 Key 只可能属于一套计费方式，管理 Key 也不会被当成推理 Key
        let all = || {
            PLANS
                .iter()
                .flat_map(|p| p.key_prefixes.iter())
                .chain([&MANAGEMENT_KEY_PREFIX])
        };
        for a in all() {
            for b in all() {
                if a != b {
                    assert!(!a.starts_with(b), "`{a}` 与 `{b}` 前缀重叠");
                }
            }
        }
    }

    #[test]
    fn keys_are_checked_against_the_plan_prefixes() {
        assert_eq!(
            check_key(&PAYG, "  sk-ai-v1-abc_DEF-123 \n").as_deref(),
            Ok("sk-ai-v1-abc_DEF-123")
        );
        assert!(check_key(&PAYG, "sk-payg-abc").is_ok());
        assert!(check_key(&BUILDER, "sk-subs-abc").is_ok());
        assert!(check_key(&BUILDER, "sk-ss-v1-abc").is_ok());

        // Builder 的 Key 放进了 PAYG 池
        let err = check_key(&PAYG, "sk-subs-abc").expect_err("放错池");
        assert_eq!(err.code, "unauthorized");
        assert!(err.message.contains("sk-payg-"), "{}", err.message);

        // 前缀不对、或只有前缀没有 Key 本体：一律拒绝
        for malformed in ["", "sk-payg-", "sk-subs-abc", "sk-mgmt-abc"] {
            assert!(check_key(&PAYG, malformed).is_err(), "{malformed:?}");
        }
        assert!(check_management_key(" sk-mgmt-xyz ").is_ok());
        assert_eq!(
            check_management_key("sk-payg-xyz")
                .expect_err("推理 Key")
                .code,
            "unauthorized"
        );
    }

    #[test]
    fn gateway_paths_map_to_zenmux_endpoints() {
        assert_eq!(
            upstream_url(CHAT_PATH),
            Some("https://zenmux.ai/api/v1/chat/completions")
        );
        assert_eq!(
            upstream_url(MESSAGES_PATH),
            Some("https://zenmux.ai/api/anthropic/v1/messages")
        );
        for other in [
            "/v1/responses",
            "/v1/models",
            "",
            "/v1/chat/completions/",
            "/v1/messages?beta=true",
        ] {
            assert_eq!(upstream_url(other), None, "{other}");
        }
    }

    #[test]
    fn auth_headers_replace_client_credentials_and_drop_reserved_headers() {
        let client = json!([
            header("Authorization", "Bearer zpk_gateway_key"),
            header("x-api-key", "zpk_gateway_key"),
            header("content-type", "application/json"),
            header("accept", "text/event-stream"),
            header("anthropic-beta", "prompt-caching"),
            header("Host", "zenmux.ai"),
            header("content-length", "12"),
            header("cookie", "session=1"),
        ]);
        let chat = Value::Array(auth_headers(&client, "sk-up", CHAT_PATH));
        assert_eq!(
            header_value(&chat, "authorization").as_deref(),
            Some("Bearer sk-up"),
            "网关 Key 不得透传上游"
        );
        assert_eq!(
            chat.as_array()
                .expect("array")
                .iter()
                .filter(|h| h.get("name").and_then(Value::as_str) == Some("authorization"))
                .count(),
            1,
            "只保留一个 authorization"
        );
        for gone in ["x-api-key", "host", "content-length", "cookie"] {
            assert!(header_value(&chat, gone).is_none(), "{gone} 应被去掉");
        }
        for kept in ["content-type", "accept", "anthropic-beta"] {
            assert!(header_value(&chat, kept).is_some(), "{kept} 应保留");
        }
        assert!(
            header_value(&chat, "anthropic-version").is_none(),
            "Chat Completions 请求不加 anthropic-version"
        );

        let messages = Value::Array(auth_headers(&client, "sk-up", MESSAGES_PATH));
        assert_eq!(
            header_value(&messages, "anthropic-version").as_deref(),
            Some(ANTHROPIC_VERSION),
            "缺省补上"
        );
        let versioned = json!([header("anthropic-version", "2023-01-01")]);
        let messages = Value::Array(auth_headers(&versioned, "sk-up", MESSAGES_PATH));
        assert_eq!(
            header_value(&messages, "anthropic-version").as_deref(),
            Some("2023-01-01"),
            "客户端带了就原样用"
        );
    }

    #[test]
    fn key_outcomes_follow_the_zenmux_error_table() {
        assert_eq!(
            key_outcome(429, Some("rate_limit"), Some(7_000)),
            ("rate-limited", Some(7_000))
        );
        assert_eq!(
            key_outcome(429, Some("rate_limit"), None),
            ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
        );
        assert_eq!(
            key_outcome(402, Some("quote_exceeded"), None),
            ("rate-limited", None),
            "订阅额度用完：Key 没坏，交给宿主退避"
        );
        assert_eq!(
            key_outcome(402, Some("reject_no_credit"), None).0,
            "rate-limited"
        );
        assert_eq!(
            key_outcome(403, Some("access_denied"), None),
            ("unauthorized", None)
        );
        assert_eq!(
            key_outcome(403, Some("safety_check_failed"), None),
            ("ok", None),
            "内容被安全策略拦截不是 Key 的问题"
        );
        assert_eq!(
            key_outcome(403, None, None),
            ("ok", None),
            "看不出错误类型时不惩罚 Key"
        );
        assert_eq!(key_outcome(401, None, None), ("unauthorized", None));
        assert_eq!(
            key_outcome(404, Some("model_not_available"), None),
            ("ok", None)
        );
        assert_eq!(
            key_outcome(422, Some("provider_unprocessable_entity_error"), None),
            ("ok", None)
        );
        assert_eq!(
            key_outcome(500, Some("provider_error"), None),
            ("transient-error", None)
        );
        assert_eq!(key_outcome(524, None, None), ("transient-error", None));
        assert_eq!(key_outcome(200, None, None), ("ok", None));
    }

    #[test]
    fn error_type_is_read_from_the_zenmux_error_envelope() {
        assert_eq!(
            error_type(br#"{"error":{"code":"403","type":"safety_check_failed","message":"x"}}"#)
                .as_deref(),
            Some("safety_check_failed")
        );
        assert_eq!(error_type(b"<html>"), None);
        assert_eq!(error_type(br#"{"error":{"type":42}}"#), None);
        assert_eq!(
            error_type(br#"{"success":false,"message":"API key not provided"}"#),
            None
        );
    }

    #[test]
    fn chat_models_keep_only_text_output_models() {
        let body = json!({"object": "list", "data": [
            {"id": "anthropic/claude-sonnet-4.5", "output_modalities": ["text"]},
            {"id": "alibaba/happywan", "output_modalities": ["video"]},
            {"id": "openai/text-embedding-3-large", "output_modalities": ["embeddings"]},
            {"id": "openai/gpt-4o-audio-preview", "output_modalities": ["text", "audio"]},
            {"id": "no-modalities"}
        ]});
        let models = chat_models(&body);
        let ids: Vec<&str> = models
            .iter()
            .map(|m| m["id"].as_str().expect("id"))
            .collect();
        assert_eq!(
            ids,
            ["anthropic/claude-sonnet-4.5", "openai/gpt-4o-audio-preview"]
        );
        assert!(chat_models(&json!({})).is_empty());
        assert!(chat_models(&json!({"data": "oops"})).is_empty());
    }

    #[test]
    fn quota_views_normalize_management_responses() {
        // 官方文档的示例响应
        let data = json!({
            "plan": {"tier": "ultra", "amount_usd": 200, "interval": "month", "expires_at": "2026-04-12T08:26:56.000Z"},
            "currency": "usd",
            "base_usd_per_flow": 0.03283,
            "effective_usd_per_flow": 0.03283,
            "account_status": "healthy",
            "quota_5_hour": {
                "usage_percentage": 0.0715, "resets_at": "2026-03-24T08:35:09.000Z", "remaining_resets": 1,
                "max_flows": 800, "used_flows": 57.2, "remaining_flows": 742.8,
                "used_value_usd": 1.88, "max_value_usd": 26.27
            },
            "quota_7_day": {
                "usage_percentage": 0.0673, "resets_at": "2026-03-26T02:15:05.000Z",
                "max_flows": 6182, "used_flows": 416.11, "remaining_flows": 5765.89,
                "used_value_usd": 13.66, "max_value_usd": 202.99
            },
            "quota_monthly": {"max_flows": 34560, "max_value_usd": 1134.33}
        });
        let builder = quota_view(&BUILDER, &data).expect("builder");
        assert_eq!(builder["plan"], "zenmux-builder");
        assert_eq!(builder["label"], "ZenMux Builder Plan");
        assert_eq!(builder["tier"], "ultra");
        assert_eq!(builder["unit"], "Flows");
        assert_eq!(builder["account_status"], "healthy");
        assert_eq!(builder["expires_at"], "2026-04-12T08:26:56.000Z");
        assert_eq!(
            builder["windows"],
            json!([
                {"name": "5 小时", "used": 57.2, "limit": 800, "resets_at": "2026-03-24T08:35:09.000Z", "remaining_resets": 1},
                {"name": "7 天", "used": 416.11, "limit": 6182, "resets_at": "2026-03-26T02:15:05.000Z"},
                {"name": "本月", "used": null, "limit": 34560.0, "resets_at": null}
            ])
        );

        let err = quota_view(&BUILDER, &json!({"plan": {"tier": "pro"}})).expect_err("缺窗口");
        assert_eq!(err.code, "internal");
        assert!(quota_view(&BUILDER, &Value::Null).is_err());

        let payg = quota_view(
            &PAYG,
            &json!({"currency": "usd", "total_credits": 482.74, "top_up_credits": 35.0, "bonus_credits": 447.74}),
        )
        .expect("payg");
        assert_eq!(
            payg,
            json!({
                "plan": "zenmux-payg", "label": "ZenMux Pay As You Go", "currency": "usd",
                "balance": 482.74, "top_up": 35.0, "bonus": 447.74, "windows": []
            })
        );
        assert!(quota_view(&PAYG, &json!({"currency": "usd"})).is_err());
        assert!(quota_view(&PAYG, &json!({"total_credits": -1})).is_err());
    }

    #[test]
    fn describe_renders_a_valid_form_settings_page() {
        let page = describe();
        let layout: PageLayout = serde_json::from_value(page["layout"].clone()).expect("layout");
        validate_layout(&layout).expect("layout 合法");
        let nodes: Vec<DeclNode> = serde_json::from_value(page["nodes"].clone()).expect("nodes");
        assert!(nodes.iter().map(DeclNode::node_count).sum::<usize>() <= MAX_NODES);
        for node in &nodes {
            validate_tree(node).expect("节点树合法");
            // 表格每行的列数必须与表头一致：`validate_tree` 只管形状，行列对齐留给渲染层
            if let DeclNode::Section { children, .. } = node {
                for child in children {
                    if let DeclNode::Table { columns, rows } = child {
                        assert!(!rows.is_empty(), "{node:?}：空表格");
                        for row in rows {
                            assert_eq!(row.len(), columns.len(), "{row:?}");
                        }
                    }
                }
            }
        }
        let text = page.to_string();
        for expected in [
            "zenmux-builder",
            "zenmux-payg",
            "provider-zenmux/zenmux-management",
            CHAT_URL,
            MESSAGES_URL,
        ] {
            assert!(text.contains(expected), "设置页应提到 {expected}");
        }
    }
}
