//! Kimi Code OAuth 设备码登录（RFC 8628）、`X-Msh-*` 设备标识头、凭据解析与令牌刷新纯函数。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{form_urlencoded, header, sha256_hex_prefix};

use crate::{ProviderSpec, check_key};

/// Kimi Code CLI 官方公开 OAuth Client ID。
pub const DEFAULT_OAUTH_CLIENT_ID: &str = "17e5f671-d194-4dfb-9706-5516cb48c098";
/// `X-Msh-Platform` 客户端平台标识。
pub const MSH_PLATFORM: &str = "kimi_cli";
/// `X-Msh-Version` 客户端版本标识。
pub const MSH_VERSION: &str = "1.12.0";
/// OAuth 模式发往 Kimi Coding 端点的默认 `User-Agent`。
pub const KIMI_CLI_USER_AGENT: &str = "KimiCLI/1.12.0";

/// OAuth 设备码凭据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthCredential {
    /// 短期访问令牌（Bearer）。
    pub access_token: String,
    /// 长期刷新令牌。
    pub refresh_token: Option<String>,
    /// 设备唯一标识（写入 `X-Msh-Device-Id`）。
    pub device_id: Option<String>,
    /// 登录时使用的 OAuth 主机根地址（刷新时保持一致）。
    pub oauth_host: Option<String>,
    /// 授权范围。
    pub scope: Option<String>,
}

impl OAuthCredential {
    /// 计算凭据指纹，校验隔离存储里的刷新缓存是否对应当前 KeyPool 条目。
    pub fn seed_hash(&self) -> String {
        let seed = self
            .refresh_token
            .as_deref()
            .unwrap_or(self.access_token.as_str());
        sha256_hex_prefix(seed)
    }

    /// 序列化为写入 KeyPool 的规范 JSON。
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("auth_type".into(), json!("oauth"));
        obj.insert("access_token".into(), json!(self.access_token));
        obj.insert("token_type".into(), json!("Bearer"));
        if let Some(rt) = &self.refresh_token {
            obj.insert("refresh_token".into(), json!(rt));
        }
        if let Some(did) = &self.device_id {
            obj.insert("device_id".into(), json!(did));
        }
        if let Some(host) = &self.oauth_host {
            obj.insert("oauth_host".into(), json!(host));
        }
        if let Some(scope) = &self.scope {
            obj.insert("scope".into(), json!(scope));
        }
        Value::Object(obj)
    }
}

/// KeyPool 中保存的 Kimi 凭据（同时兼容传统 API Key 与 Kimi Code OAuth JSON）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredCredential {
    /// 传统 API Key（`sk-...`）。
    ApiKey(String),
    /// Kimi Code OAuth 凭据。
    OAuth(OAuthCredential),
}

fn non_empty_string(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 从 JSON 对象解析 Kimi 凭据（支持 OAuth JSON 或 `{api_key}` 对象）。
pub fn parse_credential_json(v: &Value) -> Result<StoredCredential, PluginError> {
    if let Some(access_raw) = non_empty_string(v.get("access_token")) {
        let access_token = check_key(&access_raw)?;
        let refresh_token = match non_empty_string(v.get("refresh_token")) {
            Some(rt) => Some(check_key(&rt)?),
            None => None,
        };
        return Ok(StoredCredential::OAuth(OAuthCredential {
            access_token,
            refresh_token,
            device_id: non_empty_string(v.get("device_id")),
            oauth_host: non_empty_string(v.get("oauth_host"))
                .map(|s| s.trim_end_matches('/').to_string()),
            scope: non_empty_string(v.get("scope")),
        }));
    }
    if let Some(api_key) = non_empty_string(v.get("api_key")) {
        return Ok(StoredCredential::ApiKey(check_key(&api_key)?));
    }
    Err(PluginError::new(
        "needs-reauth",
        "Kimi OAuth 凭据缺少 access_token，请重新完成设备码登录或填入 API 密钥",
    ))
}

/// 解析 KeyPool 取出的凭据字符串：JSON 对象按 OAuth 解析，普通字符串按 API Key 解析。
pub fn parse_credential(secret: &str) -> Result<StoredCredential, PluginError> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err(PluginError::new(
            "unauthorized",
            "Moonshot Kimi 凭据不能为空，请配置 API 密钥或完成 Kimi Code OAuth 登录",
        ));
    }
    if trimmed.starts_with('{') {
        let v: Value = serde_json::from_str(trimmed)
            .map_err(|_| PluginError::new("unauthorized", "Kimi OAuth 凭据 JSON 格式损坏"))?;
        return parse_credential_json(&v);
    }
    Ok(StoredCredential::ApiKey(check_key(trimmed)?))
}

