//! `provider-stepfun`：阶跃星辰 StepFun 模型供应商（`provider` 多例槽位）。
//!
//! 导出 4 个渠道：
//!
//! | provider id | 区域 | 计费方式 | OpenAI 根地址 | Anthropic 根地址 |
//! | --- | --- | --- | --- | --- |
//! | `stepfun-plan-cn` | 国内（CN） | Step Plan | `https://api.stepfun.com/step_plan/v1` | `https://api.stepfun.com/step_plan` |
//! | `stepfun-cn` | 国内（CN） | 按量付费（PAYG） | `https://api.stepfun.com/v1` | `https://api.stepfun.com` |
//! | `stepfun-plan-global` | 国际（Global） | Step Plan | `https://api.stepfun.ai/step_plan/v1` | `https://api.stepfun.ai/step_plan` |
//! | `stepfun-global` | 国际（Global） | 按量付费（PAYG） | `https://api.stepfun.ai/v1` | `https://api.stepfun.ai` |

pub mod catalog;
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
pub use quota::{parse_accounts_balance, parse_plan_usage};
pub use routing::{
    auth_headers, is_allowed_inference_method, is_anthropic_path, key_outcome, upstream_url,
};
pub use ui::describe;

/// 网关 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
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
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "anthropic"];

/// 不转发给上游的请求头。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// StepFun 供应商渠道规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSpec {
    /// provider id 与缺省 KeyPool 名。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 区域代码（`cn` / `global`）。
    pub region: &'static str,
    /// 是否为 Step Plan 订阅套餐。
    pub is_plan: bool,
    /// OpenAI 兼容 API 根地址。
    pub openai_base: &'static str,
    /// Anthropic 兼容 API 根地址。
    pub anthropic_base: &'static str,
}

impl ProviderSpec {
    /// `/models` 上游地址。
    pub fn models_url(&self) -> String {
        format!("{}/models", self.openai_base)
    }

    /// 额度或余额查询上游地址。
    pub fn quota_url(&self) -> String {
        if self.is_plan {
            format!("{}/usage", self.openai_base)
        } else {
            format!("{}/accounts", self.openai_base)
        }
    }
}

/// 国内站 Step Plan。
pub const PLAN_CN: ProviderSpec = ProviderSpec {
    id: "stepfun-plan-cn",
    label: "StepFun Step Plan (CN)",
    region: "cn",
    is_plan: true,
    openai_base: "https://api.stepfun.com/step_plan/v1",
    anthropic_base: "https://api.stepfun.com/step_plan",
};

/// 国内站按量付费 PAYG。
pub const PAYG_CN: ProviderSpec = ProviderSpec {
    id: "stepfun-cn",
    label: "StepFun (CN)",
    region: "cn",
    is_plan: false,
    openai_base: "https://api.stepfun.com/v1",
    anthropic_base: "https://api.stepfun.com",
};

/// 国际站 Step Plan。
pub const PLAN_GLOBAL: ProviderSpec = ProviderSpec {
    id: "stepfun-plan-global",
    label: "StepFun Step Plan (Global)",
    region: "global",
    is_plan: true,
    openai_base: "https://api.stepfun.ai/step_plan/v1",
    anthropic_base: "https://api.stepfun.ai/step_plan",
};

/// 国际站按量付费 PAYG。
pub const PAYG_GLOBAL: ProviderSpec = ProviderSpec {
    id: "stepfun-global",
    label: "StepFun (Global)",
    region: "global",
    is_plan: false,
    openai_base: "https://api.stepfun.ai/v1",
    anthropic_base: "https://api.stepfun.ai",
};

/// 全部导出的 StepFun 渠道规格。
pub const PROVIDERS: [ProviderSpec; 4] = [PLAN_CN, PAYG_CN, PLAN_GLOBAL, PAYG_GLOBAL];

/// 按 `provider-id` 查找规格。
pub fn resolve_provider(id: &str) -> Result<&'static ProviderSpec, PluginError> {
    PROVIDERS
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-stepfun 没有 `{id}` 这个 provider（可用：stepfun-plan-cn、stepfun-cn、stepfun-plan-global、stepfun-global）"
            ))
        })
}

/// 校验 StepFun API Key 非空且为可见 ASCII。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::new(
            "unauthorized",
            "StepFun API 密钥不能为空，且不能包含空白或控制字符",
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
zenpie_plugin::export!("provider", "quota", quota);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "StepFun 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    let list: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "name": p.label,
                "kind": "stepfun",
                "region": p.region,
                "endpoint": p.openai_base,
                "protocols": PROTOCOLS,
                "auth": ["api_key"],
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
use wasm::{call, models, quota, ui_invoke_action};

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
