//! `provider-glm`：智谱 GLM（国内 `open.bigmodel.cn`）/ Z.ai（国际 `api.z.ai`）模型供应商（`provider` 多例槽位）。
//!
//! 同时支持 **国内（BigModel）与国际（Z.ai）区域选择**、**Coding Plan 与按量付费（PAYG）隔离**，
//! 以及 **API Key** 与 **ZCode 浏览器 OAuth（含 BigModel 403 `CopyRefused` 短期 PAT 自动降级）** 两种鉴权方式：
//!
//! | provider id | 区域 | 计费方式 | 鉴权方式 | 缺省 KeyPool |
//! | --- | --- | --- | --- | --- |
//! | `glm-bigmodel-coding` | 国内（CN / `open.bigmodel.cn`） | Coding Plan | `api_key`、`oauth` | `provider-glm/glm-bigmodel-coding` |
//! | `glm-bigmodel` | 国内（CN / `open.bigmodel.cn`） | Pay As You Go | `api_key` | `provider-glm/glm-bigmodel` |
//! | `glm-zai-coding` | 国际（Global / `api.z.ai`） | Coding Plan | `api_key`、`oauth` | `provider-glm/glm-zai-coding` |
//! | `glm-zai` | 国际（Global / `api.z.ai`） | Pay As You Go | `api_key` | `provider-glm/glm-zai` |
//!
//! 亦可在模块设置 `default` 中配置 `{"region": "cn" | "global" | "both", "default_plan": "coding" | "payg"}`：
//! - `list-providers` 与声明式设置页按 `region` 展示对应区域的 provider 与上游地址；
//! - 逻辑别名 `glm`、`glm-coding`、`glm-payg` 按所选 `region`（及 `default_plan`）自动路由到国内或国际端点。
//!
//! - `call`：网关同协议直通（仅 `POST`）：
//!   - `/v1/chat/completions` → Coding `/api/coding/paas/v4/chat/completions`、PAYG `/api/paas/v4/chat/completions`
//!   - `/v1/responses` → Coding `/api/v1/responses`（PAYG 不支持，直接拒绝）
//!   - `/v1/messages` → `/api/anthropic/v1/messages`（同时携带 `x-api-key` 与 `Authorization: Bearer`）
//!   - 严格保留客户端原生 `User-Agent` 及自定义 Agent 头（不改写、不注入）；
//!   - 对非流式 JSON `200` 响应（`/v1/responses`、`/v1/chat/completions`、`/v1/messages`）自动解包
//!     智谱/Z.ai 业务拒绝信封（`{"success":false,"code":...}`），将其还原为真实 HTTP 状态码并准确回报
//!     KeyPool；其余 `200` 与全部 SSE 流保持零拷贝 `BodyHandle` 直通。
//! - `authorize` / `finish` / `refresh`：完整实现 ZCode 浏览器 OAuth 登录流程
//!   （`zai`、`bigmodel`、`zai_cn` 及团队席位 `team`），支持 403 `CopyRefused` 短期项目令牌（PAT）自动签发与 `401` 自动刷新重试。
//! - `models`：请求上游 `{openai_base}/models` 并合并内置 GLM 能力表，上游 `404`/`405` 时回退到内置清单。
//! - `quota`：Coding Plan 查 `/api/monitor/usage/quota/limit` + `/api/biz/subscription/list`，
//!   PAYG 查 `/api/biz/account/query-customer-account-report`（人民币 `¥` / 美元 `$`）。

#![forbid(unsafe_code)]

pub mod catalog;
pub mod oauth;
pub mod quota;
pub mod routing;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::{AuthMethodSpec, ProviderDescriptor};

