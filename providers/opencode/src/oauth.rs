//! OpenCode Console OAuth 2.1 设备码登录（RFC 8628）与令牌刷新纯函数。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::oauth::{
    check_ascii_token, extract_oauth_error_detail, non_empty_value_str, parse_interval_secs,
};

use crate::OAUTH_CLIENT_ID;

pub const DEVICE_TOKEN_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
pub const REFRESH_TOKEN_GRANT: &str = "refresh_token";
pub const EXPIRY_LEAD_SECS: u64 = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthCredential {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub org_id: Option<String>,
    pub expires_at: Option<u64>,
    pub scope: Option<String>,
}

impl OAuthCredential {
    pub fn seed_hash(&self) -> String {
        let seed = self.refresh_token.as_deref().unwrap_or(&self.access_token);
        zenpie_plugins_kit::sha256_hex_prefix(seed)
    }

    pub fn is_expired(&self, now_unix_secs: u64) -> bool {
        self.expires_at.is_some_and(|exp| {
            now_unix_secs > 0 && exp <= now_unix_secs.saturating_add(EXPIRY_LEAD_SECS)
        })
    }

    pub fn bearer_token(&self) -> &str {
        &self.access_token
    }

    pub fn org_id(&self) -> Option<&str> {
        self.org_id.as_deref()
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("auth_type".into(), json!("oauth"));
        obj.insert("access_token".into(), json!(self.access_token));
        obj.insert("token_type".into(), json!("Bearer"));
        if let Some(rt) = &self.refresh_token {
            obj.insert("refresh_token".into(), json!(rt));
        }
        if let Some(org) = &self.org_id {
            obj.insert("org_id".into(), json!(org));
        }
        if let Some(exp) = self.expires_at {
            obj.insert("expires_at".into(), json!(exp));
        }
        if let Some(scope) = &self.scope {
            obj.insert("scope".into(), json!(scope));
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredCredential {
    ApiKey(String),
    OAuth(OAuthCredential),
}

impl StoredCredential {
    pub fn bearer_token(&self) -> &str {
        match self {
            Self::ApiKey(k) => k,
            Self::OAuth(o) => &o.access_token,
        }
    }

    pub fn org_id(&self) -> Option<&str> {
        match self {
            Self::ApiKey(_) => None,
            Self::OAuth(o) => o.org_id.as_deref(),
        }
    }
}

pub fn check_api_key(raw: &str) -> Result<String, PluginError> {
    check_ascii_token(raw, "OpenCode Console API 密钥")
}

pub fn parse_credential_json(v: &Value) -> Result<StoredCredential, PluginError> {
    if let Some(access) = non_empty_value_str(v.get("access_token")) {
        let refresh_token = non_empty_value_str(v.get("refresh_token"));
        return Ok(StoredCredential::OAuth(OAuthCredential {
            access_token: check_api_key(&access)?,
            refresh_token: refresh_token.map(|rt| check_api_key(&rt)).transpose()?,
            org_id: non_empty_value_str(v.get("org_id")),
            expires_at: parse_unix_secs(v.get("expires_at")),
            scope: non_empty_value_str(v.get("scope")),
        }));
    }
    if let Some(key) = non_empty_value_str(v.get("api_key")) {
        return Ok(StoredCredential::ApiKey(check_api_key(&key)?));
    }
    Err(PluginError::new(
        "needs-reauth",
        "OpenCode 凭据缺少 access_token 或 api_key，请重新登录或填写 API 密钥",
    ))
}

pub fn parse_credential(secret: &str) -> Result<StoredCredential, PluginError> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err(PluginError::new(
            "unauthorized",
            "OpenCode 凭据为空，请填入 Console API 密钥（oc_sk_...）或完成设备码登录",
        ));
    }
    if trimmed.starts_with('{') {
        let v: Value = serde_json::from_str(trimmed)
            .map_err(|_| PluginError::new("unauthorized", "OpenCode OAuth 凭据 JSON 格式损坏"))?;
        return parse_credential_json(&v);
    }
    Ok(StoredCredential::ApiKey(check_api_key(trimmed)?))
}

fn parse_unix_secs(v: Option<&Value>) -> Option<u64> {
    let raw = v?;
    if let Some(n) = raw.as_u64().filter(|&n| n > 0) {
        return Some(if n > 100_000_000_000 { n / 1000 } else { n });
    }
    raw.as_str()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .map(|n| if n > 100_000_000_000 { n / 1000 } else { n })
}

pub fn device_authorization_url(server: &str) -> String {
    format!("{}/auth/device/code", server.trim_end_matches('/'))
}

pub fn device_token_url(server: &str) -> String {
    format!("{}/auth/device/token", server.trim_end_matches('/'))
}

pub fn build_device_auth_body() -> Value {
    json!({"client_id": OAUTH_CLIENT_ID, "supports_org_scope": true})
}

pub fn build_device_token_body(device_code: &str) -> Value {
    json!({"grant_type": DEVICE_TOKEN_GRANT, "device_code": device_code, "client_id": OAUTH_CLIENT_ID})
}

pub fn build_refresh_token_body(refresh_token: &str) -> Value {
    json!({"grant_type": REFRESH_TOKEN_GRANT, "refresh_token": refresh_token, "client_id": OAUTH_CLIENT_ID})
}

pub struct DeviceAuthStart {
    pub auth_id: String,
    pub device_code: String,
    pub public_payload: Value,
}

pub fn interpret_device_auth_start(
    status: u16,
    body: &Value,
) -> Result<DeviceAuthStart, PluginError> {
    if status >= 400 {
        return Err(PluginError::internal(format!(
            "OpenCode 设备码申请失败（HTTP {status}）：{}",
            extract_oauth_error_detail(body).unwrap_or_else(|| body.to_string())
        )));
    }
    let device_code = non_empty_value_str(body.get("device_code"))
        .ok_or_else(|| PluginError::internal("OpenCode 设备码响应缺少 device_code"))?;
    let user_code = non_empty_value_str(body.get("user_code")).unwrap_or_default();
    let verification_uri = non_empty_value_str(body.get("verification_uri_complete"))
        .or_else(|| non_empty_value_str(body.get("verification_uri")))
        .unwrap_or_else(|| "https://opencode.ai/console".into());
    let verification_uri = if verification_uri.starts_with('/') {
        format!("https://opencode.ai{verification_uri}")
    } else {
        verification_uri
    };
    if !verification_uri.starts_with("https://opencode.ai/") {
        return Err(PluginError::internal("OpenCode 返回了非官方验证链接"));
    }
    let interval = parse_interval_secs(body.get("interval"), 5);
    let expires_in = body
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(600);
    let auth_id = zenpie_plugins_kit::sha256_hex_prefix(&device_code);
    Ok(DeviceAuthStart {
        auth_id: auth_id[..24].to_string(),
        device_code,
        public_payload: json!({
            "user_code": user_code,
            "verification_uri": verification_uri,
            "verification_uri_complete": body.get("verification_uri_complete").cloned().unwrap_or(Value::Null),
            "interval": interval,
            "expires_in": expires_in,
        }),
    })
}

pub enum DeviceTokenPoll {
    Approved(OAuthCredential),
    Pending,
    Expired(String),
    Transient(String),
}

pub fn interpret_device_token_poll(
    status: u16,
    body: &Value,
    now_unix_secs: u64,
) -> Result<DeviceTokenPoll, PluginError> {
    if non_empty_value_str(body.get("access_token")).is_some() {
        return Ok(DeviceTokenPoll::Approved(parse_token_response(
            body,
            now_unix_secs,
            None,
        )?));
    }
    if let Some(err) = non_empty_value_str(body.get("error")) {
        return match err.as_str() {
            "authorization_pending" => Ok(DeviceTokenPoll::Pending),
            "slow_down" => Ok(DeviceTokenPoll::Pending),
            "expired_token" | "access_denied" => Ok(DeviceTokenPoll::Expired(format!(
                "OpenCode 设备码授权已失效（{err}），请重新发起登录"
            ))),
            _ => Ok(DeviceTokenPoll::Transient(format!(
                "OpenCode 设备码轮询返回错误：{err}"
            ))),
        };
    }
    if status >= 500 {
        return Ok(DeviceTokenPoll::Transient(format!(
            "OpenCode 令牌服务暂时不可用（HTTP {status}）"
        )));
    }
    if status >= 400 {
        return Ok(DeviceTokenPoll::Expired(
            extract_oauth_error_detail(body).unwrap_or_else(|| format!("HTTP {status}")),
        ));
    }
    Ok(DeviceTokenPoll::Pending)
}

pub fn interpret_refresh_response(
    status: u16,
    body: &Value,
    current: &OAuthCredential,
    now_unix_secs: u64,
) -> Result<OAuthCredential, PluginError> {
    if status >= 400 {
        let err = non_empty_value_str(body.get("error")).unwrap_or_default();
        if status == 400 || status == 401 || err == "invalid_grant" {
            return Err(PluginError::new(
                "needs-reauth",
                "OpenCode 登录会话已失效，请重新进行设备码登录",
            ));
        }
        return Err(PluginError::internal(format!(
            "OpenCode 令牌刷新失败（HTTP {status}）：{}",
            extract_oauth_error_detail(body).unwrap_or_else(|| body.to_string())
        )));
    }
    parse_token_response(body, now_unix_secs, current.refresh_token.clone()).map_err(|e| {
        if e.message.contains("access_token") {
            PluginError::new(
                "needs-reauth",
                "OpenCode 刷新响应缺少 access_token，请重新登录",
            )
        } else {
            e
        }
    })
}

fn parse_token_response(
    body: &Value,
    now_unix_secs: u64,
    fallback_refresh: Option<String>,
) -> Result<OAuthCredential, PluginError> {
    let access_token = non_empty_value_str(body.get("access_token"))
        .ok_or_else(|| PluginError::internal("OpenCode 令牌响应缺少 access_token"))?;
    let access_token = check_api_key(&access_token)?;
    let refresh_token = non_empty_value_str(body.get("refresh_token"))
        .map(|rt| check_api_key(&rt))
        .transpose()?
        .or(fallback_refresh);
    let org_id = non_empty_value_str(body.get("org_id"));
    let expires_at = body
        .get("expires_in")
        .and_then(Value::as_u64)
        .filter(|&s| s > 0)
        .filter(|_| now_unix_secs > 0)
        .map(|s| now_unix_secs.saturating_add(s));
    Ok(OAuthCredential {
        access_token,
        refresh_token,
        org_id,
        expires_at,
        scope: non_empty_value_str(body.get("scope")),
    })
}
