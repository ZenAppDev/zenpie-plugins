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
pub mod quota;
pub mod routing;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};

pub use catalog::{catalog_models, is_model_id, parse_allowlist};
pub use quota::{format_unix_secs_rfc3339, quota_view, resolve_item_count};
pub use routing::{
    CODE_INSUFFICIENT_BALANCE, CODE_INVALID_API_KEY, CODE_NOT_AUTHORIZED, CODE_PLAN_RATE_LIMIT,
    CODE_RATE_LIMIT, CODE_USAGE_LIMIT_EXCEEDED, auth_headers, base_resp_error, error_type,
    is_allowed_inference_method, is_anthropic_path, is_auth_error, is_rate_or_quota_error,
    key_outcome, upstream_url,
};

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

/// 设置页声明（`form_settings` 模板）：展示区域选择、生效主机、KeyPool、端点映射与控制台外链。
pub fn describe(settings_value: &Value) -> Value {
    let parsed = Settings::parse(settings_value);
    let effective = parsed.clone().unwrap_or_default();
    let global_enabled = matches!(effective.region, RegionMode::Both | RegionMode::Global);
    let cn_enabled = matches!(effective.region, RegionMode::Both | RegionMode::China);
    let status_text = |on: bool| if on { "已启用" } else { "已停用" };

    let mut form_children = vec![
        json!({"type": "key_value", "label": "当前区域（region）", "value": effective.region.label()}),
        json!({"type": "key_value", "label": "可选值", "value": "both（同时启用国际站与国内站） / global（仅国际站） / cn（仅国内站）"}),
        json!({"type": "key_value", "label": "国内站主机（cn_host）", "value": format!("{}（可选 {CN_DEFAULT_HOST} 或 {CN_ALT_HOST}）", effective.cn_host)}),
    ];
    if let Err(err) = &parsed {
        form_children.push(json!({
            "type": "key_value",
            "label": "配置校验提示",
            "value": format!("{}（已回退默认配置）", err.message)
        }));
    }

    let endpoint_host = match effective.region {
        RegionMode::Global => GLOBAL_HOST.to_string(),
        RegionMode::China => effective.cn_host.to_string(),
        RegionMode::Both => format!("{GLOBAL_HOST} / {}", effective.cn_host),
    };

    let mut notices = Vec::new();
    let status_tone = if let Err(err) = &parsed {
        notices.push(err.message.clone());
        "warn"
    } else {
        "ok"
    };

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "区域与端点选择（国际站 / 国内站）", "children": [
                {"type": "form", "children": form_children},
                {"type": "table",
                 "columns": ["Provider", "区域", "上游主机", "缺省 KeyPool", "状态"],
                 "rows": [
                    ["minimax", "国际站（global）", GLOBAL_HOST, "provider-minimax/minimax", status_text(global_enabled)],
                    ["minimax-cn", "国内站（cn）", effective.cn_host, "provider-minimax/minimax-cn", status_text(cn_enabled)]
                 ]}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "MiniMax 上游"], "rows": [
                    [CHAT_PATH, "openai", format!("https://{endpoint_host}/v1/chat/completions")],
                    [RESPONSES_PATH, "openai_responses", format!("https://{endpoint_host}/v1/responses")],
                    [MESSAGES_PATH, "anthropic", format!("https://{endpoint_host}/anthropic/v1/messages")],
                    [COUNT_TOKENS_PATH, "anthropic", format!("https://{endpoint_host}/anthropic/v1/messages/count_tokens")]
                ]}
            ]},
            {"type": "section", "title": "API Key 与编程套餐额度", "children": [
                {"type": "key_value", "label": "按量付费 & 编程套餐 Key",
                 "value": "同一站点共用接口地址；按量付费 Key 与编程套餐 Key（sk-cp-）均可直接放入该站点 KeyPool，国际站与国内站 Key 互不通用"},
                {"type": "key_value", "label": "套餐额度查询（quota）",
                 "value": "使用池内推理 Key 直接查询 /v1/token_plan/remains（无需额外管理 Key）；按量付费 Key 不提供窗口视图"},
                {"type": "link", "label": "MiniMax 国际站 API Key 控制台（platform.minimax.io）", "url": GLOBAL_KEYS_URL},
                {"type": "link", "label": "MiniMax 国内站 API Key 控制台（platform.minimaxi.com）", "url": CN_KEYS_URL}
            ]}
        ],
        "config_schema": {
            "title": "MiniMax Region & Credentials",
            "description": "Configure MiniMax Global / China regional endpoints and isolated KeyPools.",
            "module": "default",
            "fields": [
                {
                    "key": "region",
                    "label": "Region",
                    "group": "Region & Host",
                    "kind": {
                        "type": "select",
                        "options": [
                            { "value": "both", "label": "Both (Global + China)" },
                            { "value": "global", "label": "Global (api.minimax.io)" },
                            { "value": "cn", "label": "China (api.minimaxi.com / api.minimax.cn)" }
                        ]
                    },
                    "default": "both"
                },
                {
                    "key": "cn_host",
                    "label": "China Site Host",
                    "group": "Region & Host",
                    "kind": {
                        "type": "select",
                        "options": [
                            { "value": CN_DEFAULT_HOST, "label": CN_DEFAULT_HOST },
                            { "value": CN_ALT_HOST, "label": CN_ALT_HOST }
                        ]
                    },
                    "default": CN_DEFAULT_HOST
                },
                {
                    "key": "global_api_key",
                    "label": "Global API Key (`minimax`)",
                    "group": "Credentials",
                    "kind": { "type": "secret", "pool": "minimax" }
                },
                {
                    "key": "cn_api_key",
                    "label": "China API Key (`minimax-cn`)",
                    "group": "Credentials",
                    "kind": { "type": "secret", "pool": "minimax-cn" }
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Verify MiniMax API credentials against the active regional endpoint.",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Region {} · upstream {}", effective.region.as_str(), endpoint_host),
            "tone": status_tone,
            "items": [
                {
                    "label": "Region",
                    "value": effective.region.as_str(),
                    "tone": status_tone,
                    "mono": true
                },
                {
                    "label": "Upstream Host(s)",
                    "value": endpoint_host,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Protocols",
                    "value": "openai · openai_responses · anthropic",
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": notices
        }
    })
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
        "provider-minimax 使用 API Key，经 KeyPool 管理凭据",
    )))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        retry_after_ms, str_of,
        wasm::{
            acquire_key as acquire, bearer_json_headers as bearer, http, report_send_failure,
            settings,
        },
    };

    /// 元数据请求（模型列表、额度）的超时。
    const METADATA_TIMEOUT_MS: u32 = 15_000;
    /// 推理请求超时，与网关给单次请求的预算一致。
    const CALL_TIMEOUT_MS: u64 = 600_000;
    /// 读错误体的块大小。
    const CHUNK: usize = 8 * 1024;

    /// 请求要用哪个 KeyPool：网关在 `cred.pool` 里指定了就用它，否则用解析后站点（`site.id`）同名的池。
    ///
    /// 在 `region = "cn"` 模式下，即使调用方传 `provider-id = "minimax"`，解析后的 `site.id` 也是
    /// `"minimax-cn"`，从而统一使用国内站 KeyPool，避免把残留的国际站 Key 发往国内站而被误判失效。
    fn pool_of(args: &Value, site: &Site) -> String {
        let pool = str_of(&args["cred"], "pool");
        if !pool.is_empty() {
            pool.to_string()
        } else {
            site.id.to_string()
        }
    }

    /// 领一把格式合法的 MiniMax API Key；格式非法时标记失效，不发任何网络请求。
    fn acquire_valid_key(pool: &str) -> Result<(String, String), PluginError> {
        let (key_id, secret) = acquire(pool)?;
        match check_key(&secret) {
            Ok(key) => Ok((key_id, key)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    pub fn list_providers(_: Value) -> Option<Value> {
        result((|| {
            let cfg = Settings::parse(&settings("default"))?;
            Ok(Value::Array(
                cfg.active_sites()
                    .into_iter()
                    .map(|site| {
                        json!({
                            "id": site.id,
                            "name": site.label,
                            "kind": "minimax",
                            "region": site.region.as_str(),
                            "endpoint": format!("https://{}", site.host),
                            "protocols": PROTOCOLS,
                            "auth": ["api_key"],
                            "quota_supported": true,
                        })
                    })
                    .collect(),
            ))
        })())
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let raw_settings = settings("default");
            let cfg = Settings::parse(&raw_settings)?;
            let site = cfg.resolve_site(str_of(&args, "provider-id"))?;
            let allowlist = parse_allowlist(&raw_settings, &site)?;
            if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
                return Ok(Value::Array(Vec::new()));
            }
            let pool = pool_of(&args, &site);
            let (key_id, key) = acquire_valid_key(&pool)?;
            let (status, headers, body) = match http(
                "GET",
                &site.models_url(),
                bearer(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(resp) => resp,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let base_err = base_resp_error(&body);
            let base_code = base_err.as_ref().map(|(c, _)| *c);
            let err_ty = error_type(&body);
            // GET /v1/models 不涉及内容安全拦截；403 非安全拦截均视为凭据无权
            let (outcome, retry) =
                if status == 403 && !routing::is_safety_error(base_code, err_ty.as_deref()) {
                    ("unauthorized", None)
                } else {
                    key_outcome(
                        status,
                        base_code,
                        err_ty.as_deref(),
                        retry_after_ms(&headers),
                    )
                };
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 || base_err.is_some() {
                let detail = base_err
                    .map(|(c, m)| {
                        if m.is_empty() {
                            format!("错误码 {c}")
                        } else {
                            format!("错误码 {c}：{m}")
                        }
                    })
                    .unwrap_or_else(|| format!("上游返回 {status}"));
                let message = format!("获取 {} 模型列表失败：{detail}", site.label);
                return Err(match outcome {
                    "unauthorized" => PluginError::new("unauthorized", message),
                    "rate-limited" => PluginError::quota_exhausted(message, retry),
                    _ => PluginError::internal(message),
                });
            }
            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("MiniMax 模型列表不是合法 JSON"))?;
            if !v.get("data").is_some_and(Value::is_array) {
                return Err(PluginError::internal("MiniMax 模型列表缺少 data 数组"));
            }
            Ok(Value::Array(catalog_models(&v, allowlist.as_deref())))
        })())
    }

    /// 读完 `403` 的响应体（最多 [`ERROR_BODY_CAP`] 字节）再原样装回句柄，取出错误码与 `error.type`。
    fn inspect_body(mut resp: Value) -> Result<(Value, Option<i64>, Option<String>), PluginError> {
        let Some(handle) = resp.get("body").and_then(Value::as_u64) else {
            return Ok((resp, None, None));
        };
        let handle = handle as u32;
        let mut bytes = Vec::new();
        let mut buf = [0u8; CHUNK];
        while let Some(n) = host::body_read_chunk(handle, &mut buf)? {
            let keep = n.min(ERROR_BODY_CAP.saturating_sub(bytes.len()));
            bytes.extend_from_slice(&buf[..keep]);
        }
        host::body_drop(handle);
        let rebuilt = host::body_from_bytes(&bytes);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("body".into(), json!(rebuilt));
        }
        let base_code = base_resp_error(&bytes).map(|(c, _)| c);
        let err_ty = error_type(&bytes);
        Ok((resp, base_code, err_ty))
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let cfg = Settings::parse(&settings("default"))?;
            let site = cfg.resolve_site(str_of(&args, "provider-id"))?;
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !is_allowed_inference_method(method) {
                return Err(PluginError::invalid_input(format!(
                    "provider-minimax 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let url = site.upstream_url(gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-minimax 不支持推理路径 `{gateway_path}`（支持 {CHAT_PATH}、{RESPONSES_PATH}、{MESSAGES_PATH}、{COUNT_TOKENS_PATH}、{EMBEDDINGS_PATH}、{RERANK_PATH} 与 {SYSTEMONE_PATH}）"
                ))
            })?;
            let pool = pool_of(&args, &site);
            let (key_id, key) = acquire_valid_key(&pool)?;
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &key, gateway_path),
                // 句柄直通：客户端请求体不进 Wasm 内存
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": req.get("timeout-ms").and_then(Value::as_u64).unwrap_or(CALL_TIMEOUT_MS),
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            let (resp, base_code, err_ty) = if status == BODY_INSPECTED_STATUS {
                inspect_body(resp)?
            } else {
                (resp, None, None)
            };
            let (outcome, retry) = key_outcome(
                status,
                base_code,
                err_ty.as_deref(),
                retry_after_ms(&resp["headers"]),
            );
            host::keypool_report(&pool, &key_id, outcome, retry);
            // 响应句柄原样交回网关（流式 SSE 直通）；状态码由网关决定是否跨源回退
            Ok(resp)
        })())
    }

    pub fn quota(args: Value) -> Option<Value> {
        result((|| {
            let cfg = Settings::parse(&settings("default"))?;
            let site = cfg.resolve_site(str_of(&args, "provider-id"))?;
            let pool = pool_of(&args, &site);
            let (key_id, secret) = acquire(&pool).map_err(|e| {
                if e.code == "invalid-input" {
                    PluginError::invalid_input(format!(
                        "尚未配置 {} API Key：请把它加进 KeyPool `{pool}`（编程套餐 Key 以 {CODING_PLAN_KEY_PREFIX} 开头）",
                        site.label
                    ))
                } else {
                    e
                }
            })?;
            let key = match check_key(&secret) {
                Ok(k) => k,
                Err(e) => {
                    host::keypool_report(&pool, &key_id, "unauthorized", None);
                    return Err(e);
                }
            };
            let coding_plan_key = is_coding_plan_key(&key);
            let (status, headers, body) = match http(
                "GET",
                &site.quota_url(),
                bearer(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(resp) => resp,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let base_err = base_resp_error(&body);
            let base_code = base_err.as_ref().map(|(c, _)| *c);
            let err_ty = error_type(&body);
            let auth_refused =
                status == 401 || status == 403 || is_auth_error(base_code, err_ty.as_deref());

            // 按量付费 Key（非 sk-cp-）在 /v1/token_plan/remains 会被 MiniMax 以 2049/1004 拒绝：
            // 绝不能误摘健康的按量付费推理 Key，返回 unsupported 让宿主不展示多余配额卡片。
            if auth_refused && !coding_plan_key {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Err(PluginError::unsupported(format!(
                    "{} 当前 Key 不是编程 / Token 套餐 Key（{CODING_PLAN_KEY_PREFIX} 开头），按量付费 Key 不提供套餐窗口查询",
                    site.label
                )));
            }

            let (outcome, retry) = if auth_refused {
                ("unauthorized", None)
            } else {
                key_outcome(
                    status,
                    base_code,
                    err_ty.as_deref(),
                    retry_after_ms(&headers),
                )
            };
            host::keypool_report(&pool, &key_id, outcome, retry);

            if status >= 400 || base_err.is_some() {
                let detail = base_err
                    .map(|(c, m)| {
                        if m.is_empty() {
                            format!("错误码 {c}")
                        } else {
                            format!("错误码 {c}：{m}")
                        }
                    })
                    .unwrap_or_else(|| format!("上游返回 {status}"));
                let message = format!("查询 {} 额度失败：{detail}", site.label);
                return Err(match outcome {
                    "unauthorized" => PluginError::new(
                        "unauthorized",
                        format!("{message}（请确认 Key 有效且与国际站 / 国内站匹配）"),
                    ),
                    "rate-limited" => PluginError::quota_exhausted(message, retry),
                    _ => PluginError::internal(message),
                });
            }

            let v: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("MiniMax 额度响应不是合法 JSON"))?;
            quota_view(&site, &v)
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return api_key_only(args);
        }
        let cfg = Settings::parse(&settings("default")).unwrap_or_default();
        let target_id = call
            .get("provider_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(match cfg.region {
                RegionMode::China => "minimax-cn",
                RegionMode::Global | RegionMode::Both => "minimax",
            });
        let Some(reply) = models(json!({ "provider-id": target_id, "cred": {} })) else {
            return result(Err(PluginError::internal("测试连接未返回结果")));
        };
        match zenpie_plugin::unwrap_result(reply) {
            Ok(list) => {
                let count = list.as_array().map_or(0, Vec::len);
                result(Ok(json!({
                    "ok": true,
                    "provider_id": target_id,
                    "models_count": count,
                    "message": format!("Connected to {target_id} ({count} models available)."),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};
    use zenpie_plugins_kit::{header, header_value};

    #[test]
    fn settings_support_global_cn_both_and_cn_host_allowlist() {
        let default = Settings::parse(&json!({})).expect("default");
        assert_eq!(default.region, RegionMode::Both);
        assert_eq!(default.cn_host, CN_DEFAULT_HOST);
        assert_eq!(
            default
                .active_sites()
                .iter()
                .map(|s| (s.id, s.host))
                .collect::<Vec<_>>(),
            vec![
                ("minimax", "api.minimax.io"),
                ("minimax-cn", "api.minimaxi.com")
            ]
        );
        assert_eq!(
            default.resolve_site("minimax").expect("global").host,
            "api.minimax.io"
        );
        assert_eq!(
            default.resolve_site("minimax-cn").expect("cn").host,
            "api.minimaxi.com"
        );

        let cn_only =
            Settings::parse(&json!({"region": "cn", "cn_host": "https://api.minimax.cn/"}))
                .expect("cn_only");
        assert_eq!(cn_only.region, RegionMode::China);
        assert_eq!(cn_only.cn_host, "api.minimax.cn");
        assert_eq!(
            cn_only
                .active_sites()
                .iter()
                .map(|s| (s.id, s.host))
                .collect::<Vec<_>>(),
            vec![("minimax-cn", "api.minimax.cn")]
        );
        // 仅国内站模式下 minimax 与 minimax-cn 均落到国内站主机
        assert_eq!(
            cn_only.resolve_site("minimax-cn").expect("cn").host,
            "api.minimax.cn"
        );
        assert_eq!(
            cn_only.resolve_site("minimax").expect("alias").host,
            "api.minimax.cn"
        );

        let global_only = Settings::parse(&json!({"region": "international"})).expect("global");
        assert_eq!(global_only.region, RegionMode::Global);
        assert_eq!(
            global_only
                .active_sites()
                .iter()
                .map(|s| s.id)
                .collect::<Vec<_>>(),
            vec!["minimax"]
        );
        assert_eq!(
            global_only
                .resolve_site("minimax-cn")
                .expect_err("cn disabled")
                .code,
            "invalid-input"
        );

        for bad in [
            json!({"region": "mars"}),
            json!({"region": 123}),
            json!({"cn_host": "evil.example.com"}),
            json!({"cn_host": 42}),
            json!("not-an-object"),
        ] {
            assert_eq!(
                Settings::parse(&bad).expect_err("bad").code,
                "invalid-input",
                "{bad}"
            );
        }
    }

    #[test]
    fn key_validation_accepts_payg_and_coding_plan_and_rejects_malformed() {
        assert_eq!(
            check_key("  sk-cp-abc_123-XYZ  \n").as_deref(),
            Ok("sk-cp-abc_123-XYZ")
        );
        assert_eq!(
            check_key("eyJhbGciOiJSUzI1NiJ9.payload.sig").as_deref(),
            Ok("eyJhbGciOiJSUzI1NiJ9.payload.sig")
        );
        assert_eq!(
            check_key("sk-api-token-01").as_deref(),
            Ok("sk-api-token-01")
        );
        assert!(is_coding_plan_key(" sk-cp-test "));
        assert!(!is_coding_plan_key("eyJhbGciOiJSUzI1NiJ9.a.b"));
        assert!(!is_coding_plan_key("sk-api-test"));

        for malformed in [
            "",
            "   ",
            "sk-cp-bad key",
            "sk-cp-bad\r\nx: 1",
            "sk-cp-中文",
        ] {
            assert_eq!(
                check_key(malformed).expect_err(malformed).code,
                "unauthorized"
            );
        }
    }

    #[test]
    fn gateway_paths_map_to_minimax_endpoints_strictly() {
        assert_eq!(
            upstream_url("api.minimax.io", CHAT_PATH).as_deref(),
            Some("https://api.minimax.io/v1/chat/completions")
        );
        assert_eq!(
            upstream_url("api.minimaxi.com", RESPONSES_PATH).as_deref(),
            Some("https://api.minimaxi.com/v1/responses")
        );
        assert_eq!(
            upstream_url("api.minimaxi.com", MESSAGES_PATH).as_deref(),
            Some("https://api.minimaxi.com/anthropic/v1/messages")
        );
        assert_eq!(
            upstream_url("api.minimax.cn", COUNT_TOKENS_PATH).as_deref(),
            Some("https://api.minimax.cn/anthropic/v1/messages/count_tokens")
        );

        for rejected in [
            "",
            "/v1/models",
            "/v1/chat/completions/",
            "/v1/chat/completions?foo=1",
            "/v1/messages?beta=true",
            "/v1/messages#frag",
            "/v1beta/models/gemini:generateContent",
            "https://evil.example/v1/messages",
        ] {
            assert_eq!(upstream_url("api.minimax.io", rejected), None, "{rejected}");
        }

        assert!(is_allowed_inference_method("POST"));
        assert!(is_allowed_inference_method("post"));
        assert!(!is_allowed_inference_method("GET"));
        assert!(!is_allowed_inference_method("DELETE"));
    }

    #[test]
    fn auth_headers_strip_client_credentials_and_preserve_native_ua_verbatim() {
        let client = json!([
            header("Authorization", "Bearer zpk_gateway_key"),
            header("x-api-key", "zpk_gateway_key"),
            header("x-goog-api-key", "zpk_gateway_key"),
            header("api-key", "zpk_gateway_key"),
            header("User-Agent", "claude-cli/2.1.0 (external, cli)"),
            header("anthropic-beta", "interleaved-thinking-2025-05-14"),
            header("openai-beta", "responses=v1"),
            header("x-stainless-os", "Windows"),
            header("content-type", "application/json"),
            header("accept", "text/event-stream"),
            header("Host", "api.minimaxi.com"),
            header("content-length", "42"),
            header("cookie", "sid=1"),
        ]);

        let chat = Value::Array(auth_headers(&client, "sk-cp-live", CHAT_PATH));
        assert_eq!(
            header_value(&chat, "authorization").as_deref(),
            Some("Bearer sk-cp-live")
        );
        assert_eq!(
            header_value(&chat, "user-agent").as_deref(),
            Some("claude-cli/2.1.0 (external, cli)"),
            "原生 Agent User-Agent 必须原样透传"
        );
        for gone in [
            "x-api-key",
            "x-goog-api-key",
            "api-key",
            "host",
            "content-length",
            "cookie",
        ] {
            assert!(header_value(&chat, gone).is_none(), "{gone} 应被去掉");
        }
        for kept in [
            "content-type",
            "accept",
            "anthropic-beta",
            "openai-beta",
            "x-stainless-os",
        ] {
            assert!(header_value(&chat, kept).is_some(), "{kept} 应保留");
        }
        assert!(header_value(&chat, "anthropic-version").is_none());

        // 客户端未带 User-Agent 时绝不私自注入
        let bare = Value::Array(auth_headers(
            &json!([header("content-type", "application/json")]),
            "sk-cp-live",
            CHAT_PATH,
        ));
        assert!(header_value(&bare, "user-agent").is_none());

        // Anthropic Messages 缺 anthropic-version 时补 2023-06-01；自带时优先保留
        let msg_default = Value::Array(auth_headers(&client, "sk-cp-live", MESSAGES_PATH));
        assert_eq!(
            header_value(&msg_default, "anthropic-version").as_deref(),
            Some("2023-06-01")
        );
        assert_eq!(
            header_value(&msg_default, "authorization").as_deref(),
            Some("Bearer sk-cp-live")
        );
        assert!(header_value(&msg_default, "x-api-key").is_none());

        let msg_custom = Value::Array(auth_headers(
            &json!([
                header("anthropic-version", "2024-01-01"),
                header("user-agent", "claude-cli/2.1.0")
            ]),
            "sk-cp-live",
            COUNT_TOKENS_PATH,
        ));
        assert_eq!(
            header_value(&msg_custom, "anthropic-version").as_deref(),
            Some("2024-01-01")
        );
        assert_eq!(
            header_value(&msg_custom, "user-agent").as_deref(),
            Some("claude-cli/2.1.0")
        );
    }

    #[test]
    fn key_outcome_handles_minimax_http_and_base_resp_codes() {
        assert_eq!(key_outcome(401, None, None, None), ("unauthorized", None));
        assert_eq!(
            key_outcome(429, None, None, Some(12_000)),
            ("rate-limited", Some(12_000))
        );
        assert_eq!(
            key_outcome(429, None, None, None),
            ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
        );
        assert_eq!(key_outcome(402, None, None, None), ("rate-limited", None));
        assert_eq!(
            key_outcome(403, Some(CODE_INVALID_API_KEY), None, None),
            ("unauthorized", None)
        );
        assert_eq!(
            key_outcome(403, None, Some("authorized_error"), None),
            ("unauthorized", None)
        );
        assert_eq!(
            key_outcome(403, None, Some("authentication_error"), None),
            ("unauthorized", None)
        );
        assert_eq!(
            key_outcome(403, Some(CODE_USAGE_LIMIT_EXCEEDED), None, None),
            ("rate-limited", None)
        );
        assert_eq!(
            key_outcome(403, Some(routing::CODE_INPUT_SENSITIVE), None, None),
            ("ok", None)
        );
        assert_eq!(
            key_outcome(403, None, Some("safety_check_failed"), None),
            ("ok", None)
        );
        assert_eq!(key_outcome(403, None, None, None), ("ok", None));
        assert_eq!(
            key_outcome(503, None, None, None),
            ("transient-error", None)
        );
        assert_eq!(
            key_outcome(200, Some(CODE_INVALID_API_KEY), None, None),
            ("unauthorized", None)
        );
        assert_eq!(
            key_outcome(200, Some(CODE_RATE_LIMIT), None, None),
            ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
        );
        assert_eq!(key_outcome(200, None, None, None), ("ok", None));

        assert_eq!(
            base_resp_error(
                br#"{"base_resp":{"status_code":2049,"status_msg":"invalid api key"}}"#
            ),
            Some((2049, "invalid api key".to_string()))
        );
        assert_eq!(
            base_resp_error(br#"{"base_resp":{"status_code":0,"status_msg":"success"}}"#),
            None
        );
    }

    #[test]
    fn catalog_enriches_known_models_filters_media_and_applies_allowlist() {
        let body = json!({
            "object": "list",
            "data": [
                {"id": "MiniMax-M4", "object": "model", "owned_by": "minimax"},
                {"id": "MiniMax-M3.1-Flash", "object": "model", "owned_by": "minimax"},
                {"id": "MiniMax-M2.7", "object": "model", "owned_by": "minimax"},
                {"id": "MiniMax-M9-Future", "object": "model", "owned_by": "minimax"},
                {"id": "speech-02-hd", "object": "model"},
                {"id": "video-01", "object": "model"},
                {"id": "embo-01", "object": "model"}
            ]
        });
        let models = catalog_models(&body, None);
        let ids: Vec<&str> = models
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(
            ids,
            [
                "MiniMax-M4",
                "MiniMax-M3.1-Flash",
                "MiniMax-M2.7",
                "MiniMax-M9-Future",
                "embo-01"
            ]
        );
        assert_eq!(models[4]["protocols"], json!(["embeddings"]));
        assert_eq!(models[4]["supported_apis"], json!(["embeddings"]));
        assert_eq!(models[4]["capabilities"]["reasoning"], false);
        assert_eq!(
            models[0]["limit"],
            json!({"context": 1_048_536, "output": 262_144})
        );
        assert_eq!(models[0]["capabilities"]["input"]["image"], true);
        assert_eq!(models[0]["capabilities"]["input"]["video"], true);
        assert_eq!(models[0]["preferred_protocol"], "anthropic");
        assert_eq!(
            models[0]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        assert_eq!(
            models[1]["limit"],
            json!({"context": 1_048_576, "output": 524_288})
        );
        assert_eq!(
            models[2]["limit"],
            json!({"context": 204_800, "output": 131_072})
        );
        assert_eq!(models[2]["capabilities"]["input"]["image"], false);
        assert_eq!(models[3]["preferred_protocol"], "openai");
        assert_eq!(
            models[3]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );

        let allow = vec!["MiniMax-M4".to_string(), "MiniMax-M2.7".to_string()];
        let filtered = catalog_models(&body, Some(&allow));
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0]["id"], "MiniMax-M4");
        assert_eq!(filtered[1]["id"], "MiniMax-M2.7");

        let cfg = Settings::default();
        let parsed = parse_allowlist(&json!({"cn": {"models": ["MiniMax-M4"]}}), &cfg.cn_site())
            .expect("allowlist");
        assert_eq!(parsed, Some(vec!["MiniMax-M4".to_string()]));
    }

    #[test]
    fn quota_view_matches_magpie_semantics_including_video_counts_and_exhausted() {
        let site = Settings::default().cn_site();
        let h: i64 = 3600 * 1000;
        let payload = json!({
            "model_remains": [
                {
                    "model_name": "general",
                    "start_time": 1791100800000_i64,
                    "end_time": 1791100800000_i64 + 5 * h,
                    "current_interval_total_count": 0,
                    "current_interval_usage_count": 0,
                    "current_interval_remaining_percent": 72,
                    "current_interval_status": 1,
                    "weekly_start_time": 1791043200000_i64,
                    "weekly_end_time": 1791043200000_i64 + 168 * h,
                    "current_weekly_total_count": 0,
                    "current_weekly_usage_count": 0,
                    "current_weekly_remaining_percent": 90,
                    "current_weekly_status": 1
                },
                {
                    "model_name": "video",
                    "start_time": 1791043200000_i64,
                    "end_time": 1791043200000_i64 + 24 * h,
                    "current_interval_total_count": 5,
                    "current_interval_usage_count": 1,
                    "current_interval_remaining_percent": 80,
                    "current_interval_status": 1,
                    "weekly_start_time": 1791043200000_i64,
                    "weekly_end_time": 1791043200000_i64 + 168 * h,
                    "current_weekly_total_count": 35,
                    "current_weekly_usage_count": 34,
                    "current_weekly_remaining_percent": 97.14,
                    "current_weekly_status": 1
                },
                {
                    "model_name": "music",
                    "current_interval_remaining_percent": 100,
                    "current_interval_status": 3,
                    "current_interval_total_count": 0,
                    "current_weekly_remaining_percent": 100,
                    "current_weekly_status": 3,
                    "current_weekly_total_count": 0
                }
            ],
            "base_resp": {"status_code": 0, "status_msg": "success"}
        });

        let view = quota_view(&site, &payload).expect("quota_view");
        assert_eq!(view["plan"], "minimax-cn");
        assert_eq!(view["label"], "MiniMax (China)");
        assert_eq!(view["tier"], "coding_plan");
        assert_eq!(view["healthy"], true);
        assert!(view.get("warning").is_none());
        let ws = view["windows"].as_array().expect("windows");
        assert_eq!(ws.len(), 4, "music 无限额且总量为 0 应被忽略");
        assert_eq!(ws[0]["name"], "5 hours");
        assert_eq!(ws[0]["usage_percent"], 28.0);
        assert_eq!(ws[0]["used"], Value::Null);
        assert_eq!(ws[0]["aside"], false);
        assert_eq!(ws[1]["name"], "7 days");
        assert_eq!(ws[1]["usage_percent"], 10.0);
        // video 日窗口 usage_count=1 表示已用 1/5（剩余 80%）
        assert_eq!(ws[2]["name"], "Video · 24 hours");
        assert_eq!(ws[2]["used"], 1.0);
        assert_eq!(ws[2]["limit"], 5.0);
        assert_eq!(ws[2]["remaining"], 4.0);
        assert_eq!(ws[2]["unit"], "videos");
        assert_eq!(ws[2]["aside"], true);
        // video 周窗口 usage_count=34 表示剩余 34/35（剩余 97.14%），换算为已用 1/35
        assert_eq!(ws[3]["name"], "Video · 7 days");
        assert_eq!(ws[3]["used"], 1.0);
        assert_eq!(ws[3]["limit"], 35.0);
        assert_eq!(ws[3]["remaining"], 34.0);
        assert_eq!(ws[3]["unit"], "videos");

        // 主额度耗尽（status=2）时即使 remaining_percent 非 0 也记 100% 且标为不健康
        let exhausted = quota_view(
            &site,
            &json!({
                "model_remains": [{
                    "model_name": "general",
                    "start_time": 1791100800_i64,
                    "end_time": 1791100800_i64 + 5 * 3600,
                    "current_interval_remaining_percent": 40,
                    "current_interval_status": 2,
                    "current_interval_total_count": 0,
                    "current_weekly_status": 3,
                    "current_weekly_total_count": 0
                }],
                "base_resp": {"status_code": 0}
            }),
        )
        .expect("exhausted");
        assert_eq!(exhausted["healthy"], false);
        assert!(exhausted["warning"].is_string());
        assert_eq!(exhausted["windows"][0]["usage_percent"], 100.0);
        assert!(
            exhausted["windows"][0]["resets_at"]
                .as_str()
                .unwrap()
                .ends_with('Z')
        );

        // 与百分比不一致的计数应忽略
        assert_eq!(resolve_item_count(Some(2.0), Some(5.0), Some(50.0)), None);
        assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn describe_is_valid_declarative_ui_tree() {
        for cfg in [
            json!({}),
            json!({"region": "cn", "cn_host": "api.minimax.cn"}),
            json!({"region": "global"}),
            json!({"region": "invalid-region"}),
        ] {
            let page = describe(&cfg);
            let layout: PageLayout =
                serde_json::from_value(page["layout"].clone()).expect("layout");
            assert_eq!(layout, PageLayout::FormSettings);
            let nodes: Vec<DeclNode> =
                serde_json::from_value(page["nodes"].clone()).expect("nodes");
            assert!(!nodes.is_empty());
            let total: usize = nodes.iter().map(DeclNode::node_count).sum();
            assert!(total <= MAX_NODES);
            validate_layout(&layout).expect("layout valid");
            for node in &nodes {
                validate_tree(node).expect("decl tree valid");
            }
        }
    }

    #[test]
    fn passthrough_paths_and_metadata_are_preserved() {
        for (path, expected) in [
            (EMBEDDINGS_PATH, "https://api.minimax.io/v1/embeddings"),
            (RERANK_PATH, "https://api.minimax.io/v1/rerank"),
            (SYSTEMONE_PATH, "https://api.minimax.io/v1/systemone"),
        ] {
            assert_eq!(
                upstream_url("api.minimax.io", path).as_deref(),
                Some(expected)
            );
            let hdrs = Value::Array(auth_headers(
                &json!([header("x-api-key", "zpk_gateway_key")]),
                "sk-cp-live",
                path,
            ));
            assert_eq!(
                header_value(&hdrs, "authorization").as_deref(),
                Some("Bearer sk-cp-live")
            );
            assert!(header_value(&hdrs, "x-api-key").is_none());
            assert!(header_value(&hdrs, "anthropic-version").is_none());
        }

        let models = catalog_models(
            &json!({
                "data": [
                    {"id": "embo-01"},
                    {"id": "minimax-rerank-1", "supported_apis": ["rerank"]},
                    {"id": "minimax-judge-1", "supported_apis": ["decisions"]}
                ]
            }),
            None,
        );
        assert_eq!(models.len(), 3);
        assert_eq!(models[0]["protocols"], json!(["embeddings"]));
        assert_eq!(models[1]["protocols"], json!(["rerank"]));
        assert_eq!(models[1]["supported_apis"], json!(["rerank"]));
        assert_eq!(models[2]["protocols"], json!(["systemone"]));
        assert_eq!(models[2]["supported_apis"], json!(["decisions"]));
    }
}
