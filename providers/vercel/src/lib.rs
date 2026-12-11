//! `provider-vercel`：Vercel AI Gateway 模型供应商插件（`provider` 多例槽位）。
//!
//! 支持 OpenAI Chat / Responses、Anthropic Messages、Embeddings 与 Decisions
//! （`/v1/systemone` → `/v1/decisions`）零拷贝直通、实时模型目录以及 `/v1/credits`
//! 账户余额与 `Token Pass` 附属配额窗口查询。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, SYSTEMONE_PATH, extract_model_protocols_and_apis, format_unix_secs_rfc3339,
    header, header_value, is_passthrough_protocol, without_headers,
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "vercel";
/// Vercel AI Gateway API 根地址。
pub const API_BASE: &str = "https://ai-gateway.vercel.sh/v1";
/// OpenAI Chat 上游地址。
pub const CHAT_URL: &str = "https://ai-gateway.vercel.sh/v1/chat/completions";
/// OpenAI Responses 上游地址。
pub const RESPONSES_URL: &str = "https://ai-gateway.vercel.sh/v1/responses";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://ai-gateway.vercel.sh/v1/embeddings";
/// Anthropic Messages 上游地址。
pub const MESSAGES_URL: &str = "https://ai-gateway.vercel.sh/v1/messages";
/// Decisions（`/v1/systemone`）上游地址。
pub const DECISIONS_URL: &str = "https://ai-gateway.vercel.sh/v1/decisions";
/// 模型目录地址。
pub const MODELS_URL: &str = "https://ai-gateway.vercel.sh/v1/models";
/// Credits 余额地址。
pub const CREDITS_URL: &str = "https://ai-gateway.vercel.sh/v1/credits";
/// Vercel AI Gateway 控制台地址。
pub const CONSOLE_URL: &str = "https://vercel.com/ai-gateway";
/// Anthropic 默认版本头。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 网关路径 → Vercel AI Gateway 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL),
        "/v1/responses" => Some(RESPONSES_URL),
        "/v1/messages" => Some(MESSAGES_URL),
        p if p == EMBEDDINGS_PATH => Some(EMBEDDINGS_URL),
        p if p == SYSTEMONE_PATH => Some(DECISIONS_URL),
        _ => None,
    }
}

/// 组装转发给 Vercel AI Gateway 的请求头（剥离客户端凭据与逐跳头，保留原生 `User-Agent`）。
pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path == "/v1/messages" {
        headers.push(header("x-api-key", api_key));
        if header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", ANTHROPIC_VERSION));
        }
    } else {
        headers.push(header("authorization", &format!("Bearer {api_key}")));
    }
    headers
}

/// 校验 API Key 非空且不含空白或控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || key.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(PluginError::new(
            "unauthorized",
            "Vercel AI Gateway API Key 格式无效（不能为空或包含空白字符）",
        ));
    }
    Ok(key.to_string())
}

/// 解析模型白名单设置。
pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    let arr = settings_val.get("models").and_then(Value::as_array)?;
    let list: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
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

fn has_tag(obj: &serde_json::Map<String, Value>, target: &str) -> bool {
    obj.get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|t| t.eq_ignore_ascii_case(target))
        })
}

