//! Kiro 认证与凭据解析：
//! - AWS Builder ID / IAM Identity Center (`SSO_OIDC`) 设备码授权与刷新；
//! - Kiro Desktop 社交 OAuth (`EXTERNAL_IDP`) `kiro-auth-token.json` 导入与刷新；
//! - Kiro API Key (`ksk_...`, `API_KEY`)。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::non_empty_str;
use zenpie_plugins_kit::sha256_hex_prefix;

use crate::{BUILDER_ID_PROFILE_ARN, DEFAULT_REGION, DEFAULT_START_URL};

/// Kiro 认证类型，决定请求头 `tokentype` 与令牌刷新路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    /// AWS Builder ID / IAM Identity Center OIDC 令牌。
    SsoOidc,
    /// Kiro Desktop 社交登录（Google / GitHub）OAuth 令牌。
    Social,
    /// Kiro `ksk_...` API Key。
    ApiKey,
}

impl AuthKind {
    /// 序列化标签。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SsoOidc => "sso_oidc",
            Self::Social => "social",
            Self::ApiKey => "api_key",
        }
    }

    /// Kiro 服务端 `tokentype` 请求头取值。
    pub const fn token_type_header(self) -> &'static str {
        match self {
            Self::SsoOidc => "SSO_OIDC",
            Self::Social => "EXTERNAL_IDP",
            Self::ApiKey => "API_KEY",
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
    /// AWS 区域（`us-east-1` / `eu-central-1`）。
    pub region: Option<String>,
    /// CodeWhisperer / Kiro Profile ARN。
    pub profile_arn: Option<String>,
    /// 可选账号邮箱（用于配额/UI 展示）。
    pub email: Option<String>,
    /// 可选 `startUrl`（区分 Builder ID 与企业 IdC）。
    pub start_url: Option<String>,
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
            AuthKind::SsoOidc => {
                self.refresh_token.is_some()
                    && self.client_id.is_some()
                    && self.client_secret.is_some()
            }
        }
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
        if let Some(arn) = &self.profile_arn {
            obj.insert("profile_arn".into(), json!(arn));
        }
        if let Some(email) = &self.email {
            obj.insert("email".into(), json!(email));
        }
        if let Some(url) = &self.start_url {
            obj.insert("start_url".into(), json!(url));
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
    Authorized(KiroCredential),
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

fn pick_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| non_empty_str(obj, k))
}

/// 解析 KeyPool 中的原始字符串凭据（支持 `ksk_...` API Key、原始 Bearer 令牌或 JSON 对象）。
pub fn parse_credential(raw: &str) -> Result<KiroCredential, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::invalid_input("Kiro 凭据不能为空"));
    }
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|_| PluginError::invalid_input("Kiro JSON 凭据格式无效"))?;
        return parse_credential_json(&val);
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
            profile_arn: None,
            email: None,
            start_url: None,
        });
    }
    Ok(KiroCredential {
        auth_kind: AuthKind::Social,
        access_token: token.to_string(),
        refresh_token: None,
        client_id: None,
        client_secret: None,
        region: None,
        profile_arn: None,
        email: None,
        start_url: None,
    })
}

/// 从 JSON 凭据（ZenPie 标准格式或本机 `~/.aws/sso/cache/kiro-auth-token.json`）解析 `KiroCredential`。
pub fn parse_credential_json(v: &Value) -> Result<KiroCredential, PluginError> {
    if !v.is_object() {
        return Err(PluginError::invalid_input("Kiro JSON 凭据必须是对象"));
    }
    let access_token = pick_str(v, &["access_token", "accessToken", "api_key", "apiKey"])
        .ok_or_else(|| {
            PluginError::invalid_input(
                "Kiro 凭据缺少 `access_token`（或 `accessToken` / `api_key`）",
            )
        })?
        .to_string();
    let refresh_token = pick_str(v, &["refresh_token", "refreshToken"]).map(str::to_string);
    let client_id = pick_str(v, &["client_id", "clientId"]).map(str::to_string);
    let client_secret = pick_str(v, &["client_secret", "clientSecret"]).map(str::to_string);
    let region =
        pick_str(v, &["region", "idcRegion"]).map(|r| normalize_kiro_region(r).to_string());
    let profile_arn = pick_str(v, &["profile_arn", "profileArn"]).map(str::to_string);
    let email = pick_str(v, &["email"]).map(str::to_string);
    let start_url = pick_str(v, &["start_url", "startUrl"]).map(str::to_string);

    let explicit_kind = pick_str(v, &["auth_type", "authMethod", "auth_method"]);
    let auth_kind = match explicit_kind.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("api_key" | "apikey") => AuthKind::ApiKey,
        Some("sso_oidc" | "idc" | "builder_id" | "builder-id") => AuthKind::SsoOidc,
        Some("social" | "external_idp" | "desktop") => AuthKind::Social,
        _ if access_token.starts_with("ksk_") => AuthKind::ApiKey,
        _ if client_id.is_some() && client_secret.is_some() => AuthKind::SsoOidc,
        _ => AuthKind::Social,
    };

    Ok(KiroCredential {
        auth_kind,
        access_token,
        refresh_token,
        client_id,
        client_secret,
        region,
        profile_arn,
        email,
        start_url,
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
        return DevicePollOutcome::Authorized(KiroCredential {
            auth_kind: AuthKind::SsoOidc,
            access_token: access.to_string(),
            refresh_token: refresh,
            client_id: Some(client.client_id.clone()),
            client_secret: Some(client.client_secret.clone()),
            region: Some(normalize_kiro_region(region).to_string()),
            profile_arn: default_profile_arn(AuthKind::SsoOidc, start_url),
            email: None,
            start_url: Some(start_url.to_string()),
        });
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
        profile_arn: previous.profile_arn.clone(),
        email: previous.email.clone(),
        start_url: previous.start_url.clone(),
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
        .map(str::to_string)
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
        profile_arn,
        email: previous.email.clone(),
        start_url: None,
    })
}

fn extract_error_message(body: &Value, status: u16, prefix: &str) -> String {
    let detail = pick_str(body, &["error_description", "message", "Message", "error"])
        .or_else(|| body.as_str().map(str::trim).filter(|s| !s.is_empty()));
    match detail {
        Some(d) => format!("{prefix}（HTTP {status}）：{d}"),
        None => format!("{prefix}（HTTP {status}）"),
    }
}
