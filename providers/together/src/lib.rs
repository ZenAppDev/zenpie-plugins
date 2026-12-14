//! `provider-together`：Together AI 模型供应商（`provider` 多例槽位）。
//!
//! 对齐 `yetone/magpie` `together` 预设（`https://api.together.xyz/v1`），
//! 支持 OpenAI Chat Completions、Embeddings、Rerank 零拷贝直通及 `/v1/models` 拉取。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, RERANK_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key,
    provider::{AuthMethodSpec, ProviderDescriptor, bearer_auth_headers},
};

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "together";
/// 上游主机名。
pub const API_HOST: &str = "api.together.xyz";
/// OpenAI 兼容根地址。
pub const API_BASE: &str = "https://api.together.xyz/v1";
/// Chat Completions 上游地址。
pub const CHAT_URL: &str = "https://api.together.xyz/v1/chat/completions";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://api.together.xyz/v1/embeddings";
/// Rerank 上游地址。
pub const RERANK_URL: &str = "https://api.together.xyz/v1/rerank";
/// 模型列表地址。
pub const MODELS_URL: &str = "https://api.together.xyz/v1/models";
/// 控制台地址。
pub const CONSOLE_URL: &str = "https://api.together.ai/settings/api-keys";
/// 支持协议列表。
pub const PROTOCOLS: [&str; 1] = ["openai"];

/// 网关路径 → Together AI 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL),
        EMBEDDINGS_PATH => Some(EMBEDDINGS_URL),
        RERANK_PATH => Some(RERANK_URL),
        _ => None,
    }
}

/// 组装转发给 Together AI 的鉴权头。
pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    bearer_auth_headers(client_headers, api_key)
}

/// 校验 API Key 非空且无空白/控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "Together AI")
}

/// 解析 Together AI `/v1/models` 响应（兼容顶层数组与 `{data: [...]}`，并识别 `type: embedding/rerank`）。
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
                obj.insert("protocols".into(), json!(["embeddings"]));
                obj.insert("supported_apis".into(), json!(["embeddings"]));
                obj.remove("reasoning_efforts");
                obj.remove("default_reasoning_effort");
            }
            Some("rerank" | "reranker") => {
                obj.insert("protocols".into(), json!(["rerank"]));
                obj.insert("supported_apis".into(), json!(["rerank"]));
                obj.remove("reasoning_efforts");
                obj.remove("default_reasoning_effort");
            }
            _ => {}
        }
    }
    Ok(parsed)
}

/// `list-providers` 载荷。
pub fn providers_payload() -> Value {
    Value::Array(vec![
        ProviderDescriptor::new(
            PROVIDER_ID,
            "Together AI",
            PROVIDER_ID,
            &PROTOCOLS,
            &["api_key"],
            false,
        )
        .brand_label("Together AI")
        .short_label("Together")
        .aliases(&["togetherai", "together-ai"])
        .default_base_url(API_BASE)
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
            {"type": "section", "title": "Together AI 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "Together AI 地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/embeddings", "embeddings", EMBEDDINGS_URL],
                    ["/v1/rerank", "rerank", RERANK_URL]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Together AI 密钥与选项",
            "description": "配置你的 Together AI API 密钥（加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Together AI API 密钥",
                    "description": "可在 api.together.ai/settings/api-keys 创建 API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "tgp_v1_..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空展示全部可用模型）。",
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
                "description": "使用已保存的 API 密钥请求 Together AI 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Together AI 已就绪 · 支持 OpenAI Chat / Embeddings / Rerank",
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true },
                { "label": "密钥标识", "value": "provider-together/together", "tone": "neutral", "mono": true }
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
    api_key_only_msg: "Together AI 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "Together AI 暂不提供统一余额查询接口",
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
                error_prefix: "获取 Together AI 模型列表失败",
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
                    "provider-together 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-together 不支持推理路径 `{gateway_path}`"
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
                    headers: auth_headers(&req["headers"], &key),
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
            "provider-together 不支持该操作",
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
        assert_eq!(upstream_url("/v1/embeddings"), Some(EMBEDDINGS_URL));
        assert_eq!(upstream_url("/v1/rerank"), Some(RERANK_URL));
        assert_eq!(upstream_url("/v1/responses"), None);

        // Together returns a top-level array on /v1/models with `type` classification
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
