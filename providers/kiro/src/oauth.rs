//! Kiro 认证与凭据解析：
//! - 从本机 Kiro CLI（SQLite `auth_kv`）或 Kiro IDE（`~/.aws/sso/cache/kiro-auth-token.json` + `<clientIdHash>.json`）声明式导入；
//! - AWS Builder ID / IAM Identity Center (`SSO_OIDC`) 设备码授权与刷新；
//! - Kiro Portal 浏览器 PKCE 社交登录（Google / GitHub，`EXTERNAL_IDP`）与刷新；
//! - Kiro API Key (`ksk_...`, `API_KEY`) 与多工具导出 JSON（Kiro Account Manager / `kiro2api` 等）。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::non_empty_str;
use zenpie_plugins_kit::provider::oauth::percent_decode_form;
use zenpie_plugins_kit::{
    b64url_encode, parse_utc_datetime_to_unix_secs, percent_encode, sha256_digest, sha256_hex,
    sha256_hex_prefix,
};

use crate::{BUILDER_ID_PROFILE_ARN, DEFAULT_REGION, DEFAULT_START_URL};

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

/// 构造 `local_import` 授权声明：通知桌面端待探测的 Kiro CLI SQLite 与 Kiro IDE JSON 路径。
pub fn build_local_import_descriptor(auth_id: &str) -> Value {
    json!({
        "auth_id": auth_id,
        "instructions": "选择本机已登录的 Kiro CLI 或 Kiro IDE 凭据来源，核对路径后点击确认即可直接导入；若需跨机导入，也可直接在下方粘贴 JSON。",
        "local_import": {
            "allow_manual_paste": true,
            "sources": [
                {
                    "id": "kiro_cli",
                    "label": "Kiro CLI 本机登录",
                    "description": "从 kiro-cli 的 SQLite 数据库读取已登录令牌及设备注册信息",
                    "kind": "sqlite_kv",
                    "paths": [
                        "~/Library/Application Support/kiro-cli/data.sqlite3",
                        "~/.local/share/kiro-cli/data.sqlite3",
                        "$APPDATA/kiro-cli/data.sqlite3"
                    ],
                    "table": "auth_kv",
                    "key_column": "key",
                    "value_column": "value",
                    "keys": [
                        "kirocli:social:token",
                        "kirocli:odic:token",
                        "kirocli:odic:device-registration",
                        "kirocli:external-idp:token"
                    ]
                },
                {
                    "id": "kiro_ide",
                    "label": "Kiro IDE 本机登录",
                    "description": "从 ~/.aws/sso/cache/kiro-auth-token.json 读取令牌，并自动关联 <clientIdHash>.json",
                    "kind": "json_file",
                    "paths": [
                        "~/.aws/sso/cache/kiro-auth-token.json"
                    ],
                    "companion_from_field": {
                        "field": "clientIdHash",
                        "suffix": ".json",
                        "manifest_path": "~/.aws/sso/cache/{clientIdHash}.json"
                    }
                }
            ]
        }
    })
}

/// 解析 KeyPool 中的原始字符串凭据（支持 `ksk_...` API Key、原始 Bearer 令牌、单段或多段 JSON 对象）。
pub fn parse_credential(raw: &str) -> Result<KiroCredential, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::invalid_input("Kiro 凭据不能为空"));
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let cred = parse_import_json_text(trimmed, false)?;
        if cred.access_token.is_empty() {
            return Err(PluginError::invalid_input(
                "Kiro 凭据缺少 `access_token`（或 `accessToken` / `api_key`）",
            ));
        }
        return Ok(cred);
    }
    let token = trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
        .unwrap_or(trimmed);
    if token.is_empty() {
        return Err(PluginError::invalid_input("Kiro 访问令牌不能为空"));
    }
    if token.starts_with("ksk_") {
        return Ok(KiroCredential {
            auth_kind: AuthKind::ApiKey,
            access_token: token.to_string(),
            refresh_token: None,
            client_id: None,
            client_secret: None,
            region: None,
            auth_region: None,
            token_endpoint: None,
            scopes: None,
            expires_at: None,
            profile_arn: None,
            email: None,
            start_url: None,
            login_provider: None,
        });
    }
    Ok(KiroCredential {
        auth_kind: AuthKind::Social,
        access_token: token.to_string(),
        refresh_token: None,
        client_id: None,
        client_secret: None,
        region: None,
        auth_region: None,
        token_endpoint: None,
        scopes: None,
        expires_at: None,
        profile_arn: None,
        email: None,
        start_url: None,
        login_provider: None,
    })
}

/// 从单个 JSON 对象（ZenPie 标准格式或本机 `~/.aws/sso/cache/kiro-auth-token.json`）解析 `KiroCredential`。
pub fn parse_credential_json(v: &Value) -> Result<KiroCredential, PluginError> {
    parse_credential_object(v, None, false)
}

