//! `provider-openai`：OpenAI 官方模型供应商插件（`provider` 多例槽位）。
//!
//! 仅直连 `https://api.openai.com`，支持 OpenAI Chat Completions、Responses、Embeddings
//! 以及规范媒体接口（Images / Videos）的严格白名单零拷贝 `BodyHandle` 直通，
//! 提供实时模型目录拉取（含推理档位、专用媒体分类与原生联网搜索能力推断）及可选
//! `openai-organization` / `openai-project` 组织与项目请求头补充。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, STRIPPED_HEADERS,
    catalog::parse_openai_compatible_models,
    check_non_blank_key, header, header_value,
    media::{IMAGES_EDITS_PATH, IMAGES_GENERATIONS_PATH, VIDEOS_PATH, valid_media_segment_id},
    provider::parse_simple_allowlist,
    without_headers,
};

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "openai";
/// OpenAI 官方 API 根地址。
pub const API_BASE: &str = "https://api.openai.com";
/// OpenAI 官方上游主机名。
pub const API_HOST: &str = "api.openai.com";
/// OpenAI Chat Completions 网关路径。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// OpenAI Responses 网关路径。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// OpenAI Chat Completions 上游地址。
pub const CHAT_URL: &str = "https://api.openai.com/v1/chat/completions";
/// OpenAI Responses 上游地址。
pub const RESPONSES_URL: &str = "https://api.openai.com/v1/responses";
/// OpenAI Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://api.openai.com/v1/embeddings";
/// OpenAI Images Generations 上游地址。
pub const IMAGES_GENERATIONS_URL: &str = "https://api.openai.com/v1/images/generations";
/// OpenAI Images Edits 上游地址。
pub const IMAGES_EDITS_URL: &str = "https://api.openai.com/v1/images/edits";
/// OpenAI Videos 上游地址。
pub const VIDEOS_URL: &str = "https://api.openai.com/v1/videos";
/// OpenAI 模型目录地址。
pub const MODELS_URL: &str = "https://api.openai.com/v1/models";
/// OpenAI API Key 控制台地址。
pub const API_KEYS_URL: &str = "https://platform.openai.com/api-keys";
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "openai_responses"];

/// 严格白名单内的 OpenAI 网关端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// `POST /v1/chat/completions`
    ChatCompletions,
    /// `POST /v1/responses`
    Responses,
    /// `POST /v1/embeddings`
    Embeddings,
    /// `POST /v1/images/generations`
    ImagesGenerations,
    /// `POST /v1/images/edits`
    ImagesEdits,
    /// `POST /v1/videos`
    VideosCreate,
    /// `GET /v1/videos/{id}`
    VideoStatus(String),
    /// `GET /v1/videos/{id}/content`
    VideoContent(String),
}

impl Endpoint {
    /// 解析网关路径白名单（拒绝未知路径、查询串、片段、控制字符与路径穿越）。
    pub fn from_gateway_path(gateway_path: &str) -> Option<Self> {
        if gateway_path.contains('#')
            || gateway_path.contains('?')
            || gateway_path.bytes().any(|b| b <= 0x20 || b == 0x7f)
        {
            return None;
        }
        match gateway_path {
            CHAT_PATH => Some(Self::ChatCompletions),
            RESPONSES_PATH => Some(Self::Responses),
            p if p == EMBEDDINGS_PATH => Some(Self::Embeddings),
            IMAGES_GENERATIONS_PATH => Some(Self::ImagesGenerations),
            IMAGES_EDITS_PATH => Some(Self::ImagesEdits),
            VIDEOS_PATH => Some(Self::VideosCreate),
            _ => {
                let rest = gateway_path.strip_prefix("/v1/videos/")?;
                if let Some(id) = rest.strip_suffix("/content") {
                    return valid_media_segment_id(id).then(|| Self::VideoContent(id.to_string()));
                }
                valid_media_segment_id(rest).then(|| Self::VideoStatus(rest.to_string()))
            }
        }
    }

    /// 判断 HTTP 方法是否允许访问当前端点（视频查询与内容下载仅允许 `GET`，其余仅允许 `POST`）。
    pub fn is_allowed_method(&self, method: &str) -> bool {
        match self {
            Self::VideoStatus(_) | Self::VideoContent(_) => method.eq_ignore_ascii_case("GET"),
            _ => method.eq_ignore_ascii_case("POST"),
        }
    }

