//! `provider-zenmux`：ZenMux 模型供应商（`provider` 多例槽位）。
//!
//! 一个插件导出两个互不串账的 provider，各自使用同名 KeyPool：
//!
//! | provider id | 计费方式 | 推理 Key 前缀 |
//! | --- | --- | --- |
//! | `zenmux-builder` | Builder Plan（订阅额度，按 Flows 计） | `sk-subs-`、`sk-ss-v1-` |
//! | `zenmux-payg` | Pay As You Go（按 token 计费） | `sk-payg-`、`sk-ai-v1-` |
//!
//! 两套前缀互不重叠：放错池或格式不合法的 Key 在发出任何请求之前就被拒绝并标记失效，插件从不替用户切换计费方式。
//!
//! - `call`：网关同协议零拷贝直通（`POST`）：
//!   - `/v1/chat/completions` → `https://zenmux.ai/api/v1/chat/completions`
//!   - `/v1/responses` → `https://zenmux.ai/api/v1/responses`
//!   - `/v1/messages` → `https://zenmux.ai/api/anthropic/v1/messages`
//!   - `/v1beta/models/{publisher}/{name}:{generateContent|streamGenerateContent}`（含 `/v1/models/...`、
//!     `/v1/publishers/{publisher}/models/{name}:{action}`）→
//!     `https://zenmux.ai/api/vertex-ai/v1/publishers/{publisher}/models/{name}:{action}`（流式保留 `?alt=sse`）
//!
//!   请求体与响应体句柄原样直通（字节不进 Wasm 内存），流式 SSE 与工具调用不受影响；
//!   上游状态码按 ZenMux 错误码表回报 KeyPool，见 [`key_outcome`]。
//! - `models`：合并 `GET /api/v1/models`（带推理 Key）与 `GET /api/frontend/model/available/list`（无鉴权），
//!   保留对话模型、透传模型与生图/生视频模型，附带 `supported_apis`、`protocols`、`preferred_api`、
//!   `limit`、归一化 `capabilities`（含 `output_modalities` 与 `output.{text,image,video}`）及 PAYG `cost`。
//! - `quota`：用管理 Key（`sk-mg-v1-` 或 `sk-mgmt-`，放在独立 KeyPool `zenmux-management`）查 Builder 订阅额度或 PAYG 余额；
//!   不配管理 Key 不影响推理。

pub mod catalog;
pub mod media;
pub mod model_test;
pub mod pricing;
pub mod quota;
pub mod routing;
pub mod slug;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};

pub use catalog::{
    api_to_protocol, catalog_models, catalog_models_with_custom, chat_models, family_preferred_api,
    is_model_id, parse_allowlist, protocols_for_apis, select_preferred_api,
};
pub use media::{
    IMAGES_EDITS_PATH, IMAGES_GENERATIONS_PATH, MediaKind, MediaRoute, VIDEOS_PATH,
    build_vertex_gemini_image_request, build_vertex_gemini_image_request_for, classify_media_model,
    direct_media_upstream_url, direct_media_upstream_url_for, is_gemini_multimodal_image_model,
    parse_media_route, translate_vertex_gemini_image_response,
};
pub use model_test::test_model_in_catalog;
pub use pricing::{FlatPrices, model_cost};
pub use quota::quota_view;
pub use routing::{
    auth_headers, error_type, is_allowed_inference_method, key_outcome, management_key_outcome,
    upstream_url, upstream_url_for,
};
pub use slug::{ModelSpec, is_provider_slug, parse_custom_models};
pub use ui::{describe, describe_with_settings};

/// 主域名（默认）。
pub const PRIMARY_DOMAIN: &str = "zenmux.ai";
/// 备用域名（主域名不可达时自动切换或手动指定）。
pub const FALLBACK_DOMAIN: &str = "zenmux.dev";
/// 运行期易失存储键：记录自动模式下当前生效的域名（进程重启自动恢复默认探测）。
pub const ACTIVE_DOMAIN_MEM_KEY: &str = "mem.zenmux.active_domain";

/// 上游接入域名策略（模块设置 `default.endpoint_domain`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndpointDomain {
    /// 自动优选：默认访问 `zenmux.ai`，遇连接/超时故障自动切到 `zenmux.dev`。
    #[default]
    Auto,
    /// 固定主域名 `zenmux.ai`。
    Primary,
    /// 固定备用域名 `zenmux.dev`。
    Fallback,
}

