//! `provider-opendesign`：Open Design Cloud（Design Plan）模型供应商插件（`provider` 多例槽位）。
//!
//! 同时支持 **OAuth 设备码登录** 与 **API Key** 两种鉴权方式，共用同名 KeyPool（缺省 `opendesign`）：
//!
//! | 登录方式 | 存入 KeyPool 的凭据 | 支持能力 |
//! | --- | --- | --- |
//! | **OAuth 设备码**（`authorize` → `finish`） | 控制面 + 模型面双 Key JSON（`runtime_key` + `control_key`） | 推理、`models`、`quota`（5 小时 / 7 天窗口、钱包余额、可用重置卡数）、`refresh` 核验 |
//! | **API Key**（`sk-amr-…`） | 裸 Key 字符串 | 推理、`models`（`amr-api` 不接受 API Key，无法查 Design Plan 额度） |
//!
//! - `call`：同协议转发到 `https://amr-link.open-design.ai/v1`（仅 `POST`）：
//!   - `/v1/chat/completions` → `{api_base}/chat/completions`（`Authorization: Bearer`）
//!   - `/v1/responses` → `{api_base}/responses`（`Authorization: Bearer`）
//!   - `/v1/messages`、`/v1/messages/count_tokens` → `{api_base}/messages[...]`（`x-api-key` + `anthropic-version`）
//!
//!   转发前仅剥离客户端自带凭据与宿主保留/逐跳头，原生 Agent 的 `User-Agent` 及自定义头**原样透传**。
//!   请求体始终以 `BodyHandle` 零拷贝直通；响应体除 2xx `/v1/messages` SSE 流（经增量管道修复
//!   `amr-link` 的 `redacted_thinking` 开块问题）外亦零拷贝直通。
//! - `models`：拉取 `GET {api_base}/models` 并合并内置种子元数据、Design Plan 扣除倍率与实测输出上限，
//!   过滤非对话媒体模型，支持可选模块设置白名单 `{"models": [...]}`。
//! - `quota`：使用 OAuth 凭据中的 `control_key` 查询 `amr-api.open-design.ai` 的工作区、Design Plan
//!   5 小时 / 7 天额度窗口、钱包余额与可用重置卡张数。

pub mod auth;
pub mod catalog;
pub mod quota;
pub mod routing;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};

pub use auth::{
    CLI_VERSION, CONTROL_KEY_PREFIX, Credential, DEFAULT_API_BASE, DEFAULT_CONTROL_BASE,
    DEFAULT_DEVICE_HOST, DEVICE_AUTH_PATH, DevicePoll, DeviceStart, RUNTIME_KEY_PREFIX,
    device_start_body, device_start_url, device_storage_key, device_token_url, encode_path_segment,
    interpret_device_poll, interpret_device_start, is_safe_header_token, parse_credential,
    parse_credential_json, said, scrub, validate_authorize_method,
};
pub use catalog::{
    OUTPUT_CAPS, RATES, SEED_MODELS, SeedModel, api_to_protocol, catalog_models, format_rate,
    output_cap, parse_allowlist, preferred_api, rate_multiplier, seed_catalog, seed_model,
};
pub use quota::{
    ResetCardsSummary, WorkspaceInfo, format_credits, format_plan_name, format_usd,
    parse_reset_cards, parse_workspace, quota_view, window_name,
};
pub use routing::{
    ANTHROPIC_VERSION, CHAT_PATH, EMBEDDINGS_PATH, Endpoint, MESSAGES_COUNT_TOKENS_PATH,
    MESSAGES_PATH, RERANK_PATH, RESPONSES_PATH, STRIPPED_HEADERS, SYSTEMONE_PATH,
    ThinkingSseRewriter, auth_headers, is_allowed_inference_method, key_outcome,
    rewritten_sse_headers, should_rewrite_messages_sse,
};

/// 导出的 provider id，也是缺省 KeyPool 名称。
pub const PROVIDER_ID: &str = "opendesign";
/// 展示名。
pub const PROVIDER_NAME: &str = "Open Design";
/// 本插件支持的 ZenPie 协议集合。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];
/// 本插件声明的鉴权方式（OAuth 设备码 + API Key）。
pub const AUTH_METHODS: [&str; 2] = ["device_code", "api_key"];

/// 插件模块设置（模块 `default`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// 控制面根地址（默认 `https://amr-api.open-design.ai`）。
    pub control_base: String,
    /// 模型面根地址（默认 `https://amr-link.open-design.ai/v1`）。
    pub api_base: String,
    /// 设备授权上报的主机名（默认 `"zenpie"`）。
    pub device_host: String,
}

impl Settings {
    /// 从模块设置 JSON 解析（缺省或空字符串均回退官方默认值）。
    pub fn from_value(v: &Value) -> Self {
        let pick = |key: &str, default: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default)
                .trim_end_matches('/')
                .to_string()
        };
        Self {
            control_base: pick("control_base", DEFAULT_CONTROL_BASE),
            api_base: pick("api_base", DEFAULT_API_BASE),
            device_host: pick("device_host", DEFAULT_DEVICE_HOST),
        }
    }
}

/// 校验 `provider-id` 参数（单 provider 插件允许省略或为 `"opendesign"`）。
pub fn validate_provider_id(id: &str) -> Result<(), PluginError> {
    if id.is_empty() || id == PROVIDER_ID {
        Ok(())
    } else {
        Err(PluginError::invalid_input(format!(
            "provider-opendesign 没有 `{id}` 这个 provider（可用：{PROVIDER_ID}）"
        )))
    }
}

