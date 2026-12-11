//! `provider-xai`：xAI Grok 模型供应商插件（`provider` 多例槽位）。
//!
//! 支持 OpenAI Chat / Responses、Anthropic Messages 与 Embeddings 零拷贝句柄直通、
//! 实时模型目录拉取（含对话模型 `web_search` 能力与 `omit_include_sources` 差异标记）。

pub mod media;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, extract_model_protocols_and_apis, header, header_value,
    is_passthrough_protocol, without_headers,
};

pub use media::{
    IMAGE_EDITS_URL, IMAGES_URL, MediaRoute, VIDEO_GENERATIONS_URL, build_xai_image_request,
    build_xai_video_request, normalize_xai_video_status, parse_media_route,
    translate_xai_image_response, translate_xai_video_create_response,
    translate_xai_video_status_response, video_status_url,
};
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "xai";
/// xAI API 根地址。
pub const API_BASE: &str = "https://api.x.ai/v1";
/// OpenAI Chat 上游地址。
pub const CHAT_URL: &str = "https://api.x.ai/v1/chat/completions";
/// OpenAI Responses 上游地址。
pub const RESPONSES_URL: &str = "https://api.x.ai/v1/responses";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://api.x.ai/v1/embeddings";
/// Anthropic Messages 上游地址。
pub const MESSAGES_URL: &str = "https://api.x.ai/v1/messages";
/// 模型目录地址。
pub const MODELS_URL: &str = "https://api.x.ai/v1/models";
/// xAI 控制台地址。
pub const CONSOLE_URL: &str = "https://console.x.ai";
/// Anthropic 默认版本头。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 网关路径 → xAI 上游 URL。
pub fn upstream_url(gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(CHAT_URL),
        "/v1/responses" => Some(RESPONSES_URL),
        "/v1/messages" => Some(MESSAGES_URL),
        p if p == EMBEDDINGS_PATH => Some(EMBEDDINGS_URL),
        _ => None,
    }
}

/// 组装转发给 xAI 的请求头（剥离客户端凭据与逐跳头，保留原生 `User-Agent`）。
pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path == "/v1/messages" {
        headers.push(header("x-api-key", api_key));
        if header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", ANTHROPIC_VERSION));
        }
    } else {
        headers.push(header("authorization", &format!("Bearer {api_key}")));
    }
    headers
}

/// 校验 API Key 非空且不含空白或控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || key.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(PluginError::new(
            "unauthorized",
            "xAI API Key 格式无效（不能为空或包含空白字符）",
        ));
    }
    Ok(key.to_string())
}

/// 解析模型白名单设置。
pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    let arr = settings_val.get("models").and_then(Value::as_array)?;
    let list: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaKind {
    Image,
    Video,
}

fn classify_media_model(id: &str) -> Option<MediaKind> {
    let lower = id.trim().to_ascii_lowercase();
    if lower.starts_with("grok-imagine-video") || lower.contains("-video") {
        return Some(MediaKind::Video);
    }
    if lower.starts_with("grok-imagine-image")
        || lower.starts_with("grok-imagine")
        || lower.contains("-image")
    {
        return Some(MediaKind::Image);
    }
    None
}

fn is_non_chat_media_model(id: &str) -> bool {
    let lower = id.trim().to_ascii_lowercase();
    lower.contains("-tts") || lower.contains("-audio") || lower.contains("whisper")
}