pub use catalog::{curated_models, merge_upstream_models};
pub use oauth::{
    CODING_PLAN_SCENE, OAuthLogin, OAuthPatCredParams, PollOutcome, ProjectRef, StoredCredential,
    ZCODE_APP_VERSION, ZCODE_ORIGIN, build_authorize_url, find_project_key_id, make_oauth_key_cred,
    make_oauth_pat_cred, parse_poll_data, parse_project_token, parse_stored_credential,
    percent_encode, project_keys_url, resolve_oauth_method, select_personal_project,
    select_team_projects, strip_bearer, team_biz_headers, unwrap_biz_envelope, validate_api_key,
};
pub use quota::{
    coding_quota_view, find_last_beijing_timestamp, parse_beijing_timestamp, payg_balance_view,
    span_secs, unix_ms_to_rfc3339,
};
pub use routing::{
    ZhipuEnvelope, auth_headers, extract_error_code, is_allowed_inference_method,
    is_zhipu_key_refused, key_outcome, parse_zhipu_envelope, should_inspect_responses_200,
    upstream_url, zhipu_code_status, zhipu_error_body,
};
pub use ui::describe;

/// 网关 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关 OpenAI Responses 入口。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// 网关 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = zenpie_plugins_kit::provider::MESSAGES_PATH;
/// 网关向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = zenpie_plugins_kit::EMBEDDINGS_PATH;
/// 网关文档重排透传入口。
pub const RERANK_PATH: &str = zenpie_plugins_kit::RERANK_PATH;
/// 网关 TypeSafe Jev `systemone` 结构化判定透传入口。
pub const SYSTEMONE_PATH: &str = zenpie_plugins_kit::SYSTEMONE_PATH;

/// 客户端未带 `anthropic-version` 时使用的默认版本。
pub const ANTHROPIC_VERSION: &str = zenpie_plugins_kit::provider::DEFAULT_ANTHROPIC_VERSION;
/// 读智谱 HTTP 200 拒绝信封时的上限（真实正常回复超过此长度则直接原样透传）。
pub const ENVELOPE_INSPECT_CAP: usize = 64 * 1024;
/// `429` 未携带 `Retry-After` 时的默认冷却时长。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;

/// 不转发给上游的请求头：仅客户端凭据头与宿主保留/逐跳头（保留 `user-agent` 等原生 Agent 头）。
/// 不转发给上游的客户端凭据头与宿主保留 / 逐跳头（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// GLM 站点区域（国内 BigModel vs 国际 Z.ai）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    /// 中国大陆站（智谱 BigModel，`open.bigmodel.cn` / `bigmodel.cn`）。
    BigModel,
    /// 国际站（Z.ai，`api.z.ai`）。
    Zai,
}

impl Site {
    /// 站点标识（`"bigmodel"` / `"zai"`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BigModel => "bigmodel",
            Self::Zai => "zai",
        }
    }

    /// 区域代码（`"cn"` / `"global"`）。
    pub const fn region_code(self) -> &'static str {
        match self {
            Self::BigModel => "cn",
            Self::Zai => "global",
        }
    }

    /// 展示名。
    pub const fn label(self) -> &'static str {
        match self {
            Self::BigModel => "BigModel（国内 open.bigmodel.cn）",
            Self::Zai => "Z.ai（国际 api.z.ai）",
        }
    }

    /// 推理 / 监控 / 余额 API 根地址。
    pub const fn api_origin(self) -> &'static str {
        match self {
            Self::BigModel => "https://open.bigmodel.cn",
            Self::Zai => "https://api.z.ai",
        }
    }

    /// OAuth 业务接口（`getCustomerInfo`、`api_keys`、`access_tokens`）根地址。
    pub const fn biz_origin(self) -> &'static str {
        match self {
            Self::BigModel => "https://bigmodel.cn",
            Self::Zai => "https://api.z.ai",
        }
    }
}

/// 计费方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    /// GLM Coding Plan 订阅套餐。
    Coding,
    /// Pay As You Go 按量付费。
    Payg,
}

impl PlanKind {
    /// 计费方式标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coding => "coding",
            Self::Payg => "payg",
        }
    }
}

/// 区域选择配置（模块设置 `default.region`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionSelection {
    /// 仅启用国内（BigModel `open.bigmodel.cn`）。
    Cn,
    /// 仅启用国际（Z.ai `api.z.ai`）。
    Global,
    /// 同时启用国内与国际（默认）。
    Both,
}

