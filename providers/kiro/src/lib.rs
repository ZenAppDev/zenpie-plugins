//! `provider-kiro`：AWS Kiro 模型供应商（`provider` 多例槽位）。
//!
//! 支持四条凭据路径：
//! - 从本机已登录的 Kiro CLI（SQLite `auth_kv`）或 Kiro IDE（`~/.aws/sso/cache/kiro-auth-token.json` + `<clientIdHash>.json`）直接导入；
//! - AWS Builder ID / IAM Identity Center OIDC 设备码授权与 `refresh_token` 自动刷新；
//! - Kiro Portal 浏览器 PKCE 登录（Google / GitHub 社交登录）；
//! - Kiro API Key（`ksk_...`，以 `tokentype: API_KEY` 认证）或手动粘贴多格式 JSON 凭据。
//!
//! 推理面将标准 Anthropic `/v1/messages` 请求转换为 Kiro `generateAssistantResponse` 载荷，
//! 并将上游 AWS EventStream 二进制帧实时转译为标准 Anthropic SSE（或非流式聚合 JSON）。

pub mod catalog;
pub mod eventstream;
pub mod oauth;
pub mod quota;
pub mod translate;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod thinking_tests;

use serde_json::Value;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::provider::{AuthMethodSpec, ProviderDescriptor};

pub use catalog::{catalog_models, native_efforts, parse_allowlist, seed_models};
pub use eventstream::{EventFrame, EventStreamDecoder, encode_event_frame};
pub use oauth::{
    AuthKind, DevicePollOutcome, DeviceStart, KIRO_PKCE_PORT, KiroCredential, KiroPkceSession,
    KiroPortalCallback, OidcClient, build_kiro_portal_pkce, build_local_import_descriptor,
    build_social_token_exchange_body, default_profile_arn, extract_region_from_profile_arn,
    interpret_device_poll, interpret_device_start, interpret_external_idp_refresh,
    interpret_idc_token, interpret_oidc_register, interpret_social_refresh,
    interpret_social_token_exchange, normalize_kiro_region, parse_credential,
    parse_credential_json, parse_import_input, parse_kiro_portal_callback,
};
pub use quota::parse_usage_response;
pub use translate::{
    AnthropicStreamConverter, PreparedKiroRequest, build_kiro_request, is_allowed_inference_method,
    key_outcome, kiro_headers,
};
pub use ui::describe;

/// 导出的 provider id 与默认 KeyPool 名。
pub const PROVIDER_ID: &str = "kiro";
/// 展示名称。
pub const PROVIDER_LABEL: &str = "Kiro (AWS)";
/// 默认 AWS 区域。
pub const DEFAULT_REGION: &str = "us-east-1";
/// AWS Builder ID 默认 `startUrl`。
pub const DEFAULT_START_URL: &str = "https://view.awsapps.com/start";
/// AWS Builder ID 固定 Profile ARN。
pub const BUILDER_ID_PROFILE_ARN: &str =
    "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
/// 默认网关 Anthropic Messages 路径。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// `429` 缺少 `Retry-After` 时的缺省退避毫秒数。
pub const RATE_LIMIT_RETRY_MS: u64 = 5_000;
/// 支持的对话协议列表（标准 Anthropic Messages，由协议桥支持 M×N 互转）。
pub const PROTOCOLS: [&str; 1] = ["anthropic"];
/// 支持的认证方式列表。
pub const AUTH_METHODS: [&str; 4] = ["local_import", "device_code", "oauth", "api_key"];

/// 仅对明确的未授权响应，或带已知过期时间的 403 响应刷新；权限/配额类 403 不消耗刷新令牌。
pub fn is_expired_auth_response(status: u16, expires_at: Option<i64>, now: i64) -> bool {
    status == 401 || (status == 403 && expires_at.is_some_and(|expires| expires <= now))
}

/// 插件模块设置（纯函数解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// AWS 区域（`us-east-1` 或 `eu-central-1`）。
    pub region: String,
    /// IAM Identity Center / Builder ID 的 `start_url`。
    pub start_url: String,
    /// 可选显式指定的 `profile_arn`。
    pub profile_arn: Option<String>,
    /// 可选自定义 runtime 根地址（默认按区域推导）。
    pub runtime_base: Option<String>,
    /// 可选自定义 management 根地址（默认按区域推导）。
    pub management_base: Option<String>,
}