impl EndpointDomain {
    /// 从模块设置 JSON 解析域名策略（兼容 `endpoint_domain` 与 `domain` 键）。
    pub fn parse(settings: &Value) -> Self {
        let raw = settings
            .get("endpoint_domain")
            .or_else(|| settings.get("domain"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        match raw.as_str() {
            "zenmux.ai" | "ai" | "primary" => Self::Primary,
            "zenmux.dev" | "dev" | "fallback" => Self::Fallback,
            _ => Self::Auto,
        }
    }

    /// 配置字符串值。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Primary => PRIMARY_DOMAIN,
            Self::Fallback => FALLBACK_DOMAIN,
        }
    }

    /// 显式锁定域名时返回主机名，自动模式返回 `None`。
    pub const fn fixed_host(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Primary => Some(PRIMARY_DOMAIN),
            Self::Fallback => Some(FALLBACK_DOMAIN),
        }
    }

    /// 展示给界面/默认描述的域名。
    pub const fn display_host(self) -> &'static str {
        match self {
            Self::Fallback => FALLBACK_DOMAIN,
            Self::Auto | Self::Primary => PRIMARY_DOMAIN,
        }
    }
}

/// 返回指定域名对应的 OpenAI 兼容根地址。
pub fn api_base_for(host: &str) -> String {
    format!("https://{host}/api/v1")
}

/// 返回指定域名对应的 Anthropic 兼容根地址。
pub fn anthropic_base_for(host: &str) -> String {
    format!("https://{host}/api/anthropic/v1")
}

/// 返回指定域名对应的 Gemini / Vertex AI 兼容根地址。
pub fn gemini_base_for(host: &str) -> String {
    format!("https://{host}/api/vertex-ai/v1")
}

/// 返回指定域名对应的 `/api/v1/models` 地址。
pub fn models_url_for(host: &str) -> String {
    format!("https://{host}/api/v1/models")
}

/// 返回指定域名对应的前端模型详情地址。
pub fn model_details_url_for(host: &str) -> String {
    format!("https://{host}/api/frontend/model/available/list")
}

/// 返回指定域名与计划对应的额度查询地址。
pub fn usage_url_for(host: &str, plan: &Plan) -> String {
    format!("https://{host}/api/v1/{}", plan.usage_path)
}

/// 返回与当前主机互补的另一个 ZenMux 域名。
pub const fn alternate_host(host: &str) -> &'static str {
    if matches!(host.as_bytes(), b"zenmux.dev") {
        PRIMARY_DOMAIN
    } else {
        FALLBACK_DOMAIN
    }
}

/// 判断传输层错误是否属于可触发域名故障切换的连接/超时错误。
pub fn is_connect_failover_error(err: &PluginError) -> bool {
    matches!(
        err.code.as_str(),
        "timeout" | "device-unavailable" | "transient-error" | "network-error" | "internal"
    )
}

/// OpenAI 兼容接口的根地址（模型列表与管理接口也在它下面）。
pub const API_BASE: &str = "https://zenmux.ai/api/v1";
/// Anthropic 兼容接口的根地址。
pub const ANTHROPIC_BASE: &str = "https://zenmux.ai/api/anthropic/v1";
/// Google Gemini / Vertex AI 兼容接口的根地址。
pub const GEMINI_BASE: &str = "https://zenmux.ai/api/vertex-ai/v1";

/// 网关的 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关的 OpenAI Responses 入口。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// 网关的 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关的向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = zenpie_plugins_kit::EMBEDDINGS_PATH;
/// 网关的文档重排透传入口。
pub const RERANK_PATH: &str = zenpie_plugins_kit::RERANK_PATH;
/// 网关的 TypeSafe Jev `systemone` 结构化判定透传入口。
pub const SYSTEMONE_PATH: &str = zenpie_plugins_kit::SYSTEMONE_PATH;
/// `/v1/chat/completions` 对应的 ZenMux 上游。
pub const CHAT_URL: &str = "https://zenmux.ai/api/v1/chat/completions";
/// `/v1/responses` 对应的 ZenMux 上游。
pub const RESPONSES_URL: &str = "https://zenmux.ai/api/v1/responses";
/// `/v1/messages` 对应的 ZenMux 上游。
pub const MESSAGES_URL: &str = "https://zenmux.ai/api/anthropic/v1/messages";
/// `/v1/embeddings` 对应的 ZenMux 上游。
pub const EMBEDDINGS_URL: &str = "https://zenmux.ai/api/v1/embeddings";
/// `/v1/rerank` 对应的 ZenMux 上游。
pub const RERANK_URL: &str = "https://zenmux.ai/api/v1/rerank";
/// `/v1/systemone` 对应的 ZenMux 上游。
pub const SYSTEMONE_URL: &str = "https://zenmux.ai/api/v1/systemone";
/// 推理模型列表接口。
pub const MODELS_URL: &str = "https://zenmux.ai/api/v1/models";
/// 前端模型详情接口（公开只读，不发 API Key；提供各端点 `suitable_api` 与单价元数据）。
pub const MODEL_DETAILS_URL: &str = "https://zenmux.ai/api/frontend/model/available/list";
/// 本插件支持的 ZenPie 协议集合。
pub const PROTOCOLS: [&str; 4] = ["openai", "openai_responses", "anthropic", "gemini"];

