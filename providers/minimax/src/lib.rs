//! `provider-minimax`：MiniMax 模型供应商插件（`provider` 多例槽位）。
//!
//! 完整支持 MiniMax 国际站与国内站区域选择，按量付费 Key 与编程 / Token 套餐 Key（`sk-cp-`）共用同一站点接口：
//!
//! | provider id | 区域 | 默认主机 | 缺省 KeyPool | 控制台 |
//! | --- | --- | --- | --- | --- |
//! | `minimax` | 国际站（`global`） | `api.minimax.io` | `provider-minimax/minimax` | `https://platform.minimax.io` |
//! | `minimax-cn` | 国内站（`cn`） | `api.minimaxi.com`（可选 `api.minimax.cn`） | `provider-minimax/minimax-cn` | `https://platform.minimaxi.com` |
//!
//! 区域选择（模块 `default` 设置）：
//! - `"region": "both"`（默认）：同时导出 `minimax` 与 `minimax-cn`，可在路由中分别选用或并行托管双站点 KeyPool；
//! - `"region": "global"`：仅启用国际站 `minimax`（`api.minimax.io`）；
//! - `"region": "cn"`：仅启用国内站 `minimax-cn`（`api.minimaxi.com` / `api.minimax.cn`），此时传入 `provider-id = "minimax"` 也会指向国内站；
//! - `"cn_host": "api.minimaxi.com" | "api.minimax.cn"`：可选切换国内站官方域名（严格白名单校验，防止把 Key 发往非官方主机）。
//!
//! 能力概览：
//! - `call`：同协议零拷贝直通（仅 `POST`），请求体与响应体句柄不进 Wasm 线性内存，原生 Agent 的 `User-Agent`
//!   及自定义头原样透传，仅剥离客户端凭据与逐跳头：
//!   - `/v1/chat/completions` → `https://{host}/v1/chat/completions`
//!   - `/v1/responses` → `https://{host}/v1/responses`
//!   - `/v1/messages` → `https://{host}/anthropic/v1/messages`
//!   - `/v1/messages/count_tokens` → `https://{host}/anthropic/v1/messages/count_tokens`
//! - `models`：实时调用 `GET https://{host}/v1/models`，过滤非对话模型并补全上下文 / 输出上限与多模态能力，支持按站点白名单；
//! - `quota`：使用站点 KeyPool 内的推理 Key 直接查询 `GET https://{host}/v1/token_plan/remains`（无需额外管理 Key），
//!   返回 ZenPie 统一额度视图；按量付费 Key（非 `sk-cp-`）被该端点拒绝时保持 Key 健康并返回 `unsupported`。

pub mod catalog;
pub mod media;
pub mod quota;
pub mod routing;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use serde_json::Value;
use zenpie_plugin::{PluginError, result};

pub use catalog::{catalog_models, is_model_id, parse_allowlist};
pub use media::{
    MediaRoute, build_minimax_image_request, build_minimax_video_request,
    extract_minimax_download_url, file_retrieve_url, image_generation_url,
    normalize_minimax_video_status, parse_media_route, translate_minimax_image_response,
    translate_minimax_video_create_response, translate_minimax_video_status_response,
    video_generation_url, video_query_url,
};
pub use quota::{format_unix_secs_rfc3339, quota_view, resolve_item_count};
pub use routing::{
    CODE_INSUFFICIENT_BALANCE, CODE_INVALID_API_KEY, CODE_NOT_AUTHORIZED, CODE_PLAN_RATE_LIMIT,
    CODE_RATE_LIMIT, CODE_USAGE_LIMIT_EXCEEDED, auth_headers, base_resp_error, error_type,
    is_allowed_inference_method, is_anthropic_path, is_auth_error, is_rate_or_quota_error,
    key_outcome, upstream_url,
};
pub use ui::describe;

/// 国际站官方 API 主机。
pub const GLOBAL_HOST: &str = "api.minimax.io";
/// 国内站默认官方 API 主机。
pub const CN_DEFAULT_HOST: &str = "api.minimaxi.com";
/// 国内站备用官方 API 主机（与 `api.minimaxi.com` 同等有效）。
pub const CN_ALT_HOST: &str = "api.minimax.cn";

/// 国际站控制台 Key 页面。
pub const GLOBAL_KEYS_URL: &str =
    "https://platform.minimax.io/user-center/basic-information/interface-key";
