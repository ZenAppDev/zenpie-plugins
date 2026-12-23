use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    catalog::parse_openai_compatible_models, is_passthrough_protocol, provider::SimpleProviderSpec,
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

pub const PROVIDER_ID: &str = "groq";
pub const API_HOST: &str = "api.groq.com";
pub const API_BASE: &str = "https://api.groq.com/openai/v1";
pub const CHAT_URL: &str = "https://api.groq.com/openai/v1/chat/completions";
pub const RESPONSES_URL: &str = "https://api.groq.com/openai/v1/responses";
pub const MODELS_URL: &str = "https://api.groq.com/openai/v1/models";
pub const CONSOLE_URL: &str = "https://console.groq.com";
pub const PROTOCOLS: [&str; 2] = ["openai", "openai_responses"];

pub const SPEC: SimpleProviderSpec = SimpleProviderSpec {
    id: PROVIDER_ID,
    plugin_id: "provider-groq",
    display_name: "Groq",
    brand_label: "Groq",
    short_label: "Groq",
    api_host: API_HOST,
    api_base: API_BASE,
    models_url: MODELS_URL,
    console_url: CONSOLE_URL,
    key_label: "Groq API 密钥",
    key_description: "在 console.groq.com 创建的 gsk_... API 密钥。",
    key_placeholder: "gsk_...",
    allowlist_group: "模型筛选",
    allowlist_description: "可选：仅展示列表中的模型（留空则展示全部可用模型）。",
    test_description: "使用已保存的 API 密钥请求 Groq 模型列表。",
    models_error_prefix: "获取 Groq 模型列表失败",
    status_summary: "Groq 已就绪 · 全部模型",
    status_formats: Some("OpenAI · Responses"),
    aggregator: true,
    region: None,
    quota_supported: false,
    aliases: &["groq-cloud"],
    key_prefixes: &["gsk_"],
    protocols: &PROTOCOLS,
    table_title: "Groq 接口与上游地址",
    table_columns: ["网关路径", "协议", "Groq 上游地址"],
    table_rows: &[
        ["/v1/chat/completions", "openai", CHAT_URL],
        ["/v1/responses", "openai_responses", RESPONSES_URL],
    ],
    console_link_label: Some("Groq 控制台（console.groq.com）"),
    show_allowlist_in_summary: true,
};

pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    zenpie_plugins_kit::provider::match_upstream_url(
        gateway_path,
        &[
            ("/v1/chat/completions", CHAT_URL),
            ("/v1/responses", RESPONSES_URL),
        ],
    )
}

pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    zenpie_plugins_kit::provider::bearer_auth_headers(client_headers, api_key)
}

pub fn check_key(secret: &str) -> Result<String, PluginError> {
    zenpie_plugins_kit::check_non_blank_key(secret, "Groq")
}

pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    zenpie_plugins_kit::provider::parse_simple_allowlist(settings_val)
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

pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    let mut out = parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)?;
    out.retain(|item| {
        item.get("id")
            .and_then(Value::as_str)
            .is_none_or(|id| !is_audio_or_tts_model(id))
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
        let lower = entry
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let is_reasoning =
            lower.contains("r1") || lower.contains("qwq") || lower.contains("gpt-oss");
        let supports_images = lower.contains("vision") || lower.contains("llama-4");
        if is_reasoning || supports_images {
            let caps = entry
                .entry("capabilities".to_string())
                .or_insert_with(|| json!({}));
            if let Some(c) = caps.as_object_mut() {
                if is_reasoning {
                    c.entry("reasoning").or_insert_with(|| json!(true));
                }
                if supports_images {
                    c.insert("supports_images".into(), json!(true));
                }
            }
        }
        let mut limit = serde_json::Map::new();
        if let Some(ctx) = entry
            .get("context_window")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
        {
            limit.insert("context".into(), json!(ctx));
        }
        if let Some(max_out) = entry
            .get("max_completion_tokens")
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
    api_key_only_msg: "Groq 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "Groq 暂不支持通过 API 查询账户配额，请前往 console.groq.com 查看用量",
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
        )
        .expect("models");
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog[0]["limit"]["context"], 131_072);
        assert_eq!(catalog[1]["capabilities"]["reasoning"], true);

        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