impl Settings {
    /// 从模块设置 JSON 解析配置。
    pub fn from_value(v: &Value) -> Self {
        let opt_str = |key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.trim_end_matches('/').to_string())
        };
        let region = opt_str("region")
            .filter(|r| crate::oauth::is_valid_aws_region(r))
            .unwrap_or_else(|| DEFAULT_REGION.to_string());
        let start_url = opt_str("start_url").unwrap_or_else(|| DEFAULT_START_URL.to_string());
        Self {
            region,
            start_url,
            profile_arn: opt_str("profile_arn"),
            runtime_base: opt_str("runtime_base"),
            management_base: opt_str("management_base"),
        }
    }

    /// 根据凭据与设置推导生效区域。
    pub fn effective_region<'a>(&'a self, cred: Option<&'a KiroCredential>) -> &'a str {
        if let Some(c) = cred {
            if let Some(arn) = c.profile_arn.as_deref()
                && let Some(r) = extract_region_from_profile_arn(arn)
            {
                return normalize_kiro_region(r);
            }
            if let Some(r) = c.region.as_deref() {
                return normalize_kiro_region(r);
            }
        }
        if let Some(arn) = self.profile_arn.as_deref()
            && let Some(r) = extract_region_from_profile_arn(arn)
        {
            return normalize_kiro_region(r);
        }
        normalize_kiro_region(&self.region)
    }

    /// 推导生效 `profileArn`（API Key 场景可为空；Builder ID 回退固定 Profile ARN）。
    pub fn effective_profile_arn(&self, cred: &KiroCredential) -> Option<String> {
        cred.profile_arn
            .clone()
            .or_else(|| self.profile_arn.clone())
            .or_else(|| {
                let start_url = cred.start_url.as_deref().unwrap_or("");
                default_profile_arn(cred.auth_kind, start_url)
            })
    }

    /// OIDC 服务根地址。
    pub fn oidc_base(&self, region: &str) -> String {
        format!("https://oidc.{}.amazonaws.com", region.trim())
    }

    /// Kiro Desktop 社交 OAuth 刷新接口地址。
    pub fn social_refresh_url(&self, region: &str) -> String {
        format!(
            "https://prod.{}.auth.desktop.kiro.dev/refreshToken",
            normalize_kiro_region(region)
        )
    }

    /// Kiro Portal 社交 OAuth 授权码换令牌接口地址（固定 us-east-1）。
    pub fn social_token_url(&self) -> String {
        format!("https://prod.{DEFAULT_REGION}.auth.desktop.kiro.dev/oauth/token")
    }

    /// Management 服务根地址。
    pub fn resolved_management_base(&self, region: &str) -> String {
        self.management_base.clone().unwrap_or_else(|| {
            format!(
                "https://management.{}.kiro.dev",
                normalize_kiro_region(region)
            )
        })
    }

    /// Runtime 服务根地址。
    pub fn resolved_runtime_base(&self, region: &str) -> String {
        self.runtime_base.clone().unwrap_or_else(|| {
            format!("https://runtime.{}.kiro.dev", normalize_kiro_region(region))
        })
    }

    /// 推理接口完整 URL。
    pub fn inference_url(&self, region: &str) -> String {
        format!(
            "{}/generateAssistantResponse",
            self.resolved_runtime_base(region)
        )
    }
}

/// 校验 `provider-id` 是否属于本插件。
pub fn validate_provider_id(id: &str) -> Result<(), PluginError> {
    if id.is_empty() || id == PROVIDER_ID {
        Ok(())
    } else {
        Err(PluginError::invalid_input(format!(
            "provider-kiro 没有 `{id}` 这个 provider（仅支持 `{PROVIDER_ID}`）"
        )))
    }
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

/// 列出本插件声明的供应商描述符。
pub fn list_providers(_: Value) -> Option<Value> {
    let auth_methods = [
        AuthMethodSpec::new("local_import", "本机导入", Some("local_import")),
        AuthMethodSpec::device_code("AWS 设备码"),
        AuthMethodSpec::new("oauth", "浏览器登录", Some("pkce")),
        AuthMethodSpec::new("api_key", "API Key / JSON", None),
    ];
    let desc = ProviderDescriptor::new(
        PROVIDER_ID,
        PROVIDER_LABEL,
        "kiro",
        &PROTOCOLS,
        &AUTH_METHODS,
        true,
    )
    .brand_label("Kiro (AWS)")
    .short_label("Kiro")
    .aliases(&["aws-kiro", "codewhisperer"])
    .plan("subscription", "Kiro 订阅 / API Key")
    .default_base_url(format!("https://runtime.{DEFAULT_REGION}.kiro.dev"))
    .console_url("https://kiro.dev/")
    .auth_methods(&auth_methods);
    result(Ok(Value::Array(vec![desc.into_value()])))
}