/// 国内站控制台 Key 页面。
pub const CN_KEYS_URL: &str =
    "https://platform.minimaxi.com/user-center/basic-information/interface-key";

/// 网关的 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关的 OpenAI Responses 入口。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// 网关的 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关的 Anthropic Token 计数入口。
pub const COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";
/// 网关的向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = zenpie_plugins_kit::EMBEDDINGS_PATH;
/// 网关的文档重排透传入口。
pub const RERANK_PATH: &str = zenpie_plugins_kit::RERANK_PATH;
/// 网关的 TypeSafe Jev `systemone` 结构化判定透传入口。
pub const SYSTEMONE_PATH: &str = zenpie_plugins_kit::SYSTEMONE_PATH;

/// 编程 / Token 套餐 Key 前缀。
pub const CODING_PLAN_KEY_PREFIX: &str = "sk-cp-";

/// 本插件支持的 ZenPie 协议集合。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 客户端没带 `anthropic-version` 时使用的版本。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 不转发给上游的请求头：客户端自带凭据与宿主保留 / 逐跳头（其余如 `User-Agent` 一律原样保留）。
/// 不转发给上游的客户端凭据头与宿主保留 / 逐跳头（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 需要读响应体以区分鉴权 / 限流 / 安全审核的状态码。
pub const BODY_INSPECTED_STATUS: u16 = 403;
/// 读错误体的上限；只为了看错误码，超出部分丢弃。
pub const ERROR_BODY_CAP: usize = 64 * 1024;
/// `429` 没带 `Retry-After` 时的缺省冷却时长。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;

/// MiniMax 站点区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    /// 国际站（`api.minimax.io`）。
    Global,
    /// 国内站（`api.minimaxi.com` / `api.minimax.cn`）。
    China,
}

impl Region {
    /// 区域标准短标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::China => "cn",
        }
    }
}

/// 插件设置里的区域选择模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RegionMode {
    /// 同时启用国际站与国内站（默认）。
    #[default]
    Both,
    /// 仅启用国际站。
    Global,
    /// 仅启用国内站。
    China,
}

impl RegionMode {
    /// 规范字符串值。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::Global => "global",
            Self::China => "cn",
        }
    }

    /// 展示说明。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Both => "both（同时启用国际站与国内站）",
            Self::Global => "global（仅国际站 api.minimax.io）",
            Self::China => "cn（仅国内站 api.minimaxi.com / api.minimax.cn）",
        }
    }
}

/// 一个具体的 MiniMax 站点配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// provider id（`minimax` 或 `minimax-cn`），也是缺省 KeyPool 名。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 所属区域。
    pub region: Region,
    /// 生效的 HTTPS 主机名。
    pub host: &'static str,
}

impl Site {
    /// 该站点的 OpenAI 模型列表地址。
    pub fn models_url(&self) -> String {
        format!("https://{}/v1/models", self.host)
    }

    /// 该站点的编程 / Token 套餐额度查询地址。
    pub fn quota_url(&self) -> String {
        format!("https://{}/v1/token_plan/remains", self.host)
    }

    /// 网关推理路径对应的上游地址。
    pub fn upstream_url(&self, gateway_path: &str) -> Option<String> {
        upstream_url(self.host, gateway_path)
    }
}

/// 解析后的模块设置（纯函数）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// 启用的区域模式（`both` / `global` / `cn`）。
    pub region: RegionMode,
    /// 国内站主机（`api.minimaxi.com` 或 `api.minimax.cn`）。
    pub cn_host: &'static str,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            region: RegionMode::Both,
            cn_host: CN_DEFAULT_HOST,
        }
    }
}

