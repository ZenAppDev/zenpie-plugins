//! `provider-openrouter`：OpenRouter 统一模型聚合供应商（`provider` 多例槽位）。
//!
//! 支持 OpenAI Chat / Responses、Anthropic Messages、Embeddings 与 SystemOne 零拷贝直通、
//! 实时模型目录（含单价、模态与联网搜索元数据）以及 `/api/v1/credits` + `/api/v1/key` 额度查询。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, SYSTEMONE_PATH, check_non_blank_key, extract_model_protocols_and_apis,
    format_money, header, header_value, is_passthrough_protocol, parse_json_f64,
    parse_utc_datetime_to_rfc3339, without_headers,
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "openrouter";
/// OpenRouter API 根地址。
pub const API_BASE: &str = "https://openrouter.ai/api/v1";
/// OpenAI Chat 上游地址。
pub const CHAT_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
/// OpenAI Responses 上游地址。
pub const RESPONSES_URL: &str = "https://openrouter.ai/api/v1/responses";
/// Anthropic Messages 上游地址。
pub const MESSAGES_URL: &str = "https://openrouter.ai/api/v1/messages";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://openrouter.ai/api/v1/embeddings";
/// SystemOne 上游地址。
pub const SYSTEMONE_URL: &str = "https://openrouter.ai/api/v1/systemone";
/// 模型目录地址。
pub const MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
/// Credits 余额地址。
pub const CREDITS_URL: &str = "https://openrouter.ai/api/v1/credits";
/// 密钥信息与免费模型限额地址。
pub const KEY_URL: &str = "https://openrouter.ai/api/v1/key";
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 插件设置（模块 `default`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub app_name: String,
    pub site_url: Option<String>,
    pub free_only: bool,
    pub allowlist: Option<Vec<String>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            app_name: "ZenPie".into(),
            site_url: None,
            free_only: false,
            allowlist: None,
        }
    }
}

impl Settings {
    /// 从模块设置 JSON 解析。
    pub fn from_json(v: &Value) -> Self {
        let mut out = Self::default();
        if let Some(name) = v.get("app_name").and_then(Value::as_str) {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                out.app_name = trimmed.to_string();
            }
        }
        if let Some(url) = v.get("site_url").and_then(Value::as_str) {
            let trimmed = url.trim();
            if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                out.site_url = Some(trimmed.to_string());
            }
        }
        if let Some(f) = v.get("free_only").and_then(Value::as_bool) {
            out.free_only = f;
        }
        if let Some(arr) = v.get("models").and_then(Value::as_array) {
            let list: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !list.is_empty() {
                out.allowlist = Some(list);
            }
        }
        out
    }
}

/// 网关路径 → OpenRouter 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL),
        "/v1/responses" => Some(RESPONSES_URL),
        "/v1/messages" => Some(MESSAGES_URL),
        p if p == EMBEDDINGS_PATH => Some(EMBEDDINGS_URL),
        p if p == SYSTEMONE_PATH => Some(SYSTEMONE_URL),
        _ => None,
    }
}

/// 组装转发给 OpenRouter 的请求头（含可选归因头 `X-Title` / `HTTP-Referer`）。
pub fn auth_headers(
    client_headers: &Value,
    api_key: &str,
    gateway_path: &str,
    cfg: &Settings,
) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path == "/v1/messages" {
        headers.push(header("x-api-key", api_key));
        if header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", "2023-06-01"));
        }
    } else {
        headers.push(header("authorization", &format!("Bearer {api_key}")));
    }
    if header_value(client_headers, "x-title").is_none() && !cfg.app_name.is_empty() {
        headers.push(header("x-title", &cfg.app_name));
    }
    if header_value(client_headers, "http-referer").is_none()
        && let Some(site) = &cfg.site_url
    {
        headers.push(header("http-referer", site));
    }
    headers
}

/// 校验 API Key 非空且无空白/控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "OpenRouter")
}

fn parse_per_1m(v: Option<&Value>) -> Option<f64> {
    let per_token = parse_json_f64(v)?;
    if per_token < 0.0 {
        return None;
    }
    Some((per_token * 1_000_000.0 * 10_000.0).round() / 10_000.0)
}

