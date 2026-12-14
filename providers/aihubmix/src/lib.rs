//! `provider-aihubmix`：AIHubMix 模型聚合供应商（`provider` 多例槽位）。
//!
//! 对齐 `yetone/magpie` `aihubmix` 预设（`https://aihubmix.com/v1` + `https://aihubmix.com`），
//! 支持 OpenAI Chat Completions、Anthropic Messages / `count_tokens` 与 Embeddings。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key,
    provider::{
        AuthMethodSpec, DEFAULT_ANTHROPIC_VERSION, ProviderDescriptor, auth_headers_for_path,
    },
};

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "aihubmix";
/// 上游主机名。
pub const API_HOST: &str = "aihubmix.com";
/// OpenAI 兼容根地址。
pub const API_BASE: &str = "https://aihubmix.com/v1";
/// Chat Completions 上游地址。
pub const CHAT_URL: &str = "https://aihubmix.com/v1/chat/completions";
/// Anthropic Messages 上游地址。
pub const MESSAGES_URL: &str = "https://aihubmix.com/v1/messages";
/// Anthropic Token 计数上游地址。
pub const COUNT_TOKENS_URL: &str = "https://aihubmix.com/v1/messages/count_tokens";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://aihubmix.com/v1/embeddings";
/// 模型列表地址。
pub const MODELS_URL: &str = "https://aihubmix.com/v1/models";
/// 控制台地址。
pub const CONSOLE_URL: &str = "https://console.aihubmix.com/token";
/// 支持协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "anthropic"];

/// 网关路径 → AIHubMix 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL),
        "/v1/messages" => Some(MESSAGES_URL),
        "/v1/messages/count_tokens" => Some(COUNT_TOKENS_URL),
        EMBEDDINGS_PATH => Some(EMBEDDINGS_URL),
        _ => None,
    }
}

/// 组装转发给 AIHubMix 的请求头。
pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    auth_headers_for_path(
        client_headers,
        api_key,
        gateway_path,
        DEFAULT_ANTHROPIC_VERSION,
    )
}

/// 校验 API Key。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "AIHubMix")
}

/// 解析 AIHubMix `/v1/models` 响应。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)
}

/// `list-providers` 载荷。
pub fn providers_payload() -> Value {
    Value::Array(vec![
        ProviderDescriptor::new(
            PROVIDER_ID,
            "AIHubMix",
            PROVIDER_ID,
            &PROTOCOLS,
            &["api_key"],
            false,
        )
        .brand_label("AIHubMix")
        .short_label("AIHubMix")
        .aliases(&["ai-hub-mix"])
        .default_base_url(API_BASE)
        .key_prefixes(&["sk-"])
        .console_url(CONSOLE_URL)
        .auth_methods(&[AuthMethodSpec::api_key()])
        .into_value(),
    ])
}

/// 声明式设置页（`zenpie-decl 1.1`）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "AIHubMix 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "AIHubMix 地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/messages", "anthropic", MESSAGES_URL],
                    ["/v1/messages/count_tokens", "anthropic", COUNT_TOKENS_URL],
                    ["/v1/embeddings", "embeddings", EMBEDDINGS_URL]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "AIHubMix 密钥与选项",
            "description": "配置你的 AIHubMix API 密钥（加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "AIHubMix API 密钥",
                    "description": "可在 console.aihubmix.com/token 创建令牌。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型。",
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
                "description": "使用已保存的 API 密钥请求 AIHubMix 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "AIHubMix 已就绪 · 支持 OpenAI Chat 与 Anthropic Messages",
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true },
                { "label": "密钥标识", "value": "provider-aihubmix/aihubmix", "tone": "neutral", "mono": true }
            ],
            "notices": []
        }
    })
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
    api_key_only_msg: "AIHubMix 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "AIHubMix 暂不提供统一余额查询接口",
);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugins_kit::{
        key_outcome,
        provider::parse_simple_allowlist,
        str_of,
        wasm::{
            ForwardCall, KeyedJsonReq, acquire_valid_key, bearer_json_headers, drop_req_body,
            fetch_json_with_keypool, forward_inference_call, pool_of as kit_pool_of,
            run_test_connection, settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let pool = kit_pool_of(&args, PROVIDER_ID);
            let allowlist = parse_simple_allowlist(&settings("default"));
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;
            let v = fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: MODELS_URL,
                headers: bearer_json_headers(&key),
                body: None,
                timeout_ms: METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: "获取 AIHubMix 模型列表失败",
            })?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())?))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-aihubmix 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-aihubmix 不支持推理路径 `{gateway_path}`"
                )));
            };
            let pool = kit_pool_of(&args, PROVIDER_ID);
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
                    headers: auth_headers(&req["headers"], &key, gateway_path),
                    pool: &pool,
                    key_id: Some(&key_id),
                    default_timeout_ms: CALL_TIMEOUT_MS,
                },
                key_outcome,
            )
        })())
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        run_test_connection(
            &args,
            &[PROVIDER_ID],
            "provider-aihubmix 不支持该操作",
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
        assert_eq!(upstream_url("/v1/messages"), Some(MESSAGES_URL));
        assert_eq!(
            upstream_url("/v1/messages/count_tokens"),
            Some(COUNT_TOKENS_URL)
        );
        assert_eq!(upstream_url("/v1/embeddings"), Some(EMBEDDINGS_URL));

        let models =
            parse_models(&json!({"data": [{"id": "claude-sonnet-4-5"}]}), None).expect("models");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["protocols"], json!(["openai", "anthropic"]));

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
