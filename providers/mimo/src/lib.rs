//! `provider-mimo`：小米 MiMo 模型供应商（`provider` 多例槽位）。
//!
//! 导出 4 个互不串账的供应商实例：
//!
//! | provider id | 计费方式 | 上游主机 | 密钥前缀 |
//! | --- | --- | --- | --- |
//! | `mimo-plan-cn` | Token Plan（中国区） | `token-plan-cn.xiaomimimo.com` | `tp-` / `ttp-` |
//! | `mimo-plan-sgp` | Token Plan（新加坡区） | `token-plan-sgp.xiaomimimo.com` | `tp-` / `ttp-` |
//! | `mimo-plan-ams` | Token Plan（阿姆斯特丹区） | `token-plan-ams.xiaomimimo.com` | `tp-` / `ttp-` |
//! | `mimo` | 按量付费（PAYG） | `api.xiaomimimo.com` | `sk-` |
//!
//! 能力概览：
//! - `call`：OpenAI Chat Completions、OpenAI Responses、Anthropic Messages / `count_tokens`
//!   及 PAYG `/v1/embeddings`；生成路径自动按模型真实上限（`<= 131072`）裁剪
//!   `max_completion_tokens` / `max_tokens` / `max_output_tokens`，并将 Chat 路径的
//!   `reasoning_effort` 转换为 MiMo 原生 `thinking.type`；
//! - `models`：实时请求 `/v1/models` 并合并 `mimo-v2.6-pro` / `mimo-v2.6-flash` / `mimo-v2.6-pro-ultraspeed`
//!   能力元数据（1M 上下文 / 128K 输出 / 二值思考开关 `["none", "high"]` / 显式 `web_search`），
//!   Token Plan 端点返回空或 404 时回退到内置种子目录；
//! - `quota`：Token Plan 查询 `/v1/platform/token_plan`，PAYG 查询 `/v1/platform/balance`；
//! - `ui-decl`：支持 `test_connection` 与 `query_daily_usage`（按日用量及账单汇总）。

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

pub use catalog::{
    MAX_V26_OUTPUT_LIMIT, catalog_models, is_model_id, model_max_output, parse_allowlist,
    seed_models,
};
pub use quota::{
    parse_daily_usage_summary, parse_payg_balance, parse_token_plan_quota, parse_utc_timestamp,
};
pub use routing::{
    auth_headers, is_allowed_inference_method, is_anthropic_path, key_outcome,
    sanitize_inference_body, should_sanitize_inference_body, upstream_url,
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

/// 支持的对话协议集合。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 不转发给上游的请求头。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// MiMo 供应商实例规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSpec {
    /// provider id 与缺省 KeyPool 名。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 区域代码。
    pub region: &'static str,
    /// 上游 HTTPS 主机名。
    pub host: &'static str,
    /// 是否为 Token Plan 套餐渠道。
    pub is_plan: bool,
}

impl ProviderSpec {
    /// `/v1/models` 上游地址。
    pub fn models_url(&self) -> String {
        format!("https://{}/v1/models", self.host)
    }

    /// 配额 / 余额查询地址。
    pub fn quota_url(&self) -> String {
        if self.is_plan {
            format!("https://{}/v1/platform/token_plan", self.host)
        } else {
            format!("https://{}/v1/platform/balance", self.host)
        }
    }
}

/// Token Plan 中国区。
pub const PLAN_CN: ProviderSpec = ProviderSpec {
    id: "mimo-plan-cn",
    label: "Xiaomi MiMo Token Plan (CN)",
    region: "cn",
    host: "token-plan-cn.xiaomimimo.com",
    is_plan: true,
};

/// Token Plan 新加坡区。
pub const PLAN_SGP: ProviderSpec = ProviderSpec {
    id: "mimo-plan-sgp",
    label: "Xiaomi MiMo Token Plan (SGP)",
    region: "sgp",
    host: "token-plan-sgp.xiaomimimo.com",
    is_plan: true,
};

/// Token Plan 阿姆斯特丹区。
pub const PLAN_AMS: ProviderSpec = ProviderSpec {
    id: "mimo-plan-ams",
    label: "Xiaomi MiMo Token Plan (AMS)",
    region: "ams",
    host: "token-plan-ams.xiaomimimo.com",
    is_plan: true,
};

/// 按量付费 PAYG。
pub const PAYG: ProviderSpec = ProviderSpec {
    id: "mimo",
    label: "Xiaomi MiMo (PAYG)",
    region: "cn",
    host: "api.xiaomimimo.com",
    is_plan: false,
};

/// 全部导出的 MiMo 供应商规格。
pub const PROVIDERS: [ProviderSpec; 4] = [PLAN_CN, PLAN_SGP, PLAN_AMS, PAYG];

/// 按 `provider-id` 查找对应规格。
pub fn resolve_provider(id: &str) -> Result<&'static ProviderSpec, PluginError> {
    PROVIDERS
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-mimo 没有 `{id}` 这个 provider（可用：mimo-plan-cn、mimo-plan-sgp、mimo-plan-ams、mimo）"
            ))
        })
}

/// 校验 MiMo API Key 格式，并拦截误放到错误计费池的密钥前缀。
pub fn check_key(spec: &ProviderSpec, secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::new(
            "unauthorized",
            "Xiaomi MiMo API 密钥不能为空，且不能包含空白或控制字符",
        ));
    }
    if spec.is_plan && key.starts_with("sk-") {
        return Err(PluginError::new(
            "unauthorized",
            format!(
                "{} 只能使用 `tp-` 或 `ttp-` 开头的 Token Plan 密钥，检测到按量付费密钥（`sk-`），请改用 `mimo` 或更换套餐密钥",
                spec.label
            ),
        ));
    }
    if !spec.is_plan && (key.starts_with("tp-") || key.starts_with("ttp-")) {
        return Err(PluginError::new(
            "unauthorized",
            "按量付费渠道 `mimo` 只能使用 `sk-` 开头的密钥，检测到 Token Plan 密钥（`tp-`/`ttp-`），请改用对应的 `mimo-plan-*` 渠道",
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
        "Xiaomi MiMo 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    let list: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "name": p.label,
                "kind": "mimo",
                "region": p.region,
                "endpoint": format!("https://{}", p.host),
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