fn flatten_credentials_object(v: &Value) -> Value {
    let Some(map) = v.as_object() else {
        return v.clone();
    };
    let Some(inner) = map.get("credentials").and_then(Value::as_object) else {
        return v.clone();
    };
    let mut merged = map.clone();
    for (k, val) in inner {
        merged.insert(k.clone(), val.clone());
    }
    Value::Object(merged)
}

fn parse_credential_object(
    raw_v: &Value,
    fallback_reg: Option<&OidcClient>,
    allow_refresh_only: bool,
) -> Result<KiroCredential, PluginError> {
    let owned = flatten_credentials_object(raw_v);
    let v = &owned;
    if !v.is_object() {
        return Err(PluginError::invalid_input("Kiro JSON 凭据必须是对象"));
    }

    let raw_provider = pick_str(
        v,
        &[
            "login_provider",
            "loginProvider",
            "provider",
            "idp",
            "loginMethod",
            "login_option",
        ],
    );
    let raw_method = pick_str(
        v,
        &["auth_type", "authMethod", "auth_method", "auth", "method"],
    );
    let method_sq = raw_method.map(squash_ascii_letters);
    let provider_sq = raw_provider.map(squash_ascii_letters);

    let is_external_idp = method_sq.as_deref() == Some("externalidp")
        || provider_sq.as_deref() == Some("externalidp")
        || pick_str(v, &["token_endpoint", "tokenEndpoint"]).is_some();
    if method_sq.as_deref() == Some("machinetoken") {
        return Err(PluginError::invalid_input(
            "暂不支持导入 Kiro Machine Token 凭据，请改用账号登录或 Kiro API Key",
        ));
    }

    let login_provider = if is_external_idp {
        Some("ExternalIdP".to_string())
    } else {
        match raw_provider {
            Some(p) => match normalize_login_provider(p) {
                Some(norm) => Some(norm.to_string()),
                None if allow_refresh_only => {
                    return Err(PluginError::invalid_input(format!(
                        "不支持的 Kiro 登录方式 `{p}`（支持 Google / Github / BuilderId / Enterprise）"
                    )));
                }
                None => None,
            },
            None => None,
        }
    };

    let access_token = pick_str(
        v,
        &[
            "access_token",
            "accessToken",
            "access",
            "api_key",
            "apiKey",
            "key",
        ],
    )
    .unwrap_or_default()
    .to_string();
    let refresh_token =
        pick_str(v, &["refresh_token", "refreshToken", "refresh"]).map(str::to_string);
    if access_token.is_empty() && (!allow_refresh_only || refresh_token.is_none()) {
        return Err(PluginError::invalid_input(
            "Kiro 凭据缺少 `access_token`（或 `accessToken` / `refreshToken`）",
        ));
    }

    let client_id = pick_str(v, &["client_id", "clientId"])
        .map(str::to_string)
        .or_else(|| fallback_reg.map(|r| r.client_id.clone()));
    let client_secret = pick_str(v, &["client_secret", "clientSecret"])
        .map(str::to_string)
        .or_else(|| fallback_reg.map(|r| r.client_secret.clone()));
    let start_url =
        pick_str(v, &["start_url", "startUrl", "issuer_url", "issuerUrl"]).map(str::to_string);
    let has_scopes = v
        .get("scopes")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let has_client_hash = pick_str(v, &["clientIdHash", "client_id_hash"]).is_some();

    let auth_kind = match method_sq.as_deref() {
        _ if is_external_idp => AuthKind::ExternalIdp,
        Some("apikey" | "api") => AuthKind::ApiKey,
        Some("ssooidc" | "idc" | "builderid" | "awsidc" | "enterprise") => AuthKind::SsoOidc,
        Some("social" | "desktop") => AuthKind::Social,
        _ if access_token.starts_with("ksk_") => AuthKind::ApiKey,
        _ if matches!(
            login_provider.as_deref(),
            Some("BuilderId" | "Enterprise" | "Internal")
        ) =>
        {
            AuthKind::SsoOidc
        }
        _ if matches!(login_provider.as_deref(), Some("Google" | "Github")) => AuthKind::Social,
        _ if (client_id.is_some() && client_secret.is_some())
            || start_url.is_some()
            || has_scopes
            || has_client_hash =>
        {
            AuthKind::SsoOidc
        }
        _ => AuthKind::Social,
    };

    if allow_refresh_only
        && auth_kind == AuthKind::SsoOidc
        && (client_id.is_none() || client_secret.is_none())
    {
        return Err(PluginError::invalid_input(
            "检测到 AWS Builder ID / IAM Identity Center 凭据，但缺少 `clientId` 和 `clientSecret`（通常位于 `~/.aws/sso/cache/<clientIdHash>.json` 或 `kirocli:odic:device-registration`），请一并导入或改用 AWS 设备码登录",
        ));
    }

    if allow_refresh_only
        && auth_kind == AuthKind::ExternalIdp
        && (pick_str(
            v,
            &["token_endpoint", "tokenEndpoint", "issuer_url", "issuerUrl"],
        )
        .is_none()
            || client_id.is_none())
    {
        return Err(PluginError::invalid_input(
            "External IdP 凭据缺少 token_endpoint（或 issuer_url）/ client_id",
        ));
    }

    let raw_region = pick_str(v, &["idcRegion", "idc_region", "authRegion", "region"]);
    if let Some(r) = raw_region
        && allow_refresh_only
        && !is_valid_aws_region(r)
    {
        return Err(PluginError::invalid_input(format!(
            "凭据中的 AWS 区域 `{r}` 格式无效"
        )));
    }
    let region = raw_region.map(|r| normalize_kiro_region(r).to_string());
    let auth_region = if auth_kind == AuthKind::SsoOidc {
        raw_region.map(str::to_string)
    } else {
        pick_str(v, &["auth_region"]).map(str::to_string)
    };
    let token_endpoint = if auth_kind == AuthKind::ExternalIdp {
        let endpoint = pick_str(v, &["token_endpoint", "tokenEndpoint"])
            .map(str::to_string)
            .or_else(|| {
                pick_str(v, &["issuer_url", "issuerUrl"])
                    .map(|issuer| format!("{}/v1/token", issuer.trim_end_matches('/')))
            });
        endpoint
            .map(|endpoint| validate_external_idp_endpoint(&endpoint))
            .transpose()?
    } else {
        None
    };
    let scopes = if auth_kind == AuthKind::ExternalIdp {
        v.get("scopes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .or_else(|| pick_str(v, &["scope", "scopes"]).map(str::to_string))
    } else {
        None
    };

    let profile_arn = pick_str(v, &["profile_arn", "profileArn"])
        .and_then(sanitize_profile_arn)
        .or_else(|| {
            if auth_kind == AuthKind::SsoOidc
                && (login_provider.as_deref() == Some("BuilderId")
                    || start_url.as_deref().is_some_and(|u| {
                        u.trim()
                            .trim_end_matches('/')
                            .eq_ignore_ascii_case(DEFAULT_START_URL)
                    }))
            {
                Some(BUILDER_ID_PROFILE_ARN.to_string())
            } else {
                None
            }
        });

    let email = pick_str(v, &["email", "accountId", "account_label"]).and_then(extract_email);
    let resolved_login_provider = login_provider.or_else(|| {
        if auth_kind == AuthKind::SsoOidc {
            match start_url.as_deref() {
                Some(u)
                    if u.trim()
                        .trim_end_matches('/')
                        .eq_ignore_ascii_case(DEFAULT_START_URL) =>
                {
                    Some("BuilderId".to_string())
                }
                Some(_) => Some("Enterprise".to_string()),
                None => None,
            }
        } else {
            None
        }
    });

    Ok(KiroCredential {
        auth_kind,
        access_token,
        refresh_token,
        client_id,
        client_secret,
        region,
        auth_region,
        token_endpoint,
        scopes,
        expires_at: parse_expires_at(v),
        profile_arn,
        email,
        start_url,
        login_provider: resolved_login_provider,
    })
}

fn collect_json_candidates(
    val: &Value,
    depth: usize,
    entries: &mut Vec<Value>,
    regs: &mut Vec<OidcClient>,
) {
    if depth > 4 {
        return;
    }
    match val {
        Value::Array(arr) => {
            for item in arr {
                collect_json_candidates(item, depth + 1, entries, regs);
            }
        }
        Value::Object(map) => {
            let flat = flatten_credentials_object(val);
            if pick_str(
                &flat,
                &[
                    "refreshToken",
                    "refresh_token",
                    "refresh",
                    "accessToken",
                    "access_token",
                    "access",
                    "api_key",
                    "apiKey",
                ],
            )
            .is_some()
            {
                entries.push(flat);
                return;
            }
            if let (Some(cid), Some(csec)) = (
                pick_str(&flat, &["clientId", "client_id"]),
                pick_str(&flat, &["clientSecret", "client_secret"]),
            ) {
                regs.push(OidcClient {
                    client_id: cid.to_string(),
                    client_secret: csec.to_string(),
                });
                return;
            }
            // Support multi-provider auth stores (e.g. auth.json / plugin-auth.json):
            // skip non-kiro oauth/api entries so unrelated tokens are never sent to Kiro.
            for (k, child) in map {
                if let Some(child_obj) = child.as_object()
                    && let Some(t) = child_obj.get("type").and_then(Value::as_str)
                    && (t == "oauth" || t == "api")
                {
                    let lower = k.to_ascii_lowercase();
                    if lower != "kiro" && !lower.starts_with("kiro#") {
                        continue;
                    }
                }
                collect_json_candidates(child, depth + 1, entries, regs);
            }
        }
        _ => {}
    }
}

fn parse_import_json_text(
    raw: &str,
    allow_refresh_only: bool,
) -> Result<KiroCredential, PluginError> {
    let stream = serde_json::Deserializer::from_str(raw).into_iter::<Value>();
    let mut roots = Vec::new();
    for item in stream {
        let v = item.map_err(|_| PluginError::invalid_input("Kiro JSON 凭据格式无效"))?;
        roots.push(v);
    }
    if roots.is_empty() {
        return Err(PluginError::invalid_input("Kiro JSON 凭据为空"));
    }

    let mut entries = Vec::new();
    let mut regs = Vec::new();
    for root in &roots {
        collect_json_candidates(root, 0, &mut entries, &mut regs);
    }
    if entries.len() > 1 {
        return Err(PluginError::invalid_input(format!(
            "检测到 {} 个 Kiro 账号；每次只能导入一个，请拆分后分别导入",
            entries.len()
        )));
    }
    let Some(first) = entries.first() else {
        return Err(PluginError::invalid_input(
            "未在 JSON 中找到有效的 Kiro 凭据（缺少 accessToken / refreshToken）",
        ));
    };
    let reg = if regs.len() == 1 { regs.first() } else { None };
    parse_credential_object(first, reg, allow_refresh_only)
}

fn parse_kiro_cli_kv(kv: &Map<String, Value>) -> Result<KiroCredential, PluginError> {
    let parse_kv_json = |key: &str| -> Option<Value> {
        let val = kv.get(key)?;
        match val {
            Value::String(s) => serde_json::from_str::<Value>(s).ok(),
            Value::Object(_) => Some(val.clone()),
            _ => None,
        }
    };

    if let Some(social) = parse_kv_json("kirocli:social:token")
        && pick_str(&social, &["access_token", "accessToken"]).is_some()
    {
        let mut cred = parse_credential_object(&social, None, true)?;
        cred.auth_kind = AuthKind::Social;
        return Ok(cred);
    }

    if let Some(mut odic) = parse_kv_json("kirocli:odic:token")
        && pick_str(&odic, &["access_token", "refresh_token"]).is_some()
    {
        if let Some(reg) = parse_kv_json("kirocli:odic:device-registration")
            && let (Some(cid), Some(csec)) = (
                pick_str(&reg, &["client_id", "clientId"]),
                pick_str(&reg, &["client_secret", "clientSecret"]),
            )
            && let Some(obj) = odic.as_object_mut()
        {
            obj.insert("client_id".into(), json!(cid));
            obj.insert("client_secret".into(), json!(csec));
        }
        let mut cred = parse_credential_object(&odic, None, true)?;
        cred.auth_kind = AuthKind::SsoOidc;
        if !cred.can_refresh() {
            return Err(PluginError::invalid_input(
                "Kiro CLI OIDC 凭据缺少 kirocli:odic:device-registration 中的 client_id/client_secret",
            ));
        }
        let is_builder = cred.start_url.as_deref().is_none_or(|u| {
            u.trim().is_empty()
                || u.trim()
                    .trim_end_matches('/')
                    .eq_ignore_ascii_case(DEFAULT_START_URL)
        });
        if cred.login_provider.is_none() {
            cred.login_provider = Some(if is_builder {
                "BuilderId".to_string()
            } else {
                "Enterprise".to_string()
            });
        }
        if is_builder && cred.profile_arn.is_none() {
            cred.profile_arn = Some(BUILDER_ID_PROFILE_ARN.to_string());
        }
        return Ok(cred);
    }

    if let Some(ext) = parse_kv_json("kirocli:external-idp:token")
        && pick_str(
            &ext,
            &[
                "access_token",
                "refresh_token",
                "accessToken",
                "refreshToken",
            ],
        )
        .is_some()
    {
        let mut obj = ext.as_object().cloned().unwrap_or_default();
        obj.insert("auth_type".into(), json!("external_idp"));
        let cred = parse_credential_object(&Value::Object(obj), None, true)?;
        if !cred.can_refresh() {
            return Err(PluginError::invalid_input(
                "Kiro CLI External IdP 凭据缺少刷新所需的 client_id / token_endpoint / refresh_token",
            ));
        }
        return Ok(cred);
    }

    Err(PluginError::invalid_input(
        "Kiro CLI 数据库中未找到已登录的 Kiro 账号，请先执行 `kiro-cli login`",
    ))
}

/// 解析 `finish("local_import", input)` 传入的宿主结构化导入载荷或用户手动粘贴的多格式凭据。
pub fn parse_import_input(raw: &str) -> Result<KiroCredential, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::invalid_input(
            "请选择一个本机来源确认导入，或粘贴 Kiro 凭据 JSON",
        ));
    }

    if let Ok(val) = serde_json::from_str::<Value>(trimmed)
        && let Some(local) = val.get("local_import").and_then(Value::as_object)
    {
        match local.get("kind").and_then(Value::as_str) {
            Some("sqlite_kv") => {
                let kv = local.get("kv").and_then(Value::as_object).ok_or_else(|| {
                    PluginError::invalid_input("本机 SQLite 导入载荷缺少 kv 字段")
                })?;
                return parse_kiro_cli_kv(kv);
            }
            Some("json_file") => {
                let content = local
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(|| PluginError::invalid_input("本机文件导入载荷缺少 content"))?;
                let mut combined = content.to_string();
                if let Some(comp) = local
                    .get("companion")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    combined.push('\n');
                    combined.push_str(comp);
                }
                return parse_import_json_text(&combined, true);
            }
            _ => {
                return Err(PluginError::invalid_input("不支持的本机导入载荷格式"));
            }
        }
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return parse_import_json_text(trimmed, true);
    }
    parse_credential(trimmed)
}

