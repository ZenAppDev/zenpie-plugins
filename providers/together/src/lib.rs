use serde_json::Value;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, RERANK_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key,
    provider::{SimpleProviderSpec, apply_pure_passthrough_metadata, bearer_auth_headers},
};

pub const PROVIDER_ID: &str = "together";
pub const API_HOST: &str = "api.together.xyz";
pub const API_BASE: &str = "https://api.together.xyz/v1";
pub const CHAT_URL: &str = "https://api.together.xyz/v1/chat/completions";
pub const EMBEDDINGS_URL: &str = "https://api.together.xyz/v1/embeddings";
pub const RERANK_URL: &str = "https://api.together.xyz/v1/rerank";
pub const MODELS_URL: &str = "https://api.together.xyz/v1/models";
pub const CONSOLE_URL: &str = "https://api.together.ai/settings/api-keys";
pub const PROTOCOLS: [&str; 1] = ["openai"];

pub const SPEC: SimpleProviderSpec = SimpleProviderSpec {
    id: PROVIDER_ID,
    plugin_id: "provider-together",
    display_name: "Together AI",
    brand_label: "Together AI",
    short_label: "Together",
    api_host: API_HOST,
    api_base: API_BASE,
    models_url: MODELS_URL,
    console_url: CONSOLE_URL,
    key_label: "Together AI API 密钥",
    key_description: "可在 api.together.ai/settings/api-keys 创建 API 密钥。",
    key_placeholder: "tgp_v1_...",
    allowlist_group: "可选设置",
    allowlist_description: "可选：仅展示列表中的模型（留空展示全部可用模型）。",
    test_description: "使用已保存的 API 密钥请求 Together AI 模型列表。",
    models_error_prefix: "获取 Together AI 模型列表失败",
    status_summary: "Together AI 已就绪 · 支持 OpenAI Chat / Embeddings / Rerank",
    status_formats: None,
    aggregator: true,
    region: None,
    quota_supported: false,
    aliases: &["togetherai", "together-ai"],
    key_prefixes: &[],
    protocols: &PROTOCOLS,
    table_title: "Together AI 接口与上游地址",
    table_columns: ["网关路径", "格式", "Together AI 地址"],
    table_rows: &[
        ["/v1/chat/completions", "openai", CHAT_URL],
        ["/v1/embeddings", "embeddings", EMBEDDINGS_URL],
        ["/v1/rerank", "rerank", RERANK_URL],
    ],
    console_link_label: None,
    show_allowlist_in_summary: false,
};

pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    zenpie_plugins_kit::provider::match_upstream_url(
        gateway_path,
        &[
            ("/v1/chat/completions", CHAT_URL),
            (EMBEDDINGS_PATH, EMBEDDINGS_URL),
            (RERANK_PATH, RERANK_URL),
        ],
    )
}

pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    bearer_auth_headers(client_headers, api_key)
}

pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "Together AI")
}

pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    let mut parsed = parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)?;
    for item in &mut parsed {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        match obj
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("embedding" | "embeddings") => {
                let protos = vec!["embeddings".to_string()];
                obj.remove("supported_apis");
                apply_pure_passthrough_metadata(obj, &protos, &protos);
            }
            Some("rerank" | "reranker") => {
                let protos = vec!["rerank".to_string()];
                obj.remove("supported_apis");
                apply_pure_passthrough_metadata(obj, &protos, &protos);
            }
            _ => {}
        }
    }
    Ok(parsed)
}

pub fn providers_payload() -> Value {
    SPEC.providers_payload()
}

pub fn describe() -> Value {
    SPEC.describe(None)
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(providers_payload()))
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "Together AI 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "Together AI 暂不提供统一余额查询接口",
);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use serde_json::json;
    use zenpie_plugins_kit::wasm::simple_provider::{
        simple_models, simple_post_call, simple_test_connection,
    };

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }

    pub fn models(args: Value) -> Option<Value> {
        simple_models(&SPEC, &args, parse_models)
    }

    pub fn call(args: Value) -> Option<Value> {
        simple_post_call(&SPEC, &args, upstream_url, |hdrs, key, _| {
            auth_headers(hdrs, key)
        })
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
    use serde_json::json;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };

    #[test]
    fn routing_models_and_ui_decl_validate() {
        assert_eq!(upstream_url("/v1/chat/completions"), Some(CHAT_URL));
        assert_eq!(upstream_url("/v1/embeddings"), Some(EMBEDDINGS_URL));
        assert_eq!(upstream_url("/v1/rerank"), Some(RERANK_URL));
        assert_eq!(upstream_url("/v1/responses"), None);

        let models = parse_models(
            &json!([
                {"id": "meta-llama/Llama-3.3-70B-Instruct-Turbo", "type": "chat"},
                {"id": "BAAI/bge-large-en-v1.5", "type": "embedding"},
                {"id": "Salesforce/Llama-Rank-V1", "type": "rerank"}
            ]),
            None,
        )
        .expect("array models");
        assert_eq!(models.len(), 3);
        assert_eq!(models[0]["protocols"], json!(["openai"]));
        assert_eq!(models[1]["protocols"], json!(["embeddings"]));
        assert_eq!(models[2]["protocols"], json!(["rerank"]));

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
