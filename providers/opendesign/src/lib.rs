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
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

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
pub use ui::describe;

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