/// 构造 Kiro Portal 浏览器 PKCE 登录会话（Google / GitHub 社交登录）。
pub fn build_kiro_portal_pkce(verifier_seed: &[u8], state_seed: &[u8]) -> KiroPkceSession {
    let code_verifier = b64url_encode(verifier_seed);
    let challenge = b64url_encode(&sha256_digest(code_verifier.as_bytes()));
    let state = b64url_encode(state_seed);
    let redirect_origin = format!("http://localhost:{KIRO_PKCE_PORT}");
    let authorize_url = format!(
        "{KIRO_PORTAL_URL}/signin?state={}&code_challenge={}&code_challenge_method=S256&redirect_uri={}&redirect_from=KiroIDE",
        percent_encode(&state),
        percent_encode(&challenge),
        percent_encode(&redirect_origin),
    );
    KiroPkceSession {
        state,
        code_verifier,
        redirect_origin,
        authorize_url,
    }
}

/// 解析 Kiro Portal 回调 URL（由桌面端本地监听捕获或用户手动粘贴）。
pub fn parse_kiro_portal_callback(
    raw_input: &str,
    expected_state: &str,
    redirect_origin: &str,
) -> Result<KiroPortalCallback, PluginError> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(PluginError::new(
            "refused",
            "等待浏览器完成 Kiro 登录并回跳，或粘贴地址栏完整回调链接",
        ));
    }

    let (before_query, query_raw) = trimmed.split_once('?').ok_or_else(|| {
        PluginError::invalid_input(
            "请粘贴 Kiro 登录完成后的完整回调地址（包含 code 与 state 参数）",
        )
    })?;
    let query = query_raw.split('#').next().unwrap_or(query_raw);

    let pathname = if let Some(after_scheme) = before_query
        .strip_prefix("http://")
        .or_else(|| before_query.strip_prefix("https://"))
    {
        after_scheme
            .find('/')
            .map(|idx| &after_scheme[idx..])
            .unwrap_or("/oauth/callback")
    } else if before_query.starts_with('/') {
        before_query
    } else {
        "/oauth/callback"
    };
    if pathname != "/oauth/callback" && pathname != "/signin/callback" {
        return Err(PluginError::invalid_input(format!(
            "回调路径 `{pathname}` 不是有效的 Kiro 登录回调路径"
        )));
    }

    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    let mut login_option: Option<String> = None;
    let mut oauth_err: Option<String> = None;
    let mut oauth_err_desc: Option<String> = None;

    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded = percent_decode_form(v);
        let val = decoded.trim();
        if val.is_empty() {
            continue;
        }
        match k {
            "code" => code = Some(val.to_string()),
            "state" => state = Some(val.to_string()),
            "login_option" => login_option = Some(val.to_string()),
            "error" => oauth_err = Some(val.to_string()),
            "error_description" => oauth_err_desc = Some(val.to_string()),
            _ => {}
        }
    }

    if let Some(err) = oauth_err {
        let msg = match oauth_err_desc {
            Some(desc) => format!("Kiro 登录被拒绝：{err}（{desc}）"),
            None => format!("Kiro 登录被拒绝：{err}"),
        };
        return Err(PluginError::new("needs-reauth", msg));
    }

    if !expected_state.is_empty() && state.as_deref() != Some(expected_state) {
        return Err(PluginError::new(
            "state-mismatch",
            "回调链接缺失 state，或与本次登录会话不匹配，请重新发起登录",
        ));
    }

    let opt = login_option.unwrap_or_default().to_ascii_lowercase();
    match opt.as_str() {
        "google" | "github" => {
            let code = code.ok_or_else(|| {
                PluginError::invalid_input("Kiro 登录回调缺少 `code` 参数，请重新尝试登录")
            })?;
            let login_provider = if opt == "google" { "Google" } else { "Github" }.to_string();
            let origin = redirect_origin.trim_end_matches('/');
            let redirect_uri = format!("{origin}{pathname}?login_option={opt}");
            Ok(KiroPortalCallback {
                code,
                login_provider,
                redirect_uri,
            })
        }
        "builderid" | "awsidc" | "internal" => Err(PluginError::invalid_input(
            "AWS Builder ID / IAM Identity Center 请切换使用「AWS 设备码」登录方式完成授权",
        )),
        "external_idp" => Err(PluginError::invalid_input(
            "企业自定义身份提供商暂不支持通过 Kiro 浏览器页面登录",
        )),
        "" => Err(PluginError::invalid_input(
            "回调地址缺少 `login_option` 参数，请粘贴完整回调 URL",
        )),
        other => Err(PluginError::invalid_input(format!(
            "暂不支持该 Kiro 浏览器登录方式：`{other}`"
        ))),
    }
}