impl RegionSelection {
    /// 字符串形式。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cn => "cn",
            Self::Global => "global",
            Self::Both => "both",
        }
    }

    /// 人类可读标签。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cn => "国内（China · open.bigmodel.cn）",
            Self::Global => "国际（Global · api.z.ai）",
            Self::Both => "国内 + 国际全部启用（默认）",
        }
    }

    /// 逻辑别名（`glm` / `glm-coding` / `glm-payg`）指向的默认站点。
    pub const fn default_site(self) -> Site {
        match self {
            Self::Global => Site::Zai,
            Self::Cn | Self::Both => Site::BigModel,
        }
    }

    /// 该站点是否在当前区域选择范围内。
    pub const fn includes(self, site: Site) -> bool {
        match self {
            Self::Both => true,
            Self::Cn => matches!(site, Site::BigModel),
            Self::Global => matches!(site, Site::Zai),
        }
    }
}

/// 已解析的模块设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginSettings {
    /// 区域选择（默认 `Both`）。
    pub region: RegionSelection,
    /// 逻辑别名 `glm` 的默认计费方式（默认 `Coding`）。
    pub default_plan: PlanKind,
}

impl Default for PluginSettings {
    fn default() -> Self {
        Self {
            region: RegionSelection::Both,
            default_plan: PlanKind::Coding,
        }
    }
}

impl PluginSettings {
    /// 从模块设置 JSON 解析 `region` 与 `default_plan`；非法值返回 `invalid-input`。
    pub fn parse(v: &Value) -> Result<Self, PluginError> {
        let Some(obj) = v.as_object() else {
            if v.is_null() {
                return Ok(Self::default());
            }
            return Err(PluginError::invalid_input(
                "provider-glm 设置必须是 JSON 对象",
            ));
        };
        let region = match obj.get("region") {
            None | Some(Value::Null) => RegionSelection::Both,
            Some(Value::String(raw)) => match raw.trim().to_ascii_lowercase().as_str() {
                "" | "both" | "all" => RegionSelection::Both,
                "cn" | "china" | "domestic" | "bigmodel" | "zhipu" => RegionSelection::Cn,
                "global" | "intl" | "international" | "overseas" | "zai" | "z.ai" => {
                    RegionSelection::Global
                }
                other => {
                    return Err(PluginError::invalid_input(format!(
                        "不支持的 region `{other}`（可选：cn / global / both）"
                    )));
                }
            },
            Some(_) => {
                return Err(PluginError::invalid_input(
                    "设置字段 `region` 必须是字符串（可选：cn / global / both）",
                ));
            }
        };
        let default_plan = match obj.get("default_plan") {
            None | Some(Value::Null) => PlanKind::Coding,
            Some(Value::String(raw)) => match raw.trim().to_ascii_lowercase().as_str() {
                "" | "coding" | "coding_plan" => PlanKind::Coding,
                "payg" | "api" => PlanKind::Payg,
                other => {
                    return Err(PluginError::invalid_input(format!(
                        "不支持的 default_plan `{other}`（可选：coding / payg）"
                    )));
                }
            },
            Some(_) => {
                return Err(PluginError::invalid_input(
                    "设置字段 `default_plan` 必须是字符串（可选：coding / payg）",
                ));
            }
        };
        Ok(Self {
            region,
            default_plan,
        })
    }
}

/// 一个导出的 GLM provider 规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSpec {
    /// provider id（也是缺省 KeyPool 名）。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 站点（国内 BigModel / 国际 Z.ai）。
    pub site: Site,
    /// 计费方式（Coding Plan / PAYG）。
    pub plan: PlanKind,
}

