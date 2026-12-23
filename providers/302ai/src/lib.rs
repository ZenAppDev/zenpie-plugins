use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, RERANK_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key, is_passthrough_protocol,
    provider::{
        DEFAULT_ANTHROPIC_VERSION, SimpleProviderSpec, gemini_or_path_auth_headers,
        is_gemini_native_path,
    },
};

pub const PROVIDER_ID: &str = "302ai";
pub const API_HOST: &str = "api.302.ai";
pub const API_BASE: &str = "https://api.302.ai/v1";
pub const GEMINI_API_BASE: &str = "https://api.302.ai";
pub const CHAT_URL: &str = "https://api.302.ai/v1/chat/completions";
pub const RESPONSES_URL: &str = "https://api.302.ai/v1/responses";
pub const MESSAGES_URL: &str = "https://api.302.ai/v1/messages";
pub const COUNT_TOKENS_URL: &str = "https://api.302.ai/v1/messages/count_tokens";
pub const EMBEDDINGS_URL: &str = "https://api.302.ai/v1/embeddings";
pub const RERANK_URL: &str = "https://api.302.ai/v1/rerank";
pub const MODELS_URL: &str = "https://api.302.ai/v1/models";
pub const CONSOLE_URL: &str = "https://302.ai/api-keys/list";
pub const PROTOCOLS: [&str; 4] = ["openai", "openai_responses", "anthropic", "gemini"];

pub const SPEC: SimpleProviderSpec = SimpleProviderSpec {
    id: PROVIDER_ID,
    plugin_id: "provider-302ai",
    display_name: "302.AI",
    brand_label: "302.AI",
    short_label: "302.AI",
    api_host: API_HOST,
    api_base: API_BASE,
    models_url: MODELS_URL,
    console_url: CONSOLE_URL,
    key_label: "302.AI API 密钥",
    key_description: "可在 302.ai/api-keys/list 创建 API 密钥。",
    key_placeholder: "sk-...",
    allowlist_group: "可选设置",
    allowlist_description: "可选：仅展示列表中的模型。",
    test_description: "使用已保存的 API 密钥请求 302.AI 模型列表。",
    models_error_prefix: "获取 302.AI 模型列表失败",
    status_summary: "302.AI 已就绪 · 支持 OpenAI Chat / Responses、Anthropic Messages 与 Google Gemini",
    status_formats: Some("OpenAI Chat · Responses · Anthropic · Gemini · Embeddings · Rerank"),
    aggregator: true,
    region: None,
    quota_supported: false,
    aliases: &["ai302", "302-ai"],
    key_prefixes: &["sk-"],
    protocols: &PROTOCOLS,
    table_title: "302.AI 接口与上游地址",
    table_columns: ["网关路径", "格式", "302.AI 地址"],
    table_rows: &[
        ["/v1/chat/completions", "openai", CHAT_URL],
        ["/v1/responses", "openai_responses", RESPONSES_URL],
        ["/v1/messages", "anthropic", MESSAGES_URL],
        ["/v1/messages/count_tokens", "anthropic", COUNT_TOKENS_URL],
        [
            "/v1beta/models/{model}:generateContent",
            "gemini",
            "https://api.302.ai/v1beta/models/{model}:generateContent",
        ],
        [
            "/v1beta/models/{model}:streamGenerateContent?alt=sse",
            "gemini",
            "https://api.302.ai/v1beta/models/{model}:streamGenerateContent?alt=sse",
        ],
        ["/v1/embeddings", "embeddings", EMBEDDINGS_URL],
        ["/v1/rerank", "rerank", RERANK_URL],
    ],
    console_link_label: None,
    show_allowlist_in_summary: false,
};

pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    gemini_or_path_auth_headers(
        client_headers,
        api_key,
        gateway_path,
        DEFAULT_ANTHROPIC_VERSION,
    )
}

pub fn is_allowed_method(method: &str, gateway_path: &str) -> bool {
    if is_gemini_native_path(gateway_path) {
        method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
    } else {
        method.eq_ignore_ascii_case("POST")
    }
}

pub fn upstream_url(gateway_path: &str) -> Option<String> {
    zenpie_plugins_kit::provider::resolve_aggregator_url(
        gateway_path,
        GEMINI_API_BASE,
        &[
            ("/v1/chat/completions", CHAT_URL),
            ("/v1/responses", RESPONSES_URL),
            ("/v1/messages", MESSAGES_URL),
            ("/v1/messages/count_tokens", COUNT_TOKENS_URL),
            (EMBEDDINGS_PATH, EMBEDDINGS_URL),
            (RERANK_PATH, RERANK_URL),
        ],
    )
}

pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "302.AI")
}

const NON_GEMINI_PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

fn is_gemini_model_id(id: &str) -> bool {
    let lower = id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    lower.starts_with("google/")
        || bare.starts_with("gemini-")
        || bare == "gemini"
        || bare.starts_with("gemma-")
        || bare.starts_with("learnlm-")
}

pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    let mut out =
        parse_openai_compatible_models(body, &NON_GEMINI_PROTOCOLS, API_HOST, false, allowlist)?;
    for item in &mut out {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !is_gemini_model_id(id) {
            continue;
        }
        if let Some(protos) = obj.get_mut("protocols").and_then(Value::as_array_mut) {
            let is_special = !protos.is_empty()
                && protos
                    .iter()
                    .filter_map(Value::as_str)
                    .all(|p| matches!(p, "images" | "videos") || is_passthrough_protocol(p));
            if !is_special && !protos.iter().any(|p| p.as_str() == Some("gemini")) {
                protos.push(json!("gemini"));
            }
        }
    }
    Ok(out)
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
    api_key_only_msg: "302.AI 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "302.AI 暂不提供统一余额查询接口",
);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugins_kit::wasm::simple_provider::{
        simple_call, simple_models, simple_test_connection,
    };

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }

    pub fn models(args: Value) -> Option<Value> {
        simple_models(&SPEC, &args, parse_models)
    }

    pub fn call(args: Value) -> Option<Value> {
        simple_call(&SPEC, &args, is_allowed_method, upstream_url, auth_headers)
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
    use zenpie_plugins_kit::{header, header_value};

    #[test]
    fn routing_auth_headers_models_and_ui_decl_validate() {
        assert_eq!(
            providers_payload()[0]["protocols"],
            json!(["openai", "openai_responses", "anthropic", "gemini"])
        );
        assert_eq!(
            upstream_url("/v1/chat/completions").as_deref(),
            Some(CHAT_URL)
        );
        assert_eq!(
            upstream_url("/v1/responses").as_deref(),
            Some(RESPONSES_URL)
        );
        assert_eq!(upstream_url("/v1/messages").as_deref(), Some(MESSAGES_URL));
        assert_eq!(
            upstream_url("/v1/messages/count_tokens").as_deref(),
            Some(COUNT_TOKENS_URL)
        );
        assert_eq!(upstream_url("/v1/rerank").as_deref(), Some(RERANK_URL));
        assert_eq!(
            upstream_url("/v1beta/models/gemini-2.5-pro:generateContent").as_deref(),
            Some("https://api.302.ai/v1beta/models/gemini-2.5-pro:generateContent")
        );
        assert_eq!(
            upstream_url("/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse").as_deref(),
            Some("https://api.302.ai/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse")
        );
        assert_eq!(
            upstream_url("/v1beta/models/gemini-2.5-pro:countTokens").as_deref(),
            Some("https://api.302.ai/v1beta/models/gemini-2.5-pro:countTokens")
        );
        assert_eq!(
            upstream_url("/v1beta/models/text-embedding-004:embedContent").as_deref(),
            Some("https://api.302.ai/v1beta/models/text-embedding-004:embedContent")
        );
        assert_eq!(
            upstream_url("/v1/models/gemini-2.5-pro:generateContent").as_deref(),
            Some("https://api.302.ai/v1/models/gemini-2.5-pro:generateContent")
        );
        assert_eq!(
            upstream_url("/v1beta/models/../etc/passwd:generateContent"),
            None
        );
        assert_eq!(upstream_url("/v1beta/models/:generateContent"), None);
        assert_eq!(upstream_url("/v1beta/models/"), None);

        let client_hdrs = json!([
            header("authorization", "Bearer zpk_gateway"),
            header("x-api-key", "zpk_gateway"),
            header("x-goog-api-key", "zpk_gateway"),
            header("user-agent", "gemini-cli/0.1.0")
        ]);
        let gm_hdrs = Value::Array(auth_headers(
            &client_hdrs,
            "sk-302-live",
            "/v1beta/models/gemini-2.5-pro:generateContent",
        ));
        assert_eq!(
            header_value(&gm_hdrs, "x-goog-api-key").as_deref(),
            Some("sk-302-live")
        );
        assert!(header_value(&gm_hdrs, "authorization").is_none());
        assert!(header_value(&gm_hdrs, "x-api-key").is_none());
        assert_eq!(
            header_value(&gm_hdrs, "user-agent").as_deref(),
            Some("gemini-cli/0.1.0")
        );

        let resp_hdrs = Value::Array(auth_headers(&client_hdrs, "sk-302-live", "/v1/responses"));
        assert_eq!(
            header_value(&resp_hdrs, "authorization").as_deref(),
            Some("Bearer sk-302-live")
        );
        assert!(header_value(&resp_hdrs, "x-goog-api-key").is_none());

        let models = parse_models(
            &json!({"data": [{"id": "gemini-2.5-pro"}, {"id": "claude-opus-4-5"}]}),
            None,
        )
        .expect("models");
        assert_eq!(models.len(), 2);
        assert_eq!(
            models[0]["protocols"],
            json!(["openai", "openai_responses", "anthropic", "gemini"])
        );
        assert_eq!(
            models[1]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
