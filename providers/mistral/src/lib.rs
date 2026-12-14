//! `provider-mistral`：Mistral AI 模型供应商插件（`provider` 多例槽位）。
//!
//! 支持 OpenAI Chat Completions、Responses 与 Embeddings 零拷贝句柄直通及实时模型目录拉取。

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, extract_model_protocols_and_apis, is_passthrough_protocol,
    provider::{AuthMethodSpec, ProviderDescriptor, apply_pure_passthrough_metadata},
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "mistral";
/// Mistral API 根地址。
pub const API_BASE: &str = "https://api.mistral.ai/v1";
/// OpenAI Chat 上游地址。
pub const CHAT_URL: &str = "https://api.mistral.ai/v1/chat/completions";
/// OpenAI Responses 上游地址。
pub const RESPONSES_URL: &str = "https://api.mistral.ai/v1/responses";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://api.mistral.ai/v1/embeddings";
/// 模型目录地址。
pub const MODELS_URL: &str = "https://api.mistral.ai/v1/models";
/// Mistral 控制台地址。
pub const CONSOLE_URL: &str = "https://console.mistral.ai";
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "openai_responses"];

/// 网关路径 → Mistral AI 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL),
        "/v1/responses" => Some(RESPONSES_URL),
        p if p == EMBEDDINGS_PATH => Some(EMBEDDINGS_URL),
        _ => None,
    }
}

/// 组装转发给 Mistral AI 的请求头（剥离客户端凭据与逐跳头，保留原生 `User-Agent`）。
pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    zenpie_plugins_kit::provider::bearer_auth_headers(client_headers, api_key)
}

/// 校验 API Key 非空且不含空白或控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    zenpie_plugins_kit::check_non_blank_key(secret, "Mistral AI")
}

/// 解析模型白名单设置。
pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    zenpie_plugins_kit::provider::parse_simple_allowlist(settings_val)
}

fn is_non_inference_model(id: &str) -> bool {
    let lower = id.trim().to_ascii_lowercase();
    lower.starts_with("mistral-ocr")
        || lower.starts_with("mistral-moderation")
        || lower.starts_with("voxtral-")
}

