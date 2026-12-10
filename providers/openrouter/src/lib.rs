//! `provider-openrouter`：OpenRouter 统一模型聚合供应商（`provider` 多例槽位）。
//!
//! 支持 OpenAI Chat / Responses、Anthropic Messages 与 Embeddings 零拷贝直通、实时模型目录（含单价与模态元数据）以及 `/api/v1/credits` 额度查询。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, extract_model_protocols_and_apis, header, header_value, without_headers,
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
/// 模型目录地址。
pub const MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
/// Credits 余额地址。
pub const CREDITS_URL: &str = "https://openrouter.ai/api/v1/credits";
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
    let key = secret.trim();
    if key.is_empty() || key.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(PluginError::new(
            "unauthorized",
            "OpenRouter API Key 格式无效（不能为空或包含空白字符）",
        ));
    }
    Ok(key.to_string())
}

fn parse_per_1m(v: Option<&Value>) -> Option<f64> {
    let per_token = match v? {
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    if !per_token.is_finite() || per_token < 0.0 {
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

/// 解析 OpenRouter `/api/v1/credits` 响应。
pub fn parse_credits_quota(body: &Value) -> Result<Value, PluginError> {
    let data = body.get("data").unwrap_or(body);
    let total = data
        .get("total_credits")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let used = data
        .get("total_usage")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let remaining = (total - used).max(0.0);
    Ok(json!({
        "kind": "balance",
        "plan": "OpenRouter Credits",
        "available": remaining > 0.0 || total == 0.0,
        "balance": {
            "currency": "USD",
            "total": total,
            "used": used,
            "remaining": remaining,
        },
        "summary": format!("USD {remaining:.2} remaining (used {used:.2} / {total:.2})"),
    }))
}

/// 声明式设置页（`zenpie-decl 1.1` `config_schema` / `actions` / `status`）。
pub fn describe(settings_val: &Value) -> Value {
    let cfg = Settings::from_json(settings_val);
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "OpenRouter 上游端点", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "OpenRouter 上游"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/responses", "openai_responses", RESPONSES_URL],
                    ["/v1/messages", "anthropic", MESSAGES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "OpenRouter Settings & Credentials",
            "description": "Access hundreds of models via one encrypted OpenRouter API Key.",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "OpenRouter API Key",
                    "description": "API Key (`sk-or-v1-...`) stored encrypted in KeyPool `provider-openrouter/openrouter`.",
                    "group": "Credentials",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-or-v1-..."
                },
                {
                    "key": "free_only",
                    "label": "Only Expose `:free` Models",
                    "description": "Filter catalog to zero-cost `:free` OpenRouter models.",
                    "group": "Catalog",
                    "kind": { "type": "bool" },
                    "default": false
                },
                {
                    "key": "models",
                    "label": "Model Allowlist",
                    "description": "Optional list of OpenRouter model IDs (e.g. `anthropic/claude-sonnet-4`).",
                    "group": "Catalog",
                    "kind": { "type": "string_list" },
                    "advanced": true
                },
                {
                    "key": "app_name",
                    "label": "App Title (`X-Title`)",
                    "group": "Attribution",
                    "kind": { "type": "text" },
                    "default": "ZenPie",
                    "advanced": true
                },
                {
                    "key": "site_url",
                    "label": "Site URL (`HTTP-Referer`)",
                    "group": "Attribution",
                    "kind": { "type": "text" },
                    "placeholder": "https://github.com/ZenAppDev/zenpie",
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Query OpenRouter `/api/v1/models` with your configured KeyPool.",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("OpenRouter ready · {} filter", if cfg.free_only { ":free only" } else { "full catalog" }),
            "tone": "ok",
            "items": [
                { "label": "Upstream Host", "value": "openrouter.ai", "tone": "ok", "mono": true },
                { "label": "Protocols", "value": "openai · responses · anthropic · embeddings", "tone": "neutral", "mono": true },
                { "label": "App Attribution", "value": cfg.app_name, "tone": "neutral", "mono": true }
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
        "provider-openrouter 使用 API Key，经 KeyPool 管理凭据",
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
        wasm::{acquire_key, bearer_json_headers, http, report_send_failure, settings},
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        let pool = str_of(&args["cred"], "pool");
        if pool.is_empty() {
            PROVIDER_ID.to_string()
        } else {
            pool.to_string()
        }
    }

    fn acquire_valid(pool: &str) -> Result<(String, String), PluginError> {
        let (key_id, secret) = acquire_key(pool)?;
        match check_key(&secret) {
            Ok(key) => Ok((key_id, key)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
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
        result((|| {
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid(&pool)?;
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
            parse_credits_quota(&v)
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
                    "message": format!("Connected to OpenRouter ({count} models available)."),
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
                    }
                ]
            }),
            &cfg,
        );
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0]["capabilities"]["supports_images"], true);
        assert_eq!(catalog[0]["cost"]["input"], 3.0);
        assert_eq!(catalog[0]["cost"]["output"], 15.0);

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