/// 一套计费方式（一个 provider id）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// provider id，也是缺省 KeyPool 名。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 该计费方式签发的推理 Key 前缀，任一匹配即可。
    pub key_prefixes: &'static [&'static str],
    /// 额度端点（相对 [`API_BASE`]）。
    pub usage_path: &'static str,
}

/// Builder Plan：订阅额度，按 Flows 计。
pub const BUILDER: Plan = Plan {
    id: "zenmux-builder",
    label: "ZenMux Builder Plan",
    key_prefixes: &["sk-subs-", "sk-ss-v1-"],
    usage_path: "management/subscription/detail",
};

/// Pay As You Go：按 token 计费。
pub const PAYG: Plan = Plan {
    id: "zenmux-payg",
    label: "ZenMux Pay As You Go",
    key_prefixes: &["sk-payg-", "sk-ai-v1-"],
    usage_path: "management/payg/balance",
};

/// 本插件导出的全部 provider。
pub const PLANS: [Plan; 2] = [BUILDER, PAYG];

/// 存放管理 Key 的 KeyPool，两套计费方式共用，只用于 `quota`。
pub const MANAGEMENT_POOL: &str = "zenmux-management";
/// ZenMux 官方文档主推的管理 Key 前缀（个人账户创建于控制台 Management API Key 页面）。
pub const MANAGEMENT_KEY_PREFIX: &str = "sk-mg-v1-";
/// 支持的管理 Key 前缀集合（同时兼容官方文档 `sk-mg-v1-` 与 `sk-mgmt-`）。
pub const MANAGEMENT_KEY_PREFIXES: &[&str] = &["sk-mg-v1-", "sk-mgmt-"];
/// ZenMux Builder Plan 控制台地址。
pub const SUBSCRIPTION_CONSOLE_URL: &str = "https://zenmux.ai/platform/subscription";
/// ZenMux Pay As You Go 控制台地址。
pub const PAYG_CONSOLE_URL: &str = "https://zenmux.ai/platform/pay-as-you-go";
/// ZenMux Management API Key 控制台地址。
pub const MANAGEMENT_CONSOLE_URL: &str = "https://zenmux.ai/platform/management";

/// 不转发给上游的请求头：客户端自带的凭据，以及宿主保留头（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 客户端没带 `anthropic-version` 时使用的版本。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 需要读响应体才能判定 Key 是否失效的状态码（`403` 有两种含义，见 [`key_outcome`]）。
pub const BODY_INSPECTED_STATUS: u16 = 403;
/// 读上游错误体的上限；只为了看 `error.type`，超出部分丢弃。
pub const ERROR_BODY_CAP: usize = 64 * 1024;

/// `429` 没带 `Retry-After` 时的冷却时长。
///
/// Builder Plan 的限速只有 10–15 RPM，超出是常态且很快恢复；若套用宿主缺省的指数退避
/// （15 s → 300 s），一次突发就会把 Key 锁住几分钟。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;

/// 按 provider id 查计费方式。
pub fn plan(id: &str) -> Option<&'static Plan> {
    PLANS.iter().find(|p| p.id == id)
}

/// Key 以 `prefixes` 之一开头，且后缀非空并仅含 `[A-Za-z0-9_-]`。
fn has_valid_key_format(key: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| {
        key.strip_prefix(prefix).is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    })
}

/// 校验推理 Key 属于该计费方式且字符合法，返回去掉首尾空白后的 Key。
pub fn check_key(plan: &Plan, secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if has_valid_key_format(key, plan.key_prefixes) {
        Ok(key.to_string())
    } else {
        Err(PluginError::new(
            "unauthorized",
            format!(
                "{} 需要 {} 开头的 API Key",
                plan.label,
                plan.key_prefixes.join(" 或 ")
            ),
        ))
    }
}

