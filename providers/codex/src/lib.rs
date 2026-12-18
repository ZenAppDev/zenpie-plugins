//! `provider-codex`：ChatGPT Codex 订阅模型供应商（`provider` 多例槽位）。
//!
//! 通过 ChatGPT OAuth（设备码或浏览器 PKCE）复用 ChatGPT Plus / Pro / Team 订阅：
//! - `authorize` / `finish`：支持 `device_code`（`auth.openai.com/codex/device` 自动轮询）
//!   与 `oauth`（浏览器 PKCE + 回调链接回填）；
//! - `refresh`：用 `refresh_token` 刷新短期 `access_token`，并更新插件隔离缓存；
//! - `models`：拉取 `chatgpt.com/backend-api/codex/models`，失败或空目录时回退内置种子列表；
//! - `call`：规整 `/v1/responses` 载荷并转发至 `chatgpt.com/backend-api/codex/responses`
//!   （流式响应零拷贝直通，非流式请求自动聚合 SSE 终态 JSON，遇 `401` 自动刷新重试一次）；
//! - `quota`：查询 `chatgpt.com/backend-api/wham/usage`，返回主/次滚动窗口与 Credits 快照。

pub mod catalog;
pub mod oauth;
pub mod quota;
pub mod routing;
pub mod sticky;
pub mod tool_compat;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_compat;

use serde_json::Value;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::provider::{AuthMethodSpec, ProviderDescriptor};

pub use catalog::{
    catalog_models, extract_base_instructions_map, extract_base_instructions_object,
    lookup_base_instructions, parse_allowlist, seed_models,
};
pub use oauth::{
    DeviceStart, DeviceTokenPoll, JwtClaims, OAuthMethod, PROACTIVE_REFRESH_LEAD_SECS,
    PkceAuthRequest, REFRESH_REASON_FORCED, REFRESH_REASON_PROACTIVE, REFRESH_REASON_SCHEDULED,
    REFRESH_REASON_UNAUTHORIZED, StoredCredential, build_pkce_authorize_url,
    build_pkce_token_exchange_body, build_refresh_payload, decode_jwt_claims, device_token_url,
    device_usercode_url, extract_token_error_code, interpret_device_poll, interpret_device_start,
    interpret_token_exchange, interpret_token_exchange_with_now, is_permanent_token_error,
    oauth_token_url, parse_credential, parse_pkce_callback_input, resolve_oauth_method,
    resolve_refresh_reason,
};
pub use quota::{
    codex_goes_on_credits, extract_codex_error_detail, format_usage_http_error,
    is_cloudflare_challenge, is_codex_held, normalize_spend_unit, parse_usage_response,
    parse_usage_response_with_now,
};
pub use routing::{
    CodexHeaderCtx, PreparedRequest, auth_headers, auth_headers_with_context, codex_user_agent,
    extract_completed_response_from_sse, instructions_after_input, is_allowed_inference_method,
    key_outcome, normalize_compact_body, normalize_responses_body,
    normalize_responses_body_with_instructions, upstream_url, usage_headers,
};
pub use sticky::{
    account_scope_hash, cookie_jar_mem_key, extract_allowed_set_cookies, extract_turn_key,
    is_allowed_codex_cookie, merge_cookie_jar, record_turn_state, render_cookie_header,
    resolve_turn_state, turn_state_mem_key,
};
pub use tool_compat::{
    codex_tool_name, ensure_cached_web_search, is_responses_lite, is_valid_codex_tool_name,
    normalize_input_audio, normalize_tool_strict, restore_tool_names_in_sse,
    restore_tool_names_in_value, sanitize_tool_names, sanitize_tool_names_with_map,
};
pub use ui::describe;

