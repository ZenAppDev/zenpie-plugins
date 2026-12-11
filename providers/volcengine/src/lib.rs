//! `provider-volcengine`：火山引擎方舟 Volcengine Ark 模型供应商（`provider` 多例槽位）。
//!
//! 导出 3 个渠道：
//!
//! | provider id | 类型 | OpenAI / Responses 根地址 | Anthropic 根地址 |
//! | --- | --- | --- | --- |
//! | `volcengine-coding` | Coding Plan | `https://ark.cn-beijing.volces.com/api/coding/v3` | `https://ark.cn-beijing.volces.com/api/coding` |
//! | `volcengine-agent` | Agent Plan | `https://ark.cn-beijing.volces.com/api/plan/v3` | `https://ark.cn-beijing.volces.com/api/plan` |
//! | `volcengine` | 按量付费（PAYG） | `https://ark.cn-beijing.volces.com/api/v3` | — |

pub mod catalog;
pub mod media;
pub mod routing;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use serde_json::Value;
use zenpie_plugin::{PluginError, result};

pub use catalog::{ark_plan_seed_models, catalog_models, is_model_id, parse_allowlist};
pub use media::{
    MediaRoute, build_ark_image_request, build_ark_video_request, media_upstream_url,
    normalize_ark_video_status, parse_media_route, translate_ark_image_response,
    translate_ark_video_create_response, translate_ark_video_status_response,
};
pub use routing::{
    auth_headers, is_allowed_inference_method, is_anthropic_path, key_outcome, upstream_url,
};
pub use ui::describe;

/// 网关 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关 OpenAI Responses 入口。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// 网关 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关 Anthropic Token 计数入口。
pub const COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";
/// 网关向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = zenpie_plugins_kit::EMBEDDINGS_PATH;

/// 客户端未带 `anthropic-version` 时使用的默认版本。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// `429` 没带 `Retry-After` 时的缺省冷却时长。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;

/// 不转发给上游的请求头。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Volcengine Ark 供应商渠道规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSpec {
    /// provider id 与缺省 KeyPool 名。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 是否为套餐渠道（Coding / Agent Plan）。
    pub is_plan: bool,
    /// OpenAI / Responses 根地址。
    pub openai_base: &'static str,
    /// Anthropic 兼容根地址（仅 Plan 渠道支持）。
    pub anthropic_base: Option<&'static str>,
    /// 是否支持 `/v1/embeddings`。
    pub supports_embeddings: bool,
}

impl ProviderSpec {
    /// `/models` 上游地址。
    pub fn models_url(&self) -> String {
        format!("{}/models", self.openai_base)
    }

    /// 该渠道支持的 ZenPie 协议列表。
    pub const fn protocols(&self) -> &'static [&'static str] {
        if self.anthropic_base.is_some() {
            &["openai", "openai_responses", "anthropic"]
        } else {
            &["openai", "openai_responses"]
        }
    }
}

/// 方舟 Coding Plan。
pub const CODING: ProviderSpec = ProviderSpec {
    id: "volcengine-coding",
    label: "Volcengine Ark Coding Plan",
    is_plan: true,
    openai_base: "https://ark.cn-beijing.volces.com/api/coding/v3",
    anthropic_base: Some("https://ark.cn-beijing.volces.com/api/coding"),
    supports_embeddings: false,
};

/// 方舟 Agent Plan。
pub const AGENT: ProviderSpec = ProviderSpec {
    id: "volcengine-agent",
    label: "Volcengine Ark Agent Plan",
    is_plan: true,
    openai_base: "https://ark.cn-beijing.volces.com/api/plan/v3",
    anthropic_base: Some("https://ark.cn-beijing.volces.com/api/plan"),
    supports_embeddings: false,
};

/// 方舟按量付费 PAYG。
pub const PAYG: ProviderSpec = ProviderSpec {
    id: "volcengine",
    label: "Volcengine Ark (PAYG)",
    is_plan: false,
    openai_base: "https://ark.cn-beijing.volces.com/api/v3",
    anthropic_base: None,
    supports_embeddings: true,
};

/// 全部导出的 Volcengine Ark 渠道规格。
pub const PROVIDERS: [ProviderSpec; 3] = [CODING, AGENT, PAYG];

/// 按 `provider-id` 查找规格。
pub fn resolve_provider(id: &str) -> Result<&'static ProviderSpec, PluginError> {
    PROVIDERS
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-volcengine 没有 `{id}` 这个 provider（可用：volcengine-coding、volcengine-agent、volcengine）"
            ))
        })
}

/// 校验 Volcengine Ark API Key 非空且为可见 ASCII。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::new(
            "unauthorized",
            "Volcengine Ark API 密钥不能为空，且不能包含空白或控制字符",
        ));
    }
    Ok(key.to_string())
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
        "Volcengine Ark 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn quota_unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "Volcengine Ark 暂不提供统一配额查询接口",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    let list: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "name": p.label,
                "kind": "volcengine",
                "region": "cn",
                "endpoint": p.openai_base,
                "protocols": p.protocols(),
                "auth": ["api_key"],
                "quota_supported": false,
            })
        })
        .collect();
    result(Ok(Value::Array(list)))
}

fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, models, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}