impl ProviderSpec {
    /// OpenAI Chat Completions 与 `/models` 根地址。
    pub const fn openai_base(&self) -> &'static str {
        match (self.site, self.plan) {
            (Site::BigModel, PlanKind::Coding) => "https://open.bigmodel.cn/api/coding/paas/v4",
            (Site::BigModel, PlanKind::Payg) => "https://open.bigmodel.cn/api/paas/v4",
            (Site::Zai, PlanKind::Coding) => "https://api.z.ai/api/coding/paas/v4",
            (Site::Zai, PlanKind::Payg) => "https://api.z.ai/api/paas/v4",
        }
    }

    /// OpenAI Responses API 根地址（仅 Coding Plan 提供）。
    pub const fn responses_base(&self) -> Option<&'static str> {
        match (self.site, self.plan) {
            (Site::BigModel, PlanKind::Coding) => Some("https://open.bigmodel.cn/api/v1"),
            (Site::Zai, PlanKind::Coding) => Some("https://api.z.ai/api/v1"),
            (_, PlanKind::Payg) => None,
        }
    }

    /// Anthropic Messages API 根地址。
    pub const fn anthropic_base(&self) -> &'static str {
        match self.site {
            Site::BigModel => "https://open.bigmodel.cn/api/anthropic",
            Site::Zai => "https://api.z.ai/api/anthropic",
        }
    }

    /// 是否支持 ZCode 浏览器 OAuth 登录。
    pub const fn supports_oauth(&self) -> bool {
        matches!(self.plan, PlanKind::Coding)
    }

    /// 鉴权方式声明列表。
    pub const fn auth_methods(&self) -> &'static [&'static str] {
        if self.supports_oauth() {
            &["api_key", "oauth"]
        } else {
            &["api_key"]
        }
    }

    /// 该规格原生支持的 ZenPie 协议列表（仅 Coding Plan 提供 `/v1/responses`）。
    pub const fn protocols(&self) -> &'static [&'static str] {
        if self.responses_base().is_some() {
            &["openai", "openai_responses", "anthropic"]
        } else {
            &["openai", "anthropic"]
        }
    }
}

/// 国内 BigModel Coding Plan。
pub const BIGMODEL_CODING: ProviderSpec = ProviderSpec {
    id: "glm-bigmodel-coding",
    label: "Zhipu GLM Coding Plan (CN · BigModel)",
    site: Site::BigModel,
    plan: PlanKind::Coding,
};

/// 国内 BigModel Pay As You Go。
pub const BIGMODEL_PAYG: ProviderSpec = ProviderSpec {
    id: "glm-bigmodel",
    label: "Zhipu GLM Pay As You Go (CN · BigModel)",
    site: Site::BigModel,
    plan: PlanKind::Payg,
};

/// 国际 Z.ai Coding Plan。
pub const ZAI_CODING: ProviderSpec = ProviderSpec {
    id: "glm-zai-coding",
    label: "Z.ai GLM Coding Plan (Global)",
    site: Site::Zai,
    plan: PlanKind::Coding,
};

/// 国际 Z.ai Pay As You Go。
pub const ZAI_PAYG: ProviderSpec = ProviderSpec {
    id: "glm-zai",
    label: "Z.ai GLM Pay As You Go (Global)",
    site: Site::Zai,
    plan: PlanKind::Payg,
};

/// 全部内置 provider 规格。
pub const PROVIDERS: [ProviderSpec; 4] = [BIGMODEL_CODING, BIGMODEL_PAYG, ZAI_CODING, ZAI_PAYG];

/// 按 provider id 与当前设置解析目标规格。
///
/// 除四个显式 ID 外，亦接受按 `settings.region` 路由的逻辑别名 `glm`、`glm-coding`、`glm-payg`。
/// 当 `settings.region` 限定为单区域（`cn` 或 `global`）时，另一区域的显式 ID 返回 `None`。
pub fn resolve_provider(id: &str, cfg: PluginSettings) -> Option<&'static ProviderSpec> {
    if let Some(found) = PROVIDERS.iter().find(|p| p.id == id) {
        return cfg.region.includes(found.site).then_some(found);
    }
    let site = cfg.region.default_site();
    match id {
        "glm" => Some(spec_for(site, cfg.default_plan)),
        "glm-coding" => Some(spec_for(site, PlanKind::Coding)),
        "glm-payg" => Some(spec_for(site, PlanKind::Payg)),
        "zhipu" => cfg
            .region
            .includes(Site::BigModel)
            .then_some(spec_for(Site::BigModel, cfg.default_plan)),
        "zhipu-coding" => cfg
            .region
            .includes(Site::BigModel)
            .then_some(&BIGMODEL_CODING),
        "zhipu-payg" => cfg
            .region
            .includes(Site::BigModel)
            .then_some(&BIGMODEL_PAYG),
        "zai" => cfg
            .region
            .includes(Site::Zai)
            .then_some(spec_for(Site::Zai, cfg.default_plan)),
        "zai-coding" => cfg.region.includes(Site::Zai).then_some(&ZAI_CODING),
        "zai-payg" => cfg.region.includes(Site::Zai).then_some(&ZAI_PAYG),
        _ => None,
    }
}