/// 推理与媒体接口允许 `POST` 与 `GET`（具体路径方法合法性由路由表校验）。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 解析 xAI `/v1/models` 响应，为对话模型填充 `web_search` 元数据，为 Grok Imagine 生图/视频模型标注媒体协议。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in data {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if is_non_chat_media_model(id) {
            continue;
        }
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        if let Some(media_kind) = classify_media_model(id) {
            let (proto, modality, is_image, is_video) = match media_kind {
                MediaKind::Image => ("images", "image", true, false),
                MediaKind::Video => ("videos", "video", false, true),
            };
            out.push(json!({
                "id": id,
                "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
                "protocols": [proto],
                "supported_apis": [proto],
                "preferred_api": proto,
                "preferred_protocol": proto,
                "capabilities": {
                    "reasoning": false,
                    "tool_call": false,
                    "output_modalities": [modality],
                    "output": { "text": false, "image": is_image, "video": is_video },
                },
                "web_search": {
                    "protocols": [],
                    "with_function_tools": false,
                    "quirks": [],
                },
            }));
            continue;
        }
        let (mut protocols, supported_apis) = extract_model_protocols_and_apis(id, obj);
        let pure_passthrough =
            !protocols.is_empty() && protocols.iter().all(|p| is_passthrough_protocol(p));
        if pure_passthrough {
            let mut entry = json!({
                "id": id,
                "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
                "protocols": protocols,
            });
            if !supported_apis.is_empty() {
                entry["supported_apis"] = json!(supported_apis);
            }
            out.push(entry);
            continue;
        }
        if protocols.is_empty() {
            protocols = PROTOCOLS.iter().map(|p| (*p).to_string()).collect();
        }
        let lower = id.to_ascii_lowercase();
        let is_reasoning =
            lower.contains("mini") || lower.contains("reasoning") || lower.contains("grok-4");
        let supports_images = lower.contains("vision") || lower.contains("grok-4");
        let mut entry = json!({
            "id": id,
            "name": obj.get("name").and_then(Value::as_str).unwrap_or(id),
            "protocols": protocols,
            "capabilities": {
                "reasoning": is_reasoning,
                "supports_images": supports_images,
                "tool_call": true,
            },
            "web_search": {
                "protocols": ["openai_responses"],
                "with_function_tools": true,
                "quirks": ["omit_include_sources"],
            },
        });
        if !supported_apis.is_empty() {
            entry["supported_apis"] = json!(supported_apis);
        }
        out.push(entry);
    }
    out
}

