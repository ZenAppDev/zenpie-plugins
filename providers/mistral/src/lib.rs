use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, catalog::parse_openai_compatible_models, is_passthrough_protocol,
    provider::SimpleProviderSpec,
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

pub const PROVIDER_ID: &str = "mistral";
pub const API_HOST: &str = "api.mistral.ai";
pub const API_BASE: &str = "https://api.mistral.ai/v1";
pub const CHAT_URL: &str = "https://api.mistral.ai/v1/chat/completions";
pub const RESPONSES_URL: &str = "https://api.mistral.ai/v1/responses";
pub const EMBEDDINGS_URL: &str = "https://api.mistral.ai/v1/embeddings";
pub const MODELS_URL: &str = "https://api.mistral.ai/v1/models";
pub const CONSOLE_URL: &str = "https://console.mistral.ai";
pub const PROTOCOLS: [&str; 2] = ["openai", "openai_responses"];

pub const SPEC: SimpleProviderSpec = SimpleProviderSpec {
    id: PROVIDER_ID,
    plugin_id: "provider-mistral",
    display_name: "Mistral AI",
    brand_label: "Mistral AI",
    short_label: "Mistral",
    api_host: API_HOST,
    api_base: API_BASE,
    models_url: MODELS_URL,
    console_url: CONSOLE_URL,
    key_label: "Mistral AI API 密钥",
    key_description: "在 console.mistral.ai 创建的 API 密钥。",
    key_placeholder: "...",
    allowlist_group: "模型筛选",
    allowlist_description: "可选：仅展示列表中的模型（如 mistral-large-latest，留空则展示全部可用模型）。",
    test_description: "使用已保存的 API 密钥请求 Mistral AI 模型列表。",
    models_error_prefix: "获取 Mistral AI 模型列表失败",
    status_summary: "Mistral AI 已就绪 · 全部模型",
    status_formats: Some("OpenAI · Responses · Embeddings"),
    aggregator: false,
    region: None,
    quota_supported: false,
    aliases: &["mistral-ai"],
    key_prefixes: &[],
    protocols: &PROTOCOLS,
    table_title: "Mistral AI 接口与上游地址",
    table_columns: ["网关路径", "协议", "Mistral 上游地址"],
    table_rows: &[
        ["/v1/chat/completions", "openai", CHAT_URL],
        ["/v1/responses", "openai_responses", RESPONSES_URL],
        [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL],
    ],
    console_link_label: Some("Mistral AI 控制台（console.mistral.ai）"),
    show_allowlist_in_summary: true,
};

pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    zenpie_plugins_kit::provider::match_upstream_url(
        gateway_path,
        &[
            ("/v1/chat/completions", CHAT_URL),
            ("/v1/responses", RESPONSES_URL),
            (EMBEDDINGS_PATH, EMBEDDINGS_URL),
        ],
    )
}

pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    zenpie_plugins_kit::provider::bearer_auth_headers(client_headers, api_key)
}

pub fn check_key(secret: &str) -> Result<String, PluginError> {
    zenpie_plugins_kit::check_non_blank_key(secret, "Mistral AI")
}

pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    zenpie_plugins_kit::provider::parse_simple_allowlist(settings_val)
}

fn is_non_inference_model(id: &str) -> bool {
    let lower = id.trim().to_ascii_lowercase();
    lower.starts_with("mistral-ocr")
        || lower.starts_with("mistral-moderation")
        || lower.starts_with("voxtral-")
}

pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    let mut out = parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)?;
    out.retain(|item| {
        item.get("id")
            .and_then(Value::as_str)
            .is_none_or(|id| !is_non_inference_model(id))
    });
    for item in &mut out {
        let Some(entry) = item.as_object_mut() else {
            continue;
        };
        let is_special = entry
            .get("protocols")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                !arr.is_empty()
                    && arr
                        .iter()
                        .filter_map(Value::as_str)
                        .all(|p| matches!(p, "images" | "videos") || is_passthrough_protocol(p))
            });
        if is_special {
            continue;
        }
        let id_lower = entry
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let src_caps = entry
            .get("capabilities")
            .and_then(Value::as_object)
            .cloned();
        let vision = src_caps
            .as_ref()
            .and_then(|c| c.get("vision"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || id_lower.contains("pixtral");
        let function_calling = src_caps
            .as_ref()
            .and_then(|c| c.get("function_calling"))
            .and_then(Value::as_bool);
        let is_magistral = id_lower.contains("magistral");
        if vision || function_calling.is_some() || is_magistral {
            let caps = entry
                .entry("capabilities".to_string())
                .or_insert_with(|| json!({}));
            if let Some(c) = caps.as_object_mut() {
                if vision {
                    c.insert("supports_images".into(), json!(true));
                }
                if let Some(fc) = function_calling {
                    c.insert("tool_call".into(), json!(fc));
                }
                if is_magistral {
                    c.entry("reasoning").or_insert_with(|| json!(true));
                }
            }
        }
        let mut limit = serde_json::Map::new();
        if let Some(ctx) = entry
            .get("max_context_length")
            .or_else(|| entry.get("context_length"))
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
        {
            limit.insert("context".into(), json!(ctx));
        }
        if let Some(max_out) = entry
            .get("max_output_tokens")
            .or_else(|| entry.get("max_completion_tokens"))
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
        {
            limit.insert("output".into(), json!(max_out));
        }
        if !limit.is_empty() {
            entry.insert("limit".into(), Value::Object(limit));
        }
    }
    Ok(out)
}

pub fn describe(settings_val: &Value) -> Value {
    SPEC.describe(Some(settings_val))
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
    result(Ok(SPEC.providers_payload()))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugins_kit::wasm::settings;
    use zenpie_plugins_kit::wasm::simple_provider::{
        simple_models, simple_post_call, simple_test_connection,
    };

    pub fn models(args: Value) -> Option<Value> {
        simple_models(&SPEC, &args, parse_models)
    }

    pub fn call(args: Value) -> Option<Value> {
        simple_post_call(&SPEC, &args, upstream_url, |hdrs, key, _| {
            auth_headers(hdrs, key)
        })
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        simple_test_connection(&SPEC, &args, |pid| {
            models(json!({ "provider-id": pid, "cred": {} }))
        })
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
        )
        .expect("models");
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