/// 校验管理 Key（支持 `sk-mg-v1-` 与 `sk-mgmt-` 前缀），返回去掉首尾空白后的 Key。
pub fn check_management_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if has_valid_key_format(key, MANAGEMENT_KEY_PREFIXES) {
        Ok(key.to_string())
    } else {
        Err(PluginError::new(
            "unauthorized",
            format!(
                "ZenMux 管理 Key 需要以 {} 开头",
                MANAGEMENT_KEY_PREFIXES.join(" 或 ")
            ),
        ))
    }
}

/// 解析 `provider.quota` 应当读取的管理 KeyPool 名称。
///
/// 缺省为 [`MANAGEMENT_POOL`]（`zenmux-management`）。若宿主经 `cred.pool` 显式传入了自定义管理池名则遵循它；
/// 若传入的是推理计划池（`zenmux-builder` / `zenmux-payg`，例如旧版宿主未识别 `quota_pool`），则安全回退到
/// [`MANAGEMENT_POOL`]，绝不误取推理 Key 并将其标为失效。
pub fn quota_pool_of(args: &Value) -> String {
    let pool = zenpie_plugins_kit::str_of(&args["cred"], "pool").trim();
    if pool.is_empty() || PLANS.iter().any(|p| p.id == pool) {
        MANAGEMENT_POOL.to_string()
    } else {
        pool.to_string()
    }
}

/// 独立附加 KeyPool 通用声明：让 Core / 桌面端无需硬编码 `"zenmux"` 即可渲染第二把加密密钥入口。
pub fn extra_pools_payload() -> Value {
    json!([
        {
            "pool": MANAGEMENT_POOL,
            "label": "Management Key（用量/配额查询）",
            "description": format!(
                "ZenMux 独立管理密钥（{} 开头），仅用于查询订阅额度与 PAYG 余额，不参与推理调用",
                MANAGEMENT_KEY_PREFIXES.join(" 或 ")
            ),
            "purpose": "quota",
            "optional": true,
            "prefixes": MANAGEMENT_KEY_PREFIXES,
            "console_url": MANAGEMENT_CONSOLE_URL,
        }
    ])
}

/// `provider.list-providers` 返回值（按指定主机生成 URL，供设置页选择 `zenmux.dev` 时对齐）。
pub fn providers_payload_for_host(host: &str) -> Value {
    use zenpie_plugins_kit::provider::{AuthMethodSpec, ExtraPoolSpec, ProviderDescriptor};
    let api_base = api_base_for(host);
    let systemone_url = format!("{api_base}/systemone");
    let extra_pools = [ExtraPoolSpec {
        pool: MANAGEMENT_POOL.into(),
        label: "Management Key（用量/配额查询）".into(),
        description: Some(format!(
            "ZenMux 独立管理密钥（{} 开头），仅用于查询订阅额度与 PAYG 余额，不参与推理调用",
            MANAGEMENT_KEY_PREFIXES.join(" 或 ")
        )),
        purpose: Some("quota".into()),
        optional: true,
        prefixes: MANAGEMENT_KEY_PREFIXES
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        console_url: Some(MANAGEMENT_CONSOLE_URL.into()),
    }];
    let endpoints = json!({
        "systemone": systemone_url,
        "jev": systemone_url,
    });
    Value::Array(
        PLANS
            .iter()
            .map(|p| {
                let (plan_id, plan_label, console) = if p.id == BUILDER.id {
                    ("builder", "Builder Plan", SUBSCRIPTION_CONSOLE_URL)
                } else {
                    ("payg", "Pay As You Go", PAYG_CONSOLE_URL)
                };
                ProviderDescriptor::new(p.id, p.label, "zenmux", &PROTOCOLS, &["api_key"], true)
                    .brand_label("ZenMux")
                    .short_label("ZenMux")
                    .aliases(&["zen-mux"])
                    .plan(plan_id, plan_label)
                    .default_base_url(&api_base)
                    .key_prefixes(p.key_prefixes)
                    .console_url(console)
                    .auth_methods(&[AuthMethodSpec::api_key()])
                    .quota_pool(MANAGEMENT_POOL)
                    .extra_pools(&extra_pools)
                    .extra("endpoints", endpoints.clone())
                    .into_value()
            })
            .collect(),
    )
}

/// `provider.list-providers` 返回值（纯函数）：同时暴露 `quota_supported`、`quota_pool` 与通用 `extra_pools`。
pub fn providers_payload() -> Value {
    providers_payload_for_host(PRIMARY_DOMAIN)
}

#[cfg(target_arch = "wasm32")]
fn list_providers(args: Value) -> Option<Value> {
    wasm::list_providers(args)
}

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    result(Ok(providers_payload()))
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    quota: wasm::quota,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "ZenMux 仅支持通过 API 密钥接入，请在设置页中配置密钥",
);