impl Settings {
    /// 从模块 `default` 设置 JSON 解析并校验区域与国内站主机。
    pub fn parse(v: &Value) -> Result<Self, PluginError> {
        if v.is_null() {
            return Ok(Self::default());
        }
        let Some(obj) = v.as_object() else {
            return Err(PluginError::invalid_input(
                "provider-minimax 设置必须是 JSON 对象",
            ));
        };

        let region = match obj.get("region") {
            None | Some(Value::Null) => RegionMode::Both,
            Some(Value::String(raw)) => match raw.trim().to_ascii_lowercase().as_str() {
                "" | "both" | "all" => RegionMode::Both,
                "global" | "intl" | "international" | "io" => RegionMode::Global,
                "cn" | "china" | "domestic" | "zh" | "minimaxi" => RegionMode::China,
                other => {
                    return Err(PluginError::invalid_input(format!(
                        "未知 MiniMax 区域 `{other}`（可选：both、global、cn）"
                    )));
                }
            },
            Some(_) => {
                return Err(PluginError::invalid_input(
                    "`region` 必须是字符串（both / global / cn）",
                ));
            }
        };

        let cn_host = match obj.get("cn_host") {
            None | Some(Value::Null) => CN_DEFAULT_HOST,
            Some(Value::String(raw)) => {
                let normalized = raw
                    .trim()
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .trim_end_matches('/')
                    .to_ascii_lowercase();
                match normalized.as_str() {
                    "" | "api.minimaxi.com" => CN_DEFAULT_HOST,
                    "api.minimax.cn" => CN_ALT_HOST,
                    other => {
                        return Err(PluginError::invalid_input(format!(
                            "不支持的 MiniMax 国内站主机 `{other}`（仅允许 {CN_DEFAULT_HOST} 或 {CN_ALT_HOST}）"
                        )));
                    }
                }
            }
            Some(_) => {
                return Err(PluginError::invalid_input(format!(
                    "`cn_host` 必须是字符串（{CN_DEFAULT_HOST} 或 {CN_ALT_HOST}）"
                )));
            }
        };

        Ok(Self { region, cn_host })
    }

    /// 国际站实例。
    pub const fn global_site(&self) -> Site {
        Site {
            id: "minimax",
            label: "MiniMax (Global)",
            region: Region::Global,
            host: GLOBAL_HOST,
        }
    }

    /// 国内站实例。
    pub const fn cn_site(&self) -> Site {
        Site {
            id: "minimax-cn",
            label: "MiniMax (China)",
            region: Region::China,
            host: self.cn_host,
        }
    }

    /// 当前区域设置下启用的站点列表（用于 `list-providers`）。
    pub fn active_sites(&self) -> Vec<Site> {
        match self.region {
            RegionMode::Both => vec![self.global_site(), self.cn_site()],
            RegionMode::Global => vec![self.global_site()],
            RegionMode::China => vec![self.cn_site()],
        }
    }

    /// 按 `provider-id` 解析目标站点。
    ///
    /// - `region = "both"`：`minimax` → 国际站，`minimax-cn` → 国内站；
    /// - `region = "global"`：仅允许 `minimax`；
    /// - `region = "cn"`：`minimax-cn` 与 `minimax` 均指向国内站（方便只切 `region = "cn"` 而不改路由 ID）。
    pub fn resolve_site(&self, provider_id: &str) -> Result<Site, PluginError> {
        match (self.region, provider_id) {
            (RegionMode::Both | RegionMode::Global, "minimax") => Ok(self.global_site()),
            (RegionMode::Both | RegionMode::China, "minimax-cn") => Ok(self.cn_site()),
            (RegionMode::China, "minimax") => Ok(self.cn_site()),
            (RegionMode::Global, "minimax-cn") => Err(PluginError::invalid_input(
                "当前 MiniMax 区域设置为 `global`，未启用 `minimax-cn`；如需使用国内站请将 `region` 设为 `cn` 或 `both`",
            )),
            _ => Err(PluginError::invalid_input(format!(
                "provider-minimax 没有 `{provider_id}` 这个 provider（可用：minimax、minimax-cn）"
            ))),
        }
    }
}

/// 校验 MiniMax API Key（兼容按量付费 JWT / `sk-api-` 与编程套餐 `sk-cp-` Key）。
///
/// 去掉首尾空白后要求非空且全部为可见 ASCII 字符，拒绝空白与换行，防止请求头注入或占位符误用。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    let key = secret.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::new(
            "unauthorized",
            "MiniMax API Key 不能为空，且不能包含空白或控制字符",
        ));
    }
    Ok(key.to_string())
}

/// 判断是否为 MiniMax 编程 / Token 套餐 Key（`sk-cp-` 开头）。
pub fn is_coding_plan_key(key: &str) -> bool {
    key.trim().starts_with(CODING_PLAN_KEY_PREFIX)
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
        "MiniMax 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, list_providers, models, quota, ui_describe, ui_invoke_action};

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
fn quota(_: Value) -> Option<Value> {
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