/// 解析 Mistral AI `/v1/models` 目录为 ZenPie 模型清单。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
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
        if is_non_inference_model(id) || !seen.insert(id.to_string()) {
            continue;
        }
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        let (mut protocols, supported_apis) = extract_model_protocols_and_apis(id, obj);
        let pure_passthrough =
            !protocols.is_empty() && protocols.iter().all(|p| is_passthrough_protocol(p));
        if pure_passthrough {
            let mut map = serde_json::Map::new();
            map.insert("id".into(), json!(id));
            map.insert(
                "name".into(),
                json!(obj.get("name").and_then(Value::as_str).unwrap_or(id)),
            );
            apply_pure_passthrough_metadata(&mut map, &protocols, &supported_apis);
            out.push(Value::Object(map));
            continue;
        }
        if protocols.is_empty() {
            protocols = PROTOCOLS.iter().map(|p| (*p).to_string()).collect();
        }
        let caps = obj.get("capabilities").and_then(Value::as_object);
        let supports_images = caps
            .and_then(|c| c.get("vision"))
            .and_then(Value::as_bool)
            .unwrap_or_else(|| id.to_ascii_lowercase().contains("pixtral"));
        let is_reasoning = caps
            .and_then(|c| c.get("reasoning"))
            .and_then(Value::as_bool)
            .unwrap_or_else(|| id.to_ascii_lowercase().contains("magistral"));
        let tool_call = caps
            .and_then(|c| c.get("function_calling"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut entry = json!({
            "id": id,
            "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
            "protocols": protocols,
            "supported_apis": if supported_apis.is_empty() {
                vec!["chat.completions".to_string(), "responses".to_string()]
            } else {
                supported_apis
            },
            "capabilities": {
                "reasoning": is_reasoning,
                "supports_images": supports_images,
                "tool_call": tool_call,
            },
        });
        if let Some(ctx) = obj
            .get("max_context_length")
            .or_else(|| obj.get("context_length"))
            .and_then(Value::as_u64)
        {
            entry["limit"] = json!({
                "context": ctx,
                "output": 16_384,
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
            {"type": "section", "title": "Mistral AI 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "Mistral 上游地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/responses", "openai_responses", RESPONSES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL]
                ]},
                {"type": "form", "children": [
                    {"type": "link", "label": "Mistral AI 控制台（console.mistral.ai）", "url": CONSOLE_URL}
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Mistral AI 密钥与选项",
            "description": "配置你的 Mistral AI API 密钥（将加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Mistral AI API 密钥",
                    "description": "在 console.mistral.ai 创建的 API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（如 mistral-large-latest，留空则展示全部可用模型）。",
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
                "description": "使用已保存的 API 密钥请求 Mistral AI 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Mistral AI 已就绪 · {filter_summary}"),
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": "api.mistral.ai", "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "OpenAI · Responses · Embeddings", "tone": "neutral", "mono": false },
                { "label": "密钥标识", "value": "provider-mistral/mistral", "tone": "neutral", "mono": true }
            ],
            "notices": []
        }
    })
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "Mistral AI 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "Mistral AI 暂不支持通过 API 查询账户配额，请前往 console.mistral.ai 查看用量",
);

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(Value::Array(vec![
        ProviderDescriptor::new(
            PROVIDER_ID,
            "Mistral AI",
            PROVIDER_ID,
            &PROTOCOLS,
            &["api_key"],
            false,
        )
        .brand_label("Mistral AI")
        .short_label("Mistral")
        .aliases(&["mistral-ai"])
        .default_base_url(API_BASE)
        .console_url(CONSOLE_URL)
        .auth_methods(&[AuthMethodSpec::api_key()])
        .into_value(),
    ])))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugins_kit::{
        key_outcome, str_of,
        wasm::{
            ForwardCall, KeyedJsonReq, acquire_valid_key, bearer_json_headers, drop_req_body,
            fetch_json_with_keypool, forward_inference_call, pool_of as kit_pool_of,
            run_test_connection, settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        kit_pool_of(args, PROVIDER_ID)
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let allowlist = parse_allowlist(&settings("default"));
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;
            let v = fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: MODELS_URL,
                headers: bearer_json_headers(&key),
                body: None,
                timeout_ms: METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: "获取 Mistral AI 模型列表失败",
            })?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-mistral 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-mistral 不支持推理路径 `{gateway_path}`"
                )));
            };
            let pool = pool_of(&args);
            let (key_id, key) = match acquire_valid_key(&pool, check_key) {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            forward_inference_call(
                ForwardCall {
                    req,
                    method: "POST",
                    url,
                    headers: auth_headers(&req["headers"], &key),
                    pool: &pool,
                    key_id: Some(&key_id),
                    default_timeout_ms: CALL_TIMEOUT_MS,
                },
                key_outcome,
            )
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        run_test_connection(
            &args,
            &[PROVIDER_ID],
            "provider-mistral 不支持该操作",
            |pid| models(json!({ "provider-id": pid, "cred": {} })),
        )
    }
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
        assert_eq!(upstream_url(EMBEDDINGS_PATH), Some(EMBEDDINGS_URL));
        assert_eq!(upstream_url("/v1/messages"), None);

        let catalog = parse_models(
            &json!({
                "data": [
                    {
                        "id": "mistral-large-latest",
                        "max_context_length": 131_072,
                        "capabilities": { "vision": true, "function_calling": true }
                    },
                    {
                        "id": "magistral-medium-latest",
                        "max_context_length": 40_000
                    },
                    {
                        "id": "mistral-embed"
                    }
                ]
            }),
            None,
        );
        assert_eq!(catalog.len(), 3);
        assert_eq!(catalog[0]["capabilities"]["supports_images"], true);
        assert_eq!(catalog[1]["capabilities"]["reasoning"], true);
        assert_eq!(catalog[2]["protocols"], json!(["embeddings"]));

        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
