//! Kiro 认证与凭据解析：
//! - 从本机 Kiro CLI（SQLite `auth_kv`）或 Kiro IDE（`~/.aws/sso/cache/kiro-auth-token.json` + `<clientIdHash>.json`）声明式导入；
//! - AWS Builder ID / IAM Identity Center (`SSO_OIDC`) 设备码授权与刷新；
//! - Kiro Portal 浏览器 PKCE 社交登录（Google / GitHub，`EXTERNAL_IDP`）与刷新；
//! - Kiro API Key (`ksk_...`, `API_KEY`) 与多工具导出 JSON（Kiro Account Manager / `kiro2api` 等）。

mod flow;
mod parse;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::non_empty_str;
use zenpie_plugins_kit::{parse_utc_datetime_to_unix_secs, sha256_hex, sha256_hex_prefix};

use crate::{BUILDER_ID_PROFILE_ARN, DEFAULT_REGION, DEFAULT_START_URL};

pub use flow::{
    apply_refresh_expiry, build_device_authorization_body, build_device_token_poll_body,
    build_kiro_portal_pkce, build_oidc_refresh_body, build_oidc_register_body,
    build_social_token_exchange_body, interpret_device_poll, interpret_device_start,
    interpret_external_idp_refresh, interpret_idc_token, interpret_oidc_register,
    interpret_social_refresh, interpret_social_token_exchange, parse_kiro_portal_callback,
};
pub use parse::{
    build_local_import_descriptor, parse_credential, parse_credential_json, parse_import_input,
};

/// Kiro Portal 浏览器 PKCE 回调端口（Kiro IDE 白名单高端口，避开 3128/8008 常见代理冲突）。
pub const KIRO_PKCE_PORT: u16 = 49153;
/// Kiro Portal 登录页根地址。
pub const KIRO_PORTAL_URL: &str = "https://app.kiro.dev";

/// Kiro 认证类型，决定请求头 `tokentype` 与令牌刷新路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    /// AWS Builder ID / IAM Identity Center OIDC 令牌。
    SsoOidc,
    /// Kiro Desktop 社交登录（Google / GitHub）OAuth 令牌。
    Social,
    /// 企业自建身份提供商颁发的 OAuth 令牌。
    ExternalIdp,
    /// Kiro `ksk_...` API Key。
    ApiKey,
}

impl AuthKind {
    /// 序列化标签。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SsoOidc => "sso_oidc",
            Self::Social => "social",
            Self::ExternalIdp => "external_idp",
            Self::ApiKey => "api_key",
        }
    }

    /// Kiro 服务端 `tokentype` 请求头取值。
    pub const fn token_type_header(self) -> Option<&'static str> {
        match self {
            Self::SsoOidc | Self::Social => None,
            Self::ExternalIdp => Some("EXTERNAL_IDP"),
            Self::ApiKey => Some("API_KEY"),
        }
    }
}

/// 持久化在 KeyPool 与隔离缓存中的 Kiro 凭据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KiroCredential {
    /// 认证类型。
    pub auth_kind: AuthKind,
    /// 推理与管理面使用的 Bearer 访问令牌或 `ksk_...` API Key。
    pub access_token: String,
    /// 用于刷新短期 `access_token` 的刷新令牌（API Key 为 `None`）。
    pub refresh_token: Option<String>,
    /// OIDC 动态注册得到的 `clientId`（仅 Builder ID / IdC）。
    pub client_id: Option<String>,
    /// OIDC 动态注册得到的 `clientSecret`（仅 Builder ID / IdC）。
    pub client_secret: Option<String>,
    /// Kiro API 区域（`us-east-1` / `eu-central-1`）。
    pub region: Option<String>,
    /// AWS OIDC 登录区域，保留完整区域，不与 Kiro API 区域混用。
    pub auth_region: Option<String>,
    /// External IdP 的令牌端点。
    pub token_endpoint: Option<String>,
    /// External IdP 刷新时请求的 scope（空格分隔）。
    pub scopes: Option<String>,
    /// 访问令牌的 Unix 秒过期时间。
    pub expires_at: Option<i64>,
    /// CodeWhisperer / Kiro Profile ARN。
    pub profile_arn: Option<String>,
    /// 可选账号邮箱（用于配额/UI 展示）。
    pub email: Option<String>,
    /// 可选 `startUrl`（区分 Builder ID 与企业 IdC）。
    pub start_url: Option<String>,
    /// 可选登录方式（`Google` / `Github` / `BuilderId` / `Enterprise` / `Internal`）。
    pub login_provider: Option<String>,
}

impl KiroCredential {
    /// 稳定摘要，用于隔离缓存键绑定原始凭据，换号时自动失效旧缓存。
    pub fn seed_hash(&self) -> String {
        let seed = self
            .refresh_token
            .as_deref()
            .unwrap_or(self.access_token.as_str());
        sha256_hex_prefix(seed)
    }

