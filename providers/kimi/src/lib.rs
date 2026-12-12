//! `provider-kimi`：Moonshot Kimi 模型供应商（`provider` 多例槽位）。
//!
//! 导出 4 个渠道（Kimi Coding 渠道同时支持 OAuth 设备码登录与 API 密钥；开放平台渠道支持 API 密钥）：
//!
//! | provider id | 区域 | 计费方式 | 认证方式 | OpenAI 根地址 | Anthropic 根地址 |
//! | --- | --- | --- | --- | --- | --- |
//! | `kimi-code-cn` | 国内（CN） | Kimi Coding | `device_code` / `api_key` | `https://api.kimi.com/coding/v1` | `https://api.kimi.com/coding` |
//! | `kimi-code-global` | 国际（Global） | Kimi Coding | `device_code` / `api_key` | `https://api.kimi.ai/coding/v1` | `https://api.kimi.ai/coding` |
//! | `kimi-cn` | 国内（CN） | 按量付费（PAYG） | `api_key` | `https://api.moonshot.cn/v1` | `https://api.moonshot.cn/anthropic` |
//! | `kimi-global` | 国际（Global） | 按量付费（PAYG） | `api_key` | `https://api.moonshot.ai/v1` | `https://api.moonshot.ai/anthropic` |

pub mod catalog;
pub mod oauth;
pub mod quota;
pub mod routing;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use serde_json::Value;
use zenpie_plugin::{PluginError, result};

pub use catalog::{catalog_models, is_model_id, parse_allowlist, seed_models};
pub use oauth::{
    DEFAULT_OAUTH_CLIENT_ID, DeviceAuthStart, DeviceTokenPoll, KIMI_CLI_USER_AGENT, MSH_PLATFORM,
    MSH_VERSION, OAuthCredential, StoredCredential, build_device_auth_body,
    build_device_token_body, build_refresh_token_body, device_authorization_url,
    interpret_device_auth_start, interpret_device_token_poll, interpret_refresh_response,
    msh_headers, oauth_token_url, parse_credential, parse_credential_json, resolve_oauth_client_id,
    resolve_oauth_host, validate_oauth_authorize,
};
pub use quota::{parse_coding_usages, parse_moonshot_balance};
pub use routing::{
    auth_headers, is_allowed_inference_method, is_anthropic_path, key_outcome, oauth_auth_headers,
    oauth_metadata_headers, upstream_url,
};
pub use ui::describe;

/// 网关 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关 Anthropic Token 计数入口。
pub const COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";

/// 客户端未带 `anthropic-version` 时使用的默认版本。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// `429` 没带 `Retry-After` 时的缺省冷却时长。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "anthropic"];

/// 不转发给上游的请求头。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Kimi 供应商渠道规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSpec {
    /// provider id 与缺省 KeyPool 名。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 区域代码（`cn` / `global`）。
    pub region: &'static str,
    /// 是否为 Kimi Coding Plan（支持 OAuth 设备码与 API Key）。
    pub is_coding: bool,
    /// OpenAI 兼容 API 根地址。
    pub openai_base: &'static str,
    /// Anthropic 兼容 API 根地址。
    pub anthropic_base: &'static str,
    /// 默认 OAuth 服务主机根地址（仅 Coding 渠道有效）。
    pub oauth_host: &'static str,
}

impl ProviderSpec {
    /// `/models` 上游地址。
    pub fn models_url(&self) -> String {
        format!("{}/models", self.openai_base)
    }

    /// 配额或余额查询上游地址。
    pub fn quota_url(&self) -> String {
        if self.is_coding {
            format!("{}/usages", self.openai_base)
        } else {
            format!("{}/users/me/balance", self.openai_base)
        }
    }

    /// 该渠道支持的认证方式列表。
    pub const fn auth_methods(&self) -> &'static [&'static str] {
        if self.is_coding {
            &["device_code", "api_key"]
        } else {
            &["api_key"]
        }
    }
}

/// 国内 Kimi Coding Plan。
pub const CODE_CN: ProviderSpec = ProviderSpec {
    id: "kimi-code-cn",
    label: "Kimi Coding (CN)",
    region: "cn",
    is_coding: true,
    openai_base: "https://api.kimi.com/coding/v1",
    anthropic_base: "https://api.kimi.com/coding",
    oauth_host: "https://auth.kimi.com",
};

/// 国际 Kimi Coding Plan。
pub const CODE_GLOBAL: ProviderSpec = ProviderSpec {
    id: "kimi-code-global",
    label: "Kimi Coding (Global)",
    region: "global",
    is_coding: true,
    openai_base: "https://api.kimi.ai/coding/v1",
    anthropic_base: "https://api.kimi.ai/coding",
    oauth_host: "https://auth.kimi.ai",
};

/// 国内 Moonshot 按量付费。
pub const PAYG_CN: ProviderSpec = ProviderSpec {
    id: "kimi-cn",
    label: "Moonshot Kimi (CN)",
    region: "cn",
    is_coding: false,
    openai_base: "https://api.moonshot.cn/v1",
    anthropic_base: "https://api.moonshot.cn/anthropic",
    oauth_host: "",
};

/// 国际 Moonshot 按量付费。
pub const PAYG_GLOBAL: ProviderSpec = ProviderSpec {
    id: "kimi-global",
    label: "Moonshot Kimi (Global)",
    region: "global",
    is_coding: false,
    openai_base: "https://api.moonshot.ai/v1",
    anthropic_base: "https://api.moonshot.ai/anthropic",
    oauth_host: "",
};

/// 全部导出的 Kimi 渠道规格。
pub const PROVIDERS: [ProviderSpec; 4] = [CODE_CN, CODE_GLOBAL, PAYG_CN, PAYG_GLOBAL];

/// 按 `provider-id` 查找规格。
pub fn resolve_provider(id: &str) -> Result<&'static ProviderSpec, PluginError> {
    PROVIDERS
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-kimi 没有 `{id}` 这个 provider（可用：kimi-code-cn、kimi-code-global、kimi-cn、kimi-global）"
            ))
        })
}

/// 校验 Kimi API Key 或 OAuth 令牌非空且为可见 ASCII。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::new(
            "unauthorized",
            "Moonshot Kimi 密钥或令牌不能为空，且不能包含空白或控制字符",
        ));
    }
    Ok(key.to_string())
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
    let list: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "name": p.label,
                "kind": "kimi",
                "region": p.region,
                "endpoint": p.openai_base,
                "protocols": PROTOCOLS,
                "auth": p.auth_methods(),
                "quota_supported": true,
            })
        })
        .collect();
    result(Ok(Value::Array(list)))
}

fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

#[cfg(target_arch = "wasm32")]
use wasm::{authorize, call, finish, models, quota, refresh, ui_invoke_action};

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
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}
