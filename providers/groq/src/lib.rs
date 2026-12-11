//! `provider-groq`：Groq 模型供应商插件（`provider` 多例槽位）。
//!
//! 支持 OpenAI Chat Completions 与 Responses 零拷贝句柄直通及实时模型目录拉取。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, without_headers};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "groq";
/// Groq OpenAI 兼容 API 根地址。
pub const API_BASE: &str = "https://api.groq.com/openai/v1";
/// OpenAI Chat 上游地址。
pub const CHAT_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
/// OpenAI Responses 上游地址。
pub const RESPONSES_URL: &str = "https://api.groq.com/openai/v1/responses";
/// 模型目录地址。
pub const MODELS_URL: &str = "https://api.groq.com/openai/v1/models";
/// Groq 控制台地址。
pub const CONSOLE_URL: &str = "https://console.groq.com";
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "openai_responses"];

/// 网关路径 → Groq 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL),
        "/v1/responses" => Some(RESPONSES_URL),
        _ => None,
    }
}

/// 组装转发给 Groq 的请求头（剥离客户端凭据与逐跳头，保留原生 `User-Agent`）。
pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("authorization", &format!("Bearer {api_key}")));
    headers
}

/// 校验 API Key 非空且不含空白或控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || key.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(PluginError::new(
            "unauthorized",
            "Groq API Key 格式无效（不能为空或包含空白字符）",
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

fn is_audio_or_tts_model(id: &str) -> bool {
    let lower = id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    bare.starts_with("whisper")
        || bare.contains("whisper-")
        || bare.contains("-tts")
        || bare.starts_with("playai-tts")
        || bare.starts_with("orpheus-")
}

/// 解析 Groq `/openai/v1/models` 目录为 ZenPie 模型清单。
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
        if is_audio_or_tts_model(id) {
            continue;
        }
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        let lower = id.to_ascii_lowercase();
        let is_reasoning =
            lower.contains("r1") || lower.contains("qwq") || lower.contains("gpt-oss");
        let supports_images = lower.contains("vision") || lower.contains("llama-4");
        let mut entry = json!({
            "id": id,
            "name": id,
            "protocols": PROTOCOLS,
            "supported_apis": ["chat.completions", "responses"],
            "capabilities": {
                "reasoning": is_reasoning,
                "supports_images": supports_images,
                "tool_call": true,
            },
        });
        if let Some(ctx) = obj.get("context_window").and_then(Value::as_u64) {
            let max_out = obj
                .get("max_completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(8_192);
            entry["limit"] = json!({
                "context": ctx,
                "output": max_out,
            });
        }
        out.push(entry);
    }
    out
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
            {"type": "section", "title": "Groq 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "Groq 上游地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/responses", "openai_responses", RESPONSES_URL]
                ]},
                {"type": "form", "children": [
                    {"type": "link", "label": "Groq 控制台（console.groq.com）", "url": CONSOLE_URL}
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Groq 密钥与选项",
            "description": "配置你的 Groq API 密钥（将加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Groq API 密钥",
                    "description": "在 console.groq.com 创建的 gsk_... API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "gsk_..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空则展示全部可用模型）。",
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
                "description": "使用已保存的 API 密钥请求 Groq 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Groq 已就绪 · {filter_summary}"),
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": "api.groq.com", "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "OpenAI · Responses", "tone": "neutral", "mono": false },
                { "label": "密钥标识", "value": "provider-groq/groq", "tone": "neutral", "mono": true }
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
zenpie_plugin::export!("provider", "quota", quota_unsupported);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "Groq 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn quota_unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "Groq 暂不支持通过 API 查询账户配额，请前往 console.groq.com 查看用量",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": "Groq",
        "kind": PROVIDER_ID,
        "protocols": PROTOCOLS,
        "auth": ["api_key"],
        "quota_supported": false,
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
                        PluginError::new("unauthorized", format!("Groq 返回 {status}"))
                    }
                    "rate-limited" => PluginError::quota_exhausted("Groq 限流", retry),
                    _ => PluginError::internal(format!("获取 Groq 模型列表失败：HTTP {status}")),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("Groq 模型列表不是合法 JSON"))?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                return Err(PluginError::invalid_input(format!(
                    "provider-groq 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let url = upstream_url(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!("provider-groq 不支持推理路径 `{gateway_path}`"))
            })?;
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid(&pool)?;
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &key),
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
                    "message": format!("已连接到 Groq（获取到 {count} 个可用模型）。"),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, models, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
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
    fn routing_models_and_ui_decl_validate() {
        assert_eq!(upstream_url("/v1/chat/completions"), Some(CHAT_URL));
        assert_eq!(upstream_url("/v1/responses"), Some(RESPONSES_URL));
        assert_eq!(upstream_url("/v1/embeddings"), None);

        let catalog = parse_models(
            &json!({
                "data": [
                    {"id": "llama-3.3-70b-versatile", "context_window": 131_072, "max_completion_tokens": 32_768},
                    {"id": "whisper-large-v3"},
                    {"id": "deepseek-r1-distill-llama-70b", "context_window": 131_072}
                ]
            }),
            None,
        );
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0]["limit"]["context"], 131_072);
        assert_eq!(catalog[1]["capabilities"]["reasoning"], true);

        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