/// 导出的 provider id 与默认 KeyPool 名。
pub const PROVIDER_ID: &str = "codex";
/// 展示名称。
pub const PROVIDER_LABEL: &str = "ChatGPT Codex";
/// 官方公开 Codex OAuth Client ID。
pub const DEFAULT_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// 默认 OpenAI Auth 根地址。
pub const DEFAULT_AUTH_BASE: &str = "https://auth.openai.com";
/// 默认 ChatGPT Codex 后端根地址。
pub const DEFAULT_CODEX_BASE: &str = "https://chatgpt.com/backend-api/codex";
/// 默认 PKCE 回调地址（与 Codex CLI 一致）。
pub const DEFAULT_PKCE_REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
/// Codex `originator` 请求头默认值。
pub const DEFAULT_ORIGINATOR: &str = "codex_cli_rs";
/// 拉取 `/models` 及请求头携带的固定默认客户端稳定版本（对齐 `@openai/codex` 稳定发布版，不做运行时动态探测）。
pub const DEFAULT_CLIENT_VERSION: &str = "0.179.0";
/// 持久化存储键：按模型缓存上游 `/codex/models` 返回的官方指令（冷启动直接 `call` 也可命中）。
pub const BASE_INSTRUCTIONS_STORAGE_KEY: &str = "codex.base_instructions";
/// 兼容旧版易失存储键：读取回退使用。
pub const BASE_INSTRUCTIONS_MEM_KEY: &str = "mem.codex.base_instructions";
/// `429` 缺少 `Retry-After` 时的缺省退避毫秒数。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;
/// 网关 Responses 对话入口。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// 网关 Responses 压缩入口。
pub const RESPONSES_COMPACT_PATH: &str = "/v1/responses/compact";
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 1] = ["openai_responses"];
/// 支持的认证方式列表。
pub const AUTH_METHODS: [&str; 2] = ["device_code", "oauth"];

/// 不转发给上游的请求头。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 插件模块设置（纯函数解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// OAuth Client ID。
    pub client_id: String,
    /// OpenAI Auth 站点根地址。
    pub auth_base: String,
    /// ChatGPT Codex 后端根地址。
    pub codex_base: String,
    /// 可选自定义配额查询地址。
    pub usage_url: Option<String>,
    /// `/models` 查询携带的 `client_version`。
    pub client_version: String,
}

impl Settings {
    /// 从模块设置 JSON 解析配置。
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
        let usage_url = v
            .get("usage_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string());
        Self {
            client_id: pick("client_id", DEFAULT_CLIENT_ID),
            auth_base: pick("auth_base", DEFAULT_AUTH_BASE),
            codex_base: pick("codex_base", DEFAULT_CODEX_BASE),
            usage_url,
            client_version: pick("client_version", DEFAULT_CLIENT_VERSION),
        }
    }

    /// 推导 `/models` 查询地址。
    pub fn models_url(&self) -> String {
        format!(
            "{}/models?client_version={}",
            self.codex_base,
            zenpie_plugins_kit::percent_encode(&self.client_version)
        )
    }

    /// 推导配额查询地址（默认把 `/codex` 后缀替换为 `/wham/usage`）。
    pub fn resolved_usage_url(&self) -> String {
        if let Some(u) = &self.usage_url {
            return u.clone();
        }
        let backend_root = self
            .codex_base
            .strip_suffix("/codex")
            .unwrap_or(&self.codex_base);
        format!("{backend_root}/wham/usage")
    }
}

/// 校验 `provider-id` 是否属于本插件。
pub fn validate_provider_id(id: &str) -> Result<(), PluginError> {
    if id.is_empty() || id == PROVIDER_ID {
        Ok(())
    } else {
        Err(PluginError::invalid_input(format!(
            "provider-codex 没有 `{id}` 这个 provider（仅支持 `{PROVIDER_ID}`）"
        )))
    }
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    authorize: wasm::authorize,
    finish: wasm::finish,
    refresh: wasm::refresh,
    models: wasm::models,
    call: wasm::call,
    quota: wasm::quota,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
);

fn list_providers(_: Value) -> Option<Value> {
    let auth_methods = [
        AuthMethodSpec::device_code("OpenAI 设备码登录"),
        AuthMethodSpec::new("oauth", "浏览器 OAuth (PKCE)", Some("pkce")),
    ];
    let desc = ProviderDescriptor::new(
        PROVIDER_ID,
        PROVIDER_LABEL,
        "codex",
        &PROTOCOLS,
        &AUTH_METHODS,
        true,
    )
    .brand_label("ChatGPT Codex")
    .short_label("Codex")
    .aliases(&["chatgpt-codex", "openai-codex"])
    .plan("subscription", "ChatGPT 订阅")
    .default_base_url(DEFAULT_CODEX_BASE)
    .console_url("https://chatgpt.com/codex")
    .auth_methods(&auth_methods);
    result(Ok(Value::Array(vec![desc.into_value()])))
}