const fn spec_for(site: Site, plan: PlanKind) -> &'static ProviderSpec {
    match (site, plan) {
        (Site::BigModel, PlanKind::Coding) => &BIGMODEL_CODING,
        (Site::BigModel, PlanKind::Payg) => &BIGMODEL_PAYG,
        (Site::Zai, PlanKind::Coding) => &ZAI_CODING,
        (Site::Zai, PlanKind::Payg) => &ZAI_PAYG,
    }
}

/// 按当前设置过滤可见 provider 列表（供 `list-providers` 与 UI 使用）。
pub fn visible_providers(cfg: PluginSettings) -> Vec<&'static ProviderSpec> {
    PROVIDERS
        .iter()
        .filter(|p| cfg.region.includes(p.site))
        .collect()
}

/// `list-providers` 返回值（纯函数）。
pub fn providers_payload(cfg: PluginSettings) -> Value {
    let cn_coding_auth = [
        AuthMethodSpec::new("bigmodel", "智谱 BigModel 账号", Some("browser_poll")),
        AuthMethodSpec::new("zai_cn", "Z.ai 中国区", Some("browser_poll")),
        AuthMethodSpec::new("team", "企业团队账号", Some("browser_poll")),
        AuthMethodSpec::new("zai_cn_team", "Z.ai 中国区团队", Some("browser_poll")),
        AuthMethodSpec::api_key(),
    ];
    let global_coding_auth = [
        AuthMethodSpec::new("zai", "Z.ai 账号", Some("browser_poll")),
        AuthMethodSpec::new("team", "Z.ai 团队账号", Some("browser_poll")),
        AuthMethodSpec::api_key(),
    ];
    let payg_auth = [AuthMethodSpec::api_key()];

    Value::Array(
        visible_providers(cfg)
            .into_iter()
            .map(|p| {
                let (brand, short, aliases, plan_label, console_url, auth_methods) = match p.id {
                    "glm-bigmodel-coding" => (
                        "智谱 GLM",
                        "GLM Coding CN",
                        &["glm", "glm-coding", "zhipu", "zhipu-coding"][..],
                        "Coding Plan",
                        "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys",
                        &cn_coding_auth[..],
                    ),
                    "glm-bigmodel" => (
                        "智谱 GLM",
                        "GLM CN",
                        &["glm-payg", "zhipu-payg"][..],
                        "按量付费",
                        "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys",
                        &payg_auth[..],
                    ),
                    "glm-zai-coding" => (
                        "Z.ai GLM",
                        "GLM Coding Global",
                        &["zai", "zai-coding"][..],
                        "Coding Plan",
                        "https://z.ai/manage-apikey/apikey-list",
                        &global_coding_auth[..],
                    ),
                    _ => (
                        "Z.ai GLM",
                        "GLM Global",
                        &["zai-payg"][..],
                        "按量付费",
                        "https://z.ai/manage-apikey/apikey-list",
                        &payg_auth[..],
                    ),
                };
                let mut desc = ProviderDescriptor::new(
                    p.id,
                    p.label,
                    "glm",
                    p.protocols(),
                    p.auth_methods(),
                    true,
                )
                .brand_label(brand)
                .short_label(short)
                .region(p.site.region_code())
                .plan(p.plan.as_str(), plan_label)
                .default_base_url(p.openai_base())
                .console_url(console_url)
                .auth_methods(auth_methods)
                .quota_exhausted_markers(&["1113", "余额不足", "资源包不足"])
                .extra("site", json!(p.site.as_str()));
                if !aliases.is_empty() {
                    desc = desc.aliases(aliases);
                }
                desc.into_value()
            })
            .collect(),
    )
}

#[cfg(target_arch = "wasm32")]
fn list_providers(args: Value) -> Option<Value> {
    wasm::list_providers(args)
}

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    zenpie_plugin::result(Ok(providers_payload(PluginSettings::default())))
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
