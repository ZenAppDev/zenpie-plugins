//! `provider-gemini`：Google Gemini 官方模型供应商（`provider` 多例槽位）。
//!
//! 同时支持三类上游入口：
//! - Gemini 原生协议（`/v1beta/models/{model}:generateContent`、`:streamGenerateContent?alt=sse`、
//!   `:countTokens` 等）：零拷贝句柄直通 `https://generativelanguage.googleapis.com{gateway_path}`，
//!   使用 `x-goog-api-key` 鉴权并原样保留 `User-Agent`、`x-goog-api-client` 等客户端头；
//! - OpenAI 兼容协议（`POST /v1/chat/completions`、`POST /v1/embeddings`）：零拷贝直通
//!   `https://generativelanguage.googleapis.com/v1beta/openai/{chat/completions|embeddings}`，
//!   使用 `Authorization: Bearer <key>` 鉴权；
//! - 规范媒体协议（`/v1/images/generations`、`/v1/images/edits`、`/v1/videos`、`GET /v1/videos/{id}`、
//!   `GET /v1/videos/{id}/content`）：通过 `zenpie-plugins-kit` 转换为 Imagen `:predict`、
//!   Nano Banana / Gemini 多模态 `:generateContent` 与 Veo `:predictLongRunning` / 轮询 / 零拷贝视频流下载。

#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    catalog::{parse_gemini_native_models, parse_openai_compatible_models},
    check_non_blank_key, join_url,
    media::parse_media_route_with_operation_id,
    provider::{
        AuthMethodSpec, ProviderDescriptor, bearer_auth_headers, gemini_native_auth_headers,
        parse_simple_allowlist,
    },
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;
pub use zenpie_plugins_kit::media::{
    MediaRoute, build_gemini_image_request, build_gemini_veo_create_request,
    gemini_veo_operation_url, gemini_video_download_url, translate_gemini_image_response,
    translate_gemini_veo_create_response, translate_gemini_veo_status_response,
};
pub use zenpie_plugins_kit::provider::{
    gemini_api_root, is_allowed_inference_method, is_gemini_native_path,
};

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "gemini";
/// Google Gemini 官方 API 根地址。
pub const API_BASE: &str = "https://generativelanguage.googleapis.com";
/// Google Gemini 官方主机名。
pub const API_HOST: &str = "generativelanguage.googleapis.com";
/// Google Gemini 原生模型目录地址。
pub const MODELS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";
/// OpenAI 兼容 Chat Completions 上游地址。
pub const CHAT_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions";
/// OpenAI 兼容 Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str =
    "https://generativelanguage.googleapis.com/v1beta/openai/embeddings";
/// Google AI Studio API 密钥控制台地址。
pub const CONSOLE_URL: &str = "https://aistudio.google.com/apikey";
/// 支持的对外协议列表。
pub const PROTOCOLS: [&str; 2] = ["gemini", "openai"];

/// 解析规范媒体路由（支持 URL 编码的 Veo 异步操作名）。
pub fn parse_media_route(method: &str, gateway_path: &str) -> Option<MediaRoute> {
    parse_media_route_with_operation_id(method, gateway_path, true)
}

fn is_safe_gateway_path(gateway_path: &str) -> bool {
    if gateway_path.is_empty()
        || !gateway_path.starts_with('/')
        || gateway_path.contains('#')
        || gateway_path.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return false;
    }
    let path_only = gateway_path.split('?').next().unwrap_or(gateway_path);
    !path_only.split('/').any(|seg| seg == "..")
}

/// 网关路径与 HTTP 方法 → Google Gemini 直通上游 URL（不含规范媒体转换路由）。
///
/// - Gemini 原生路径（如 `/v1beta/models/{m}:generateContent`、`:streamGenerateContent?alt=sse`、
///   `:countTokens`）：允许 `POST` / `GET`，映射至 `https://generativelanguage.googleapis.com{gateway_path}`；
/// - OpenAI 兼容路径（`POST /v1/chat/completions`、`POST /v1/embeddings`）：
///   映射至 `https://generativelanguage.googleapis.com/v1beta/openai/{chat/completions|embeddings}`。
pub fn upstream_url(method: &str, gateway_path: &str) -> Option<String> {
    if !is_safe_gateway_path(gateway_path) || !is_allowed_inference_method(method, gateway_path) {
        return None;
    }
    if is_gemini_native_path(gateway_path) {
        return Some(join_url(API_BASE, gateway_path));
    }
    if !method.eq_ignore_ascii_case("POST") {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL.to_string()),
        "/v1/embeddings" => Some(EMBEDDINGS_URL.to_string()),
        _ => None,
    }
}

/// 按网关路径组装转发给 Google Gemini 的鉴权请求头。
///
/// - Gemini 原生路径使用 `x-goog-api-key`（保留 `User-Agent`、`x-goog-api-client` 等客户端头）；
/// - OpenAI 兼容路径使用 `Authorization: Bearer <key>`。
pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    if is_gemini_native_path(gateway_path) {
        gemini_native_auth_headers(client_headers, api_key)
    } else {
        bearer_auth_headers(client_headers, api_key)
    }
}

/// 校验 API Key 非空且不含空白/控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "Google Gemini")
}

