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
//!   - 对 `/v1/responses` 的非流式 JSON `200` 响应自动解包智谱/Z.ai 业务拒绝信封（`{"success":false,"code":...}`），
//!     将其还原为真实 HTTP 状态码并准确回报 KeyPool；其余 `200` 与全部 SSE 流保持零拷贝 `BodyHandle` 直通。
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

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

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

/// 网关 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关 OpenAI Responses 入口。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// 网关 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = zenpie_plugins_kit::EMBEDDINGS_PATH;
/// 网关文档重排透传入口。
pub const RERANK_PATH: &str = zenpie_plugins_kit::RERANK_PATH;
/// 网关 TypeSafe Jev `systemone` 结构化判定透传入口。
pub const SYSTEMONE_PATH: &str = zenpie_plugins_kit::SYSTEMONE_PATH;

/// 客户端未带 `anthropic-version` 时使用的默认版本。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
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
    Value::Array(
        visible_providers(cfg)
            .into_iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.label,
                    "kind": "glm",
                    "region": p.site.region_code(),
                    "site": p.site.as_str(),
                    "plan": p.plan.as_str(),
                    "protocols": p.protocols(),
                    "auth": p.auth_methods(),
                    "quota_supported": true,
                })
            })
            .collect(),
    )
}

/// 声明式设置页（`form_settings` 模板）：展示国内/国际区域选择、KeyPool、端点与 OAuth 登录方式。
pub fn describe(settings: &Value) -> Value {
    let cfg = PluginSettings::parse(settings).unwrap_or_default();
    let active = visible_providers(cfg);

    let provider_rows: Vec<Value> = active
        .iter()
        .map(|p| {
            json!([
                p.id,
                if p.site == Site::BigModel {
                    "国内（CN）"
                } else {
                    "国际（Global）"
                },
                if p.plan == PlanKind::Coding {
                    "Coding Plan"
                } else {
                    "Pay As You Go"
                },
                p.auth_methods().join(" / "),
                format!("provider-glm/{}", p.id)
            ])
        })
        .collect();

    let mut endpoint_rows = Vec::new();
    for p in &active {
        endpoint_rows.push(json!([
            p.id,
            CHAT_PATH,
            format!("{}/chat/completions", p.openai_base())
        ]));
        if let Some(resp_base) = p.responses_base() {
            endpoint_rows.push(json!([
                p.id,
                RESPONSES_PATH,
                format!("{resp_base}/responses")
            ]));
        }
        endpoint_rows.push(json!([
            p.id,
            MESSAGES_PATH,
            format!("{}/v1/messages", p.anthropic_base())
        ]));
    }

    let mut oauth_rows = Vec::new();
    if cfg.region.includes(Site::BigModel) {
        oauth_rows.push(json!([
            BIGMODEL_CODING.id,
            "bigmodel / zai_cn / team / zai_cn_team",
            "bigmodel.cn 或 zchat.z.ai（国内）"
        ]));
    }
    if cfg.region.includes(Site::Zai) {
        oauth_rows.push(json!([ZAI_CODING.id, "zai / team", "chat.z.ai（国际）"]));
    }

    let hosts: Vec<&str> = active
        .iter()
        .map(|p| match p.site {
            Site::BigModel => "open.bigmodel.cn",
            Site::Zai => "api.z.ai",
        })
        .collect();
    let mut uniq_hosts = Vec::new();
    for h in hosts {
        if !uniq_hosts.contains(&h) {
            uniq_hosts.push(h);
        }
    }

    let mut schema_fields = vec![
        json!({
            "key": "region",
            "label": "Region",
            "description": "Expose China (BigModel), Global (Z.ai), or both regional providers.",
            "group": "Region & Defaults",
            "kind": {
                "type": "select",
                "options": [
                    { "value": "both", "label": "Both (CN + Global)" },
                    { "value": "cn", "label": "China (open.bigmodel.cn)" },
                    { "value": "global", "label": "Global (api.z.ai)" }
                ]
            },
            "default": "both"
        }),
        json!({
            "key": "default_plan",
            "label": "Default Plan (for `glm` alias)",
            "group": "Region & Defaults",
            "kind": {
                "type": "select",
                "options": [
                    { "value": "coding", "label": "Coding Plan" },
                    { "value": "payg", "label": "Pay As You Go" }
                ]
            },
            "default": "coding"
        }),
    ];
    if cfg.region.includes(Site::BigModel) {
        schema_fields.push(json!({
            "key": "bigmodel_coding_key",
            "label": "BigModel Coding Plan Key (CN)",
            "group": "Credentials",
            "kind": { "type": "secret", "pool": BIGMODEL_CODING.id }
        }));
        schema_fields.push(json!({
            "key": "bigmodel_payg_key",
            "label": "BigModel PAYG Key (CN)",
            "group": "Credentials",
            "kind": { "type": "secret", "pool": BIGMODEL_PAYG.id }
        }));
    }
    if cfg.region.includes(Site::Zai) {
        schema_fields.push(json!({
            "key": "zai_coding_key",
            "label": "Z.ai Coding Plan Key (Global)",
            "group": "Credentials",
            "kind": { "type": "secret", "pool": ZAI_CODING.id }
        }));
        schema_fields.push(json!({
            "key": "zai_payg_key",
            "label": "Z.ai PAYG Key (Global)",
            "group": "Credentials",
            "kind": { "type": "secret", "pool": ZAI_PAYG.id }
        }));
    }

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "区域与端点选择（国内 / 国际）", "children": [
                {"type": "form", "children": [
                    {"type": "key_value", "label": "当前区域（region）", "value": cfg.region.label()},
                    {"type": "key_value", "label": "可选值", "value": "cn（国内 open.bigmodel.cn） / global（国际 api.z.ai） / both（全部）"},
                    {"type": "key_value", "label": "默认套餐（default_plan）", "value": format!("{}（可选 coding / payg，作用于别名 `glm`）", cfg.default_plan.as_str())},
                    {"type": "link", "label": "国内 BigModel API Keys 控制台", "url": "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys"},
                    {"type": "link", "label": "国际 Z.ai API Keys 控制台", "url": "https://z.ai/manage-apikey/apikey-list"}
                ]}
            ]},
            {"type": "section", "title": "当前生效 Provider 与 KeyPool", "children": [
                {"type": "table",
                 "columns": ["Provider", "区域", "计费方式", "鉴权方式", "KeyPool"],
                 "rows": provider_rows}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table",
                 "columns": ["Provider", "网关路径", "上游地址"],
                 "rows": endpoint_rows}
            ]},
            {"type": "section", "title": "OAuth 浏览器登录（Coding Plan）", "children": [
                {"type": "table",
                 "columns": ["Provider", "authorize method", "登录站点"],
                 "rows": oauth_rows}
            ]}
        ],
        "config_schema": {
            "title": "GLM / Z.ai Settings & Credentials",
            "description": "Select regional endpoints (BigModel CN / Z.ai Global) and configure isolated API Key / OAuth pools.",
            "module": "default",
            "fields": schema_fields
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Verify credentials by querying the active GLM/Z.ai models endpoint.",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("{} active providers ({}) · default plan {}", active.len(), cfg.region.as_str(), cfg.default_plan.as_str()),
            "tone": "ok",
            "items": [
                {
                    "label": "Region / Default Plan",
                    "value": format!("{} / {}", cfg.region.as_str(), cfg.default_plan.as_str()),
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "Upstream Hosts",
                    "value": uniq_hosts.join(", "),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Active Providers",
                    "value": active.iter().map(|p| p.id).collect::<Vec<_>>().join(", "),
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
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

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugin::result;
    use zenpie_plugins_kit::wasm::{
        acquire_key as acquire, http, load_json, report_send_failure, save_json, settings,
    };
    use zenpie_plugins_kit::{header, header_value, retry_after_ms, str_of};

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;
    const CHUNK: usize = 8 * 1024;
    const ENTROPY_KEY: &str = "oauth-entropy-v1";

    fn current_settings() -> Result<PluginSettings, PluginError> {
        PluginSettings::parse(&settings("default"))
    }

    fn spec_of(args: &Value) -> Result<&'static ProviderSpec, PluginError> {
        let cfg = current_settings()?;
        let id = str_of(args, "provider-id");
        if let Some(spec) = resolve_provider(id, cfg) {
            return Ok(spec);
        }
        if let Some(disabled) = PROVIDERS.iter().find(|p| p.id == id) {
            return Err(PluginError::invalid_input(format!(
                "当前区域设置 `region = {}` 未启用 `{}`（请在插件设置切换 region 为 `{}` 或 `both`）",
                cfg.region.as_str(),
                disabled.id,
                disabled.site.region_code()
            )));
        }
        Err(PluginError::invalid_input(format!(
            "provider-glm 没有 `{id}` 这个 provider（可用：{}、glm、glm-coding、glm-payg）",
            visible_providers(cfg)
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>()
                .join("、")
        )))
    }

    fn pool_of(spec: &ProviderSpec, args: &Value) -> String {
        let pool = str_of(&args["cred"], "pool");
        if pool.is_empty() {
            spec.id.to_string()
        } else {
            pool.to_string()
        }
    }

    fn unconfigured_pool_err(spec: &ProviderSpec, pool: &str, e: PluginError) -> PluginError {
        if e.code == "invalid-input" {
            let extra = if spec.supports_oauth() {
                " 或完成 ZCode OAuth 登录"
            } else {
                ""
            };
            PluginError::invalid_input(format!(
                "尚未配置 `{}` 凭据：请向 KeyPool `{pool}` 添加 API Key{extra}",
                spec.id
            ))
        } else {
            e
        }
    }

    /// 推进插件持久熵状态并返回新的 32 字节种子（Core Wasm 无 `getrandom`）。
    fn next_entropy(label: &str, extra: &str) -> [u8; 32] {
        let mut st = load_json(ENTROPY_KEY);
        let prev = st
            .get("seed")
            .and_then(Value::as_str)
            .unwrap_or("zenpie-provider-glm-initial-seed");
        let counter = st.get("counter").and_then(Value::as_u64).unwrap_or(0) + 1;
        let material = format!("{prev}\0{counter}\0{label}\0{extra}");
        let digest = zenpie_plugins_kit::sha256_digest(material.as_bytes());
        let next_hex = zenpie_plugins_kit::hex_lower(&digest);
        st = json!({ "seed": next_hex, "counter": counter });
        let _ = save_json(ENTROPY_KEY, &st);
        digest
    }

    /// 把服务端响应头/业务 ID 混入持久熵池，提高后续 OAuth 流程不可预测性。
    fn mix_server_entropy(headers: &Value, salt: &str) {
        let date = header_value(headers, "date").unwrap_or_default();
        let req_id = header_value(headers, "x-request-id")
            .or_else(|| header_value(headers, "cf-ray"))
            .unwrap_or_default();
        let _ = next_entropy("server-mix", &format!("{date}|{req_id}|{salt}"));
    }

    fn pat_cache_key(pool: &str, key_id: &str) -> String {
        format!("pat-{pool}-{key_id}")
    }

    /// 走 ZCode 4.0 项目短期访问令牌接口（`POST .../api_keys/{id}/access_tokens`）签发 PAT。
    fn mint_project_token(
        biz_root: &str,
        org: &str,
        project: &str,
        api_key_id: &str,
        biz_token: &str,
        extra_headers: &[Value],
    ) -> Result<String, PluginError> {
        let url = format!(
            "{}/{}/access_tokens",
            project_keys_url(biz_root, org, project),
            percent_encode(api_key_id),
        );
        let mut headers = vec![
            header("accept", "application/json"),
            header("content-type", "application/json"),
            header(
                "authorization",
                &format!("Bearer {}", strip_bearer(biz_token)),
            ),
        ];
        headers.extend(extra_headers.iter().cloned());
        let body = serde_json::to_vec(&json!({
            "clientType": "zcode",
            "clientVersion": ZCODE_APP_VERSION,
        }))
        .unwrap_or_default();
        let (status, _, raw) = http("POST", &url, headers, Some(&body), METADATA_TIMEOUT_MS)?;
        let data = unwrap_biz_envelope(status, &raw)?;
        parse_project_token(&data)
    }

    /// 为 KeyPool 中取出的凭据解析本次可用的实际 Bearer Key（PAT 模式按需签发并缓存）。
    fn resolve_active_key(
        pool: &str,
        key_id: &str,
        cred: &StoredCredential,
        force_refresh: bool,
    ) -> Result<String, PluginError> {
        match cred {
            StoredCredential::ApiKey(k) | StoredCredential::OAuthKey { api_key: k, .. } => {
                Ok(k.clone())
            }
            StoredCredential::OAuthPat {
                site,
                biz_root,
                org,
                project,
                api_key_id,
                biz_token,
                team,
            } => {
                let cache_key = pat_cache_key(pool, key_id);
                if !force_refresh
                    && let Some(cached) = load_json(&cache_key).get("token").and_then(Value::as_str)
                    && !cached.is_empty()
                {
                    return Ok(cached.to_string());
                }
                let extra = if *team {
                    team_biz_headers(*site, org, project)
                } else {
                    Vec::new()
                };
                let token =
                    mint_project_token(biz_root, org, project, api_key_id, biz_token, &extra)?;
                let _ = save_json(&cache_key, &json!({ "token": token }));
                Ok(token)
            }
        }
    }

    fn acquire_cred(
        spec: &ProviderSpec,
        pool: &str,
    ) -> Result<(String, StoredCredential), PluginError> {
        let (key_id, secret) = acquire(pool)?;
        match parse_stored_credential(spec, &secret) {
            Ok(cred) => Ok((key_id, cred)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    /// 请求 ZCode / 智谱 / Z.ai 业务 JSON 接口并解包 `{code, msg, data}`。
    fn biz_call(
        method: &str,
        url: &str,
        auth: Option<&str>,
        device: Option<&str>,
        extra_headers: &[Value],
        body: Option<&Value>,
    ) -> Result<(u16, Value, Value), PluginError> {
        let mut headers = vec![header("accept", "application/json")];
        if let Some(a) = auth {
            headers.push(header("authorization", a));
        }
        if let Some(d) = device {
            headers.push(header("X-Device-Mid", d));
        }
        headers.extend(extra_headers.iter().cloned());
        let bytes = body.map(|b| {
            headers.push(header("content-type", "application/json"));
            serde_json::to_vec(b).unwrap_or_default()
        });
        let (status, resp_headers, raw) =
            http(method, url, headers, bytes.as_deref(), METADATA_TIMEOUT_MS)?;
        let data = unwrap_biz_envelope(status, &raw)?;
        Ok((status, resp_headers, data))
    }

    /// 查找或创建项目密钥并读取明文；遇到 `403 CopyRefused` 时返回 `Ok(Err(api_key_id))` 触发 PAT 降级。
    fn fetch_or_mint_project_key(
        biz_root: &str,
        org: &str,
        project: &str,
        auth: &str,
        extra_headers: &[Value],
        want_name: &str,
        want_key_type: Option<u64>,
    ) -> Result<Result<String, String>, PluginError> {
        let keys_url = project_keys_url(biz_root, org, project);
        let (_, _, list) = biz_call("GET", &keys_url, Some(auth), None, extra_headers, None)?;
        let api_key_id = match find_project_key_id(&list, want_name, want_key_type) {
            Some(id) => id,
            None => {
                let mut create_body = json!({
                    "name": want_name,
                    "usageScene": CODING_PLAN_SCENE,
                });
                if let Some(kt) = want_key_type {
                    create_body["keyType"] = json!(kt);
                }
                let (_, _, created) = biz_call(
                    "POST",
                    &keys_url,
                    Some(auth),
                    None,
                    extra_headers,
                    Some(&create_body),
                )?;
                created
                    .get("apiKey")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| PluginError::internal("创建 GLM 项目 API Key 未返回 apiKey"))?
            }
        };

        let copy_url = format!("{keys_url}/copy/{}", percent_encode(&api_key_id));
        let mut copy_headers = vec![
            header("accept", "application/json"),
            header("authorization", auth),
        ];
        copy_headers.extend(extra_headers.iter().cloned());
        let (copy_status, _, copy_raw) =
            http("GET", &copy_url, copy_headers, None, METADATA_TIMEOUT_MS)?;
        if copy_status == 403 {
            // BigModel 403「请求地址不允许访问」→ 切换 ZCode 4.0 短期 PAT 模式
            return Ok(Err(api_key_id));
        }
        let copy_data = unwrap_biz_envelope(copy_status, &copy_raw)?;
        let secret = copy_data
            .get("secretKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if secret.is_empty() {
            if want_key_type.is_some() {
                return Ok(Ok(api_key_id));
            }
            return Err(PluginError::internal("读取 GLM API Key 缺少 secretKey"));
        }
        Ok(Ok(format!("{api_key_id}.{secret}")))
    }

    fn query_active_plan_name(site: Site, api_key: &str) -> Option<String> {
        let url = format!("{}/api/biz/subscription/list", site.api_origin());
        let (_, _, data) = biz_call("GET", &url, Some(api_key), None, &[], None).ok()?;
        data.as_array()?.iter().find_map(|sub| {
            let valid = sub
                .get("status")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("VALID"));
            valid
                .then(|| sub.get("productName").and_then(Value::as_str))
                .flatten()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
    }

    /// 尝试在团队项目里找到已生效且有席位的 Coding Plan 并签发凭据。
    fn try_team_signin(
        site: Site,
        biz_auth: &str,
        info: &Value,
        account: &str,
        device: &str,
    ) -> Result<Option<Value>, PluginError> {
        let biz_root = site.biz_origin();
        let projects = select_team_projects(info);
        if projects.is_empty() {
            return Ok(None);
        }
        let mut last_reason = String::new();
        for proj in projects {
            let hdrs = team_biz_headers(site, &proj.org_id, &proj.project_id);
            let detail_url =
                format!("{biz_root}/api/biz/team/subscribe/product/querySubscribeDetail");
            let detail = match biz_call("GET", &detail_url, Some(biz_auth), None, &hdrs, None) {
                Ok((_, _, d)) => d,
                Err(e) => {
                    last_reason = e.message;
                    continue;
                }
            };
            let status = detail
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let grant = detail
                .get("memberGrantStatus")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let has_sub = detail.get("hasSubscription") != Some(&Value::Bool(false));
            if !(has_sub
                && status.eq_ignore_ascii_case("EFFECTIVE")
                && grant.eq_ignore_ascii_case("VALID"))
            {
                if last_reason.is_empty()
                    && status.eq_ignore_ascii_case("EFFECTIVE")
                    && grant.eq_ignore_ascii_case("UNASSIGNED")
                {
                    last_reason = "该账号所在团队有 GLM Coding Plan，但尚未分配席位".into();
                } else if last_reason.is_empty() && status.eq_ignore_ascii_case("EXPIRED") {
                    last_reason = "所在团队的 GLM Coding Plan 已过期".into();
                }
                continue;
            }
            let plan_name = detail
                .get("productName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("GLM Coding Team");
            match fetch_or_mint_project_key(
                biz_root,
                &proj.org_id,
                &proj.project_id,
                biz_auth,
                &hdrs,
                "zcode-team-api-key",
                Some(2),
            )? {
                Ok(key) => {
                    return Ok(Some(make_oauth_key_cred(
                        site,
                        &key,
                        account,
                        Some(plan_name),
                        device,
                        true,
                    )));
                }
                Err(api_key_id) => {
                    let _ = mint_project_token(
                        biz_root,
                        &proj.org_id,
                        &proj.project_id,
                        &api_key_id,
                        biz_auth,
                        &hdrs,
                    )?;
                    return Ok(Some(make_oauth_pat_cred(&OAuthPatCredParams {
                        site,
                        biz_root,
                        org: &proj.org_id,
                        project: &proj.project_id,
                        api_key_id: &api_key_id,
                        biz_token: biz_auth,
                        account,
                        plan: Some(plan_name),
                        device,
                        team: true,
                    })));
                }
            }
        }
        if !last_reason.is_empty() {
            return Err(PluginError::new("needs-reauth", last_reason));
        }
        Ok(None)
    }

    pub fn list_providers(_: Value) -> Option<Value> {
        result(current_settings().map(providers_payload))
    }

    pub fn authorize(args: Value) -> Option<Value> {
        result((|| {
            let spec = spec_of(&args)?;
            let method = str_of(&args, "method");
            let (login, on_team) = resolve_oauth_method(spec, method)?;
            let poll_hex = zenpie_plugins_kit::hex_lower(&next_entropy(
                "poll",
                &format!("{}:{}", spec.id, method),
            ));
            let poll_auth = format!("Bearer {poll_hex}");
            let device =
                zenpie_plugins_kit::uuid_v4_from_seed(&next_entropy("device", login.as_str()));
            let (_, resp_headers, data) = biz_call(
                "POST",
                &format!("{ZCODE_ORIGIN}/api/v1/oauth/cli/init"),
                Some(&poll_auth),
                Some(&device),
                &[],
                Some(&json!({ "provider": login.as_str() })),
            )?;
            let flow_id = data
                .get("flow_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| PluginError::internal("ZCode OAuth init 响应缺少 flow_id"))?;
            let raw_url = data
                .get("authorize_url")
                .and_then(Value::as_str)
                .ok_or_else(|| PluginError::internal("ZCode OAuth init 响应缺少 authorize_url"))?;
            let verification_uri = build_authorize_url(raw_url, login)?;
            mix_server_entropy(&resp_headers, flow_id);

            let flow_key = format!("oauth-flow-{flow_id}");
            save_json(
                &flow_key,
                &json!({
                    "poll": poll_auth,
                    "device": device,
                    "login": login.as_str(),
                    "site": login.site().as_str(),
                    "on_team": on_team,
                }),
            )?;
            let interval = data
                .get("poll_interval_sec")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .max(1);
            let expires_at = data.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
            Ok(json!({
                "auth_id": flow_id,
                "verification_uri": verification_uri,
                "interval": interval,
                "expires_at": expires_at,
                "login": login.as_str(),
                "site": login.site().as_str(),
                "instructions": format!(
                    "请在浏览器打开链接登录 {}（{}），完成后宿主会自动拉取凭据。",
                    login.label(),
                    login.login_host()
                ),
            }))
        })())
    }

    pub fn finish(args: Value) -> Option<Value> {
        result((|| {
            let spec = spec_of(&args)?;
            if !spec.supports_oauth() {
                return Err(PluginError::unsupported(
                    "按量付费 provider 不支持 OAuth 登录，请直接使用 API Key",
                ));
            }
            let auth_id = str_of(&args, "auth-id").trim();
            if auth_id.is_empty() {
                return Err(PluginError::invalid_input("缺少 auth-id"));
            }
            let flow_key = format!("oauth-flow-{auth_id}");
            let flow = load_json(&flow_key);
            let poll_auth = flow
                .get("poll")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    PluginError::new(
                        "state-mismatch",
                        "找不到对应的 OAuth 授权流程，请重新发起登录",
                    )
                })?;
            let device = flow
                .get("device")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let login = flow
                .get("login")
                .and_then(Value::as_str)
                .and_then(OAuthLogin::parse)
                .ok_or_else(|| PluginError::new("state-mismatch", "OAuth 流程状态已损坏"))?;
            if login.site() != spec.site {
                return Err(PluginError::new(
                    "state-mismatch",
                    "OAuth 授权流程的站点与目标 provider 不匹配",
                ));
            }
            let on_team = flow
                .get("on_team")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let poll_url = format!(
                "{ZCODE_ORIGIN}/api/v1/oauth/cli/poll/{}",
                percent_encode(auth_id)
            );
            let (_, _, data) =
                biz_call("GET", &poll_url, Some(poll_auth), Some(device), &[], None)?;
            let outcome = match parse_poll_data(login, &data) {
                Ok(o) => o,
                Err(e) => {
                    let _ = host::storage_delete(&flow_key);
                    return Err(e);
                }
            };
            let (oauth_token, account) = match outcome {
                PollOutcome::Pending => {
                    return Err(PluginError::new("refused", "authorization_pending"));
                }
                PollOutcome::Declined => {
                    let _ = host::storage_delete(&flow_key);
                    return Err(PluginError::new(
                        "needs-reauth",
                        format!("{} 登录已被取消或拒绝", login.label()),
                    ));
                }
                PollOutcome::Expired => {
                    let _ = host::storage_delete(&flow_key);
                    return Err(PluginError::new(
                        "auth-expired",
                        "OAuth 登录已过期，请重新发起",
                    ));
                }
                PollOutcome::Ready {
                    oauth_token,
                    account,
                } => (oauth_token, account),
            };

            let site = login.site();
            let biz_root = site.biz_origin();
            // Z.ai 需先把 OAuth access_token 换成业务令牌；BigModel 直接使用令牌
            let biz_auth = match site {
                Site::BigModel => oauth_token,
                Site::Zai => {
                    let (_, _, login_data) = biz_call(
                        "POST",
                        &format!("{biz_root}/api/auth/z/login"),
                        None,
                        None,
                        &[],
                        Some(&json!({ "token": oauth_token })),
                    )?;
                    let biz_tok = login_data
                        .get("access_token")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            PluginError::internal("Z.ai 业务令牌交换响应缺少 access_token")
                        })?;
                    format!("Bearer {biz_tok}")
                }
            };

            let (_, _, info) = biz_call(
                "GET",
                &format!("{biz_root}/api/biz/customer/getCustomerInfo"),
                Some(&biz_auth),
                None,
                &[],
                None,
            )?;

            if on_team {
                let team_cred = try_team_signin(site, &biz_auth, &info, &account, device)?
                    .ok_or_else(|| {
                        PluginError::new(
                            "needs-reauth",
                            format!(
                                "该 {} 账号没有可用的团队 GLM Coding Plan 席位",
                                site.label()
                            ),
                        )
                    })?;
                let _ = host::storage_delete(&flow_key);
                return Ok(team_cred);
            }

            // 优先个人默认项目；个人无 Coding Plan 时尝试团队席位回退
            let mut personal_cred: Option<Value> = None;
            let mut personal_has_plan = false;
            if let Some(proj) = select_personal_project(&info) {
                match fetch_or_mint_project_key(
                    biz_root,
                    &proj.org_id,
                    &proj.project_id,
                    &biz_auth,
                    &[],
                    "zcode-api-key",
                    None,
                )? {
                    Ok(api_key) => {
                        let plan_name = query_active_plan_name(site, &api_key);
                        personal_has_plan = plan_name.is_some();
                        personal_cred = Some(make_oauth_key_cred(
                            site,
                            &api_key,
                            &account,
                            plan_name.as_deref(),
                            device,
                            false,
                        ));
                    }
                    Err(api_key_id) => {
                        let pat = mint_project_token(
                            biz_root,
                            &proj.org_id,
                            &proj.project_id,
                            &api_key_id,
                            &biz_auth,
                            &[],
                        )?;
                        let plan_name = query_active_plan_name(site, &pat);
                        personal_has_plan = plan_name.is_some();
                        personal_cred = Some(make_oauth_pat_cred(&OAuthPatCredParams {
                            site,
                            biz_root,
                            org: &proj.org_id,
                            project: &proj.project_id,
                            api_key_id: &api_key_id,
                            biz_token: &biz_auth,
                            account: &account,
                            plan: plan_name.as_deref(),
                            device,
                            team: false,
                        }));
                    }
                }
            }

            let final_cred = if personal_has_plan {
                personal_cred.expect("personal_cred present")
            } else if let Ok(Some(team_cred)) =
                try_team_signin(site, &biz_auth, &info, &account, device)
            {
                team_cred
            } else if let Some(cred) = personal_cred {
                cred
            } else {
                let _ = host::storage_delete(&flow_key);
                return Err(PluginError::new(
                    "needs-reauth",
                    format!("该 {} 账号下没有可用于签发 API Key 的项目", site.label()),
                ));
            };

            let _ = host::storage_delete(&flow_key);
            Ok(final_cred)
        })())
    }

    /// 解析本次可用的实际 Key，并在 PAT 签发失败时统一向 KeyPool 回报健康状态。
    fn resolve_key_or_report(
        pool: &str,
        key_id: &str,
        cred: &StoredCredential,
        force_refresh: bool,
    ) -> Result<String, PluginError> {
        resolve_active_key(pool, key_id, cred, force_refresh).inspect_err(|e| {
            if e.code == "unauthorized" || e.code == "needs-reauth" {
                host::keypool_report(pool, key_id, "unauthorized", None);
            } else {
                report_send_failure(pool, key_id, e);
            }
        })
    }

    pub fn refresh(args: Value) -> Option<Value> {
        result((|| {
            let spec = spec_of(&args)?;
            let pool = pool_of(spec, &args);
            let (key_id, cred) = acquire_cred(spec, &pool)?;
            match &cred {
                StoredCredential::OAuthPat { .. } => {
                    let _ = resolve_key_or_report(&pool, &key_id, &cred, true)?;
                    host::keypool_report(&pool, &key_id, "ok", None);
                    Ok(json!({ "refreshed": true, "mode": "oauth_pat" }))
                }
                StoredCredential::OAuthKey { .. } => {
                    host::keypool_report(&pool, &key_id, "ok", None);
                    Ok(json!({ "refreshed": false, "mode": "oauth_key" }))
                }
                StoredCredential::ApiKey(_) => {
                    host::keypool_report(&pool, &key_id, "ok", None);
                    Ok(json!({ "refreshed": false, "mode": "api_key" }))
                }
            }
        })())
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let spec = spec_of(&args)?;
            let pool = pool_of(spec, &args);
            let (key_id, cred) = acquire_cred(spec, &pool)?;
            let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
            let url = format!("{}/models", spec.openai_base());

            let mut force_refresh = false;
            loop {
                let active_key = resolve_key_or_report(&pool, &key_id, &cred, force_refresh)?;
                let headers = vec![
                    header("accept", "application/json"),
                    header("authorization", &format!("Bearer {active_key}")),
                ];
                let (status, resp_headers, body) =
                    match http("GET", &url, headers, None, METADATA_TIMEOUT_MS) {
                        Ok(r) => r,
                        Err(e) => {
                            report_send_failure(&pool, &key_id, &e);
                            return Err(e);
                        }
                    };
                if matches!(status, 404 | 405) {
                    host::keypool_report(&pool, &key_id, "ok", None);
                    return Ok(Value::Array(curated_models(spec)));
                }
                if (200..300).contains(&status)
                    && let Some(env) = parse_zhipu_envelope(&body)
                {
                    let mapped_status = zhipu_code_status(env.code);
                    if is_pat && mapped_status == 401 && !force_refresh {
                        force_refresh = true;
                        continue;
                    }
                    let (outcome, retry) = key_outcome(mapped_status, Some(env.code), None);
                    host::keypool_report(&pool, &key_id, outcome, retry);
                    return Err(match outcome {
                        "unauthorized" => PluginError::new("unauthorized", env.msg),
                        "rate-limited" => PluginError::quota_exhausted(env.msg, retry),
                        _ => PluginError::internal(env.msg),
                    });
                }
                if is_pat && status == 401 && !force_refresh {
                    force_refresh = true;
                    continue;
                }
                let biz_code = if status >= 400 {
                    extract_error_code(&body)
                } else {
                    None
                };
                let (outcome, retry) = key_outcome(status, biz_code, retry_after_ms(&resp_headers));
                host::keypool_report(&pool, &key_id, outcome, retry);
                if status >= 400 {
                    let message = format!("获取 GLM 模型列表失败：上游返回 {status}");
                    return Err(match outcome {
                        "unauthorized" => PluginError::new("unauthorized", message),
                        "rate-limited" => PluginError::quota_exhausted(message, retry),
                        _ => PluginError::internal(message),
                    });
                }
                let parsed: Value = serde_json::from_slice(&body)
                    .map_err(|_| PluginError::internal("GLM 模型列表不是合法 JSON"))?;
                let merged = merge_upstream_models(spec, &parsed);
                return if merged.is_empty() {
                    Ok(Value::Array(curated_models(spec)))
                } else {
                    Ok(Value::Array(merged))
                };
            }
        })())
    }

    /// 检查 `/v1/responses` 的非流式 JSON `200` 响应体是否包裹了智谱业务拒绝信封。
    /// 若响应体超过 64 KiB 则视为真实正常回复，拼接回句柄原样透传（不截断）。
    fn inspect_responses_200(mut resp: Value) -> Result<(Value, u16, Option<i64>), PluginError> {
        let Some(handle) = resp.get("body").and_then(Value::as_u64) else {
            return Ok((resp, 200, None));
        };
        let handle = handle as u32;
        let mut bytes = Vec::new();
        let mut buf = [0u8; CHUNK];
        let mut exceeded = false;
        while let Some(n) = host::body_read_chunk(handle, &mut buf)? {
            bytes.extend_from_slice(&buf[..n]);
            if bytes.len() > ENVELOPE_INSPECT_CAP {
                exceeded = true;
                break;
            }
        }
        if exceeded {
            let (read_h, write_h) = host::body_new_pipe();
            let _ = host::body_write_chunk(write_h, &bytes);
            while let Some(n) = host::body_read_chunk(handle, &mut buf)? {
                if host::body_write_chunk(write_h, &buf[..n]).is_err() {
                    break;
                }
            }
            host::body_drop(handle);
            host::body_finish(write_h, None);
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("body".into(), json!(read_h));
            }
            return Ok((resp, 200, None));
        }
        host::body_drop(handle);
        if let Some(env) = parse_zhipu_envelope(&bytes) {
            let mapped = zhipu_code_status(env.code);
            let normalized = zhipu_error_body(&env);
            let rebuilt = host::body_from_bytes(&normalized);
            if let Some(obj) = resp.as_object_mut() {
                obj.insert("status".into(), json!(mapped));
                obj.insert("body".into(), json!(rebuilt));
            }
            return Ok((resp, mapped, Some(env.code)));
        }
        let rebuilt = host::body_from_bytes(&bytes);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("body".into(), json!(rebuilt));
        }
        Ok((resp, 200, None))
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let spec = spec_of(&args)?;
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !is_allowed_inference_method(method) {
                return Err(PluginError::invalid_input(format!(
                    "provider-glm 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let url = upstream_url(spec, gateway_path).ok_or_else(|| {
                if gateway_path == RESPONSES_PATH && spec.plan == PlanKind::Payg {
                    PluginError::invalid_input(format!(
                        "`{}`（按量付费）不支持 {RESPONSES_PATH}，请改用 {CHAT_PATH} / {MESSAGES_PATH} 或切换到 Coding Plan",
                        spec.id
                    ))
                } else {
                    PluginError::invalid_input(format!(
                        "provider-glm 不支持推理路径 `{gateway_path}`"
                    ))
                }
            })?;
            let pool = pool_of(spec, &args);
            let (key_id, cred) = acquire_cred(spec, &pool)?;
            let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
            let timeout = req
                .get("timeout-ms")
                .and_then(Value::as_u64)
                .unwrap_or(CALL_TIMEOUT_MS);

            // PAT 模式可能因短期令牌过期触发一次 401 自动刷新重试，需要保留请求体；
            // 普通 API Key / 持久化 OAuth Key 走零拷贝句柄直通（字节不进 Wasm 内存）。
            let buffered_req = if is_pat {
                match req.get("body").and_then(Value::as_u64) {
                    Some(h) => Some(host::body_read_all(h as u32)?),
                    None => Some(Vec::new()),
                }
            } else {
                None
            };

            let mut force_refresh = false;
            loop {
                let active_key = resolve_key_or_report(&pool, &key_id, &cred, force_refresh)?;
                let body_val = match &buffered_req {
                    Some(bytes) => json!(host::body_from_bytes(bytes)),
                    None => req.get("body").cloned().unwrap_or(Value::Null),
                };
                let resp = match host::http_send(&json!({
                    "method": "POST",
                    "url": url,
                    "headers": auth_headers(&req["headers"], &active_key, gateway_path),
                    "body": body_val,
                    "timeout-ms": timeout,
                })) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
                let raw_status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
                let (resp, status, biz_code) = if gateway_path == RESPONSES_PATH
                    && raw_status == 200
                    && should_inspect_responses_200(&resp["headers"])
                {
                    inspect_responses_200(resp)?
                } else {
                    (resp, raw_status, None)
                };
                if is_pat && status == 401 && !force_refresh {
                    if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                        host::body_drop(h as u32);
                    }
                    force_refresh = true;
                    continue;
                }
                let (outcome, retry) =
                    key_outcome(status, biz_code, retry_after_ms(&resp["headers"]));
                host::keypool_report(&pool, &key_id, outcome, retry);
                return Ok(resp);
            }
        })())
    }

    pub fn quota(args: Value) -> Option<Value> {
        result((|| {
            let spec = spec_of(&args)?;
            let pool = pool_of(spec, &args);
            let (key_id, cred) =
                acquire_cred(spec, &pool).map_err(|e| unconfigured_pool_err(spec, &pool, e))?;
            let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
            let origin = spec.site.api_origin();

            let mut force_refresh = false;
            loop {
                let active_key = resolve_key_or_report(&pool, &key_id, &cred, force_refresh)?;

                if spec.plan == PlanKind::Payg {
                    let url = format!("{origin}/api/biz/account/query-customer-account-report");
                    let (status, resp_headers, raw) = match http(
                        "GET",
                        &url,
                        vec![
                            header("accept", "application/json"),
                            header("authorization", &format!("Bearer {active_key}")),
                        ],
                        None,
                        METADATA_TIMEOUT_MS,
                    ) {
                        Ok(r) => r,
                        Err(e) => {
                            report_send_failure(&pool, &key_id, &e);
                            return Err(e);
                        }
                    };
                    let data = match unwrap_biz_envelope(status, &raw) {
                        Ok(d) => {
                            host::keypool_report(&pool, &key_id, "ok", None);
                            d
                        }
                        Err(e) => {
                            let biz_code = extract_error_code(&raw);
                            let mapped = biz_code.map(zhipu_code_status).unwrap_or(status);
                            if is_pat && mapped == 401 && !force_refresh {
                                force_refresh = true;
                                continue;
                            }
                            let (outcome, retry) =
                                key_outcome(mapped, biz_code, retry_after_ms(&resp_headers));
                            host::keypool_report(&pool, &key_id, outcome, retry);
                            return Err(e);
                        }
                    };
                    return payg_balance_view(spec, &data);
                }

                // Coding Plan：查 /api/monitor/usage/quota/limit + 可选 /api/biz/subscription/list
                let limit_url = format!("{origin}/api/monitor/usage/quota/limit");
                let (status, resp_headers, raw) = match http(
                    "GET",
                    &limit_url,
                    vec![
                        header("accept", "application/json"),
                        header("authorization", &active_key),
                    ],
                    None,
                    METADATA_TIMEOUT_MS,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
                let limit_data = match unwrap_biz_envelope(status, &raw) {
                    Ok(d) => {
                        host::keypool_report(&pool, &key_id, "ok", None);
                        d
                    }
                    Err(e) => {
                        let biz_code = extract_error_code(&raw);
                        let mapped = biz_code.map(zhipu_code_status).unwrap_or(status);
                        if is_pat && mapped == 401 && !force_refresh {
                            force_refresh = true;
                            continue;
                        }
                        let (outcome, retry) =
                            key_outcome(mapped, biz_code, retry_after_ms(&resp_headers));
                        host::keypool_report(&pool, &key_id, outcome, retry);
                        return Err(e);
                    }
                };
                let subs_data = http(
                    "GET",
                    &format!("{origin}/api/biz/subscription/list"),
                    vec![
                        header("accept", "application/json"),
                        header("authorization", &active_key),
                    ],
                    None,
                    METADATA_TIMEOUT_MS,
                )
                .ok()
                .and_then(|(s, _, b)| unwrap_biz_envelope(s, &b).ok());

                return Ok(coding_quota_view(spec, &limit_data, subs_data.as_ref()));
            }
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return result(Err(PluginError::unsupported(
                "provider-glm 通过模块设置（region / default_plan）、KeyPool 与 OAuth 接口管理",
            )));
        }
        let cfg = match current_settings() {
            Ok(c) => c,
            Err(e) => return result(Err(e)),
        };
        let active = visible_providers(cfg);
        let target_id = call
            .get("provider_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| active.first().map(|p| p.id))
            .unwrap_or(BIGMODEL_CODING.id);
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
use wasm::{
    authorize, call, finish, list_providers, models, quota, refresh, ui_describe, ui_invoke_action,
};

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    None
}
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
    fn sha256_matches_nist_vectors_and_uuid_shape() {
        assert_eq!(
            zenpie_plugins_kit::sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            zenpie_plugins_kit::sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let id = zenpie_plugins_kit::uuid_v4_from_seed(b"glm-device-1");
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn region_settings_control_visible_providers_and_aliases() {
        let both = PluginSettings::parse(&json!({})).expect("default");
        assert_eq!(both.region, RegionSelection::Both);
        assert_eq!(visible_providers(both).len(), 4);
        assert_eq!(resolve_provider("glm", both), Some(&BIGMODEL_CODING));

        let cn =
            PluginSettings::parse(&json!({"region": "cn", "default_plan": "payg"})).expect("cn");
        assert_eq!(
            visible_providers(cn)
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            ["glm-bigmodel-coding", "glm-bigmodel"]
        );
        assert_eq!(resolve_provider("glm", cn), Some(&BIGMODEL_PAYG));
        assert_eq!(resolve_provider("glm-coding", cn), Some(&BIGMODEL_CODING));
        assert_eq!(resolve_provider("glm-zai-coding", cn), None);

        let global = PluginSettings::parse(&json!({"region": "global"})).expect("global");
        assert_eq!(
            visible_providers(global)
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            ["glm-zai-coding", "glm-zai"]
        );
        assert_eq!(resolve_provider("glm", global), Some(&ZAI_CODING));
        assert_eq!(resolve_provider("glm-payg", global), Some(&ZAI_PAYG));
        assert_eq!(resolve_provider("glm-bigmodel-coding", global), None);

        assert!(PluginSettings::parse(&json!({"region": "mars"})).is_err());
        assert!(PluginSettings::parse(&json!({"default_plan": "free"})).is_err());
        assert!(PluginSettings::parse(&json!({"region": 123})).is_err());
        assert!(PluginSettings::parse(&json!({"default_plan": true})).is_err());
        assert_eq!(
            PluginSettings::parse(&json!({"region": null, "default_plan": null})).expect("nulls"),
            PluginSettings::default()
        );
    }

    #[test]
    fn protocols_advertise_openai_responses_only_on_coding_plan() {
        let cfg = PluginSettings::default();
        let payload = providers_payload(cfg);
        let items = payload.as_array().expect("providers array");
        assert_eq!(items.len(), 4);
        assert_eq!(
            items[0]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        assert_eq!(items[1]["protocols"], json!(["openai", "anthropic"]));
        assert_eq!(
            items[2]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        assert_eq!(items[3]["protocols"], json!(["openai", "anthropic"]));

        // 逻辑别名解析后的规格同样按套餐区分协议声明
        assert_eq!(
            resolve_provider("glm-coding", cfg).unwrap().protocols(),
            ["openai", "openai_responses", "anthropic"]
        );
        assert_eq!(
            resolve_provider("glm-payg", cfg).unwrap().protocols(),
            ["openai", "anthropic"]
        );

        // catalog 条目：Coding Plan 含 responses 与 openai_responses；PAYG 均不含
        let coding_models = curated_models(&BIGMODEL_CODING);
        assert!(!coding_models.is_empty());
        for m in &coding_models {
            assert_eq!(
                m["supported_apis"],
                json!(["chat.completions", "responses", "messages"])
            );
            assert_eq!(
                m["protocols"],
                json!(["openai", "openai_responses", "anthropic"])
            );
        }
        let merged_coding =
            merge_upstream_models(&ZAI_CODING, &json!({"data": [{"id": "glm-5.3"}]}));
        assert_eq!(
            merged_coding[0]["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );

        let payg_models = curated_models(&BIGMODEL_PAYG);
        assert!(!payg_models.is_empty());
        for m in &payg_models {
            assert_eq!(m["supported_apis"], json!(["chat.completions", "messages"]));
            assert_eq!(m["protocols"], json!(["openai", "anthropic"]));
        }
        let merged_payg = merge_upstream_models(&ZAI_PAYG, &json!({"data": [{"id": "glm-4.7"}]}));
        assert_eq!(merged_payg[0]["protocols"], json!(["openai", "anthropic"]));
    }

    #[test]
    fn upstream_urls_separate_coding_plan_and_payg_across_regions() {
        assert_eq!(
            upstream_url(&BIGMODEL_CODING, CHAT_PATH).as_deref(),
            Some("https://open.bigmodel.cn/api/coding/paas/v4/chat/completions")
        );
        assert_eq!(
            upstream_url(&BIGMODEL_CODING, RESPONSES_PATH).as_deref(),
            Some("https://open.bigmodel.cn/api/v1/responses")
        );
        assert_eq!(
            upstream_url(&BIGMODEL_CODING, MESSAGES_PATH).as_deref(),
            Some("https://open.bigmodel.cn/api/anthropic/v1/messages")
        );
        assert_eq!(
            upstream_url(&BIGMODEL_PAYG, CHAT_PATH).as_deref(),
            Some("https://open.bigmodel.cn/api/paas/v4/chat/completions")
        );
        assert_eq!(upstream_url(&BIGMODEL_PAYG, RESPONSES_PATH), None);
        assert_eq!(
            upstream_url(&ZAI_CODING, CHAT_PATH).as_deref(),
            Some("https://api.z.ai/api/coding/paas/v4/chat/completions")
        );
        assert_eq!(
            upstream_url(&ZAI_CODING, RESPONSES_PATH).as_deref(),
            Some("https://api.z.ai/api/v1/responses")
        );
        assert_eq!(
            upstream_url(&ZAI_CODING, MESSAGES_PATH).as_deref(),
            Some("https://api.z.ai/api/anthropic/v1/messages")
        );
        assert_eq!(
            upstream_url(&ZAI_PAYG, CHAT_PATH).as_deref(),
            Some("https://api.z.ai/api/paas/v4/chat/completions")
        );
        assert_eq!(upstream_url(&ZAI_PAYG, RESPONSES_PATH), None);

        for bad in [
            "/v1/models",
            "/v1/chat/completions?foo=1",
            "/v1/messages#frag",
            "https://evil.example/v1/messages",
        ] {
            assert_eq!(upstream_url(&BIGMODEL_CODING, bad), None, "{bad}");
        }
    }

    #[test]
    fn auth_headers_strip_client_credentials_and_preserve_native_agent_ua() {
        let client = json!([
            header("Authorization", "Bearer zpk_gateway_key"),
            header("x-api-key", "zpk_gateway_key"),
            header("x-goog-api-key", "zpk_gateway_key"),
            header("User-Agent", "claude-cli/1.0.50 (external, cli)"),
            header("anthropic-beta", "prompt-caching"),
            header("x-session-id", "sess-123"),
            header("content-type", "application/json"),
            header("Host", "open.bigmodel.cn"),
            header("content-length", "42"),
            header("cookie", "sid=1"),
        ]);

        let chat = Value::Array(auth_headers(&client, "id.secret", CHAT_PATH));
        assert_eq!(
            header_value(&chat, "authorization").as_deref(),
            Some("Bearer id.secret")
        );
        assert!(header_value(&chat, "x-api-key").is_none());
        assert_eq!(
            header_value(&chat, "user-agent").as_deref(),
            Some("claude-cli/1.0.50 (external, cli)")
        );
        assert_eq!(
            header_value(&chat, "x-session-id").as_deref(),
            Some("sess-123")
        );
        for gone in ["x-goog-api-key", "host", "content-length", "cookie"] {
            assert!(header_value(&chat, gone).is_none(), "{gone}");
        }

        let msgs = Value::Array(auth_headers(&client, "id.secret", MESSAGES_PATH));
        assert_eq!(
            header_value(&msgs, "x-api-key").as_deref(),
            Some("id.secret")
        );
        assert_eq!(
            header_value(&msgs, "authorization").as_deref(),
            Some("Bearer id.secret")
        );
        assert_eq!(
            header_value(&msgs, "anthropic-version").as_deref(),
            Some(ANTHROPIC_VERSION)
        );
        assert_eq!(
            header_value(&msgs, "user-agent").as_deref(),
            Some("claude-cli/1.0.50 (external, cli)")
        );

        // 客户端未带 User-Agent 时绝不私自注入
        let bare = Value::Array(auth_headers(
            &json!([header("content-type", "application/json")]),
            "id.secret",
            CHAT_PATH,
        ));
        assert!(header_value(&bare, "user-agent").is_none());
    }

    #[test]
    fn zhipu_envelope_maps_codes_to_real_http_statuses_and_key_outcomes() {
        let auth_fail = parse_zhipu_envelope(
            r#"{"code":1000,"msg":"身份验证失败。","success":false}"#.as_bytes(),
        )
        .expect("envelope");
        assert_eq!(auth_fail.code, 1000);
        assert_eq!(zhipu_code_status(auth_fail.code), 401);
        assert_eq!(key_outcome(401, Some(1000), None), ("unauthorized", None));

        let no_bal = parse_zhipu_envelope(
            r#"{"code":"1113","msg":"余额不足或无可用资源包","success":false}"#.as_bytes(),
        )
        .expect("1113");
        assert_eq!(zhipu_code_status(no_bal.code), 429);
        assert_eq!(key_outcome(429, Some(1113), None), ("rate-limited", None));
        assert_eq!(
            key_outcome(429, Some(1302), None),
            ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
        );
        assert_eq!(zhipu_code_status(1220), 403);
        assert_eq!(zhipu_code_status(1214), 400);
        assert_eq!(zhipu_code_status(500), 502);

        // 正常响应不是拒绝信封
        assert!(parse_zhipu_envelope(br#"{"id":"resp_1","output":[]}"#).is_none());
        assert!(parse_zhipu_envelope(br#"{"code":200,"success":true,"data":{}}"#).is_none());
    }

    #[test]
    fn oauth_url_rewriting_poll_parsing_and_project_selection_match_zcode() {
        assert_eq!(
            resolve_oauth_method(&BIGMODEL_CODING, "").expect("default"),
            (OAuthLogin::BigModel, false)
        );
        assert_eq!(
            resolve_oauth_method(&BIGMODEL_CODING, "zai_cn").expect("zai_cn"),
            (OAuthLogin::ZaiCn, false)
        );
        assert_eq!(
            resolve_oauth_method(&BIGMODEL_CODING, "zai_cn_team").expect("zai_cn_team"),
            (OAuthLogin::ZaiCn, true)
        );
        assert_eq!(
            resolve_oauth_method(&ZAI_CODING, "team").expect("zai team"),
            (OAuthLogin::Zai, true)
        );
        assert_eq!(
            resolve_oauth_method(&BIGMODEL_PAYG, "")
                .expect_err("payg")
                .code,
            "unsupported"
        );

        let bm_url = build_authorize_url(
            "https://bigmodel.cn/login?client_id=c1&redirect=https%3A%2F%2Fold.example",
            OAuthLogin::BigModel,
        )
        .expect("bm");
        assert!(bm_url.contains("client_id=c1"));
        assert!(bm_url.contains("redirect=https%3A%2F%2Fzcode.z.ai%2Fapp%2Foauth%2Flogin"));
        assert!(!bm_url.contains("old.example"));

        let cn_url = build_authorize_url(
            "https://zchat.z.ai/api/oauth/authorize?client_id=cn&redirect_uri=old",
            OAuthLogin::ZaiCn,
        )
        .expect("cn");
        assert!(cn_url.contains("redirect_uri="));
        assert!(cn_url.contains("provider%3Dzai_cn"));
        assert!(build_authorize_url("http://insecure.example", OAuthLogin::Zai).is_err());

        // ready 但缺 OAuth access token 必须显式报错（对应 zcode/oauth.test.mjs）
        assert_eq!(
            parse_poll_data(OAuthLogin::Zai, &json!({"status": "pending"})).expect("pending"),
            PollOutcome::Pending
        );
        assert!(
            parse_poll_data(
                OAuthLogin::Zai,
                &json!({"status": "ready", "token": "jwt.only", "user": {"email": "a@b.c"}})
            )
            .is_err()
        );
        assert_eq!(
            parse_poll_data(
                OAuthLogin::Zai,
                &json!({"status": "ready", "zai": {"access_token": "za-tok"}, "user": {"email": "a@b.c"}})
            )
            .expect("ready"),
            PollOutcome::Ready {
                oauth_token: "za-tok".into(),
                account: "a@b.c".into(),
            }
        );

        let info = json!({
            "organizations": [
                {"organizationId": "o1", "organizationName": "其它", "projects": [{"projectId": "p1", "projectName": "P1", "projectType": 1}]},
                {"organizationId": "o2", "organizationName": "默认机构", "projects": [
                    {"projectId": "p2a", "projectName": "自定义", "projectType": 1},
                    {"projectId": "p2b", "projectName": "默认项目", "projectType": 1},
                    {"projectId": "pt1", "projectName": "Team", "projectType": 2}
                ]}
            ]
        });
        assert_eq!(
            select_personal_project(&info),
            Some(ProjectRef {
                org_id: "o2".into(),
                project_id: "p2b".into()
            })
        );
        assert_eq!(
            select_team_projects(&info),
            vec![ProjectRef {
                org_id: "o2".into(),
                project_id: "pt1".into()
            }]
        );
    }

    #[test]
    fn stored_credentials_parse_api_key_oauth_and_pat_with_site_isolation() {
        assert_eq!(
            parse_stored_credential(&BIGMODEL_CODING, "  abc.secret  ").expect("api"),
            StoredCredential::ApiKey("abc.secret".into())
        );
        assert!(parse_stored_credential(&BIGMODEL_CODING, "bad key").is_err());

        let oauth_json = make_oauth_key_cred(
            Site::BigModel,
            "k1.s1",
            "user@cn",
            Some("GLM Coding Pro"),
            "dev-1",
            false,
        )
        .to_string();
        assert_eq!(
            parse_stored_credential(&BIGMODEL_CODING, &oauth_json).expect("oauth"),
            StoredCredential::OAuthKey {
                api_key: "k1.s1".into(),
                site: Site::BigModel,
            }
        );
        // 跨站点串用 OAuth 凭据必须被拒绝
        assert!(parse_stored_credential(&ZAI_CODING, &oauth_json).is_err());

        let pat_json = make_oauth_pat_cred(&OAuthPatCredParams {
            site: Site::BigModel,
            biz_root: "https://bigmodel.cn",
            org: "org1",
            project: "proj1",
            api_key_id: "key1",
            biz_token: "Bearer biz-jwt",
            account: "user@cn",
            plan: Some("GLM Coding Pro"),
            device: "dev-1",
            team: false,
        })
        .to_string();
        assert_eq!(
            parse_stored_credential(&BIGMODEL_CODING, &pat_json).expect("pat"),
            StoredCredential::OAuthPat {
                site: Site::BigModel,
                biz_root: "https://bigmodel.cn".into(),
                org: "org1".into(),
                project: "proj1".into(),
                api_key_id: "key1".into(),
                biz_token: "biz-jwt".into(),
                team: false,
            }
        );
    }

    #[test]
    fn quota_and_balance_views_normalize_coding_and_payg_responses() {
        assert_eq!(
            parse_beijing_timestamp("2026-10-18 12:00:00").as_deref(),
            Some("2026-10-18T04:00:00Z")
        );
        // 订阅 valid 字段三种形态：ASCII 日期时间区间、纯日期区间、含中文多字节分隔符（绝不 panic）
        assert_eq!(
            find_last_beijing_timestamp("2026-09-18 12:00:00-2026-10-18 12:00:00").as_deref(),
            Some("2026-10-18T04:00:00Z")
        );
        assert_eq!(
            find_last_beijing_timestamp("2026-09-18-2026-10-18").as_deref(),
            Some("2026-10-17T16:00:00Z")
        );
        assert_eq!(
            find_last_beijing_timestamp("2026-09-18 至 2026-10-18").as_deref(),
            Some("2026-10-17T16:00:00Z")
        );
        assert_eq!(
            find_last_beijing_timestamp("非日期中文字符串长度超过十九字节测试"),
            None
        );
        let limit = json!({
            "level": "pro",
            "limits": [
                {"type": "TIME_LIMIT", "unit": 5, "number": 1, "usage": 1000, "currentValue": 50, "percentage": 5},
                {"type": "CREDIT_LIMIT", "unit": 1, "number": 30, "usage": 100, "remaining": 80, "percentage": 20},
                {"type": "CREDIT_LIMIT", "unit": 3, "number": 5, "usage": 2000, "remaining": 1500, "percentage": 25, "nextResetTime": 1_760_000_000_000i64},
                {"type": "CREDIT_LIMIT", "unit": 6, "number": 1, "usage": 10000, "remaining": 9000, "percentage": 10}
            ]
        });
        let subs = json!([
            {"status": "VALID", "productName": "GLM Coding Pro", "autoRenew": 1, "nextRenewTime": "2026-10-18 12:00:00"}
        ]);
        let view = coding_quota_view(&ZAI_CODING, &limit, Some(&subs));
        assert_eq!(view["tier"], "GLM Coding Pro");
        assert_eq!(view["healthy"], true);
        assert_eq!(view["warning"], Value::Null);
        assert_eq!(view["expires_at"], "2026-10-18T04:00:00Z");
        assert_eq!(view["renew"], "auto");
        let wins = view["windows"].as_array().expect("windows");
        assert_eq!(wins.len(), 4);
        assert_eq!(wins[0]["name"], "30 分钟");
        assert_eq!(wins[1]["name"], "5 小时");
        assert_eq!(wins[1]["display"], "500 / 2000");
        assert_eq!(wins[2]["name"], "7 天");
        assert_eq!(wins[3]["name"], "MCP · 本月");
        assert_eq!(wins[3]["aside"], true);

        // 非自动续费 valid 中文日期范围解析 + 主窗口耗尽置 healthy=false 并附带 warning（aside 窗口满不误报）
        let exhausted = coding_quota_view(
            &BIGMODEL_CODING,
            &json!({
                "level": "max",
                "limits": [
                    {"type": "CREDIT_LIMIT", "unit": 3, "number": 5, "usage": 100, "remaining": 0, "percentage": 100}
                ]
            }),
            Some(&json!([
                {"status": "VALID", "productName": "GLM Coding Max", "autoRenew": 0, "valid": "2026-09-18 至 2026-10-18"}
            ])),
        );
        assert_eq!(exhausted["healthy"], false);
        assert!(exhausted["warning"].as_str().is_some());
        assert_eq!(exhausted["expires_at"], "2026-10-17T16:00:00Z");
        assert_eq!(exhausted["renew"], "off");

        let aside_full = coding_quota_view(
            &BIGMODEL_CODING,
            &json!({
                "level": "pro",
                "limits": [
                    {"type": "TIME_LIMIT", "unit": 5, "number": 1, "usage": 100, "currentValue": 100, "percentage": 100},
                    {"type": "CREDIT_LIMIT", "unit": 3, "number": 5, "usage": 100, "remaining": 50, "percentage": 50}
                ]
            }),
            None,
        );
        assert_eq!(aside_full["healthy"], true);
        assert_eq!(aside_full["warning"], Value::Null);

        let report = json!({
            "balance": 15.5,
            "availableBalance": 12.5,
            "frozenBalance": 3.0,
            "totalSpendAmount": 4.5
        });
        let cn_bal = payg_balance_view(&BIGMODEL_PAYG, &report).expect("cn");
        assert_eq!(cn_bal["currency"], "CNY");
        assert_eq!(cn_bal["balance"], 12.5);
        assert_eq!(cn_bal["total_balance"], 15.5);
        assert_eq!(cn_bal["healthy"], true);
        assert_eq!(cn_bal["display"], "¥12.50");
        let zai_bal = payg_balance_view(&ZAI_PAYG, &report).expect("zai");
        assert_eq!(zai_bal["currency"], "USD");
        assert_eq!(zai_bal["balance"], 12.5);
        assert_eq!(zai_bal["display"], "$12.50");
        let arrears =
            payg_balance_view(&BIGMODEL_PAYG, &json!({"availableBalance": -2.5})).expect("arrears");
        assert_eq!(arrears["healthy"], false);
        assert_eq!(arrears["display"], "-¥2.50");
        assert!(arrears["warning"].as_str().is_some());
        assert!(payg_balance_view(&BIGMODEL_PAYG, &json!({"cash": 1})).is_err());
    }

    #[test]
    fn describe_renders_valid_form_settings_for_each_region() {
        for raw in [
            json!({}),
            json!({"region": "cn"}),
            json!({"region": "global"}),
        ] {
            let page = describe(&raw);
            let layout: PageLayout =
                serde_json::from_value(page["layout"].clone()).expect("layout");
            validate_layout(&layout).expect("layout valid");
            let nodes: Vec<DeclNode> =
                serde_json::from_value(page["nodes"].clone()).expect("nodes");
            assert!(nodes.iter().map(DeclNode::node_count).sum::<usize>() <= MAX_NODES);
            for node in &nodes {
                validate_tree(node).expect("tree valid");
            }
        }
        let cn_text = describe(&json!({"region": "cn"})).to_string();
        assert!(cn_text.contains("open.bigmodel.cn"));
        assert!(!cn_text.contains("glm-zai-coding"));
        let global_text = describe(&json!({"region": "global"})).to_string();
        assert!(global_text.contains("api.z.ai"));
        assert!(!global_text.contains("glm-bigmodel-coding"));
    }

    #[test]
    fn passthrough_paths_and_upstream_models_preserve_metadata() {
        assert_eq!(
            upstream_url(&BIGMODEL_PAYG, EMBEDDINGS_PATH).as_deref(),
            Some("https://open.bigmodel.cn/api/paas/v4/embeddings")
        );
        assert_eq!(
            upstream_url(&BIGMODEL_PAYG, RERANK_PATH).as_deref(),
            Some("https://open.bigmodel.cn/api/paas/v4/rerank")
        );
        assert_eq!(
            upstream_url(&BIGMODEL_PAYG, SYSTEMONE_PATH).as_deref(),
            Some("https://open.bigmodel.cn/api/paas/v4/systemone")
        );
        assert_eq!(
            upstream_url(&ZAI_CODING, EMBEDDINGS_PATH).as_deref(),
            Some("https://api.z.ai/api/coding/paas/v4/embeddings")
        );
        assert_eq!(
            upstream_url(&ZAI_CODING, RERANK_PATH).as_deref(),
            Some("https://api.z.ai/api/coding/paas/v4/rerank")
        );
        assert_eq!(
            upstream_url(&ZAI_CODING, SYSTEMONE_PATH).as_deref(),
            Some("https://api.z.ai/api/coding/paas/v4/systemone")
        );

        for path in [EMBEDDINGS_PATH, RERANK_PATH, SYSTEMONE_PATH] {
            let hdrs = Value::Array(auth_headers(
                &json!([
                    header("x-api-key", "zpk_gateway_key"),
                    header("content-type", "application/json")
                ]),
                "id.secret",
                path,
            ));
            assert_eq!(
                header_value(&hdrs, "authorization").as_deref(),
                Some("Bearer id.secret")
            );
            assert!(header_value(&hdrs, "x-api-key").is_none());
            assert!(header_value(&hdrs, "anthropic-version").is_none());
        }

        let merged = merge_upstream_models(
            &BIGMODEL_PAYG,
            &json!({
                "data": [
                    {"id": "glm-5.3"},
                    {"id": "embedding-3"},
                    {"id": "rerank", "supported_apis": ["rerank"]},
                    {"id": "glm-judge", "supported_apis": ["systemone"]}
                ]
            }),
        );
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0]["protocols"], json!(["openai", "anthropic"]));
        assert_eq!(merged[1]["id"], "embedding-3");
        assert_eq!(merged[1]["protocols"], json!(["embeddings"]));
        assert_eq!(merged[1]["supported_apis"], json!(["embeddings"]));
        assert!(merged[1].get("reasoning_efforts").is_none());

        assert_eq!(merged[2]["id"], "rerank");
        assert_eq!(merged[2]["protocols"], json!(["rerank"]));
        assert_eq!(merged[2]["supported_apis"], json!(["rerank"]));

        assert_eq!(merged[3]["id"], "glm-judge");
        assert_eq!(merged[3]["protocols"], json!(["systemone"]));
        assert_eq!(merged[3]["supported_apis"], json!(["systemone"]));
    }
}
