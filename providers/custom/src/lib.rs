//! `provider-custom`：纯自定义模型接口供应商（`provider` 多例槽位）。
//!
//! 取代旧版 `provider-std` 中的自定义端点能力，默认**绝不**自动创建 OpenAI / Anthropic / Gemini
//! 官方供应商；仅按用户显式配置的多实例 `instances` 或顶层快捷表单（`api_base` + `protocol`）
//! 接入第三方中转站或局域网自托管服务。
//!
//! 支持四种上游协议模式：`openai`（OpenAI Chat）、`openai_responses`（OpenAI Responses）、
//! `anthropic`（Anthropic Messages）与 `gemini`（Google Gemini 原生及 `/v1beta/openai` 兼容），
//! 并支持可选免密局域网直连、智能 `/v1` 防重拼、零拷贝流式透传与 Gemini 规范媒体转换。

mod config;
mod routing;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use serde_json::Value;
use zenpie_plugin::{PluginError, result};

pub use config::{
    AuthMode, CustomInstance, CustomTemplate, DEFAULT_QUICK_LABEL, DEFAULT_QUICK_PROVIDER_ID,
    SUPPORTED_PROTOCOLS, TEMPLATES, instance, instances, list_presets_payload, normalize_protocol,
    normalize_provider_id, quick_provider_id, template_to_json,
};
pub use ui::describe;

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", api_key_or_none_only);
zenpie_plugin::export!("provider", "finish", api_key_or_none_only);
zenpie_plugin::export!("provider", "refresh", api_key_or_none_only);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", quota_unsupported);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_or_none_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "自定义模型接口支持通过 API 密钥或局域网免密接入，不支持 OAuth 授权流程",
    )))
}

fn quota_unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "自定义模型接口不提供统一的余额/配额查询接口",
    )))
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, list_providers, models, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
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
fn ui_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}