/// 校验该渠道与 `method` 是否支持 Kimi Code OAuth 设备码登录。
pub fn validate_oauth_authorize(spec: &ProviderSpec, method: &str) -> Result<(), PluginError> {
    if !spec.is_coding {
        return Err(PluginError::unsupported(format!(
            "`{}` 是 Moonshot 开放平台按量付费渠道，仅支持 API 密钥；OAuth 设备码登录请使用 `kimi-code-cn` 或 `kimi-code-global`",
            spec.id
        )));
    }
    let m = method.trim().to_ascii_lowercase();
    if m.is_empty() || matches!(m.as_str(), "device_code" | "device-code" | "oauth") {
        Ok(())
    } else {
        Err(PluginError::invalid_input(format!(
            "`{}` 不支持 `{m}` 登录方式（支持 `device_code` 设备码登录，或直接配置 API 密钥）",
            spec.id
        )))
    }
}

/// 解析该渠道使用的 OAuth 主机根地址（优先读取 `<provider-id>.oauth_host`，其次顶层 `oauth_host`，最后渠道默认值）。
pub fn resolve_oauth_host(settings: &Value, spec: &ProviderSpec) -> String {
    settings
        .get(spec.id)
        .and_then(|s| s.get("oauth_host"))
        .or_else(|| settings.get("oauth_host"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(spec.oauth_host)
        .trim_end_matches('/')
        .to_string()
}

/// 解析 OAuth `client_id`（默认使用 Kimi Code CLI 官方公开 Client ID）。
pub fn resolve_oauth_client_id(settings: &Value, spec: &ProviderSpec) -> String {
    settings
        .get(spec.id)
        .and_then(|s| s.get("oauth_client_id"))
        .or_else(|| settings.get("oauth_client_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_OAUTH_CLIENT_ID)
        .to_string()
}

/// Kimi Code 设备码授权启动端点。
pub fn device_authorization_url(oauth_host: &str) -> String {
    format!(
        "{}/api/oauth/device_authorization",
        oauth_host.trim_end_matches('/')
    )
}

/// Kimi Code OAuth 令牌轮询与刷新端点。
pub fn oauth_token_url(oauth_host: &str) -> String {
    format!("{}/api/oauth/token", oauth_host.trim_end_matches('/'))
}

/// 构造发往 Kimi OAuth / Coding 后端的 `X-Msh-*` 客户端标识头（纯 ASCII）。
pub fn msh_headers(device_id: &str) -> Vec<Value> {
    vec![
        header("user-agent", KIMI_CLI_USER_AGENT),
        header("x-msh-platform", MSH_PLATFORM),
        header("x-msh-version", MSH_VERSION),
        header("x-msh-device-name", "zenpie"),
        header("x-msh-device-model", "ZenPie"),
        header("x-msh-os-version", "1.0.0"),
        header("x-msh-device-id", device_id),
    ]
}

/// 构造设备码申请表单。
pub fn build_device_auth_body(client_id: &str) -> String {
    form_urlencoded(&[("client_id", client_id)])
}

/// 构造设备码轮询换令牌表单。
pub fn build_device_token_body(client_id: &str, device_code: &str) -> String {
    form_urlencoded(&[
        ("client_id", client_id),
        ("device_code", device_code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ])
}

/// 构造 `refresh_token` 刷新表单。
pub fn build_refresh_token_body(client_id: &str, refresh_token: &str) -> String {
    form_urlencoded(&[
        ("client_id", client_id),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ])
}

/// 设备码启动解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAuthStart {
    /// 设备授权会话码（作为 `auth_id`）。
    pub device_code: String,
    /// 展示给宿主登录弹窗的公开载荷。
    pub public_payload: Value,
}

/// 解析 `POST /api/oauth/device_authorization` 响应。
pub fn interpret_device_auth_start(
    status: u16,
    body: &Value,
) -> Result<DeviceAuthStart, PluginError> {
    if status >= 400 {
        let detail = extract_error_detail(body)
            .unwrap_or_else(|| format!("申请 Kimi Code 设备码失败：HTTP {status}"));
        return Err(PluginError::internal(detail));
    }
    let device_code = non_empty_string(body.get("device_code"))
        .ok_or_else(|| PluginError::internal("Kimi Code 设备码响应缺少 device_code"))?;
    let user_code = non_empty_string(body.get("user_code"))
        .ok_or_else(|| PluginError::internal("Kimi Code 设备码响应缺少 user_code"))?;
    let verification_uri = non_empty_string(body.get("verification_uri"))
        .or_else(|| non_empty_string(body.get("verification_uri_complete")))
        .ok_or_else(|| PluginError::internal("Kimi Code 设备码响应缺少 verification_uri"))?;
    let verification_uri_complete = non_empty_string(body.get("verification_uri_complete"));
    let interval = body
        .get("interval")
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(2, 15);
    let expires_in = body
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(600);

    let mut payload = json!({
        "auth_id": device_code,
        "user_code": user_code,
        "verification_uri": verification_uri,
        "interval": interval,
        "expires_in": expires_in,
        "instructions": "请在浏览器打开授权链接并确认登录 Kimi Code 账号，完成后 ZenPie 会自动保存凭据。",
    });
    if let Some(complete) = verification_uri_complete {
        payload["verification_uri_complete"] = json!(complete);
    }
    Ok(DeviceAuthStart {
        device_code,
        public_payload: payload,
    })
}

/// 设备码轮询解释结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceTokenPoll {
    /// 等待用户在浏览器确认授权。
    Pending,
    /// 授权成功并拿到 OAuth 凭据。
    Approved(OAuthCredential),
    /// 设备码过期或用户拒绝授权。
    Expired(String),
    /// 其它临时错误。
    Transient(String),
}

fn extract_error_detail(body: &Value) -> Option<String> {
    let desc = non_empty_string(body.get("error_description"))
        .or_else(|| non_empty_string(body.get("message")))
        .or_else(|| non_empty_string(body.pointer("/error/message")));
    let code = non_empty_string(body.get("error"))
        .or_else(|| non_empty_string(body.pointer("/error/code")));
    match (code, desc) {
        (Some(c), Some(d)) if c != d => Some(format!("{d}（{c}）")),
        (Some(c), _) => Some(c),
        (None, Some(d)) => Some(d),
        (None, None) => None,
    }
}

/// 解析 `POST /api/oauth/token`（`device_code` 轮询）响应。
pub fn interpret_device_token_poll(
    status: u16,
    body: &Value,
    device_id: &str,
    oauth_host: &str,
) -> DeviceTokenPoll {
    if status == 429 {
        return DeviceTokenPoll::Pending;
    }
    if let Some(access_raw) = non_empty_string(body.get("access_token"))
        && status < 400
    {
        let Ok(access_token) = check_key(&access_raw) else {
            return DeviceTokenPoll::Transient("Kimi Code 返回的 access_token 格式无效".into());
        };
        let refresh_token =
            non_empty_string(body.get("refresh_token")).and_then(|rt| check_key(&rt).ok());
        return DeviceTokenPoll::Approved(OAuthCredential {
            access_token,
            refresh_token,
            device_id: Some(device_id.to_string()),
            oauth_host: Some(oauth_host.trim_end_matches('/').to_string()),
            scope: non_empty_string(body.get("scope")),
        });
    }

    let err_code = non_empty_string(body.get("error"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    match err_code.as_str() {
        "authorization_pending" | "slow_down" => DeviceTokenPoll::Pending,
        "expired_token" | "access_denied" => DeviceTokenPoll::Expired(format!(
            "Kimi Code 设备码授权未完成（{err_code}），请重新登录"
        )),
        _ => {
            let detail = extract_error_detail(body)
                .unwrap_or_else(|| format!("换取 Kimi Code OAuth 令牌失败：HTTP {status}"));
            if status == 400 && detail.to_ascii_lowercase().contains("pending") {
                DeviceTokenPoll::Pending
            } else {
                DeviceTokenPoll::Transient(detail)
            }
        }
    }
}

/// 解析 `POST /api/oauth/token`（`refresh_token` 刷新）响应。
pub fn interpret_refresh_response(
    status: u16,
    body: &Value,
    current: &OAuthCredential,
) -> Result<OAuthCredential, PluginError> {
    if status >= 400 {
        let code = non_empty_string(body.get("error"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let detail = extract_error_detail(body)
            .unwrap_or_else(|| format!("刷新 Kimi Code OAuth 令牌失败：HTTP {status}"));
        if status == 401
            || matches!(
                code.as_str(),
                "invalid_grant" | "invalid_token" | "expired_token" | "access_denied"
            )
        {
            return Err(PluginError::new(
                "needs-reauth",
                format!("Kimi Code 登录已失效（{detail}），请重新通过设备码登录"),
            ));
        }
        return Err(PluginError::internal(detail));
    }
    let access_raw = non_empty_string(body.get("access_token"))
        .ok_or_else(|| PluginError::internal("Kimi Code 刷新令牌响应缺少 access_token"))?;
    let access_token = check_key(&access_raw)?;
    let refresh_token = match non_empty_string(body.get("refresh_token")) {
        Some(rt) => Some(check_key(&rt)?),
        None => current.refresh_token.clone(),
    };
    Ok(OAuthCredential {
        access_token,
        refresh_token,
        device_id: current.device_id.clone(),
        oauth_host: current.oauth_host.clone(),
        scope: non_empty_string(body.get("scope")).or_else(|| current.scope.clone()),
    })
}
