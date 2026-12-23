use serde_json::Value;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key,
    provider::{SimpleProviderSpec, bearer_auth_headers},
};

pub const PROVIDER_ID: &str = "modelscope";
pub const API_HOST: &str = "api-inference.modelscope.cn";
pub const API_BASE: &str = "https://api-inference.modelscope.cn/v1";
pub const CHAT_URL: &str = "https://api-inference.modelscope.cn/v1/chat/completions";
pub const EMBEDDINGS_URL: &str = "https://api-inference.modelscope.cn/v1/embeddings";
pub const MODELS_URL: &str = "https://api-inference.modelscope.cn/v1/models";
pub const CONSOLE_URL: &str = "https://modelscope.cn/my/myaccesstoken";
pub const PROTOCOLS: [&str; 1] = ["openai"];

pub const SPEC: SimpleProviderSpec = SimpleProviderSpec {
    id: PROVIDER_ID,
    plugin_id: "provider-modelscope",
    display_name: "ModelScope",
    brand_label: "魔搭 ModelScope",
    short_label: "ModelScope",
    api_host: API_HOST,
    api_base: API_BASE,
    models_url: MODELS_URL,
    console_url: CONSOLE_URL,
    key_label: "ModelScope Access Token",
    key_description: "可在 modelscope.cn/my/myaccesstoken 获取访问令牌。",
    key_placeholder: "ms-...",
    allowlist_group: "可选设置",
    allowlist_description: "可选：仅展示列表中的模型。",
    test_description: "使用已保存的令牌请求 ModelScope 模型列表。",
    models_error_prefix: "获取 ModelScope 模型列表失败",
    status_summary: "魔搭 ModelScope 已就绪 · 支持 OpenAI Chat 与 Embeddings",
    status_formats: None,
    aggregator: true,
    region: Some("cn"),
    quota_supported: false,
    aliases: &["model-scope"],
    key_prefixes: &[],
    protocols: &PROTOCOLS,
    table_title: "ModelScope 接口与上游地址",
    table_columns: ["网关路径", "格式", "ModelScope 地址"],
    table_rows: &[
        ["/v1/chat/completions", "openai", CHAT_URL],
        ["/v1/embeddings", "embeddings", EMBEDDINGS_URL],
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
        ],
    )
}

pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    bearer_auth_headers(client_headers, api_key)
}

pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "ModelScope")
}

pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)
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
    api_key_only_msg: "ModelScope 仅支持通过 Access Token 接入，请在设置页中配置密钥",
    quota_unsupported_msg: "ModelScope 暂不提供统一余额查询接口",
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
        assert_eq!(upstream_url("/v1/responses"), None);
        assert_eq!(upstream_url("/v1/embeddings"), Some(EMBEDDINGS_URL));
        assert_eq!(upstream_url("/v1/messages"), None);

        let models =
            parse_models(&json!({"data": [{"id": "Qwen/Qwen3-235B-A22B"}]}), None).expect("models");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["protocols"], json!(["openai"]));

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