/// 声明式设置页（`zenpie-decl 1.1`）。
pub fn describe(settings_val: &Value) -> Value {
    let allowlist_count = parse_allowlist(settings_val).map_or(0, |l| l.len());
    let filter_summary = if allowlist_count == 0 {
        "全部模型".to_string()
    } else {
        format!("白名单 {allowlist_count} 个")
    };
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "xAI Grok 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "xAI 上游地址"], "rows": [
                    ["/v1/chat/completions", "openai", CHAT_URL],
                    ["/v1/responses", "openai_responses", RESPONSES_URL],
                    ["/v1/messages", "anthropic", MESSAGES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL]
                ]},
                {"type": "form", "children": [
                    {"type": "link", "label": "xAI 控制台（console.x.ai）", "url": CONSOLE_URL}
                ]}
            ]}
        ],
        "config_schema": {
            "title": "xAI Grok 密钥与选项",
            "description": "配置你的 xAI API 密钥（将加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "xAI API 密钥",
                    "description": "在 console.x.ai 创建的 xai-... API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "xai-..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空则展示全部可用模型）。",
                    "group": "模型筛选",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用已保存的 API 密钥请求 xAI 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("xAI Grok 已就绪 · {filter_summary}"),
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": "api.x.ai", "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "OpenAI · Responses · Anthropic · Embeddings", "tone": "neutral", "mono": false },
                { "label": "密钥标识", "value": "provider-xai/xai", "tone": "neutral", "mono": true }
            ],
            "notices": []
        }
    })
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", api_key_only);
zenpie_plugin::export!("provider", "finish", api_key_only);
zenpie_plugin::export!("provider", "refresh", api_key_only);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", quota_unsupported);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "xAI Grok 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn quota_unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "xAI Grok 暂不支持通过 API 查询账户配额，请前往 console.x.ai 查看用量与余额",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": "xAI Grok",
        "kind": PROVIDER_ID,
        "protocols": PROTOCOLS,
        "auth": ["api_key"],
        "quota_supported": false,
    }])))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        key_outcome, retry_after_ms, str_of,
        wasm::{acquire_key, bearer_json_headers, http, report_send_failure, settings},
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        let pool = str_of(&args["cred"], "pool");
        if pool.is_empty() {
            PROVIDER_ID.to_string()
        } else {
            pool.to_string()
        }
    }

    fn acquire_valid(pool: &str) -> Result<(String, String), PluginError> {
        let (key_id, secret) = acquire_key(pool)?;
        match check_key(&secret) {
            Ok(key) => Ok((key_id, key)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let allowlist = parse_allowlist(&settings("default"));
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid(&pool)?;
            let (status, headers, body) = match http(
                "GET",
                MODELS_URL,
                bearer_json_headers(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(match outcome {
                    "unauthorized" => {
                        PluginError::new("unauthorized", format!("xAI 返回 {status}"))
                    }
                    "quota-exhausted" | "rate-limited" => {
                        PluginError::quota_exhausted("xAI 限流", retry)
                    }
                    _ => PluginError::internal(format!("获取 xAI 模型列表失败：HTTP {status}")),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("xAI 模型列表不是合法 JSON"))?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())))
        })())
    }

    fn json_response(status: u16, body: &Value) -> Value {
        let bytes = serde_json::to_vec(body).unwrap_or_default();
        let handle = host::body_from_bytes(&bytes);
        json!({
            "status": status,
            "headers": [header("content-type", "application/json")],
            "body": handle,
        })
    }

    fn drop_req_body(req: &Value) {
        if let Some(handle) = req.get("body").and_then(Value::as_u64) {
            host::body_drop(handle as u32);
        }
    }

    fn read_req_json(req: &Value) -> Result<Value, PluginError> {
        let Some(handle) = req.get("body").and_then(Value::as_u64) else {
            return Ok(json!({}));
        };
        let raw = host::body_read_all(handle as u32)?;
        serde_json::from_slice(&raw)
            .map_err(|_| PluginError::invalid_input("媒体请求体必须是合法 JSON"))
    }

    fn send_xai_json(
        method: &str,
        url: &str,
        key: &str,
        body: Option<&Value>,
        timeout_ms: u32,
        pool: &str,
        key_id: &str,
    ) -> Result<(u16, Value), PluginError> {
        let (status, headers, parsed) = match zenpie_plugins_kit::wasm::http_json(
            method,
            url,
            vec![header("authorization", &format!("Bearer {key}"))],
            body,
            timeout_ms,
        ) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(pool, key_id, &e);
                return Err(e);
            }
        };
        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        host::keypool_report(pool, key_id, outcome, retry);
        Ok((status, parsed))
    }

    fn call_media(
        route: MediaRoute,
        req: &Value,
        pool: &str,
        key_id: &str,
        key: &str,
    ) -> Result<Value, PluginError> {
        let timeout_ms = req
            .get("timeout-ms")
            .and_then(Value::as_u64)
            .unwrap_or(CALL_TIMEOUT_MS)
            .min(u32::MAX as u64) as u32;
        match route {
            MediaRoute::ImageGenerations | MediaRoute::ImageEdits => {
                let is_edit = matches!(route, MediaRoute::ImageEdits);
                let req_json = read_req_json(req)?;
                let model = req_json
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("grok-imagine-image")
                    .to_string();
                let body = build_xai_image_request(&req_json, is_edit)?;
                let url = if is_edit { IMAGE_EDITS_URL } else { IMAGES_URL };
                let (status, upstream) =
                    send_xai_json("POST", url, key, Some(&body), timeout_ms, pool, key_id)?;
                if status >= 400 {
                    return Ok(json_response(status, &upstream));
                }
                Ok(json_response(
                    200,
                    &translate_xai_image_response(&model, &upstream),
                ))
            }
            MediaRoute::VideoCreate => {
                let req_json = read_req_json(req)?;
                let model = req_json
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("grok-imagine-video")
                    .to_string();
                let body = build_xai_video_request(&req_json)?;
                let (status, upstream) = send_xai_json(
                    "POST",
                    VIDEO_GENERATIONS_URL,
                    key,
                    Some(&body),
                    timeout_ms,
                    pool,
                    key_id,
                )?;
                if status >= 400 {
                    return Ok(json_response(status, &upstream));
                }
                let normalized = translate_xai_video_create_response(&model, &upstream)?;
                Ok(json_response(200, &normalized))
            }
            MediaRoute::VideoStatus(id) => {
                drop_req_body(req);
                let url = video_status_url(&id);
                let (status, upstream) =
                    send_xai_json("GET", &url, key, None, timeout_ms, pool, key_id)?;
                if status >= 400 {
                    return Ok(json_response(status, &upstream));
                }
                Ok(json_response(
                    200,
                    &translate_xai_video_status_response(&id, &upstream),
                ))
            }
            MediaRoute::VideoContent(id) => {
                drop_req_body(req);
                let url = video_status_url(&id);
                let (status, upstream) =
                    send_xai_json("GET", &url, key, None, timeout_ms, pool, key_id)?;
                if status >= 400 {
                    return Ok(json_response(status, &upstream));
                }
                let normalized = translate_xai_video_status_response(&id, &upstream);
                let Some(video_url) = normalized.get("video_url").and_then(Value::as_str) else {
                    return Ok(json_response(
                        409,
                        &json!({"error": {"message": "视频尚未生成完成或缺少下载地址"}}),
                    ));
                };
                if !video_url.starts_with("https://") {
                    return Err(PluginError::internal("xAI 返回了非 HTTPS 视频地址"));
                }
                let mut dl_headers = Vec::new();
                if let Some(range) = header_value(&req["headers"], "range") {
                    dl_headers.push(header("range", &range));
                }
                if video_url.starts_with("https://api.x.ai/") {
                    dl_headers.push(header("authorization", &format!("Bearer {key}")));
                }
                let resp = match host::http_send(&json!({
                    "method": "GET",
                    "url": video_url,
                    "headers": dl_headers,
                    "body": Value::Null,
                    "timeout-ms": timeout_ms,
                })) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(pool, key_id, &e);
                        return Err(e);
                    }
                };
                Ok(resp)
            }
        }
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !is_allowed_inference_method(method) {
                return Err(PluginError::invalid_input(format!(
                    "provider-xai 推理接口只支持 POST / GET，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            if let Some(route) = parse_media_route(method, gateway_path) {
                let pool = pool_of(&args);
                let (key_id, key) = acquire_valid(&pool)?;
                return call_media(route, req, &pool, &key_id, &key);
            }
            if !method.eq_ignore_ascii_case("POST") {
                return Err(PluginError::invalid_input(format!(
                    "provider-xai 对话接口 `{gateway_path}` 只支持 POST，收到 `{method}`"
                )));
            }
            let url = upstream_url(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!("provider-xai 不支持推理路径 `{gateway_path}`"))
            })?;
            let pool = pool_of(&args);
            let (key_id, key) = acquire_valid(&pool)?;
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &key, gateway_path),
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": req.get("timeout-ms").and_then(Value::as_u64).unwrap_or(CALL_TIMEOUT_MS),
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);
            Ok(resp)
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return api_key_only(args);
        }
        let Some(reply) = models(json!({ "provider-id": PROVIDER_ID, "cred": {} })) else {
            return result(Err(PluginError::internal("测试连接未返回结果")));
        };
        match zenpie_plugin::unwrap_result(reply) {
            Ok(list) => {
                let count = list.as_array().map_or(0, Vec::len);
                result(Ok(json!({
                    "ok": true,
                    "provider_id": PROVIDER_ID,
                    "models_count": count,
                    "message": format!("已连接到 xAI Grok（获取到 {count} 个可用模型）。"),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, models, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };

    #[test]
    fn routing_web_search_and_ui_decl_validate() {
        assert_eq!(upstream_url("/v1/chat/completions"), Some(CHAT_URL));
        assert_eq!(upstream_url("/v1/responses"), Some(RESPONSES_URL));
        assert_eq!(upstream_url("/v1/messages"), Some(MESSAGES_URL));
        assert_eq!(upstream_url(EMBEDDINGS_PATH), Some(EMBEDDINGS_URL));
        assert_eq!(upstream_url("/v1/rerank"), None);

        let catalog = parse_models(
            &json!({
                "data": [
                    {"id": "grok-4"},
                    {"id": "grok-2-image-1212"},
                    {"id": "grok-imagine-image"},
                    {"id": "grok-imagine-video"},
                    {"id": "grok-embed-1", "supported_apis": ["embeddings"]},
                    {"id": "grok-tts-1"}
                ]
            }),
            None,
        );
        assert_eq!(catalog.len(), 5);
        assert_eq!(
            catalog[0]["web_search"],
            json!({
                "protocols": ["openai_responses"],
                "with_function_tools": true,
                "quirks": ["omit_include_sources"]
            })
        );
        for img in [&catalog[1], &catalog[2]] {
            assert_eq!(img["protocols"], json!(["images"]));
            assert_eq!(img["supported_apis"], json!(["images"]));
            assert_eq!(img["preferred_api"], json!("images"));
            assert_eq!(img["preferred_protocol"], json!("images"));
            assert_eq!(img["capabilities"]["output_modalities"], json!(["image"]));
            assert_eq!(
                img["capabilities"]["output"],
                json!({"text": false, "image": true, "video": false})
            );
            assert_eq!(
                img["web_search"],
                json!({"protocols": [], "with_function_tools": false, "quirks": []})
            );
        }
        assert_eq!(catalog[3]["protocols"], json!(["videos"]));
        assert_eq!(catalog[3]["supported_apis"], json!(["videos"]));
        assert_eq!(catalog[3]["preferred_api"], json!("videos"));
        assert_eq!(catalog[3]["preferred_protocol"], json!("videos"));
        assert_eq!(
            catalog[3]["capabilities"]["output_modalities"],
            json!(["video"])
        );
        assert_eq!(
            catalog[3]["capabilities"]["output"],
            json!({"text": false, "image": false, "video": true})
        );
        assert_eq!(catalog[4]["protocols"], json!(["embeddings"]));
        assert!(catalog[4].get("web_search").is_none());

        // Media routing & Grok Imagine translations
        assert_eq!(
            parse_media_route("POST", "/v1/images/generations"),
            Some(MediaRoute::ImageGenerations)
        );
        assert_eq!(
            parse_media_route("POST", "/v1/videos"),
            Some(MediaRoute::VideoCreate)
        );
        assert_eq!(
            parse_media_route("GET", "/v1/videos/req-1"),
            Some(MediaRoute::VideoStatus("req-1".into()))
        );
        assert_eq!(
            parse_media_route("GET", "/v1/videos/req-1/content"),
            Some(MediaRoute::VideoContent("req-1".into()))
        );
        assert_eq!(
            video_status_url("req-1"),
            "https://api.x.ai/v1/videos/req-1"
        );

        let img_req = build_xai_image_request(
            &json!({"model": "grok-imagine-image", "prompt": "mars base", "size": "1280x720"}),
            false,
        )
        .expect("img req");
        assert_eq!(img_req["aspect_ratio"], "16:9");
        assert_eq!(img_req["response_format"], "b64_json");

        let img_resp = translate_xai_image_response(
            "grok-imagine-image",
            &json!({"data": [{"b64_json": "iVBORw0KGgo=", "revised_prompt": "mars"}]}),
        );
        assert_eq!(img_resp["data"][0]["mime_type"], "image/png");
        assert_eq!(img_resp["data"][0]["revised_prompt"], "mars");

        let vid_req = build_xai_video_request(&json!({
            "model": "grok-imagine-video",
            "prompt": "rocket launch",
            "seconds": 5,
            "size": "1280x720",
            "input_reference": {"image_url": "https://example.com/pad.png"}
        }))
        .expect("vid req");
        assert_eq!(vid_req["duration"], 5);
        assert_eq!(vid_req["aspect_ratio"], "16:9");
        assert_eq!(vid_req["image"]["url"], "https://example.com/pad.png");

        let created = translate_xai_video_create_response(
            "grok-imagine-video",
            &json!({"request_id": "xai-vid-1"}),
        )
        .expect("vid create");
        assert_eq!(created["id"], "xai-vid-1");
        assert_eq!(created["status"], "queued");

        assert_eq!(normalize_xai_video_status("done"), "completed");
        assert_eq!(normalize_xai_video_status("pending"), "queued");
        assert_eq!(normalize_xai_video_status("expired"), "failed");

        let polled = translate_xai_video_status_response(
            "xai-vid-1",
            &json!({
                "status": "done",
                "video": {"url": "https://vidgen.x.ai/out.mp4", "duration": 5}
            }),
        );
        assert_eq!(polled["status"], "completed");
        assert_eq!(polled["seconds"], "5");
        assert_eq!(polled["video_url"], "https://vidgen.x.ai/out.mp4");

        let ui: PluginUiDescribe = serde_json::from_value(describe(&json!({}))).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
