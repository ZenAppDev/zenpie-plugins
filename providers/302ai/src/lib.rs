//! `provider-302ai`：302.AI 模型聚合供应商（`provider` 多例槽位）。
//!
//! 对齐官方 `302ai` API 预设（`https://api.302.ai/v1` + `https://api.302.ai`），
//! 支持 OpenAI Chat Completions、OpenAI Responses、Anthropic Messages / `count_tokens`、
//! Google Gemini 原生协议（`/v1beta/models/...`）、Embeddings 与 Rerank。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, RERANK_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key, join_url,
    provider::{
        AuthMethodSpec, DEFAULT_ANTHROPIC_VERSION, ProviderDescriptor, auth_headers_for_path,
        gemini_native_auth_headers, is_gemini_native_path,
    },
};

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "302ai";
/// 上游主机名。
pub const API_HOST: &str = "api.302.ai";
/// OpenAI 兼容根地址。
pub const API_BASE: &str = "https://api.302.ai/v1";
/// Google Gemini 原生协议根地址。
pub const GEMINI_API_BASE: &str = "https://api.302.ai";
/// Chat Completions 上游地址。
pub const CHAT_URL: &str = "https://api.302.ai/v1/chat/completions";
/// OpenAI Responses 上游地址。
pub const RESPONSES_URL: &str = "https://api.302.ai/v1/responses";
/// Anthropic Messages 上游地址。
pub const MESSAGES_URL: &str = "https://api.302.ai/v1/messages";
/// Anthropic Token 计数上游地址。
pub const COUNT_TOKENS_URL: &str = "https://api.302.ai/v1/messages/count_tokens";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://api.302.ai/v1/embeddings";
/// Rerank 上游地址。
pub const RERANK_URL: &str = "https://api.302.ai/v1/rerank";
/// 模型列表地址。
pub const MODELS_URL: &str = "https://api.302.ai/v1/models";
/// 控制台地址。
pub const CONSOLE_URL: &str = "https://302.ai/api-keys/list";
/// 支持协议列表。
pub const PROTOCOLS: [&str; 4] = ["openai", "openai_responses", "anthropic", "gemini"];

fn is_safe_gateway_path(gateway_path: &str) -> bool {
    if gateway_path.is_empty()
        || !gateway_path.starts_with('/')
        || gateway_path.contains('#')
        || gateway_path.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return false;
    }
    let path_only = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path_only.contains("//") {
        return false;
    }
    let lower = path_only.to_ascii_lowercase();
    if lower.contains("%2f..") || lower.contains("..%2f") {
        return false;
    }
    !path_only.split('/').any(|seg| {
        seg == "."
            || seg == ".."
            || seg.eq_ignore_ascii_case("%2e")
            || seg.eq_ignore_ascii_case("%2e%2e")
    })
}

fn is_valid_gemini_gateway_path(gateway_path: &str) -> bool {
    if !is_safe_gateway_path(gateway_path) || !is_gemini_native_path(gateway_path) {
        return false;
    }
    let path_only = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path_only.ends_with('/') {
        return false;
    }
    if let Some(rest) = path_only
        .strip_prefix("/v1beta/models/")
        .or_else(|| path_only.strip_prefix("/v1/models/"))
    {
        return !rest.is_empty() && !rest.starts_with(':');
    }
    true
}

/// 判断给定 HTTP 方法是否允许访问指定网关路径（Gemini 原生路径允许 `POST` / `GET`，其余仅允许 `POST`）。
pub fn is_allowed_method(method: &str, gateway_path: &str) -> bool {
    if is_gemini_native_path(gateway_path) {
        method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
    } else {
        method.eq_ignore_ascii_case("POST")
    }
}

/// 网关路径 → 302.AI 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<String> {
    if !is_safe_gateway_path(gateway_path) {
        return None;
    }
    if is_valid_gemini_gateway_path(gateway_path) {
        return Some(join_url(GEMINI_API_BASE, gateway_path));
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL.to_string()),
        "/v1/responses" => Some(RESPONSES_URL.to_string()),
        "/v1/messages" => Some(MESSAGES_URL.to_string()),
        "/v1/messages/count_tokens" => Some(COUNT_TOKENS_URL.to_string()),
        EMBEDDINGS_PATH => Some(EMBEDDINGS_URL.to_string()),
        RERANK_PATH => Some(RERANK_URL.to_string()),
        _ => None,
    }
}

/// 组装转发给 302.AI 的请求头：
/// - Gemini 原生路径使用 `x-goog-api-key`；
/// - Anthropic 路径使用 `x-api-key` + `anthropic-version`；
/// - OpenAI Chat / Responses / Embeddings / Rerank 使用 `Authorization: Bearer`。
pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    if is_gemini_native_path(gateway_path) {
        gemini_native_auth_headers(client_headers, api_key)
    } else {
        auth_headers_for_path(
            client_headers,
            api_key,
            gateway_path,
            DEFAULT_ANTHROPIC_VERSION,
        )
    }
}

/// 校验 API Key。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "302.AI")
}

/// 解析 302.AI `/v1/models` 响应。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)
}

/// `list-providers` 载荷。
pub fn providers_payload() -> Value {
    Value::Array(vec![
        ProviderDescriptor::new(
            PROVIDER_ID,
            "302.AI",
            PROVIDER_ID,
            &PROTOCOLS,
            &["api_key"],
            false,
        )
        .brand_label("302.AI")
        .short_label("302.AI")
        .aliases(&["ai302", "302-ai"])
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
            {"type": "section", "title": "302.AI 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "302.AI 地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/responses", "openai_responses", RESPONSES_URL],
                    ["/v1/messages", "anthropic", MESSAGES_URL],
                    ["/v1/messages/count_tokens", "anthropic", COUNT_TOKENS_URL],
                    ["/v1beta/models/{model}:generateContent", "gemini", "https://api.302.ai/v1beta/models/{model}:generateContent"],
                    ["/v1beta/models/{model}:streamGenerateContent?alt=sse", "gemini", "https://api.302.ai/v1beta/models/{model}:streamGenerateContent?alt=sse"],
                    ["/v1/embeddings", "embeddings", EMBEDDINGS_URL],
                    ["/v1/rerank", "rerank", RERANK_URL]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "302.AI 密钥与选项",
            "description": "配置你的 302.AI API 密钥（加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "302.AI API 密钥",
                    "description": "可在 302.ai/api-keys/list 创建 API 密钥。",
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
                "description": "使用已保存的 API 密钥请求 302.AI 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "302.AI 已就绪 · 支持 OpenAI Chat / Responses、Anthropic Messages 与 Google Gemini",
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "OpenAI Chat · Responses · Anthropic · Gemini · Embeddings · Rerank", "tone": "neutral", "mono": false },
                { "label": "密钥标识", "value": "provider-302ai/302ai", "tone": "neutral", "mono": true }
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
    api_key_only_msg: "302.AI 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "302.AI 暂不提供统一余额查询接口",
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
                error_prefix: "获取 302.AI 模型列表失败",
            })?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())?))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            let gateway_path = str_of(req, "url");
            if !is_allowed_method(method, gateway_path) {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-302ai 不支持方法 `{method}` 访问 `{gateway_path}`"
                )));
            }
            let Some(url) = upstream_url(gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-302ai 不支持推理路径 `{gateway_path}`"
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
            let upper_method = method.to_ascii_uppercase();
            forward_inference_call(
                ForwardCall {
                    req,
                    method: &upper_method,
                    url: &url,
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
            "provider-302ai 不支持该操作",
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
            json!(["openai", "openai_responses", "anthropic", "gemini"])
        );

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
