//! `provider-qwen`：阿里云百炼 DashScope 与 Qwen Token Plan 模型供应商（`provider` 多例槽位）。
//!
//! 导出 5 个渠道：
//!
//! | provider id | 区域 | 计费方式 | 上游主机 |
//! | --- | --- | --- | --- |
//! | `qwen-cn` | 国内 | 按量付费（含 Embeddings / Rerank） | `dashscope.aliyuncs.com` |
//! | `qwen-global` | 国际 | 按量付费（含 Embeddings） | `dashscope-intl.aliyuncs.com` |
//! | `bailian-token-plan` | 国内 | 百炼 Token Plan（含 SystemOne） | `token-plan.cn-beijing.maas.aliyuncs.com` |
//! | `qwen-token-plan` | 国内 | Qwen Token Plan | `token-plan.maas.qianwenaiapi.com` |
//! | `alibaba-token-plan` | 国际 | Alibaba Token Plan | `token-plan.ap-southeast-1.maas.aliyuncs.com` |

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

pub use catalog::{alibaba_plan_models, catalog_models, is_model_id, parse_allowlist};
pub use media::{
    MediaRoute, build_dashscope_image_request, build_dashscope_video_request, dashscope_size,
    dashscope_task_url, normalize_dashscope_status, parse_media_route,
    translate_dashscope_image_response, translate_dashscope_task_status_response,
    translate_dashscope_video_create_response,
};
pub use routing::{
    auth_headers, is_allowed_inference_method, is_anthropic_path, key_outcome, upstream_url,
};
pub use ui::describe;

/// 网关 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = zenpie_plugins_kit::provider::MESSAGES_PATH;
/// 网关 Anthropic Token 计数入口。
pub const COUNT_TOKENS_PATH: &str = zenpie_plugins_kit::provider::COUNT_TOKENS_PATH;
/// 网关向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = zenpie_plugins_kit::EMBEDDINGS_PATH;
/// 网关文档重排透传入口。
pub const RERANK_PATH: &str = zenpie_plugins_kit::RERANK_PATH;
/// 网关结构化判定透传入口。
pub const SYSTEMONE_PATH: &str = zenpie_plugins_kit::SYSTEMONE_PATH;

/// 客户端未带 `anthropic-version` 时使用的默认版本。
pub const ANTHROPIC_VERSION: &str = zenpie_plugins_kit::provider::DEFAULT_ANTHROPIC_VERSION;
/// `429` 没带 `Retry-After` 时的缺省冷却时长。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;
/// 支持的对话协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "anthropic"];

/// 不转发给上游的请求头。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Qwen 供应商渠道规格。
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
    /// 是否为 Token Plan 渠道。
    pub is_plan: bool,
    /// 是否支持 `/v1/embeddings`。
    pub supports_embeddings: bool,
    /// 是否支持 `/v1/rerank`。
    pub supports_rerank: bool,
    /// 是否支持 `/v1/systemone`。
    pub supports_systemone: bool,
}

impl ProviderSpec {
    /// OpenAI 兼容根地址。
    pub fn openai_base(&self) -> String {
        format!("https://{}/compatible-mode/v1", self.host)
    }

    /// Anthropic 兼容根地址。
    pub fn anthropic_base(&self) -> String {
        format!("https://{}/apps/anthropic", self.host)
    }

    /// `/models` 上游地址。
    pub fn models_url(&self) -> String {
        format!("{}/models", self.openai_base())
    }
}

/// 国内百炼按量付费。
pub const QWEN_CN: ProviderSpec = ProviderSpec {
    id: "qwen-cn",
    label: "Alibaba Qwen (CN)",
    region: "cn",
    host: "dashscope.aliyuncs.com",
    is_plan: false,
    supports_embeddings: true,
    supports_rerank: true,
    supports_systemone: false,
};

/// 国际 DashScope 按量付费。
pub const QWEN_GLOBAL: ProviderSpec = ProviderSpec {
    id: "qwen-global",
    label: "Alibaba Qwen (Global)",
    region: "global",
    host: "dashscope-intl.aliyuncs.com",
    is_plan: false,
    supports_embeddings: true,
    supports_rerank: false,
    supports_systemone: false,
};

/// 百炼国内 Token Plan（含 `/v1/systemone`）。
pub const BAILIAN_PLAN: ProviderSpec = ProviderSpec {
    id: "bailian-token-plan",
    label: "Alibaba Bailian Token Plan",
    region: "cn",
    host: "token-plan.cn-beijing.maas.aliyuncs.com",
    is_plan: true,
    supports_embeddings: false,
    supports_rerank: false,
    supports_systemone: true,
};

/// Qwen Token Plan。
pub const QWEN_PLAN: ProviderSpec = ProviderSpec {
    id: "qwen-token-plan",
    label: "Qwen Token Plan",
    region: "cn",
    host: "token-plan.maas.qianwenaiapi.com",
    is_plan: true,
    supports_embeddings: false,
    supports_rerank: false,
    supports_systemone: false,
};

/// Alibaba Cloud 国际 Token Plan。
pub const ALIBABA_PLAN: ProviderSpec = ProviderSpec {
    id: "alibaba-token-plan",
    label: "Alibaba Cloud Token Plan (Global)",
    region: "global",
    host: "token-plan.ap-southeast-1.maas.aliyuncs.com",
    is_plan: true,
    supports_embeddings: false,
    supports_rerank: false,
    supports_systemone: false,
};

/// 全部导出的 Qwen 渠道规格。
pub const PROVIDERS: [ProviderSpec; 5] =
    [QWEN_CN, QWEN_GLOBAL, BAILIAN_PLAN, QWEN_PLAN, ALIBABA_PLAN];

/// 按 `provider-id` 查找规格。
pub fn resolve_provider(id: &str) -> Result<&'static ProviderSpec, PluginError> {
    PROVIDERS
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-qwen 没有 `{id}` 这个 provider（可用：qwen-cn、qwen-global、bailian-token-plan、qwen-token-plan、alibaba-token-plan）"
            ))
        })
}

/// 校验 DashScope / Token Plan API Key 非空且为可见 ASCII。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    zenpie_plugins_kit::check_non_blank_key(secret, "Alibaba Qwen")
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "Alibaba Qwen 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "Alibaba Qwen 暂不提供统一配额查询接口",
);

fn list_providers(_: Value) -> Option<Value> {
    use zenpie_plugins_kit::provider::{AuthMethodSpec, ProviderDescriptor};
    let list: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            let (plan, plan_label) = if p.is_plan {
                ("token_plan", "Token Plan")
            } else {
                ("payg", "按量付费")
            };
            let console = if p.region == "cn" {
                "https://bailian.console.aliyun.com"
            } else {
                "https://modelstudio.console.alibabacloud.com"
            };
            ProviderDescriptor::new(p.id, p.label, "qwen", &PROTOCOLS, &["api_key"], false)
                .brand_label("Alibaba Qwen")
                .short_label("Qwen")
                .aliases(&["dashscope", "bailian", "通义千问", "百炼"])
                .region(p.region)
                .plan(plan, plan_label)
                .default_base_url(p.openai_base())
                .key_prefixes(&["sk-"])
                .console_url(console)
                .auth_methods(&[AuthMethodSpec::api_key()])
                .into_value()
        })
        .collect();
    result(Ok(Value::Array(list)))
}
