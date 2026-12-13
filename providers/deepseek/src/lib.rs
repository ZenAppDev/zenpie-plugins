//! `provider-deepseek`：DeepSeek 模型供应商（`provider` 多例槽位）。
//!
//! 支持 OpenAI Chat Completions / Responses 与 Anthropic Messages / `count_tokens` 零拷贝句柄直通、
//! 模型目录拉取以及 `/user/balance` 余额查询。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    check_non_blank_key, format_money, header, parse_json_f64, without_headers,
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "deepseek";
/// DeepSeek OpenAI 兼容根地址。
pub const API_BASE: &str = "https://api.deepseek.com";
/// OpenAI Chat Completions 上游地址。
pub const CHAT_URL: &str = "https://api.deepseek.com/v1/chat/completions";
/// OpenAI Responses 上游地址。
pub const RESPONSES_URL: &str = "https://api.deepseek.com/v1/responses";
/// Anthropic Messages 上游地址。
pub const MESSAGES_URL: &str = "https://api.deepseek.com/anthropic/v1/messages";
/// Anthropic Messages Token 计数上游地址。
pub const COUNT_TOKENS_URL: &str = "https://api.deepseek.com/anthropic/v1/messages/count_tokens";
/// 模型列表地址。
pub const MODELS_URL: &str = "https://api.deepseek.com/models";
/// 账户余额地址。
pub const BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
/// Anthropic 默认版本头。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// 支持协议列表。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 网关路径 → DeepSeek 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL),
        "/v1/responses" => Some(RESPONSES_URL),
        "/v1/messages" => Some(MESSAGES_URL),
        "/v1/messages/count_tokens" => Some(COUNT_TOKENS_URL),
        _ => None,
    }
}

/// 组装转发给 DeepSeek 的请求头（保留原生 `User-Agent`，剥离客户端凭据与逐跳头）。
pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if matches!(path, "/v1/messages" | "/v1/messages/count_tokens") {
        headers.push(header("x-api-key", api_key));
        if zenpie_plugins_kit::header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", ANTHROPIC_VERSION));
        }
    } else {
        headers.push(header("authorization", &format!("Bearer {api_key}")));
    }
    headers
}

/// 校验 API Key 非空且不含空白/控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "DeepSeek")
}

/// 解析 DeepSeek `/models` 响应并附加推理能力与原生联网搜索元数据。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        let is_reasoner = id.contains("reasoner") || id.contains("r1");
        out.push(json!({
            "id": id,
            "name": id,
            "protocols": PROTOCOLS,
            "supported_apis": ["chat.completions", "responses", "messages"],
            "capabilities": {
                "reasoning": is_reasoner,
                "tool_call": true,
            },
            "limit": {
                "context": 128_000,
                "output": if is_reasoner { 64_000 } else { 8_192 },
            },
            "web_search": {
                "protocols": ["anthropic", "openai_responses"],
                "with_function_tools": true,
                "quirks": ["deepseek_native_web_tools"],
            },
        }));
    }
    out
}

/// 解析 DeepSeek `/user/balance` 响应为 `ProviderQuotaSnapshot` 契约格式（正余额币种优先）。
pub fn parse_balance_quota(body: &Value) -> Result<Value, PluginError> {
    use zenpie_plugins_kit::quota::QuotaReply;

    let available = body
        .get("is_available")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut entries: Vec<(&str, f64, Option<f64>, Option<f64>)> = body
        .get("balance_infos")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|i| {
                    let currency = i
                        .get("currency")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("USD");
                    let total = parse_json_f64(i.get("total_balance")).unwrap_or(0.0);
                    let topped_up = parse_json_f64(i.get("topped_up_balance"));
                    let granted = parse_json_f64(i.get("granted_balance"));
                    (currency, total, topped_up, granted)
                })
                .collect()
        })
        .unwrap_or_default();
    entries.sort_by_key(|a| std::cmp::Reverse(a.1 > 0.0));

    let (currency, total, top_up, bonus) =
        entries.first().copied().unwrap_or(("USD", 0.0, None, None));
    let warning = (!available)
        .then(|| "DeepSeek 账户当前不可用，请前往 platform.deepseek.com 检查余额".to_string());
    Ok(QuotaReply::ok(PROVIDER_ID, "DeepSeek")
        .healthy(Some(available))
        .currency(Some(currency.to_string()))
        .balance(Some(total))
        .top_up(top_up)
        .bonus(bonus)
        .display(Some(format_money(total, currency)))
        .warning(warning)
        .into_value())
}