    /// 返回规范化后的上游 HTTP 方法。
    pub const fn upstream_method(&self) -> &'static str {
        match self {
            Self::VideoStatus(_) | Self::VideoContent(_) => "GET",
            _ => "POST",
        }
    }

    /// 拼装目标 OpenAI 上游完整 URL。
    pub fn upstream_url(&self) -> String {
        match self {
            Self::ChatCompletions => CHAT_URL.to_string(),
            Self::Responses => RESPONSES_URL.to_string(),
            Self::Embeddings => EMBEDDINGS_URL.to_string(),
            Self::ImagesGenerations => IMAGES_GENERATIONS_URL.to_string(),
            Self::ImagesEdits => IMAGES_EDITS_URL.to_string(),
            Self::VideosCreate => VIDEOS_URL.to_string(),
            Self::VideoStatus(id) => format!("{API_BASE}/v1/videos/{id}"),
            Self::VideoContent(id) => format!("{API_BASE}/v1/videos/{id}/content"),
        }
    }
}

/// 校验 HTTP 方法与网关路径，返回对应的 OpenAI 上游完整 URL。
pub fn upstream_url(method: &str, gateway_path: &str) -> Option<String> {
    let endpoint = Endpoint::from_gateway_path(gateway_path)?;
    endpoint
        .is_allowed_method(method)
        .then(|| endpoint.upstream_url())
}

/// 读取设置中可用于 HTTP 请求头的非空安全值（自动裁剪空白并过滤控制字符）。
pub fn header_setting<'a>(settings_val: &'a Value, key: &str) -> Option<&'a str> {
    settings_val
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b >= 0x20 && b != 0x7f))
}

/// 组装转发给 OpenAI 的请求头：
/// - 剥离 `STRIPPED_HEADERS`（客户端凭据与逐跳头），保留 `User-Agent`、`openai-beta` 等业务头；
/// - 注入 `Authorization: Bearer <api_key>`；
/// - 若设置中配置了 `organization` / `project` 且客户端未传入对应头，则自动补充。
pub fn auth_headers(client_headers: &Value, api_key: &str, settings_val: &Value) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("authorization", &format!("Bearer {api_key}")));
    if let Some(org) = header_setting(settings_val, "organization")
        && header_value(client_headers, "openai-organization").is_none()
    {
        headers.push(header("openai-organization", org));
    }
    if let Some(project) = header_setting(settings_val, "project")
        && header_value(client_headers, "openai-project").is_none()
    {
        headers.push(header("openai-project", project));
    }
    headers
}

/// 组装拉取 `/v1/models` 的元数据请求头（含可选 `openai-organization` / `openai-project`）。
pub fn models_headers(api_key: &str, settings_val: &Value) -> Vec<Value> {
    let mut headers = vec![
        header("accept", "application/json"),
        header("authorization", &format!("Bearer {api_key}")),
    ];
    if let Some(org) = header_setting(settings_val, "organization") {
        headers.push(header("openai-organization", org));
    }
    if let Some(project) = header_setting(settings_val, "project") {
        headers.push(header("openai-project", project));
    }
    headers
}

/// 校验 API Key 非空且不含空白或控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "OpenAI")
}

/// 解析设置中的模型白名单数组（空数组或缺失时返回 `None`，表示不过滤）。
pub fn parse_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    parse_simple_allowlist(settings_val)
}

/// 解析 OpenAI `/v1/models` 响应并归一化协议、推理档位、媒体分类与原生联网搜索能力。
pub fn parse_models(body: &Value, allowlist: Option<&[String]>) -> Result<Vec<Value>, PluginError> {
    parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)
}