/// 构造 Kiro Portal 社交登录 `/oauth/token` 换令牌请求体。
pub fn build_social_token_exchange_body(
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Value {
    json!({
        "code": code,
        "code_verifier": code_verifier,
        "redirect_uri": redirect_uri,
    })
}

/// 解析 Kiro Portal `/oauth/token` 响应为 `KiroCredential`。
pub fn interpret_social_token_exchange(
    status: u16,
    body: &Value,
    login_provider: &str,
) -> Result<KiroCredential, PluginError> {
    if status >= 400 {
        let msg = extract_error_message(body, status, "Kiro 浏览器登录换取令牌失败");
        if status == 400 || status == 401 || status == 403 {
            return Err(PluginError::new("needs-reauth", msg));
        }
        return Err(PluginError::internal(msg));
    }
    let access = pick_str(body, &["accessToken", "access_token"])
        .ok_or_else(|| PluginError::internal("Kiro /oauth/token 响应缺少 accessToken"))?;
    let refresh = pick_str(body, &["refreshToken", "refresh_token"]).map(str::to_string);
    let profile_arn = pick_str(body, &["profileArn", "profile_arn"]).and_then(sanitize_profile_arn);
    let region = profile_arn
        .as_deref()
        .and_then(extract_region_from_profile_arn)
        .map(|r| normalize_kiro_region(r).to_string())
        .or_else(|| Some(DEFAULT_REGION.to_string()));
    Ok(KiroCredential {
        auth_kind: AuthKind::Social,
        access_token: access.to_string(),
        refresh_token: refresh,
        client_id: None,
        client_secret: None,
        region,
        auth_region: None,
        token_endpoint: None,
        scopes: None,
        expires_at: None,
        profile_arn,
        email: None,
        start_url: None,
        login_provider: normalize_login_provider(login_provider).map(str::to_string),
    })
}

/// 构造 AWS OIDC `/client/register` 请求载荷。
pub fn build_oidc_register_body() -> Value {
    json!({
        "clientName": "Kiro IDE",
        "clientType": "public",
        "scopes": [
            "codewhisperer:completions",
            "codewhisperer:analysis",
            "codewhisperer:conversations",
            "codewhisperer:transformations",
            "codewhisperer:taskassist"
        ]
    })
}

/// 解析 `/client/register` 响应。
pub fn interpret_oidc_register(status: u16, body: &Value) -> Result<OidcClient, PluginError> {
    if status >= 400 {
        let msg = extract_error_message(body, status, "注册 AWS OIDC 客户端失败");
        return Err(PluginError::internal(msg));
    }
    let client_id = pick_str(body, &["clientId", "client_id"])
        .ok_or_else(|| PluginError::internal("AWS OIDC /client/register 缺少 clientId"))?;
    let client_secret = pick_str(body, &["clientSecret", "client_secret"])
        .ok_or_else(|| PluginError::internal("AWS OIDC /client/register 缺少 clientSecret"))?;
    Ok(OidcClient {
        client_id: client_id.to_string(),
        client_secret: client_secret.to_string(),
    })
}

/// 构造 `/device_authorization` 请求体。
pub fn build_device_authorization_body(client: &OidcClient, start_url: &str) -> Value {
    json!({
        "clientId": client.client_id,
        "clientSecret": client.client_secret,
        "startUrl": start_url,
    })
}

/// 解析 `/device_authorization` 响应为 ZenPie 设备码载荷。
pub fn interpret_device_start(status: u16, body: &Value) -> Result<DeviceStart, PluginError> {
    if status >= 400 {
        let msg = extract_error_message(body, status, "发起 AWS Kiro 设备码授权失败");
        return Err(PluginError::internal(msg));
    }
    let device_code = pick_str(body, &["deviceCode", "device_code"])
        .ok_or_else(|| PluginError::internal("AWS OIDC /device_authorization 缺少 deviceCode"))?;
    let user_code = pick_str(body, &["userCode", "user_code"])
        .ok_or_else(|| PluginError::internal("AWS OIDC /device_authorization 缺少 userCode"))?;
    let verification_uri = pick_str(
        body,
        &[
            "verificationUriComplete",
            "verification_uri_complete",
            "verificationUri",
            "verification_uri",
        ],
    )
    .unwrap_or("https://device.sso.us-east-1.amazonaws.com/");
    let interval = body
        .get("interval")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
        .unwrap_or(5);
    let expires_in = body
        .get("expiresIn")
        .or_else(|| body.get("expires_in"))
        .and_then(Value::as_u64)
        .unwrap_or(600);

    Ok(DeviceStart {
        device_code: device_code.to_string(),
        public_payload: json!({
            "auth_id": device_code,
            "user_code": user_code,
            "verification_uri": verification_uri,
            "interval": interval,
            "expires_in": expires_in,
            "instructions": "请在浏览器打开 AWS 验证链接并确认一次性验证码完成 Kiro 登录。",
        }),
    })
}

/// 构造 OIDC `/token` 设备码轮询载荷。
pub fn build_device_token_poll_body(client: &OidcClient, device_code: &str) -> Value {
    json!({
        "clientId": client.client_id,
        "clientSecret": client.client_secret,
        "deviceCode": device_code,
        "grantType": "urn:ietf:params:oauth:grant-type:device_code",
    })
}

/// 构造 OIDC `/token` 刷新载荷。
pub fn build_oidc_refresh_body(client_id: &str, client_secret: &str, refresh_token: &str) -> Value {
    json!({
        "clientId": client_id,
        "clientSecret": client_secret,
        "refreshToken": refresh_token,
        "grantType": "refresh_token",
    })
}

/// 解析 OIDC `/token` 设备码轮询响应。
pub fn interpret_device_poll(
    status: u16,
    body: &Value,
    client: &OidcClient,
    region: &str,
    start_url: &str,
) -> DevicePollOutcome {
    if status < 400 {
        let Some(access) = pick_str(body, &["accessToken", "access_token"]) else {
            return DevicePollOutcome::Transient("AWS OIDC 响应缺少 accessToken".to_string());
        };
        let refresh = pick_str(body, &["refreshToken", "refresh_token"]).map(str::to_string);
        let is_builder = start_url
            .trim()
            .trim_end_matches('/')
            .eq_ignore_ascii_case(DEFAULT_START_URL);
        return DevicePollOutcome::Authorized(Box::new(KiroCredential {
            auth_kind: AuthKind::SsoOidc,
            access_token: access.to_string(),
            refresh_token: refresh,
            client_id: Some(client.client_id.clone()),
            client_secret: Some(client.client_secret.clone()),
            region: Some(normalize_kiro_region(region).to_string()),
            auth_region: Some(region.to_string()),
            token_endpoint: None,
            scopes: None,
            expires_at: None,
            profile_arn: default_profile_arn(AuthKind::SsoOidc, start_url),
            email: None,
            start_url: Some(start_url.to_string()),
            login_provider: Some(
                if is_builder {
                    "BuilderId"
                } else {
                    "Enterprise"
                }
                .to_string(),
            ),
        }));
    }
    let err_code = pick_str(body, &["error", "errorCode", "__type"])
        .unwrap_or("")
        .to_ascii_lowercase();
    if err_code.contains("authorization_pending") || err_code.contains("slow_down") {
        return DevicePollOutcome::Pending;
    }
    if err_code.contains("expired_token")
        || err_code.contains("access_denied")
        || err_code.contains("invalid_grant")
    {
        return DevicePollOutcome::Expired("AWS Kiro 设备码已过期或被取消，请重新发起登录".into());
    }
    DevicePollOutcome::Transient(extract_error_message(
        body,
        status,
        "轮询 AWS Kiro 设备码授权状态失败",
    ))
}

/// 解析 OIDC `refresh_token` 响应，保留原凭据里的 `client_id` / `profile_arn` / `region`。
pub fn interpret_idc_token(
    status: u16,
    body: &Value,
    previous: &KiroCredential,
) -> Result<KiroCredential, PluginError> {
    if status >= 400 {
        let code = pick_str(body, &["error", "errorCode"])
            .unwrap_or("")
            .to_ascii_lowercase();
        let msg = extract_error_message(body, status, "刷新 AWS Kiro OIDC 令牌失败");
        if status == 400 || status == 401 || code.contains("invalid_grant") {
            return Err(PluginError::new("needs-reauth", msg));
        }
        return Err(PluginError::internal(msg));
    }
    let access = pick_str(body, &["accessToken", "access_token"])
        .ok_or_else(|| PluginError::internal("AWS OIDC 刷新响应缺少 accessToken"))?;
    let refresh = pick_str(body, &["refreshToken", "refresh_token"])
        .map(str::to_string)
        .or_else(|| previous.refresh_token.clone());
    Ok(KiroCredential {
        auth_kind: AuthKind::SsoOidc,
        access_token: access.to_string(),
        refresh_token: refresh,
        client_id: previous.client_id.clone(),
        client_secret: previous.client_secret.clone(),
        region: previous.region.clone(),
        auth_region: previous.auth_region.clone(),
        token_endpoint: previous.token_endpoint.clone(),
        scopes: previous.scopes.clone(),
        expires_at: None,
        profile_arn: previous.profile_arn.clone(),
        email: previous.email.clone(),
        start_url: previous.start_url.clone(),
        login_provider: previous.login_provider.clone(),
    })
}

/// 解析 Kiro Desktop Social OAuth `/refreshToken` 响应。
pub fn interpret_social_refresh(
    status: u16,
    body: &Value,
    previous: &KiroCredential,
) -> Result<KiroCredential, PluginError> {
    if status >= 400 {
        let msg = extract_error_message(body, status, "刷新 Kiro 社交 OAuth 令牌失败");
        if status == 400 || status == 401 || status == 403 {
            return Err(PluginError::new("needs-reauth", msg));
        }
        return Err(PluginError::internal(msg));
    }
    let access = pick_str(body, &["accessToken", "access_token"])
        .ok_or_else(|| PluginError::internal("Kiro /refreshToken 响应缺少 accessToken"))?;
    let refresh = pick_str(body, &["refreshToken", "refresh_token"])
        .map(str::to_string)
        .or_else(|| previous.refresh_token.clone());
    let profile_arn = pick_str(body, &["profileArn", "profile_arn"])
        .and_then(sanitize_profile_arn)
        .or_else(|| previous.profile_arn.clone());
    let region = profile_arn
        .as_deref()
        .and_then(extract_region_from_profile_arn)
        .map(|r| normalize_kiro_region(r).to_string())
        .or_else(|| previous.region.clone());
    Ok(KiroCredential {
        auth_kind: AuthKind::Social,
        access_token: access.to_string(),
        refresh_token: refresh,
        client_id: None,
        client_secret: None,
        region,
        auth_region: None,
        token_endpoint: None,
        scopes: None,
        expires_at: None,
        profile_arn,
        email: previous.email.clone(),
        start_url: None,
        login_provider: previous.login_provider.clone(),
    })
}

/// 解析企业 External IdP 的表单刷新响应，保留原端点、client_id 与 scopes。
pub fn interpret_external_idp_refresh(
    status: u16,
    body: &Value,
    previous: &KiroCredential,
) -> Result<KiroCredential, PluginError> {
    if status >= 400 {
        let msg = extract_error_message(body, status, "刷新企业 External IdP 令牌失败");
        if status == 400 || status == 401 || status == 403 {
            return Err(PluginError::new("needs-reauth", msg));
        }
        return Err(PluginError::internal(msg));
    }
    let access = pick_str(body, &["access_token", "accessToken"])
        .ok_or_else(|| PluginError::internal("External IdP 刷新响应缺少 access_token"))?;
    let refresh = pick_str(body, &["refresh_token", "refreshToken"])
        .map(str::to_string)
        .or_else(|| previous.refresh_token.clone());
    Ok(KiroCredential {
        auth_kind: AuthKind::ExternalIdp,
        access_token: access.to_string(),
        refresh_token: refresh,
        client_id: previous.client_id.clone(),
        client_secret: previous.client_secret.clone(),
        region: previous.region.clone(),
        auth_region: previous.auth_region.clone(),
        token_endpoint: previous.token_endpoint.clone(),
        scopes: previous.scopes.clone(),
        expires_at: None,
        profile_arn: previous.profile_arn.clone(),
        email: previous.email.clone(),
        start_url: previous.start_url.clone(),
        login_provider: previous.login_provider.clone(),
    })
}

/// 将刷新响应的 `expiresIn` / `expires_in` 转为绝对过期时间；缺少时清空旧时间，避免反复刷新。
pub fn apply_refresh_expiry(cred: &mut KiroCredential, body: &Value, now: i64) {
    let seconds = pick_str(body, &["expiresIn", "expires_in"])
        .and_then(|raw| raw.parse::<i64>().ok())
        .or_else(|| {
            body.get("expiresIn")
                .or_else(|| body.get("expires_in"))
                .and_then(Value::as_i64)
        })
        .filter(|seconds| *seconds >= 0);
    cred.expires_at = seconds.and_then(|seconds| now.checked_add(seconds));
}

fn extract_error_message(body: &Value, status: u16, prefix: &str) -> String {
    let detail = pick_str(body, &["error_description", "message", "Message", "error"])
        .or_else(|| body.as_str().map(str::trim).filter(|s| !s.is_empty()));
    match detail {
        Some(d) => format!("{prefix}（HTTP {status}）：{d}"),
        None => format!("{prefix}（HTTP {status}）"),
    }
}