/// 解析 OpenRouter `/api/v1/models` 目录为 ZenPie 模型清单。
pub fn parse_models(body: &Value, cfg: &Settings) -> Vec<Value> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in data {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_str) else {
            continue;
        };
        if cfg.free_only && !id.ends_with(":free") {
            continue;
        }
        if let Some(allow) = &cfg.allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        let (mut protocols, supported_apis) = extract_model_protocols_and_apis(id, obj);
        if protocols.is_empty() {
            protocols = PROTOCOLS.iter().map(|p| (*p).to_string()).collect();
        }
        let input_mods = obj
            .get("architecture")
            .and_then(|a| a.get("input_modalities"))
            .and_then(Value::as_array);
        let supports_images = input_mods.is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|m| m.eq_ignore_ascii_case("image"))
        });
        let pricing = obj.get("pricing");
        let input_price = parse_per_1m(pricing.and_then(|p| p.get("prompt")));
        let output_price = parse_per_1m(pricing.and_then(|p| p.get("completion")));
        let context_len = obj.get("context_length").and_then(Value::as_u64);
        let max_out = obj
            .get("top_provider")
            .and_then(|t| t.get("max_completion_tokens"))
            .and_then(Value::as_u64);

        let mut entry = json!({
            "id": id,
            "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
            "protocols": protocols,
            "capabilities": {
                "supports_images": supports_images,
                "tool_call": true,
            },
        });
        if !supported_apis.is_empty() {
            entry["supported_apis"] = json!(supported_apis);
        }
        if !protocols.iter().all(|p| is_passthrough_protocol(p)) {
            entry["web_search"] = json!({
                "protocols": ["openai_chat"],
                "with_function_tools": true,
                "quirks": ["openrouter_web_plugin"],
            });
        }
        if let Some(ctx) = context_len {
            entry["limit"] = json!({
                "context": ctx,
                "output": max_out.unwrap_or(16_384),
            });
        }
        if let (Some(inp), Some(outp)) = (input_price, output_price) {
            entry["cost"] = json!({
                "input": inp,
                "output": outp,
                "currency": "USD",
            });
        }
        out.push(entry);
    }
    out
}

/// 解析 OpenRouter `/api/v1/credits`（及可选 `/api/v1/key`）响应为 `ProviderQuotaSnapshot` 契约格式。
pub fn parse_credits_quota(body: &Value) -> Result<Value, PluginError> {
    parse_credits_quota_with_key(body, None)
}

/// 合并 OpenRouter `/api/v1/credits` 与可选 `/api/v1/key`（密钥限额与免费模型每日额度窗口）。
pub fn parse_credits_quota_with_key(
    credits_body: &Value,
    key_body: Option<&Value>,
) -> Result<Value, PluginError> {
    use zenpie_plugins_kit::quota::{QuotaReply, QuotaWindow};

    let data = credits_body.get("data").unwrap_or(credits_body);
    let total = parse_json_f64(data.get("total_credits")).unwrap_or(0.0);
    let used = parse_json_f64(data.get("total_usage")).unwrap_or(0.0);
    let remaining = total - used;
    let healthy = remaining > 0.0 || (total == 0.0 && remaining >= 0.0);

    let mut windows = Vec::new();
    let mut tier: Option<&str> = None;

    if let Some(key_data) = key_body
        .and_then(|k| k.get("data").or(Some(k)))
        .filter(|v| v.is_object())
    {
        if let Some(limit) = parse_json_f64(key_data.get("limit")).filter(|&l| l > 0.0) {
            let key_used = parse_json_f64(key_data.get("limit_remaining"))
                .map(|r| (limit - r).max(0.0))
                .or_else(|| parse_json_f64(key_data.get("usage")));
            let limit_reset = key_data
                .get("limit_reset")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let resets_at = limit_reset.and_then(parse_utc_datetime_to_rfc3339);
            let name = match limit_reset {
                Some(r) if r.eq_ignore_ascii_case("daily") => "密钥每日限额",
                Some(r) if r.eq_ignore_ascii_case("weekly") => "密钥每周限额",
                Some(r) if r.eq_ignore_ascii_case("monthly") => "密钥每月限额",
                _ => "密钥消费限额",
            };
            let usage_percent = key_used.map(|u| (u / limit * 100.0).clamp(0.0, 100.0));
            windows.push(
                QuotaWindow::new(name)
                    .used(key_used)
                    .limit(Some(limit))
                    .usage_percent(usage_percent)
                    .resets_at(resets_at)
                    .unit(Some("USD".into()))
                    .aside(false),
            );
        }

        let is_free_tier = key_data.get("is_free_tier").and_then(Value::as_bool);
        if let Some(free) = is_free_tier {
            tier = Some(if free { "Free Tier" } else { "Paid" });
        }
        let free_daily_limit =
            if is_free_tier == Some(true) || (is_free_tier.is_none() && total < 10.0) {
                50.0
            } else {
                1000.0
            };
        let free_used = parse_json_f64(key_data.get("free_requests_used"));
        let free_usage_percent =
            free_used.map(|u| (u / free_daily_limit * 100.0).clamp(0.0, 100.0));
        windows.push(
            QuotaWindow::new("免费模型每日额度")
                .used(free_used)
                .limit(Some(free_daily_limit))
                .usage_percent(free_usage_percent)
                .unit(Some("Requests".into()))
                .aside(true),
        );
    }

    let warning = (!healthy).then(|| "OpenRouter Credits 余额已用尽，请前往控制台充值".to_string());
    Ok(QuotaReply::ok(PROVIDER_ID, "OpenRouter")
        .tier(tier.map(str::to_string))
        .healthy(Some(healthy))
        .currency(Some("USD".into()))
        .balance(Some(remaining))
        .used(Some(used))
        .limit(Some(total))
        .remaining(Some(remaining))
        .top_up(Some(total))
        .display(Some(format_money(remaining, "USD")))
        .warning(warning)
        .windows(windows)
        .into_value())
}