/// 声明式设置页（`form_settings` 1.0 视图 + `zenpie-decl 1.1` `config_schema`/`actions`/`status`）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "登录方式与凭据（KeyPool `provider-opendesign/opendesign`）", "children": [
                {"type": "table",
                 "columns": ["方式", "凭据内容", "可用能力"],
                 "rows": [
                    ["OAuth 设备码登录", "经 authorize / finish 获取 runtime_key + control_key（加密存池）", "推理、模型列表、Design Plan 额度与重置卡统计"],
                    ["API Key", "sk-amr-… 直接加入 KeyPool", "推理、模型列表（控制面不接受 API Key，无法查套餐额度）"]
                 ]}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table",
                 "columns": ["网关路径", "协议", "鉴权头", "Open Design 上游"],
                 "rows": [
                    [CHAT_PATH, "openai", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/chat/completions")],
                    [RESPONSES_PATH, "openai_responses", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/responses")],
                    [MESSAGES_PATH, "anthropic", "x-api-key", format!("{DEFAULT_API_BASE}/messages")],
                    [MESSAGES_COUNT_TOKENS_PATH, "anthropic", "x-api-key", format!("{DEFAULT_API_BASE}/messages/count_tokens")]
                 ]}
            ]},
            {"type": "section", "title": "控制面与可选设置", "children": [
                {"type": "key_value", "label": "控制面地址", "value": DEFAULT_CONTROL_BASE},
                {"type": "key_value", "label": "设备名设置", "value": "模块 default 可配置 device_host（默认 zenpie）与可选模型白名单 models"}
            ]}
        ],
        "config_schema": {
            "title": "Open Design Cloud Settings",
            "description": "Manage API Key / OAuth credentials and optional device host or model allowlist.",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Open Design Credential / API Key",
                    "description": "Paste an `sk-amr-...` API Key or sign in via OAuth device flow.",
                    "group": "Credentials",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-amr-..."
                },
                {
                    "key": "device_host",
                    "label": "OAuth Device Label",
                    "description": "Device hostname reported during OAuth device-code authorization.",
                    "group": "Options",
                    "kind": { "type": "text" },
                    "default": "zenpie",
                    "placeholder": "zenpie"
                },
                {
                    "key": "models",
                    "label": "Model Allowlist",
                    "description": "Optional list of model IDs to expose (empty exposes all available models).",
                    "group": "Options",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Fetch available Open Design models using the configured KeyPool credential.",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Open Design Cloud ready · OpenAI / Responses / Anthropic",
            "tone": "ok",
            "items": [
                {
                    "label": "Inference Base",
                    "value": DEFAULT_API_BASE,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Control Plane",
                    "value": DEFAULT_CONTROL_BASE,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Auth Modes",
                    "value": "device_code · api_key",
                    "tone": "ok",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", authorize);
zenpie_plugin::export!("provider", "finish", finish);
zenpie_plugin::export!("provider", "refresh", refresh);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", quota);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": PROVIDER_NAME,
        "kind": PROVIDER_ID,
        "protocols": PROTOCOLS,
        "auth": AUTH_METHODS,
        "quota_supported": true,
    }])))
}

fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        header, retry_after_ms, str_of,
        wasm::{
            acquire_key as acquire, http_json, load_json, report_send_failure, save_json, settings,
        },
    };

    /// 控制面与元数据请求超时。
    const CONTROL_TIMEOUT_MS: u32 = 20_000;
    /// 推理请求默认超时，与网关预算对齐。
    const CALL_TIMEOUT_MS: u64 = 600_000;
    /// 流式 SSE 改写块大小。
    const STREAM_CHUNK: usize = 8 * 1024;

    fn pool_of(args: &Value) -> String {
        let pool = str_of(&args["cred"], "pool");
        if pool.is_empty() {
            PROVIDER_ID.to_string()
        } else {
            pool.to_string()
        }
    }

    fn bearer_headers(token: &str) -> Vec<Value> {
        vec![header("authorization", &format!("Bearer {token}"))]
    }

    fn acquire_credential(pool: &str) -> Result<(String, Credential), PluginError> {
        let (key_id, secret) = acquire(pool)?;
        match parse_credential(&secret) {
            Ok(cred) => Ok((key_id, cred)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    /// 获取用于推理与模型列举的运行时 Key（支持 OAuth 双 Key 与裸 `sk-amr-…` API Key）。
    fn acquire_runtime_key(pool: &str) -> Result<(String, String), PluginError> {
        let (key_id, cred) = acquire_credential(pool).map_err(|e| {
            if e.code == "invalid-input" {
                PluginError::invalid_input(format!(
                    "尚未配置 Open Design 凭据：请通过 OAuth 设备码登录，或在 KeyPool `provider-opendesign/{pool}` 添加 API Key（sk-amr-…）"
                ))
            } else {
                e
            }
        })?;
        match cred.require_runtime_key() {
            Ok(k) => Ok((key_id, k.to_string())),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    pub fn authorize(args: Value) -> Option<Value> {
        result((|| {
            validate_provider_id(str_of(&args, "provider-id"))?;
            validate_authorize_method(str_of(&args, "method"))?;
            let cfg = Settings::from_value(&settings("default"));
            let body = device_start_body(&cfg.device_host);
            let (status, _, resp) = http_json(
                "POST",
                &device_start_url(&cfg.control_base),
                Vec::new(),
                Some(&body),
                CONTROL_TIMEOUT_MS,
            )?;
            let started = interpret_device_start(status, &resp)?;
            let key = device_storage_key(&started.device_id);
            save_json(
                &key,
                &json!({
                    "device_id": started.device_id,
                    "device_secret": started.device_secret,
                }),
            )
            .map_err(|e| PluginError::internal(format!("暂存设备授权会话失败：{}", e.message)))?;
            Ok(started.public_payload)
        })())
    }

    pub fn finish(args: Value) -> Option<Value> {
        result((|| {
            validate_provider_id(str_of(&args, "provider-id"))?;
            let auth_id = str_of(&args, "auth-id").trim().to_string();
            if auth_id.is_empty() {
                return Err(PluginError::invalid_input(
                    "缺少 auth-id（设备授权会话 ID）",
                ));
            }
            let storage_key = device_storage_key(&auth_id);
            let saved = load_json(&storage_key);
            let stored_secret = (str_of(&saved, "device_id") == auth_id)
                .then(|| str_of(&saved, "device_secret").trim().to_string())
                .filter(|s| !s.is_empty());
            let fallback_input = str_of(&args, "input").trim().to_string();
            let device_secret = stored_secret
                .or_else(|| (!fallback_input.is_empty()).then_some(fallback_input))
                .ok_or_else(|| {
                    PluginError::new(
                        "needs-reauth",
                        "未找到对应的 Open Design 设备授权会话，请重新发起登录",
                    )
                })?;

            let cfg = Settings::from_value(&settings("default"));
            let body = json!({ "deviceSecret": device_secret });
            let (status, _, resp) = http_json(
                "POST",
                &device_token_url(&cfg.control_base, &auth_id),
                Vec::new(),
                Some(&body),
                CONTROL_TIMEOUT_MS,
            )?;
            match interpret_device_poll(status, &resp) {
                DevicePoll::Approved(cred) => {
                    let _ = host::storage_delete(&storage_key);
                    Ok(cred.to_json())
                }
                DevicePoll::Pending => Err(PluginError::new("refused", "authorization_pending")),
                DevicePoll::Expired(msg) => {
                    let _ = host::storage_delete(&storage_key);
                    Err(PluginError::new("needs-reauth", msg))
                }
                DevicePoll::Transient(msg) => Err(PluginError::internal(msg)),
            }
        })())
    }

    /// 核验 OAuth 凭据在控制面是否仍有效；Open Design 密钥本身为长期有效，不轮换。
    pub fn refresh(args: Value) -> Option<Value> {
        result((|| {
            validate_provider_id(str_of(&args, "provider-id"))?;
            let cred_arg = &args["cred"];
            let (pool_lease, cred) = if cred_arg.is_object()
                && (cred_arg.get("runtime_key").is_some()
                    || cred_arg.get("runtimeKey").is_some()
                    || cred_arg.get("control_key").is_some()
                    || cred_arg.get("controlKey").is_some()
                    || cred_arg.get("access").is_some()
                    || cred_arg.get("control").is_some())
            {
                (None, parse_credential_json(cred_arg)?)
            } else if let Some(raw) = cred_arg.get("secret").and_then(Value::as_str) {
                (None, parse_credential(raw)?)
            } else {
                let pool = pool_of(&args);
                match acquire_credential(&pool) {
                    Ok((key_id, cred)) => (Some((pool, key_id)), cred),
                    Err(e) => return Err(e),
                }
            };

            let Some(control_key) = cred.control_key.as_deref() else {
                if let Some((pool, key_id)) = &pool_lease {
                    host::keypool_report(pool, key_id, "ok", None);
                }
                return Err(PluginError::unsupported(
                    "Open Design API Key 为长期密钥且无刷新流程；OAuth 账号凭据可通过 refresh 核验登录状态",
                ));
            };

            let cfg = Settings::from_value(&settings("default"));
            let url = format!("{}/api/v1/workspaces/current", cfg.control_base);
            let (status, headers, body) = match http_json(
                "GET",
                &url,
                bearer_headers(control_key),
                None,
                CONTROL_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    if let Some((pool, key_id)) = &pool_lease {
                        report_send_failure(pool, key_id, &e);
                    }
                    return Err(e);
                }
            };
            let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
            if let Some((pool, key_id)) = &pool_lease {
                host::keypool_report(pool, key_id, outcome, retry);
            }
            if status == 401 || status == 403 {
                return Err(PluginError::new(
                    "needs-reauth",
                    "Open Design 账号登录已失效，请重新通过 OAuth 设备码登录",
                ));
            }
            if status == 429 {
                return Err(PluginError::quota_exhausted(
                    "Open Design 控制面限流，请稍后再试",
                    retry,
                ));
            }
            if status >= 400 {
                return Err(PluginError::internal(format!(
                    "核验 Open Design 账号状态失败：控制面返回 {status}（{}）",
                    said(&body, "上游异常")
                )));
            }
            Ok(cred.to_json())
        })())
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            validate_provider_id(str_of(&args, "provider-id"))?;
            let raw_settings = settings("default");
            let allowlist = parse_allowlist(&raw_settings)?;
            if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
                return Ok(Value::Array(Vec::new()));
            }
            let cfg = Settings::from_value(&raw_settings);
            let pool = pool_of(&args);
            let (key_id, runtime_key) = acquire_runtime_key(&pool)?;
            let url = format!("{}/models", cfg.api_base);
            let (status, headers, body) = match http_json(
                "GET",
                &url,
                bearer_headers(&runtime_key),
                None,
                CONTROL_TIMEOUT_MS,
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
                let detail = said(&body, &format!("上游返回 {status}"));
                let msg = format!("获取 Open Design 模型列表失败：{detail}");
                return Err(match outcome {
                    "unauthorized" => PluginError::new("unauthorized", msg),
                    "rate-limited" => PluginError::quota_exhausted(msg, retry),
                    _ => PluginError::internal(msg),
                });
            }
            if !body.get("data").is_some_and(Value::is_array) {
                return Err(PluginError::internal("Open Design 模型列表缺少 data 数组"));
            }
            Ok(Value::Array(catalog_models(&body, allowlist.as_deref())))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        let prepared = (|| {
            validate_provider_id(str_of(&args, "provider-id"))?;
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !is_allowed_inference_method(method) {
                return Err(PluginError::invalid_input(format!(
                    "provider-opendesign 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let endpoint = Endpoint::from_gateway_path(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-opendesign 不支持推理路径 `{gateway_path}`（支持 {CHAT_PATH}、{RESPONSES_PATH}、{MESSAGES_PATH}、{MESSAGES_COUNT_TOKENS_PATH}、{EMBEDDINGS_PATH}、{RERANK_PATH} 与 {SYSTEMONE_PATH}）"
                ))
            })?;
            let cfg = Settings::from_value(&settings("default"));
            let pool = pool_of(&args);
            let (key_id, runtime_key) = acquire_runtime_key(&pool)?;
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": endpoint.upstream_url(&cfg.api_base),
                "headers": auth_headers(&req["headers"], &runtime_key, endpoint),
                // 请求体句柄零拷贝直通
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
            Ok((endpoint, status, resp))
        })();

        let (endpoint, status, resp) = match prepared {
            Ok(v) => v,
            Err(e) => return result(Err(e)),
        };

        // 仅在 2xx Anthropic /v1/messages SSE 流上增量修复 amr-link redacted_thinking 块；
        // 其余全部路径保持零拷贝 BodyHandle 直通。
        if !should_rewrite_messages_sse(endpoint, status, &resp["headers"]) {
            return result(Ok(resp));
        }
        let Some(upstream) = resp.get("body").and_then(Value::as_u64).map(|h| h as u32) else {
            return result(Ok(resp));
        };
        let (reader, writer) = host::body_new_pipe();
        let headers = rewritten_sse_headers(&resp["headers"]);
        host::early_return(&json!({
            "ok": {
                "status": status,
                "headers": headers,
                "body": reader,
            }
        }));

        let mut rewriter = ThinkingSseRewriter::new();
        let mut buf = vec![0u8; STREAM_CHUNK];
        loop {
            match host::body_read_chunk(upstream, &mut buf) {
                Ok(Some(n)) => {
                    let out = rewriter.push(&buf[..n]);
                    if !out.is_empty() && host::body_write_chunk(writer, &out).is_err() {
                        host::body_drop(upstream);
                        host::body_finish(writer, None);
                        return None;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    host::body_drop(upstream);
                    host::body_finish(writer, Some(&e));
                    return None;
                }
            }
        }
        let tail = rewriter.finish();
        if !tail.is_empty() {
            let _ = host::body_write_chunk(writer, &tail);
        }
        host::body_drop(upstream);
        host::body_finish(writer, None);
        None
    }

    pub fn quota(args: Value) -> Option<Value> {
        result((|| {
            validate_provider_id(str_of(&args, "provider-id"))?;
            let cfg = Settings::from_value(&settings("default"));
            let pool = pool_of(&args);
            let (key_id, cred) = acquire_credential(&pool).map_err(|e| {
                if e.code == "invalid-input" {
                    PluginError::invalid_input(
                        "尚未配置 Open Design 凭据：请先通过 OAuth 设备码登录以查看 Design Plan 额度（API Key 仅用于推理，不支持控制面额度查询）",
                    )
                } else {
                    e
                }
            })?;
            let control_key = match cred.require_control_key() {
                Ok(k) => k,
                Err(e) => {
                    // API Key 对推理仍然有效，不能因查不到控制面额度而惩罚它
                    host::keypool_report(&pool, &key_id, "ok", None);
                    return Err(e);
                }
            };

            let ws_url = format!("{}/api/v1/workspaces/current", cfg.control_base);
            let (ws_status, ws_headers, ws_body) = match http_json(
                "GET",
                &ws_url,
                bearer_headers(control_key),
                None,
                CONTROL_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            if ws_status >= 400 {
                let (outcome, retry) = key_outcome(ws_status, retry_after_ms(&ws_headers));
                host::keypool_report(&pool, &key_id, outcome, retry);
                if ws_status == 429 {
                    return Err(PluginError::quota_exhausted(
                        "Open Design 控制面限流，请稍后再试",
                        retry,
                    ));
                }
            }
            let ws = parse_workspace(ws_status, &ws_body)?;

            let preflight_url = format!(
                "{}/api/v1/workspaces/{}/billing/preflight",
                cfg.control_base,
                encode_path_segment(&ws.active_id)
            );
            let (pf_status, pf_headers, pf_body) = match http_json(
                "GET",
                &preflight_url,
                bearer_headers(control_key),
                None,
                CONTROL_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let (outcome, retry) = key_outcome(pf_status, retry_after_ms(&pf_headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if pf_status == 401 || pf_status == 403 {
                return Err(PluginError::new(
                    "needs-reauth",
                    "Open Design 拒绝了账号登录凭据，请重新通过 OAuth 设备码登录",
                ));
            }
            if pf_status == 429 {
                return Err(PluginError::quota_exhausted(
                    "Open Design 额度查询被限流，请稍后再试",
                    retry,
                ));
            }
            if !(200..300).contains(&pf_status) {
                return Err(PluginError::internal(format!(
                    "读取 Open Design Design Plan 额度失败：控制面返回 {pf_status}（{}）",
                    said(&pf_body, "无响应内容")
                )));
            }

            // billing/summary 与 reset-cards 均为增量补充，失败时平滑降级
            let summary = http_json(
                "GET",
                &format!("{}/api/v1/billing/summary", cfg.control_base),
                bearer_headers(control_key),
                None,
                CONTROL_TIMEOUT_MS,
            )
            .ok()
            .filter(|(s, _, _)| (200..300).contains(s))
            .map(|(_, _, b)| b);

            let reset_cards = http_json(
                "GET",
                &format!(
                    "{}/api/v1/reset-cards?limit=100&tab=available",
                    cfg.control_base
                ),
                bearer_headers(control_key),
                None,
                CONTROL_TIMEOUT_MS,
            )
            .ok()
            .filter(|(s, _, _)| (200..300).contains(s))
            .and_then(|(_, _, b)| parse_reset_cards(&b));

            let user = cred.email.as_deref().or(cred.account_id.as_deref());
            Ok(quota_view(
                &pf_body,
                summary.as_ref(),
                reset_cards.as_ref(),
                ws.tier.as_deref(),
                user,
            ))
        })())
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return result(Err(PluginError::unsupported(
                "provider-opendesign 设置页仅支持 test_connection，OAuth 登录请调用 provider.authorize / finish",
            )));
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
                    "message": format!("Connected to Open Design ({count} models available)."),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{authorize, call, finish, models, quota, refresh, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn authorize(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn finish(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn refresh(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn quota(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};
    use zenpie_host::wasm::validate_storage_key;
    use zenpie_plugins_kit::{header, header_value};

    #[test]
    fn settings_defaults_and_overrides() {
        let d = Settings::from_value(&json!({}));
        assert_eq!(d.control_base, DEFAULT_CONTROL_BASE);
        assert_eq!(d.api_base, DEFAULT_API_BASE);
        assert_eq!(d.device_host, DEFAULT_DEVICE_HOST);

        let custom = Settings::from_value(&json!({
            "control_base": "https://ctrl.example.test/",
            "api_base": "https://link.example.test/v1/",
            "device_host": "workstation-1"
        }));
        assert_eq!(custom.control_base, "https://ctrl.example.test");
        assert_eq!(custom.api_base, "https://link.example.test/v1");
        assert_eq!(custom.device_host, "workstation-1");
    }

    #[test]
    fn provider_id_and_authorize_method_validation() {
        assert!(validate_provider_id("").is_ok());
        assert!(validate_provider_id("opendesign").is_ok());
        assert_eq!(
            validate_provider_id("openai").expect_err("unknown").code,
            "invalid-input"
        );

        for ok in ["", "oauth", "OAUTH", "device_code", "device-code"] {
            assert!(validate_authorize_method(ok).is_ok(), "{ok}");
        }
        assert_eq!(
            validate_authorize_method("pkce")
                .expect_err("unsupported method")
                .code,
            "invalid-input"
        );
    }

    #[test]
    fn credential_parsing_supports_oauth_magpie_and_api_key() {
        let api = parse_credential("  sk-amr-abc123 \n").expect("api key");
        assert_eq!(api.runtime_key.as_deref(), Some("sk-amr-abc123"));
        assert_eq!(api.control_key, None);
        assert!(!api.is_oauth);
        assert_eq!(
            api.require_control_key().expect_err("no control").code,
            "invalid-input"
        );

        let ctrl_only = parse_credential("vela_ctrl_xyz").expect("control key");
        assert_eq!(ctrl_only.runtime_key, None);
        assert_eq!(ctrl_only.control_key.as_deref(), Some("vela_ctrl_xyz"));
        assert_eq!(
            ctrl_only
                .require_runtime_key()
                .expect_err("no runtime")
                .code,
            "unauthorized"
        );

        let oauth_json = json!({
            "auth_type": "oauth",
            "runtime_key": "sk-amr-rt1",
            "control_key": "vela_ctrl_ct1",
            "email": "ada@example.com",
            "uid": "u1"
        })
        .to_string();
        let oauth = parse_credential(&oauth_json).expect("oauth json");
        assert!(oauth.is_oauth);
        assert_eq!(oauth.runtime_key.as_deref(), Some("sk-amr-rt1"));
        assert_eq!(oauth.control_key.as_deref(), Some("vela_ctrl_ct1"));
        assert_eq!(oauth.email.as_deref(), Some("ada@example.com"));
        assert_eq!(oauth.account_id.as_deref(), Some("ada@example.com"));
        assert_eq!(oauth.uid.as_deref(), Some("u1"));

        // 兼容 Magpie access/control/metadata.control 结构
        let magpie_json = json!({
            "access": "sk-amr-m1",
            "metadata": {"control": "vela_ctrl_m2"},
            "accountId": "dev@example.com",
            "appUserId": "u2"
        })
        .to_string();
        let magpie = parse_credential(&magpie_json).expect("magpie json");
        assert!(magpie.is_oauth);
        assert_eq!(magpie.runtime_key.as_deref(), Some("sk-amr-m1"));
        assert_eq!(magpie.control_key.as_deref(), Some("vela_ctrl_m2"));
        assert_eq!(magpie.account_id.as_deref(), Some("dev@example.com"));
        assert_eq!(magpie.uid.as_deref(), Some("u2"));

        // 控制 Key 放在 access 字段时不得被误用为 runtime_key
        let bad_swap =
            parse_credential(&json!({"access": "vela_ctrl_only"}).to_string()).expect_err("swap");
        assert_eq!(bad_swap.code, "unauthorized");

        // 防头注入：含空白或 CRLF 一律拒绝
        for bad in [
            "",
            "   ",
            "sk-amr-a b",
            "sk-amr-a\r\nx: 1",
            "{invalid",
            "{}",
        ] {
            assert_eq!(
                parse_credential(bad).expect_err(bad).code,
                "unauthorized",
                "{bad:?}"
            );
        }
    }

    #[test]
    fn device_auth_start_poll_storage_key_and_scrubbing() {
        // 存储键必须始终通过宿主的 validate_storage_key 校验
        for raw_id in [
            "dev_123",
            "../weird/id:with:colons",
            &"x".repeat(250),
            ".dotstart",
        ] {
            let k = device_storage_key(raw_id);
            validate_storage_key(&k).unwrap_or_else(|e| panic!("bad key `{k}`: {e}"));
        }

        let started = interpret_device_start(
            200,
            &json!({
                "deviceId": "dev/1",
                "deviceSecret": "sec_1",
                "userCode": "4HYFNA",
                "activationUrl": "https://open-design.ai/cloud/cli/activate?code=4HYFNA",
                "pollIntervalSeconds": 3,
                "expiresAt": "2026-12-09T10:00:00Z"
            }),
        )
        .expect("start");
        assert_eq!(started.device_id, "dev/1");
        assert_eq!(started.device_secret, "sec_1");
        assert_eq!(started.public_payload["auth_id"], "dev/1");
        assert_eq!(started.public_payload["user_code"], "4HYFNA");
        assert_eq!(
            started.public_payload["verification_uri"],
            "https://open-design.ai/cloud/cli/activate?code=4HYFNA"
        );
        assert_eq!(started.public_payload["interval"], 3);
        assert!(
            !started.public_payload.to_string().contains("sec_1"),
            "deviceSecret 不得暴露在公共返回体中"
        );
        assert_eq!(
            device_token_url(DEFAULT_CONTROL_BASE, "dev/1"),
            "https://amr-api.open-design.ai/api/v1/cli/device-authorizations/dev%2F1/token"
        );

        assert_eq!(
            interpret_device_poll(
                200,
                &json!({"status": "pending", "controlKey": null, "runtimeKey": null})
            ),
            DevicePoll::Pending
        );
        match interpret_device_poll(
            200,
            &json!({
                "status": "approved",
                "controlKey": "vela_ctrl_a",
                "runtimeKey": "sk-amr-b",
                "user": {"id": "u1", "email": "ada@example.com"}
            }),
        ) {
            DevicePoll::Approved(cred) => {
                assert!(cred.is_oauth);
                assert_eq!(cred.runtime_key.as_deref(), Some("sk-amr-b"));
                assert_eq!(cred.control_key.as_deref(), Some("vela_ctrl_a"));
                assert_eq!(cred.email.as_deref(), Some("ada@example.com"));
                assert_eq!(cred.uid.as_deref(), Some("u1"));
            }
            other => panic!("expected Approved, got {other:?}"),
        }
        assert!(matches!(
            interpret_device_poll(200, &json!({"status": "expired"})),
            DevicePoll::Expired(_)
        ));
        assert!(matches!(
            interpret_device_poll(404, &json!({})),
            DevicePoll::Expired(_)
        ));
        assert!(matches!(
            interpret_device_poll(401, &json!({"error": "invalid_device_secret"})),
            DevicePoll::Expired(_)
        ));
        assert!(matches!(
            interpret_device_poll(503, &json!({"message": "busy"})),
            DevicePoll::Transient(_)
        ));

        // 脱敏必须在截断前运行，避免半截密钥残留
        assert_eq!(scrub("bad vela_ctrl_abc.def here"), "bad vela_ctrl_… here");
        assert_eq!(scrub("leak sk-amr-XYZ-99"), "leak sk-amr-…");
        let long = format!("{} vela_ctrl_supersecret", "x".repeat(400));
        let cleaned = said(&json!({"error": {"message": long}}), "fallback");
        assert!(!cleaned.contains("supersecret"), "{cleaned}");
        assert_eq!(said(&json!("<html>502</html>"), "fallback"), "fallback");
    }

    #[test]
    fn routing_and_native_user_agent_passthrough() {
        assert_eq!(
            Endpoint::from_gateway_path(CHAT_PATH).map(|e| e.upstream_url(DEFAULT_API_BASE)),
            Some("https://amr-link.open-design.ai/v1/chat/completions".to_string())
        );
        assert_eq!(
            Endpoint::from_gateway_path(RESPONSES_PATH).map(|e| e.upstream_url(DEFAULT_API_BASE)),
            Some("https://amr-link.open-design.ai/v1/responses".to_string())
        );
        assert_eq!(
            Endpoint::from_gateway_path(MESSAGES_PATH).map(|e| e.upstream_url(DEFAULT_API_BASE)),
            Some("https://amr-link.open-design.ai/v1/messages".to_string())
        );
        assert_eq!(
            Endpoint::from_gateway_path(MESSAGES_COUNT_TOKENS_PATH)
                .map(|e| e.upstream_url(DEFAULT_API_BASE)),
            Some("https://amr-link.open-design.ai/v1/messages/count_tokens".to_string())
        );
        for bad in [
            "",
            "/v1/models",
            "/v1/chat/completions/",
            "/v1/chat/completions?x=1",
            "/v1/messages#frag",
            "https://evil.example/v1/messages",
        ] {
            assert_eq!(Endpoint::from_gateway_path(bad), None, "{bad}");
        }

        let client = json!([
            header("Authorization", "Bearer zpk_gateway_key"),
            header("x-api-key", "zpk_gateway_key"),
            header("x-goog-api-key", "zpk_gateway_key"),
            header("User-Agent", "claude-cli/1.0.42 (external, cli)"),
            header("anthropic-beta", "prompt-caching-2024-07-31"),
            header("openai-beta", "responses=v1"),
            header("x-stainless-os", "Windows"),
            header("content-type", "application/json"),
            header("Host", "amr-link.open-design.ai"),
            header("content-length", "42"),
            header("cookie", "sid=1"),
        ]);

        // Chat / Responses: Bearer + 原生 UA 透传 + 不加 anthropic-version
        let chat_h = Value::Array(auth_headers(&client, "sk-amr-1", Endpoint::ChatCompletions));
        assert_eq!(
            header_value(&chat_h, "authorization").as_deref(),
            Some("Bearer sk-amr-1")
        );
        assert!(header_value(&chat_h, "x-api-key").is_none());
        assert!(header_value(&chat_h, "anthropic-version").is_none());
        assert_eq!(
            header_value(&chat_h, "user-agent").as_deref(),
            Some("claude-cli/1.0.42 (external, cli)")
        );
        assert_eq!(
            header_value(&chat_h, "x-stainless-os").as_deref(),
            Some("Windows")
        );
        for gone in ["x-goog-api-key", "host", "content-length", "cookie"] {
            assert!(header_value(&chat_h, gone).is_none(), "{gone}");
        }

        // Messages: x-api-key + 缺省 anthropic-version + 原生 UA 透传 + 无 authorization
        let msg_h = Value::Array(auth_headers(&client, "sk-amr-1", Endpoint::Messages));
        assert_eq!(
            header_value(&msg_h, "x-api-key").as_deref(),
            Some("sk-amr-1")
        );
        assert!(header_value(&msg_h, "authorization").is_none());
        assert_eq!(
            header_value(&msg_h, "anthropic-version").as_deref(),
            Some("2023-06-01")
        );
        assert_eq!(
            header_value(&msg_h, "user-agent").as_deref(),
            Some("claude-cli/1.0.42 (external, cli)")
        );
        assert_eq!(
            header_value(&msg_h, "anthropic-beta").as_deref(),
            Some("prompt-caching-2024-07-31")
        );

        // 客户端未带 User-Agent 时绝不私自注入
        let bare = Value::Array(auth_headers(
            &json!([header("content-type", "application/json")]),
            "sk-amr-1",
            Endpoint::Responses,
        ));
        assert!(header_value(&bare, "user-agent").is_none());

        // 客户端自定义 anthropic-version 时原样保留
        let custom_ver = Value::Array(auth_headers(
            &json!([header("anthropic-version", "2024-01-01")]),
            "sk-amr-1",
            Endpoint::Messages,
        ));
        assert_eq!(
            header_value(&custom_ver, "anthropic-version").as_deref(),
            Some("2024-01-01")
        );
    }

    #[test]
    fn thinking_sse_rewriter_fixes_amr_redacted_and_preserves_anthropic_redacted() {
        // amr-link 的伪 redacted_thinking（含 thinking 字段）在 3 字节极小分片下仍被精确改写
        let stream = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"thinking\":\"\",\"signature\":\"\",\"data\":\"u-0\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"u-0\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        );
        let mut rw = ThinkingSseRewriter::new();
        let mut out = Vec::new();
        for chunk in stream.as_bytes().chunks(3) {
            out.extend_from_slice(&rw.push(chunk));
        }
        out.extend_from_slice(&rw.finish());
        let text = String::from_utf8(out).expect("utf8");
        assert!(!text.contains("\"redacted_thinking\""), "{text}");
        assert!(text.contains("\"type\":\"thinking\""), "{text}");
        assert!(text.contains("\"signature\":\"u-0\""), "{text}");

        // 真正的 Anthropic redacted_thinking（仅带 data 字段，不含 thinking）必须逐字节原样透传
        let real_anthropic = concat!(
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"EmwK...\"}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let mut rw2 = ThinkingSseRewriter::new();
        let mut out2 = rw2.push(real_anthropic.as_bytes());
        out2.extend_from_slice(&rw2.finish());
        assert_eq!(String::from_utf8(out2).expect("utf8"), real_anthropic);

        // CRLF 换行风格必须保持 CRLF
        let crlf = "event: content_block_start\r\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"thinking\":\"\",\"signature\":\"\",\"data\":\"u-0\"}}\r\n\r\n";
        let mut rw3 = ThinkingSseRewriter::new();
        let mut out3 = rw3.push(crlf.as_bytes());
        out3.extend_from_slice(&rw3.finish());
        let text3 = String::from_utf8(out3).expect("utf8");
        assert!(text3.ends_with("\r\n\r\n"), "{text3:?}");
        assert!(text3.contains("\"type\":\"thinking\""), "{text3}");
    }

    #[test]
    fn catalog_merges_seed_rates_caps_and_filters_media() {
        let live = json!({
            "data": [
                {
                    "id": "gpt-6-luna",
                    "architecture": {"input_modalities": ["text", "image", "file"], "output_modalities": ["text"]},
                    "metadata": {"cost": "low", "capability": "standard", "context_limit": 1050000, "context_budget": 304000}
                },
                {
                    "id": "glm-5.3-flash",
                    "architecture": {"input_modalities": ["text", "image", "video"], "output_modalities": ["text"]},
                    "metadata": {"cost": "low", "capability": "advanced", "context_limit": 1048000, "context_budget": 232000}
                },
                {
                    "id": "deepseek-v4.1-flash-eco",
                    "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
                    "metadata": {"cost": "low", "capability": "advanced", "context_limit": 1048000, "context_budget": 232000}
                },
                {
                    "id": "deepseek-v4-pro",
                    "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
                    "metadata": {"cost": "high", "capability": "advanced", "context_limit": 1048000, "context_budget": 232000}
                },
                {
                    "id": "brand-new-9",
                    "architecture": {"input_modalities": ["text", "image"]},
                    "metadata": {"cost": "high", "capability": "advanced"}
                },
                {
                    "id": "wan-2.7",
                    "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["video"]},
                    "metadata": {}
                },
                {
                    "id": "seedream-5.0-flash",
                    "architecture": {"input_modalities": ["text"], "output_modalities": ["image"]},
                    "metadata": {}
                }
            ]
        });

        let models = catalog_models(&live, None);
        let ids: Vec<&str> = models.iter().filter_map(|m| m["id"].as_str()).collect();
        assert_eq!(
            ids,
            [
                "gpt-6-luna",
                "glm-5.3-flash",
                "deepseek-v4.1-flash-eco",
                "deepseek-v4-pro",
                "brand-new-9"
            ]
        );
        // GPT-6 Luna：x4 倍率、不思考、无档位
        assert_eq!(models[0]["rate"], "x4");
        assert_eq!(models[0]["capabilities"]["reasoning"], false);
        assert_eq!(models[0]["reasoning_efforts"], json!([]));
        assert_eq!(models[0]["preferred_protocol"], "openai");
        assert_eq!(
            models[0]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        // GLM 5.3 Flash：实测输出上限钳制到 131072、首选 messages
        assert_eq!(models[1]["limit"]["output"], 131_072);
        assert_eq!(models[1]["preferred_api"], "messages");
        assert_eq!(models[1]["preferred_protocol"], "anthropic");
        assert_eq!(models[1]["rate"], "x1");
        // DeepSeek V4.1 Flash Eco：保留种子 image 模态、0.27x 倍率
        assert_eq!(models[2]["capabilities"]["input"]["image"], true);
        assert_eq!(models[2]["rate"], "x0.27");
        // DeepSeek V4 Pro：首选 responses、x1 倍率
        assert_eq!(models[3]["preferred_api"], "responses");
        assert_eq!(models[3]["preferred_protocol"], "openai_responses");
        assert_eq!(
            models[3]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        assert_eq!(models[3]["rate"], "x1");
        // 未知新模型：沿用目录 cost 词 high -> x2、默认上限 200k/32k、advanced -> reasoning=true
        assert_eq!(models[4]["rate"], "x2");
        assert_eq!(
            models[4]["limit"],
            json!({"context": 200_000, "output": 32_000})
        );
        assert_eq!(models[4]["capabilities"]["reasoning"], true);

        // 白名单过滤
        let filtered = catalog_models(&live, Some(&["glm-5.3-flash".into()]));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["id"], "glm-5.3-flash");
        assert_eq!(seed_catalog().len(), SEED_MODELS.len());
    }

    #[test]
    fn quota_formats_windows_balance_and_reset_cards() {
        let preflight = json!({
            "balanceUsd": "1.5000",
            "codingPlan": {
                "eligible": true,
                "tier": "go",
                "windows": [
                    {"durationSeconds": 604800, "usedCredits": "16251", "limitCredits": "150000", "resetsAt": "2026-10-18T06:36:14.000Z"},
                    {"durationSeconds": 18000, "usedCredits": "16251", "limitCredits": "50000", "resetsAt": "2026-10-11T11:36:14.000Z"},
                    {"durationSeconds": 3600, "usedCredits": "10", "limitCredits": "0"}
                ]
            }
        });
        let summary = json!({
            "membershipTier": "go",
            "subscriptionStatus": "active",
            "subscriptionCancelAtPeriodEnd": false,
            "subscriptionCurrentPeriodEnd": "2026-11-11T06:36:14.000Z",
            "balanceUsd": "1.5000"
        });
        let cards = parse_reset_cards(&json!({
            "items": [
                {"id": "c1", "state": "available", "expiresAt": "2026-12-20T00:00:00Z"},
                {"id": "c2", "state": "used", "expiresAt": "2026-12-01T00:00:00Z"},
                {"id": "c3", "state": "available", "expiresAt": "2026-12-15T00:00:00Z"}
            ]
        }))
        .expect("cards");
        assert_eq!(cards.available, 2);
        assert_eq!(
            cards.earliest_expires_at.as_deref(),
            Some("2026-12-15T00:00:00Z")
        );

        let view = quota_view(
            &preflight,
            Some(&summary),
            Some(&cards),
            Some("go"),
            Some("ada@example.com"),
        );
        assert_eq!(view["plan"], "opendesign");
        assert_eq!(view["label"], "Design Plan Go");
        assert_eq!(view["tier"], "go");
        assert_eq!(view["unit"], "Credits");
        assert_eq!(view["account_status"], "active");
        assert_eq!(view["healthy"], true);
        assert_eq!(view["currency"], "usd");
        assert_eq!(view["balance"], 1.5);
        assert_eq!(view["display"], "$1.50");
        assert_eq!(view["renew"], "auto");
        assert_eq!(view["user"], "ada@example.com");
        let windows = view["windows"].as_array().expect("windows");
        assert_eq!(
            windows.len(),
            2,
            "limit<=0 的窗口应被跳过，且短窗口排在前面"
        );
        assert_eq!(windows[0]["name"], "5 小时");
        assert_eq!(windows[0]["usage_percent"], 32.5);
        assert_eq!(windows[0]["display"], "16.3k / 50k credits");
        assert_eq!(windows[0]["remaining_resets"], 2);
        assert_eq!(windows[1]["name"], "7 天");
        assert_eq!(windows[1]["usage_percent"], 10.8);
        assert_eq!(windows[1]["display"], "16.3k / 150k credits");
        assert_eq!(view["reset_cards"]["available"], 2);
    }

    #[test]
    fn describe_ui_validates_against_zenpie_decl() {
        let doc = describe();
        let layout: PageLayout = serde_json::from_value(doc["layout"].clone()).expect("layout");
        validate_layout(&layout).expect("layout 合法");
        let nodes: Vec<DeclNode> =
            serde_json::from_value(doc["nodes"].clone()).expect("合法 DeclNode 树");
        assert!(nodes.iter().map(DeclNode::node_count).sum::<usize>() <= MAX_NODES);
        for node in &nodes {
            validate_tree(node).expect("节点树通过 zenpie-decl 校验");
            if let DeclNode::Section { children, .. } = node {
                for child in children {
                    if let DeclNode::Table { columns, rows } = child {
                        assert!(!rows.is_empty(), "{node:?}：空表格");
                        for row in rows {
                            assert_eq!(row.len(), columns.len(), "{row:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn passthrough_endpoints_and_catalog_metadata_are_preserved() {
        for (path, endpoint, expected) in [
            (
                EMBEDDINGS_PATH,
                Endpoint::Embeddings,
                "https://amr-link.open-design.ai/v1/embeddings",
            ),
            (
                RERANK_PATH,
                Endpoint::Rerank,
                "https://amr-link.open-design.ai/v1/rerank",
            ),
            (
                SYSTEMONE_PATH,
                Endpoint::SystemOne,
                "https://amr-link.open-design.ai/v1/systemone",
            ),
        ] {
            assert_eq!(Endpoint::from_gateway_path(path), Some(endpoint));
            assert_eq!(endpoint.upstream_url(DEFAULT_API_BASE), expected);
            assert!(!endpoint.is_anthropic_messages());
            let hdrs = Value::Array(auth_headers(
                &json!([header("x-api-key", "zpk_gateway_key")]),
                "sk-amr-rt1",
                endpoint,
            ));
            assert_eq!(
                header_value(&hdrs, "authorization").as_deref(),
                Some("Bearer sk-amr-rt1")
            );
            assert!(header_value(&hdrs, "x-api-key").is_none());
        }

        let live = json!({
            "data": [
                {
                    "id": "text-embedding-3-large",
                    "architecture": {"output_modalities": ["embeddings"]}
                },
                {
                    "id": "od-rerank-1",
                    "supported_apis": ["rerank"]
                },
                {
                    "id": "od-systemone-1",
                    "supported_apis": ["systemone"]
                }
            ]
        });
        let models = catalog_models(&live, None);
        assert_eq!(models.len(), 3);
        assert_eq!(models[0]["protocols"], json!(["embeddings"]));
        assert_eq!(models[0]["supported_apis"], json!(["embeddings"]));
        assert_eq!(models[0]["capabilities"]["reasoning"], false);
        assert_eq!(models[1]["protocols"], json!(["rerank"]));
        assert_eq!(models[2]["protocols"], json!(["systemone"]));
    }
}
