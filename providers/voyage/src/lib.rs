//! `provider-voyage`：Voyage AI 向量嵌入与重排供应商（`provider` 多例槽位）。
//!
//! 对齐 `yetone/magpie` `voyage` 预设（`https://api.voyageai.com/v1`），
//! 支持 `/v1/embeddings` 与 `/v1/rerank` 零拷贝直通以及内置模型清单。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, RERANK_PATH, check_non_blank_key,
    provider::{AuthMethodSpec, ProviderDescriptor, bearer_auth_headers},
};

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "voyage";
/// 上游主机名。
pub const API_HOST: &str = "api.voyageai.com";
/// API 根地址。
pub const API_BASE: &str = "https://api.voyageai.com/v1";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://api.voyageai.com/v1/embeddings";
/// Rerank 上游地址。
pub const RERANK_URL: &str = "https://api.voyageai.com/v1/rerank";
/// 控制台地址。
pub const CONSOLE_URL: &str = "https://dashboard.voyageai.com/organization/api-keys";
/// 支持协议列表。
pub const PROTOCOLS: [&str; 2] = ["embeddings", "rerank"];

/// 内置 Voyage 向量嵌入模型列表（对齐 `magpie` `presets.go`）。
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

/// 内置 Voyage 文档重排模型列表（对齐 `magpie` `presets.go`）。
pub const RERANK_MODELS: &[&str] = &["rerank-3", "rerank-3-lite", "rerank-2.5", "rerank-2.5-lite"];

/// 网关路径 → Voyage AI 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        EMBEDDINGS_PATH => Some(EMBEDDINGS_URL),
        RERANK_PATH => Some(RERANK_URL),
        _ => None,
    }
}

/// 组装转发给 Voyage AI 的鉴权头。
pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    bearer_auth_headers(client_headers, api_key)
}

/// 校验 Voyage AI API Key。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "Voyage AI")
}

/// 返回内置 Embeddings 与 Rerank 模型清单（应用可选白名单）。
pub fn curated_models(allowlist: Option<&[String]>) -> Vec<Value> {
    let mut out = Vec::with_capacity(EMBEDDING_MODELS.len() + RERANK_MODELS.len());
    for id in EMBEDDING_MODELS {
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
            "protocols": ["embeddings"],
            "supported_apis": ["embeddings"],
        }));
    }
    for id in RERANK_MODELS {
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
            "protocols": ["rerank"],
            "supported_apis": ["rerank"],
        }));
    }
    out
}

/// `list-providers` 载荷。
pub fn providers_payload() -> Value {
    Value::Array(vec![
        ProviderDescriptor::new(
            PROVIDER_ID,
            "Voyage AI",
            PROVIDER_ID,
            &PROTOCOLS,
            &["api_key"],
            false,
        )
        .brand_label("Voyage AI")
        .short_label("Voyage")
        .aliases(&["voyageai", "voyage-ai"])
        .default_base_url(API_BASE)
        .key_prefixes(&["pa-"])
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
            {"type": "section", "title": "Voyage AI 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "Voyage AI 地址"], "rows": [
                    ["/v1/embeddings", "embeddings", EMBEDDINGS_URL],
                    ["/v1/rerank", "rerank", RERANK_URL]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Voyage AI 密钥与选项",
            "description": "配置你的 Voyage AI API 密钥（用于向量嵌入与文档重排）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Voyage AI API 密钥",
                    "description": "可在 dashboard.voyageai.com/organization/api-keys 创建密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "pa-..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的 Embeddings / Rerank 模型。",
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
                "description": "向 Voyage AI 发送轻量嵌入探测请求验证 API 密钥。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Voyage AI 已就绪 · 专用 Embeddings 与 Rerank",
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true },
                { "label": "密钥标识", "value": "provider-voyage/voyage", "tone": "neutral", "mono": true }
            ],
            "notices": []
        }
    })
}

/// 从 `ui-decl#invoke-action` 参数中提取动作名（兼容包裹在 `call` 对象内与平铺两种形态）。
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
        header, key_outcome,
        provider::parse_simple_allowlist,
        str_of,
        wasm::{
            ForwardCall, KeyedJsonReq, acquire_valid_key, drop_req_body, fetch_json_with_keypool,
            forward_inference_call, pool_of as kit_pool_of, settings,
        },
    };

    const PROBE_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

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
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-voyage 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-voyage 仅支持 /v1/embeddings 与 /v1/rerank，收到 `{gateway_path}`"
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
                headers: vec![
                    header("accept", "application/json"),
                    header("content-type", "application/json"),
                    header("authorization", &format!("Bearer {key}")),
                ],
                body: Some(&probe_body),
                timeout_ms: PROBE_TIMEOUT_MS,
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