/// 声明式设置页（`zenpie-decl 1.1` `config_schema` / `actions` / `status`）。
pub fn describe(settings_val: &Value) -> Value {
    let cfg = Settings::from_json(settings_val);
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "OpenRouter 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "OpenRouter 地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/responses", "openai_responses", RESPONSES_URL],
                    ["/v1/messages", "anthropic", MESSAGES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL],
                    [SYSTEMONE_PATH, "systemone", SYSTEMONE_URL]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "OpenRouter 密钥与设置",
            "description": "只需一把加密保存的 OpenRouter API 密钥，即可使用上百款主流模型。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "OpenRouter API 密钥",
                    "description": "粘贴 sk-or-v1-... 密钥，将加密保存在本机密钥库中。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-or-v1-..."
                },
                {
                    "key": "free_only",
                    "label": "仅显示免费模型（:free）",
                    "description": "开启后仅列出 OpenRouter 提供的零费用免费模型。",
                    "group": "模型筛选",
                    "kind": { "type": "bool" },
                    "default": false
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示指定的 OpenRouter 模型（如 anthropic/claude-sonnet-4）。",
                    "group": "模型筛选",
                    "kind": { "type": "string_list" },
                    "advanced": true
                },
                {
                    "key": "app_name",
                    "label": "应用标识（X-Title）",
                    "group": "来源标识",
                    "kind": { "type": "text" },
                    "default": "ZenPie",
                    "advanced": true
                },
                {
                    "key": "site_url",
                    "label": "站点地址（HTTP-Referer）",
                    "group": "来源标识",
                    "kind": { "type": "text" },
                    "placeholder": "https://zenappdev.com/",
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用已保存的 API 密钥请求 OpenRouter 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("OpenRouter 已就绪 · {}", if cfg.free_only { "仅免费模型" } else { "全部模型" }),
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": "openrouter.ai", "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "OpenAI · Responses · Anthropic · Embeddings · SystemOne", "tone": "neutral", "mono": false },
                { "label": "应用标识", "value": cfg.app_name, "tone": "neutral", "mono": true }
            ],
            "notices": []
        }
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
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "OpenRouter 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": "OpenRouter",
        "kind": PROVIDER_ID,
        "protocols": PROTOCOLS,
        "auth": ["api_key"],
        "quota_supported": true,
    }])))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        key_outcome, retry_after_ms, str_of,
        wasm::{
            acquire_valid_key, bearer_json_headers, http, pool_of as kit_pool_of,
            report_send_failure, settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        kit_pool_of(args, PROVIDER_ID)
    }

    fn acquire_valid(pool: &str) -> Result<(String, String), PluginError> {
        acquire_valid_key(pool, check_key)
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let cfg = Settings::from_json(&settings("default"));
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid(&pool)?;
            let (status, headers, body) = match http(
                "GET",
                MODELS_URL,
                bearer_json_headers(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(match outcome {
                    "unauthorized" => {
                        PluginError::new("unauthorized", format!("OpenRouter 返回 {status}"))
                    }
                    "rate-limited" => PluginError::quota_exhausted("OpenRouter 限流", retry),
                    _ => PluginError::internal(format!(
                        "获取 OpenRouter 模型列表失败：HTTP {status}"
                    )),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("OpenRouter 模型列表不是合法 JSON"))?;
            Ok(Value::Array(parse_models(&v, &cfg)))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let cfg = Settings::from_json(&settings("default"));
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                return Err(PluginError::invalid_input(format!(
                    "provider-openrouter 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let url = upstream_url(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-openrouter 不支持推理路径 `{gateway_path}`"
                ))
            })?;
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid(&pool)?;
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &key, gateway_path, &cfg),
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
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);
            Ok(resp)
        })())
    }

    pub fn quota(args: Value) -> Option<Value> {
        use zenpie_plugins_kit::quota::QuotaReply;
        use zenpie_plugins_kit::wasm::is_unconfigured_error;

        result((|| {
            let pool = pool_of(&args);
            let (key_id, key) = match acquire_valid(&pool) {
                Ok(pair) => pair,
                Err(e) if is_unconfigured_error(&e) => {
                    return Ok(QuotaReply::unconfigured(e.message)
                        .plan(PROVIDER_ID)
                        .label("OpenRouter")
                        .quota_pool(Some(pool))
                        .into_value());
                }
                Err(e) => return Err(e),
            };
            let (status, headers, body) = match http(
                "GET",
                CREDITS_URL,
                bearer_json_headers(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(PluginError::internal(format!(
                    "查询 OpenRouter Credits 失败：HTTP {status}"
                )));
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("OpenRouter Credits 响应不是合法 JSON"))?;
            let key_info = http(
                "GET",
                KEY_URL,
                bearer_json_headers(&key),
                None,
                METADATA_TIMEOUT_MS,
            )
            .ok()
            .filter(|(st, _, _)| *st < 400)
            .and_then(|(_, _, raw)| serde_json::from_slice::<Value>(&raw).ok());
            parse_credits_quota_with_key(&v, key_info.as_ref())
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return api_key_only(args);
        }
        let Some(reply) = models(json!({ "provider-id": PROVIDER_ID, "cred": {} })) else {
            return result(Err(PluginError::internal("测试连接未返回结果")));
        };
        match zenpie_plugin::unwrap_result(reply) {
            Ok(list) => {
                let count = list.as_array().map_or(0, Vec::len);
                result(Ok(json!({
                    "ok": true,
                    "provider_id": PROVIDER_ID,
                    "models_count": count,
                    "message": format!("已连接到 OpenRouter（获取到 {count} 个可用模型）。"),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, models, quota, ui_describe, ui_invoke_action};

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
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };

    #[test]
    fn openrouter_catalog_pricing_and_ui_decl_validate() {
        assert_eq!(upstream_url("/v1/systemone"), Some(SYSTEMONE_URL));

        let cfg = Settings::from_json(&json!({"free_only": false, "app_name": "ZenPieTest"}));
        let catalog = parse_models(
            &json!({
                "data": [
                    {
                        "id": "anthropic/claude-sonnet-4",
                        "name": "Claude Sonnet 4",
                        "context_length": 200_000,
                        "architecture": { "input_modalities": ["text", "image"] },
                        "pricing": { "prompt": "0.000003", "completion": "0.000015" }
                    },
                    {
                        "id": "meta-llama/llama-3.3-70b:free",
                        "name": "Llama 3.3 70B Free",
                        "context_length": 131_072
                    },
                    {
                        "id": "openai/text-embedding-3-small",
                        "name": "Text Embedding 3 Small"
                    }
                ]
            }),
            &cfg,
        );
        assert_eq!(catalog.len(), 3);
        assert_eq!(catalog[0]["capabilities"]["supports_images"], true);
        assert_eq!(catalog[0]["cost"]["input"], 3.0);
        assert_eq!(catalog[0]["cost"]["output"], 15.0);
        assert_eq!(
            catalog[0]["web_search"],
            json!({
                "protocols": ["openai_chat"],
                "with_function_tools": true,
                "quirks": ["openrouter_web_plugin"],
            })
        );
        assert_eq!(catalog[2]["protocols"], json!(["embeddings"]));
        assert!(catalog[2].get("web_search").is_none());

        let q = parse_credits_quota_with_key(
            &json!({"data": {"total_credits": 25.0, "total_usage": 4.25}}),
            Some(&json!({
                "data": {
                    "limit": 10.0,
                    "limit_remaining": 7.5,
                    "limit_reset": "daily",
                    "is_free_tier": false
                }
            })),
        )
        .expect("quota");
        assert_eq!(q["balance"], 20.75);
        assert_eq!(q["currency"], "USD");
        assert_eq!(q["top_up"], 25.0);
        assert_eq!(q["display"], "$20.75");
        assert_eq!(q["healthy"], true);
        assert_eq!(q["windows"][0]["limit"], 10.0);
        assert_eq!(q["windows"][0]["used"], 2.5);
        assert_eq!(q["windows"][1]["limit"], 1000.0);
        assert_eq!(q["windows"][1]["aside"], true);

        let free_cfg = Settings::from_json(&json!({"free_only": true}));
        let free_only = parse_models(
            &json!({
                "data": [
                    {"id": "anthropic/claude-sonnet-4"},
                    {"id": "meta-llama/llama-3.3-70b:free"}
                ]
            }),
            &free_cfg,
        );
        assert_eq!(free_only.len(), 1);
        assert_eq!(free_only[0]["id"], "meta-llama/llama-3.3-70b:free");

        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