    /// 是否支持自动刷新。
    pub fn can_refresh(&self) -> bool {
        match self.auth_kind {
            AuthKind::ApiKey => false,
            AuthKind::Social => self.refresh_token.is_some(),
            AuthKind::ExternalIdp => {
                self.refresh_token.is_some()
                    && self.client_id.is_some()
                    && self.token_endpoint.is_some()
            }
            AuthKind::SsoOidc => {
                self.refresh_token.is_some()
                    && self.client_id.is_some()
                    && self.client_secret.is_some()
            }
        }
    }

    /// 生成人类可读账号标识（例如 `alice@example.com (Google)` 或 `alice@example.com (Builder ID)`）。
    pub fn account_label(&self) -> Option<String> {
        let email = self
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let suffix = self
            .login_provider
            .as_deref()
            .and_then(display_login_provider);
        Some(match suffix {
            Some(way) => format!("{email} ({way})"),
            None => email.to_string(),
        })
    }

    /// 序列化为标准 KeyPool JSON 凭据对象。
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("auth_type".into(), json!(self.auth_kind.as_str()));
        obj.insert("access_token".into(), json!(self.access_token));
        if let Some(rt) = &self.refresh_token {
            obj.insert("refresh_token".into(), json!(rt));
        }
        if let Some(cid) = &self.client_id {
            obj.insert("client_id".into(), json!(cid));
        }
        if let Some(csec) = &self.client_secret {
            obj.insert("client_secret".into(), json!(csec));
        }
        if let Some(r) = &self.region {
            obj.insert("region".into(), json!(r));
        }
        if let Some(r) = &self.auth_region {
            obj.insert("auth_region".into(), json!(r));
        }
        if let Some(endpoint) = &self.token_endpoint {
            obj.insert("token_endpoint".into(), json!(endpoint));
        }
        if let Some(scopes) = &self.scopes {
            obj.insert("scopes".into(), json!(scopes));
        }
        if let Some(expires_at) = self.expires_at {
            obj.insert("expires_at".into(), json!(expires_at));
        }
        if let Some(arn) = &self.profile_arn {
            obj.insert("profile_arn".into(), json!(arn));
        }
        if let Some(email) = &self.email {
            obj.insert("email".into(), json!(email));
        }
        if let Some(url) = &self.start_url {
            obj.insert("start_url".into(), json!(url));
        }
        if let Some(lp) = &self.login_provider {
            obj.insert("login_provider".into(), json!(lp));
        }
        if let Some(label) = self.account_label() {
            obj.insert("account_label".into(), json!(label));
        }
        Value::Object(obj)
    }
}

/// OIDC `/client/register` 注册结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcClient {
    /// 动态颁发的 `clientId`。
    pub client_id: String,
    /// 动态颁发的 `clientSecret`。
    pub client_secret: String,
}

/// OIDC `/device_authorization` 启动结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStart {
    /// 服务端下发的 `deviceCode`（兼作本地会话 `auth_id`）。
    pub device_code: String,
    /// 返回给宿主/界面展示的公开设备码载荷。
    pub public_payload: Value,
}

/// OIDC `/token` 设备码轮询状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicePollOutcome {
    /// 用户尚未完成浏览器授权。
    Pending,
    /// 验证码过期或被用户拒绝。
    Expired(String),
    /// 服务端临时异常，允许继续轮询。
    Transient(String),
    /// 授权完成，返回新凭据。
    Authorized(Box<KiroCredential>),
}

/// Kiro Portal 浏览器 PKCE 登录会话参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KiroPkceSession {
    /// 随机 `state`（兼作 `auth_id`）。
    pub state: String,
    /// PKCE `code_verifier`。
    pub code_verifier: String,
    /// 本地回调源地址（如 `http://localhost:49153`）。
    pub redirect_origin: String,
    /// Kiro Portal 授权页完整 URL。
    pub authorize_url: String,
}

/// Kiro Portal 回调解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KiroPortalCallback {
    /// 授权码 `code`。
    pub code: String,
    /// 规范化登录方式（`Google` / `Github`）。
    pub login_provider: String,
    /// 换取 token 时需要原样传回的 `redirect_uri`（含路径与 `login_option`）。
    pub redirect_uri: String,
}

fn squash_ascii_letters(s: &str) -> String {
    s.bytes()
        .filter(u8::is_ascii_alphabetic)
        .map(|b| (b as char).to_ascii_lowercase())
        .collect()
}

fn normalize_login_provider(raw: &str) -> Option<&'static str> {
    match squash_ascii_letters(raw).as_str() {
        "google" => Some("Google"),
        "github" => Some("Github"),
        "builderid" | "awsbuilderid" => Some("BuilderId"),
        "enterprise" | "idc" | "awsidc" | "identitycenter" | "iamidentitycenter" => {
            Some("Enterprise")
        }
        "internal" => Some("Internal"),
        _ => None,
    }
}