/// 声明式设置页（`zenpie-decl 1.1` `config_schema` / `actions` / `status`）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "DeepSeek 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "DeepSeek 地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/responses", "openai_responses", RESPONSES_URL],
                    ["/v1/messages", "anthropic", MESSAGES_URL],
                    ["/v1/messages/count_tokens", "anthropic", COUNT_TOKENS_URL]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "DeepSeek 密钥与选项",
            "description": "配置你的 DeepSeek API 密钥（将加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "DeepSeek API 密钥",
                    "description": "可在 platform.deepseek.com 创建 API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空则展示全部可用模型）。",
                    "group": "可选设置",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用已保存的 API 密钥请求 DeepSeek 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "DeepSeek 已就绪 · 支持 OpenAI、Responses 与 Anthropic 格式",
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": "api.deepseek.com", "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "OpenAI · Responses · Anthropic", "tone": "neutral", "mono": false },
                { "label": "密钥标识", "value": "provider-deepseek/deepseek", "tone": "neutral", "mono": true }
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
        "DeepSeek 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": "DeepSeek",
        "kind": PROVIDER_ID,
        "protocols": PROTOCOLS,
        "auth": ["api_key"],
        "quota_supported": true,
    }])))
}

fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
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
            let pool = pool_of(&args);
            let cfg = settings("default");
            let allowlist: Option<Vec<String>> =
                cfg.get("models").and_then(Value::as_array).map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                });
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
                        PluginError::new("unauthorized", format!("DeepSeek 返回 {status}"))
                    }
                    "rate-limited" => PluginError::quota_exhausted("DeepSeek 限流", retry),
                    _ => {
                        PluginError::internal(format!("获取 DeepSeek 模型列表失败：HTTP {status}"))
                    }
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("DeepSeek 模型列表不是合法 JSON"))?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                return Err(PluginError::invalid_input(format!(
                    "provider-deepseek 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let url = upstream_url(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-deepseek 不支持推理路径 `{gateway_path}`"
                ))
            })?;
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid(&pool)?;
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &key, gateway_path),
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
                        .label("DeepSeek")
                        .quota_pool(Some(pool))
                        .into_value());
                }
                Err(e) => return Err(e),
            };
            let (status, headers, body) = match http(
                "GET",
                BALANCE_URL,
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
                    "查询 DeepSeek 余额失败：HTTP {status}"
                )));
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("DeepSeek 余额响应不是合法 JSON"))?;
            parse_balance_quota(&v)
        })())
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
                    "message": format!("已连接到 DeepSeek（获取到 {count} 个可用模型）。"),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, models, quota, ui_invoke_action};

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
    fn routing_models_quota_and_ui_decl_validate() {
        assert_eq!(upstream_url("/v1/chat/completions"), Some(CHAT_URL));
        assert_eq!(upstream_url("/v1/responses"), Some(RESPONSES_URL));
        assert_eq!(upstream_url("/v1/messages"), Some(MESSAGES_URL));
        assert_eq!(
            upstream_url("/v1/messages/count_tokens"),
            Some(COUNT_TOKENS_URL)
        );
        assert_eq!(upstream_url("/v1/unknown"), None);

        let models = parse_models(
            &json!({"data": [{"id": "deepseek-chat"}, {"id": "deepseek-reasoner"}]}),
            None,
        );
        assert_eq!(models.len(), 2);
        assert_eq!(
            models[0]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        assert_eq!(
            models[0]["web_search"],
            json!({
                "protocols": ["anthropic", "openai_responses"],
                "with_function_tools": true,
                "quirks": ["deepseek_native_web_tools"],
            })
        );
        assert_eq!(models[1]["capabilities"]["reasoning"], true);

        let q = parse_balance_quota(&json!({
            "is_available": true,
            "balance_infos": [
                {"currency": "USD", "total_balance": "0.00", "granted_balance": "0.00", "topped_up_balance": "0.00"},
                {"currency": "CNY", "total_balance": "42.50", "granted_balance": "2.50", "topped_up_balance": "40.00"}
            ]
        }))
        .expect("quota");
        assert_eq!(q["currency"], "CNY");
        assert_eq!(q["balance"], 42.5);
        assert_eq!(q["top_up"], 40.0);
        assert_eq!(q["bonus"], 2.5);
        assert_eq!(q["display"], "¥42.50");
        assert_eq!(q["healthy"], true);

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