/// 解析 Vercel AI Gateway `/v1/models` 目录为 ZenPie 模型清单。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in data {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        let (mut protocols, supported_apis) = extract_model_protocols_and_apis(id, obj);
        let pure_passthrough =
            !protocols.is_empty() && protocols.iter().all(|p| is_passthrough_protocol(p));
        if pure_passthrough {
            let mut entry = json!({
                "id": id,
                "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
                "protocols": protocols,
            });
            if !supported_apis.is_empty() {
                entry["supported_apis"] = json!(supported_apis);
            }
            out.push(entry);
            continue;
        }
        if protocols.is_empty() {
            protocols = PROTOCOLS.iter().map(|p| (*p).to_string()).collect();
        }
        let supports_images = has_tag(obj, "vision");
        let reasoning = has_tag(obj, "reasoning");
        let mut entry = json!({
            "id": id,
            "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
            "protocols": protocols,
            "capabilities": {
                "supports_images": supports_images,
                "reasoning": reasoning,
                "tool_call": true,
            },
        });
        if !supported_apis.is_empty() {
            entry["supported_apis"] = json!(supported_apis);
        }
        let ctx = obj
            .get("context_window")
            .or_else(|| obj.get("context_length"))
            .and_then(Value::as_u64);
        if let Some(c) = ctx {
            let max_out = obj
                .get("max_tokens")
                .or_else(|| obj.get("max_output_tokens"))
                .and_then(Value::as_u64);
            entry["limit"] = json!({
                "context": c,
                "output": max_out.unwrap_or(16_384),
            });
        }
        if let Some(pricing) = obj.get("pricing")
            && let (Some(inp), Some(outp)) = (
                parse_per_1m(pricing.get("input").or_else(|| pricing.get("prompt"))),
                parse_per_1m(pricing.get("output").or_else(|| pricing.get("completion"))),
            )
        {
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

fn parse_finite_number(v: Option<&Value>) -> Option<f64> {
    let n = match v? {
        Value::Number(num) => num.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

fn parse_timestamp(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => {
            let raw = n.as_i64()?;
            let secs = if raw > 1_000_000_000_000 {
                raw / 1000
            } else {
                raw
            };
            Some(format_unix_secs_rfc3339(secs))
        }
        _ => None,
    }
}

fn format_usd(amount: f64) -> String {
    let abs = amount.abs();
    let prefix = if amount < 0.0 { "-$" } else { "$" };
    if abs > 0.0 && (abs * 100.0).fract().abs() > 1e-6 {
        format!("{prefix}{abs:.4}")
    } else {
        format!("{prefix}{abs:.2}")
    }
}

/// 解析 Vercel AI Gateway `/v1/credits` 响应为归一化 `ProviderQuotaSnapshot`（纯函数）。
pub fn parse_credits_quota(body: &Value) -> Result<Value, PluginError> {
    let data = body.get("data").filter(|d| d.is_object()).unwrap_or(body);
    let balance = parse_finite_number(data.get("balance"));
    let token_pass = data.get("token_pass").and_then(Value::as_object);
    if balance.is_none() && token_pass.is_none() {
        return Err(PluginError::internal(
            "Vercel AI Gateway Credits 响应缺少 balance 字段",
        ));
    }

    let mut windows = Vec::new();
    if let Some(tp) = token_pass {
        let remaining = parse_finite_number(tp.get("remaining"));
        let limit = parse_finite_number(tp.get("limit").or_else(|| tp.get("total")));
        let used = parse_finite_number(tp.get("used")).or_else(|| match (limit, remaining) {
            (Some(l), Some(r)) => Some((l - r).max(0.0)),
            _ => None,
        });
        let usage_percent = match (used, limit) {
            (Some(u), Some(l)) if l > 0.0 => Some(((u / l) * 10_000.0).round() / 100.0),
            _ => None,
        };
        let resets_at = parse_timestamp(tp.get("resets_at"));
        let unit = tp
            .get("unit")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut win = json!({
            "name": "Token Pass",
            "used": used,
            "limit": limit,
            "usage_percent": usage_percent,
            "resets_at": resets_at,
            "aside": true,
        });
        if let Some(u) = unit {
            win["unit"] = json!(u);
        }
        if let Some(r) = remaining {
            win["remaining"] = json!(r);
        }
        windows.push(win);
    }

    let display = balance.map(format_usd);
    let healthy = balance.is_none_or(|b| b >= 0.0);
    let mut out = json!({
        "plan": PROVIDER_ID,
        "label": "Vercel AI Gateway",
        "currency": "USD",
        "balance": balance,
        "display": display,
        "healthy": healthy,
        "windows": windows,
    });
    if !healthy {
        out["warning"] = json!(format!(
            "Vercel AI Gateway 账户余额已透支，请前往控制台充值：{CONSOLE_URL}"
        ));
    }
    Ok(out)
}

/// 声明式设置页（`zenpie-decl 1.1`）。
pub fn describe(settings_val: &Value) -> Value {
    let allowlist_count = parse_allowlist(settings_val).map_or(0, |l| l.len());
    let filter_summary = if allowlist_count == 0 {
        "全部模型".to_string()
    } else {
        format!("白名单 {allowlist_count} 个")
    };
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Vercel AI Gateway 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "Vercel 上游地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/responses", "openai_responses", RESPONSES_URL],
                    ["/v1/messages", "anthropic", MESSAGES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL],
                    [SYSTEMONE_PATH, "systemone", DECISIONS_URL]
                ]},
                {"type": "form", "children": [
                    {"type": "link", "label": "Vercel AI Gateway 控制台", "url": CONSOLE_URL}
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Vercel AI Gateway 密钥与选项",
            "description": "配置你的 Vercel AI Gateway API 密钥（将加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Vercel AI Gateway 密钥",
                    "description": "在 Vercel AI Gateway 控制台创建的 vck_... API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "vck_..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（如 openai/gpt-5，留空则展示全部可用模型）。",
                    "group": "模型筛选",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用已保存的 API 密钥请求 Vercel AI Gateway 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Vercel AI Gateway 已就绪 · {filter_summary}"),
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": "ai-gateway.vercel.sh", "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "OpenAI · Responses · Anthropic · Embeddings · Decisions", "tone": "neutral", "mono": false },
                { "label": "密钥标识", "value": "provider-vercel/vercel", "tone": "neutral", "mono": true }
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
        "Vercel AI Gateway 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": "Vercel AI Gateway",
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
            let allowlist = parse_allowlist(&settings("default"));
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
                        PluginError::new("unauthorized", format!("Vercel AI Gateway 返回 {status}"))
                    }
                    "rate-limited" => PluginError::quota_exhausted("Vercel AI Gateway 限流", retry),
                    _ => PluginError::internal(format!(
                        "获取 Vercel AI Gateway 模型列表失败：HTTP {status}"
                    )),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("Vercel AI Gateway 模型列表不是合法 JSON"))?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                return Err(PluginError::invalid_input(format!(
                    "provider-vercel 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let url = upstream_url(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-vercel 不支持推理路径 `{gateway_path}`"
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
                return Err(match outcome {
                    "unauthorized" => PluginError::new(
                        "unauthorized",
                        format!("Vercel AI Gateway 密钥无效（HTTP {status}）"),
                    ),
                    "rate-limited" => {
                        PluginError::quota_exhausted("Vercel AI Gateway 余额查询限流", retry)
                    }
                    _ => PluginError::internal(format!(
                        "查询 Vercel AI Gateway Credits 失败：HTTP {status}"
                    )),
                });
            }
            let v: Value = serde_json::from_slice(&body).map_err(|_| {
                PluginError::internal("Vercel AI Gateway Credits 响应不是合法 JSON")
            })?;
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
                    "message": format!("已连接到 Vercel AI Gateway（获取到 {count} 个可用模型）。"),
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
    fn routing_models_credits_and_ui_decl_validate() {
        assert_eq!(upstream_url("/v1/chat/completions"), Some(CHAT_URL));
        assert_eq!(upstream_url("/v1/responses"), Some(RESPONSES_URL));
        assert_eq!(upstream_url("/v1/messages"), Some(MESSAGES_URL));
        assert_eq!(upstream_url(EMBEDDINGS_PATH), Some(EMBEDDINGS_URL));
        assert_eq!(upstream_url(SYSTEMONE_PATH), Some(DECISIONS_URL));
        assert_eq!(upstream_url("/v1/rerank"), None);

        let catalog = parse_models(
            &json!({
                "data": [
                    {
                        "id": "anthropic/claude-sonnet-4",
                        "context_window": 200_000,
                        "max_tokens": 16_384,
                        "tags": ["vision", "reasoning"],
                        "pricing": { "input": "0.000003", "output": "0.000015" }
                    },
                    {
                        "id": "openai/text-embedding-3-small",
                        "supported_apis": ["embeddings"]
                    }
                ]
            }),
            None,
        );
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0]["capabilities"]["supports_images"], true);
        assert_eq!(catalog[0]["cost"]["input"], 3.0);
        assert_eq!(catalog[1]["protocols"], json!(["embeddings"]));

        let q = parse_credits_quota(&json!({
            "balance": "14.50",
            "total_used": "5.50",
            "token_pass": {
                "remaining": 4.25,
                "limit": 10.0,
                "resets_at": "2026-12-31T00:00:00Z"
            }
        }))
        .expect("credits");
        assert_eq!(q["currency"], "USD");
        assert_eq!(q["balance"], 14.5);
        assert_eq!(q["display"], "$14.50");
        assert_eq!(q["windows"][0]["name"], "Token Pass");
        assert_eq!(q["windows"][0]["aside"], true);
        assert_eq!(q["windows"][0]["resets_at"], "2026-12-31T00:00:00Z");
        assert_eq!(q["windows"][0]["remaining"], 4.25);

        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