fn display_login_provider(provider: &str) -> Option<&'static str> {
    match squash_ascii_letters(provider).as_str() {
        "google" => Some("Google"),
        "github" => Some("GitHub"),
        "builderid" | "awsbuilderid" => Some("Builder ID"),
        "enterprise" | "idc" | "awsidc" | "identitycenter" | "iamidentitycenter" => {
            Some("IAM Identity Center")
        }
        "internal" => Some("Internal"),
        "externalidp" => Some("External IdP"),
        _ => None,
    }
}

/// 校验字符串是否符合合法 AWS 区域格式（`xx-word-N`，如 `us-east-1`、`eu-central-1`）。
pub fn is_valid_aws_region(raw: &str) -> bool {
    let trimmed = raw.trim();
    let mut parts = trimmed.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    if first.len() != 2 || !first.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    if rest.len() < 2 {
        return false;
    }
    let Some((last, middle)) = rest.split_last() else {
        return false;
    };
    if !(1..=2).contains(&last.len()) || !last.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    middle
        .iter()
        .all(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_lowercase()))
}

/// 将任意 AWS 区域归一化为 Kiro 支持的两大区域之一（`eu-*` -> `eu-central-1`，其余 `us-east-1`）。
pub fn normalize_kiro_region(raw: &str) -> &'static str {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.starts_with("eu-") {
        "eu-central-1"
    } else {
        DEFAULT_REGION
    }
}

/// 校验并保留符合 CodeWhisperer Profile ARN 形状的值（不合法的返回 `None`，交由服务端重新发现）。
pub fn sanitize_profile_arn(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let mut parts = trimmed.splitn(6, ':');
    let arn = parts.next()?;
    let partition = parts.next()?;
    let service = parts.next()?;
    let region = parts.next()?;
    let account = parts.next()?;
    let resource = parts.next()?;
    if arn == "arn"
        && partition == "aws"
        && service == "codewhisperer"
        && is_valid_aws_region(region)
        && !account.is_empty()
        && account.bytes().all(|b| b.is_ascii_digit())
        && resource
            .strip_prefix("profile/")
            .is_some_and(|id| !id.is_empty() && !id.chars().any(char::is_whitespace))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// 从 `arn:aws:codewhisperer:<region>:<account>:profile/<id>` 提取区域段。
pub fn extract_region_from_profile_arn(arn: &str) -> Option<&str> {
    let mut parts = arn.split(':');
    let _arn = parts.next()?;
    let _partition = parts.next()?;
    let _service = parts.next()?;
    let region = parts.next()?.trim();
    if region.is_empty() {
        None
    } else {
        Some(region)
    }
}

/// 为 AWS Builder ID 推导默认 Profile ARN（企业 IdC 或 API Key 返回 `None`）。
pub fn default_profile_arn(auth_kind: AuthKind, start_url: &str) -> Option<String> {
    if auth_kind == AuthKind::SsoOidc
        && start_url
            .trim()
            .trim_end_matches('/')
            .eq_ignore_ascii_case(DEFAULT_START_URL)
    {
        Some(BUILDER_ID_PROFILE_ARN.to_string())
    } else {
        None
    }
}

/// 构造模仿 Kiro IDE 的稳定 `User-Agent`（供 Kiro Portal `/oauth/token` 使用）。
pub fn kiro_ide_user_agent(seed: &str) -> String {
    format!("KiroIDE-1.1.70-{}", sha256_hex(seed.as_bytes()))
}

fn pick_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| non_empty_str(obj, k))
}

fn parse_expires_at(v: &Value) -> Option<i64> {
    let value = v.get("expires_at").or_else(|| v.get("expiresAt"))?;
    let raw = match value {
        Value::Number(number) => number.as_i64()?,
        Value::String(text) => {
            let trimmed = text.trim();
            if let Ok(seconds) = trimmed.parse::<i64>() {
                seconds
            } else {
                return parse_utc_datetime_to_unix_secs(trimmed);
            }
        }
        _ => return None,
    };
    Some(if raw > 10_000_000_000 {
        raw / 1000
    } else {
        raw
    })
}

fn validate_external_idp_endpoint(raw: &str) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err(PluginError::invalid_input(
            "External IdP token_endpoint 必须是不带用户信息的 HTTPS URL",
        ));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || trimmed.chars().any(char::is_whitespace)
        || !authority
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    {
        return Err(PluginError::invalid_input(
            "External IdP token_endpoint 必须是不带用户信息的 HTTPS URL",
        ));
    }
    Ok(trimmed.to_string())
}

fn extract_email(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let candidate = trimmed
        .split_once(" (")
        .map_or(trimmed, |(left, _)| left.trim());
    if candidate.contains('@')
        && !candidate.chars().any(char::is_whitespace)
        && !candidate.contains('(')
        && !candidate.contains(')')
    {
        Some(candidate.to_string())
    } else {
        None
    }
}