/// 解析 Google Gemini 模型目录响应（优先解析原生 `models[]`，兼容回退 OpenAI `data[]` 或顶层数组）。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    if body.get("models").and_then(Value::as_array).is_some() {
        parse_gemini_native_models(body, &PROTOCOLS, API_HOST, allowlist)
    } else if body.get("data").and_then(Value::as_array).is_some() || body.is_array() {
        parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, true, allowlist)
    } else {
        Err(PluginError::internal(
            "Google Gemini 模型列表缺少 models 或 data 数组",
        ))
    }
}

/// 声明式设置页（`zenpie-decl 1.1` `config_schema` / `actions` / `status`）。
pub fn describe(settings_val: &Value) -> Value {
    let allowlist_count = parse_simple_allowlist(settings_val).map_or(0, |list| list.len());
    let filter_summary = if allowlist_count == 0 {
        "全部可用模型".to_string()
    } else {
        format!("白名单 {allowlist_count} 个模型")
    };
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Google Gemini 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "Google Gemini 上游地址"], "rows": [
                    ["/v1beta/models/{model}:generateContent", "gemini", "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"],
                    ["/v1beta/models/{model}:streamGenerateContent?alt=sse", "gemini", "https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent?alt=sse"],
                    ["/v1beta/models/{model}:countTokens", "gemini", "https://generativelanguage.googleapis.com/v1beta/models/{model}:countTokens"],
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/embeddings", "embeddings", EMBEDDINGS_URL],
                    ["/v1/images/generations · /edits", "images", "Imagen :predict / Nano Banana :generateContent"],
                    ["/v1/videos · /{id} · /{id}/content", "videos", "Veo :predictLongRunning · 轮询 · 视频流直通"]
                ]},
                {"type": "form", "children": [
                    {"type": "link", "label": "Google AI Studio API 密钥控制台（aistudio.google.com/apikey）", "url": CONSOLE_URL}
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Google Gemini 密钥与选项",
            "description": "配置你的 Google Gemini API 密钥（将加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Google Gemini API 密钥",
                    "description": "可在 Google AI Studio（aistudio.google.com/apikey）创建 API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "AIza..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（如 gemini-2.5-pro，留空则展示全部可用模型）。",
                    "group": "高级选项",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用已保存的 API 密钥请求 Google Gemini 原生模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Google Gemini 已就绪 · {filter_summary}"),
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "Gemini 原生 · OpenAI 兼容 · Imagen / Veo", "tone": "neutral", "mono": false },
                { "label": "密钥标识", "value": "provider-gemini/gemini", "tone": "neutral", "mono": true }
            ],
            "notices": []
        }
    })
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "Google Gemini 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "Google Gemini 官方 API 暂不提供余额/配额查询接口，请前往 Google AI Studio 查看用量",
);

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(Value::Array(vec![
        ProviderDescriptor::new(
            PROVIDER_ID,
            "Google Gemini",
            PROVIDER_ID,
            &PROTOCOLS,
            &["api_key"],
            false,
        )
        .brand_label("Google Gemini")
        .short_label("Gemini")
        .aliases(&["google", "google-gemini"])
        .default_base_url(API_BASE)
        .key_prefixes(&["AIza"])
        .console_url(CONSOLE_URL)
        .auth_methods(&[AuthMethodSpec::api_key()])
        .into_value(),
    ])))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugins_kit::{
        header, key_outcome, str_of,
        wasm::{
            ForwardCall, KeyedJsonReq, acquire_valid_key, call_gemini_media, drop_req_body,
            fetch_json_with_keypool, forward_inference_call, pool_of as kit_pool_of,
            run_test_connection, settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        kit_pool_of(args, PROVIDER_ID)
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let pool = pool_of(&args);
            let cfg = settings("default");
            let allowlist = parse_simple_allowlist(&cfg);
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;
            let parsed = fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: MODELS_URL,
                headers: vec![
                    header("accept", "application/json"),
                    header("x-goog-api-key", &key),
                ],
                body: None,
                timeout_ms: METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: "获取 Google Gemini 模型列表失败",
            })?;
            Ok(Value::Array(parse_models(&parsed, allowlist.as_deref())?))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            let gateway_path = str_of(req, "url");
            if !is_allowed_inference_method(method, gateway_path) {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-gemini 不支持方法 `{method}` 访问 `{gateway_path}`"
                )));
            }
            let media_route = parse_media_route(method, gateway_path);
            let passthrough_url = if media_route.is_none() {
                match upstream_url(method, gateway_path) {
                    Some(url) => Some(url),
                    None => {
                        drop_req_body(req);
                        return Err(PluginError::invalid_input(format!(
                            "provider-gemini 不支持推理路径 `{gateway_path}`（方法 `{method}`）"
                        )));
                    }
                }
            } else {
                None
            };

            let pool = pool_of(&args);
            let (key_id, key) = match acquire_valid_key(&pool, check_key) {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };

            if let Some(route) = media_route {
                return call_gemini_media(API_BASE, route, req, &pool, Some(&key_id), Some(&key));
            }

            let url = passthrough_url.unwrap_or_default();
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

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        run_test_connection(
            &args,
            &[PROVIDER_ID],
            "provider-gemini 不支持该操作",
            |pid| models(json!({ "provider-id": pid, "cred": {} })),
        )
    }
}