/// 声明式设置页（`zenpie-decl 1.1`：`config_schema` / `actions` / `status`）。
pub fn describe(settings_val: &Value) -> Value {
    let allowlist_count = parse_allowlist(settings_val).map_or(0, |list| list.len());
    let filter_summary = if allowlist_count == 0 {
        "全部模型".to_string()
    } else {
        format!("白名单 {allowlist_count} 个")
    };
    let mut status_items = vec![
        json!({ "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true }),
        json!({
            "label": "支持格式",
            "value": "OpenAI · Responses · Embeddings · Images · Videos",
            "tone": "neutral",
            "mono": false,
        }),
        json!({
            "label": "密钥标识",
            "value": "provider-openai/openai",
            "tone": "neutral",
            "mono": true,
        }),
    ];
    if let Some(org) = header_setting(settings_val, "organization") {
        status_items.push(json!({
            "label": "默认组织",
            "value": org,
            "tone": "neutral",
            "mono": true,
        }));
    }
    if let Some(project) = header_setting(settings_val, "project") {
        status_items.push(json!({
            "label": "默认项目",
            "value": project,
            "tone": "neutral",
            "mono": true,
        }));
    }

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "OpenAI 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "OpenAI 上游地址"], "rows": [
                    [CHAT_PATH, "openai", CHAT_URL],
                    [RESPONSES_PATH, "openai_responses", RESPONSES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL],
                    [IMAGES_GENERATIONS_PATH, "images", IMAGES_GENERATIONS_URL],
                    [IMAGES_EDITS_PATH, "images", IMAGES_EDITS_URL],
                    [VIDEOS_PATH, "videos", VIDEOS_URL],
                    ["/v1/videos/{id}", "videos", "https://api.openai.com/v1/videos/{id}"],
                    ["/v1/videos/{id}/content", "videos", "https://api.openai.com/v1/videos/{id}/content"]
                ]},
                {"type": "form", "children": [
                    {"type": "link", "label": "OpenAI API 密钥控制台（platform.openai.com/api-keys）", "url": API_KEYS_URL}
                ]}
            ]}
        ],
        "config_schema": {
            "title": "OpenAI 密钥与选项",
            "description": "配置 OpenAI 官方 API 密钥及可选组织、项目与模型筛选设置（密钥将加密保存在本机密钥库中）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "OpenAI API 密钥",
                    "description": "可在 platform.openai.com/api-keys 创建 API 密钥。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-..."
                },
                {
                    "key": "organization",
                    "label": "OpenAI Organization ID",
                    "description": "可选：客户端未传入 openai-organization 头时自动补充（如 org-...）。",
                    "group": "可选设置",
                    "kind": { "type": "text" },
                    "placeholder": "org-...",
                    "advanced": true
                },
                {
                    "key": "project",
                    "label": "OpenAI Project ID",
                    "description": "可选：客户端未传入 openai-project 头时自动补充（如 proj_...）。",
                    "group": "可选设置",
                    "kind": { "type": "text" },
                    "placeholder": "proj_...",
                    "advanced": true
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空则展示全部可用模型）。",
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
                "description": "使用已保存的 API 密钥请求 OpenAI 模型列表（GET /v1/models）。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("OpenAI 已就绪 · {filter_summary}"),
            "tone": "ok",
            "items": status_items,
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
        "OpenAI 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn quota_unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "OpenAI 暂不支持通过 API 查询账户配额，请前往 platform.openai.com 查看用量与账单",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": "OpenAI",
        "kind": PROVIDER_ID,
        "protocols": PROTOCOLS,
        "auth": ["api_key"],
        "quota_supported": false,
        "default_base_url": API_BASE,
    }])))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        key_outcome, key_outcome_for_response, retry_after_ms, str_of,
        wasm::{
            acquire_valid_key, drop_req_body, http, http_status_error, pool_of as kit_pool_of,
            report_send_failure, settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        kit_pool_of(args, PROVIDER_ID)
    }

    fn ensure_provider_id(args: &Value) -> Result<(), PluginError> {
        let pid = str_of(args, "provider-id");
        if pid.is_empty() || pid == PROVIDER_ID {
            Ok(())
        } else {
            Err(PluginError::invalid_input(format!(
                "provider-openai 仅提供 `{PROVIDER_ID}`，收到未知 provider-id `{pid}`"
            )))
        }
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            ensure_provider_id(&args)?;
            let pool = pool_of(&args);
            let cfg = settings("default");
            let allowlist = parse_allowlist(&cfg);
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;
            let (status, headers, body) = match http(
                "GET",
                MODELS_URL,
                models_headers(&key, &cfg),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let parsed = serde_json::from_slice::<Value>(&body).ok();
            let (outcome, retry) =
                key_outcome_for_response(status, retry_after_ms(&headers), parsed.as_ref());
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(http_status_error(
                    outcome,
                    retry,
                    format!("获取 OpenAI 模型列表失败：HTTP {status}"),
                ));
            }
            let v = parsed.ok_or_else(|| PluginError::internal("OpenAI 模型列表不是合法 JSON"))?;
            Ok(Value::Array(parse_models(&v, allowlist.as_deref())?))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            if let Err(e) = ensure_provider_id(&args) {
                drop_req_body(req);
                return Err(e);
            }
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            let gateway_path = str_of(req, "url");
            let Some(endpoint) = Endpoint::from_gateway_path(gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-openai 不支持推理路径 `{gateway_path}`"
                )));
            };
            if !endpoint.is_allowed_method(method) {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-openai 不支持方法 `{method}` 访问 `{gateway_path}`"
                )));
            }
            let pool = pool_of(&args);
            let (key_id, key) = match acquire_valid_key(&pool, check_key) {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let cfg = settings("default");
            let body = if endpoint.upstream_method() == "GET" {
                drop_req_body(req);
                Value::Null
            } else {
                req.get("body").cloned().unwrap_or(Value::Null)
            };
            let resp = match host::http_send(&json!({
                "method": endpoint.upstream_method(),
                "url": endpoint.upstream_url(),
                "headers": auth_headers(&req["headers"], &key, &cfg),
                "body": body,
                "timeout-ms": req
                    .get("timeout-ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(CALL_TIMEOUT_MS),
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

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        let action = str_of(call, "action");
        if action != "test_connection" {
            return result(Err(PluginError::unsupported(format!(
                "provider-openai 不支持动作 `{action}`"
            ))));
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
                    "message": format!("已连接到 OpenAI（获取到 {count} 个可用模型）。"),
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
mod tests;
