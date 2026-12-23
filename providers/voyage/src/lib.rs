use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, RERANK_PATH, check_non_blank_key,
    provider::{SimpleProviderSpec, bearer_auth_headers},
};

pub const PROVIDER_ID: &str = "voyage";
pub const API_HOST: &str = "api.voyageai.com";
pub const API_BASE: &str = "https://api.voyageai.com/v1";
pub const EMBEDDINGS_URL: &str = "https://api.voyageai.com/v1/embeddings";
pub const RERANK_URL: &str = "https://api.voyageai.com/v1/rerank";
pub const CONSOLE_URL: &str = "https://dashboard.voyageai.com/organization/api-keys";
pub const PROTOCOLS: [&str; 2] = ["embeddings", "rerank"];

pub const SPEC: SimpleProviderSpec = SimpleProviderSpec {
    id: PROVIDER_ID,
    plugin_id: "provider-voyage",
    display_name: "Voyage AI",
    brand_label: "Voyage AI",
    short_label: "Voyage",
    api_host: API_HOST,
    api_base: API_BASE,
    models_url: "",
    console_url: CONSOLE_URL,
    key_label: "Voyage AI API 密钥",
    key_description: "可在 dashboard.voyageai.com/organization/api-keys 创建密钥。",
    key_placeholder: "pa-...",
    allowlist_group: "可选设置",
    allowlist_description: "可选：仅展示列表中的 Embeddings / Rerank 模型。",
    test_description: "向 Voyage AI 发送轻量嵌入探测请求验证 API 密钥。",
    models_error_prefix: "",
    status_summary: "Voyage AI 已就绪 · 专用 Embeddings 与 Rerank",
    status_formats: None,
    aggregator: false,
    region: None,
    quota_supported: false,
    aliases: &["voyageai", "voyage-ai"],
    key_prefixes: &["pa-"],
    protocols: &PROTOCOLS,
    table_title: "Voyage AI 接口与上游地址",
    table_columns: ["网关路径", "格式", "Voyage AI 地址"],
    table_rows: &[
        ["/v1/embeddings", "embeddings", EMBEDDINGS_URL],
        ["/v1/rerank", "rerank", RERANK_URL],
    ],
    console_link_label: None,
    show_allowlist_in_summary: false,
};

pub const EMBEDDING_MODELS: &[&str] = &[
    "voyage-4-large",
    "voyage-4",
    "voyage-4-lite",
    "voyage-code-4",
    "voyage-finance-2",
    "voyage-law-2",
    "voyage-3-large",
    "voyage-3.5",
    "voyage-3.5-lite",
    "voyage-code-3",
    "voyage-code-2",
];

pub const RERANK_MODELS: &[&str] = &["rerank-3", "rerank-3-lite", "rerank-2.5", "rerank-2.5-lite"];

pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    zenpie_plugins_kit::provider::match_upstream_url(
        gateway_path,
        &[(EMBEDDINGS_PATH, EMBEDDINGS_URL), (RERANK_PATH, RERANK_URL)],
    )
}

pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    bearer_auth_headers(client_headers, api_key)
}

pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "Voyage AI")
}

pub fn curated_models(allowlist: Option<&[String]>) -> Vec<Value> {
    let mut out = Vec::with_capacity(EMBEDDING_MODELS.len() + RERANK_MODELS.len());
    for (ids, proto) in [(EMBEDDING_MODELS, "embeddings"), (RERANK_MODELS, "rerank")] {
        for id in ids {
            if let Some(allow) = allowlist
                && !allow.iter().any(|a| a.trim() == *id)
            {
                continue;
            }
            out.push(json!({
                "id": id,
                "name": id,
                "object": "model",
                "owned_by": "voyageai",
                "protocols": [proto],
                "supported_apis": [proto],
            }));
        }
    }
    out
}

pub fn providers_payload() -> Value {
    SPEC.providers_payload()
}

pub fn describe() -> Value {
    SPEC.describe(None)
}

pub fn extract_action_name(args: &Value) -> &str {
    args.get("call")
        .unwrap_or(args)
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default()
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
    api_key_only_msg: "Voyage AI 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "Voyage AI 暂不提供统一余额查询接口",
);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        header,
        provider::parse_simple_allowlist,
        wasm::{
            KeyedJsonReq, acquire_valid_key, fetch_json_with_keypool, pool_of as kit_pool_of,
            settings,
            simple_provider::{SIMPLE_METADATA_TIMEOUT_MS, simple_post_call},
        },
    };

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let pool = kit_pool_of(&args, PROVIDER_ID);
            let allowlist = parse_simple_allowlist(&settings("default"));
            let (key_id, _key) = acquire_valid_key(&pool, check_key)?;
            host::keypool_report(&pool, &key_id, "ok", None);
            Ok(Value::Array(curated_models(allowlist.as_deref())))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        simple_post_call(&SPEC, &args, upstream_url, |hdrs, key, _| {
            auth_headers(hdrs, key)
        })
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        result((|| {
            let action = extract_action_name(&args);
            if action != "test_connection" {
                return Err(PluginError::unsupported("provider-voyage 不支持该操作"));
            }
            let pool = PROVIDER_ID;
            let (key_id, key) = acquire_valid_key(pool, check_key)?;
            let probe_body = json!({
                "model": "voyage-4-lite",
                "input": "ping"
            });
            let _ = fetch_json_with_keypool(KeyedJsonReq {
                method: "POST",
                url: EMBEDDINGS_URL,
                headers: vec![header("authorization", &format!("Bearer {key}"))],
                body: Some(&probe_body),
                timeout_ms: SIMPLE_METADATA_TIMEOUT_MS,
                pool,
                key_id: &key_id,
                error_prefix: "探测 Voyage AI 连接失败",
            })?;
            let count =
                curated_models(parse_simple_allowlist(&settings("default")).as_deref()).len();
            Ok(json!({
                "ok": true,
                "provider_id": PROVIDER_ID,
                "models_count": count,
                "message": format!("Voyage AI 连接正常（可用 {count} 个嵌入/重排模型）"),
            }))
        })())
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
        assert_eq!(upstream_url("/v1/embeddings"), Some(EMBEDDINGS_URL));
        assert_eq!(upstream_url("/v1/rerank"), Some(RERANK_URL));
        assert_eq!(upstream_url("/v1/chat/completions"), None);

        let all = curated_models(None);
        assert_eq!(all.len(), EMBEDDING_MODELS.len() + RERANK_MODELS.len());
        assert_eq!(all[0]["id"], "voyage-4-large");
        assert_eq!(all[0]["protocols"], json!(["embeddings"]));
        assert_eq!(all.last().unwrap()["protocols"], json!(["rerank"]));

        let filtered = curated_models(Some(&["rerank-3".to_string()]));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["id"], "rerank-3");

        assert_eq!(
            extract_action_name(&json!({ "call": { "action": "test_connection" } })),
            "test_connection"
        );
        assert_eq!(
            extract_action_name(&json!({ "action": "test_connection" })),
            "test_connection"
        );

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
