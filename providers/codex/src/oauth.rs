//! ChatGPT Codex OAuth（设备码 + 浏览器 PKCE）、JWT 账号解析与凭据刷新纯函数。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::oauth::{
    check_ascii_token, extract_oauth_error_detail, non_empty_value_str as non_empty_string,
    parse_interval_secs, parse_pkce_callback_input as kit_parse_pkce_callback_input,
};
use zenpie_plugins_kit::{
    b64url_decode, b64url_encode, form_urlencoded, parse_utc_datetime_to_unix_secs, percent_encode,
    sha256_digest, sha256_hex_prefix,
};

use crate::{DEFAULT_ORIGINATOR, DEFAULT_PKCE_REDIRECT_URI};

/// 主动续期提前量（秒）：距离 JWT `exp` 不足 5 分钟时提前刷新，避免请求中撞上过期。
pub const PROACTIVE_REFRESH_LEAD_SECS: u64 = 300;
/// `refresh_reason`：访问令牌即将过期触发的主动刷新。
pub const REFRESH_REASON_PROACTIVE: &str = "proactive_expiry";
/// `refresh_reason`：上游返回 401 触发的恢复刷新。
pub const REFRESH_REASON_UNAUTHORIZED: &str = "unauthorized_recovery";
/// `refresh_reason`：显式调用 `refresh` 未指定原因时的默认值。
pub const REFRESH_REASON_FORCED: &str = "forced";

/// 支持的 ChatGPT Codex OAuth 授权方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthMethod {
    /// 设备码轮询流程（`auth.openai.com/codex/device`）。
    DeviceCode,
    /// 浏览器 PKCE 授权码回填流程（`auth.openai.com/oauth/authorize`）。
    Pkce,
}

/// 解析 `authorize` 的 `method` 参数。
pub fn resolve_oauth_method(method: &str) -> Result<OAuthMethod, PluginError> {
    let m = method.trim().to_ascii_lowercase();
    match m.as_str() {
        "" | "device_code" | "device-code" | "device" => Ok(OAuthMethod::DeviceCode),
        "oauth" | "pkce" | "browser" => Ok(OAuthMethod::Pkce),
        other => Err(PluginError::invalid_input(format!(
            "ChatGPT Codex 不支持 `{other}` 登录方式（可用：`device_code` 设备码登录或 `oauth` 浏览器账号登录）"
        ))),
    }
}

/// 从 JWT 中解析出的 ChatGPT 账号元数据（无需验签，仅提取 payload 字段）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JwtClaims {
    /// ChatGPT 账号 / 工作区 ID（用于 `ChatGPT-Account-ID` 请求头）。
    pub account_id: Option<String>,
    /// 账号邮箱（若存在）。
    pub email: Option<String>,
    /// 订阅计划类型（如 `plus` / `pro` / `team`）。
    pub plan_type: Option<String>,
    /// JWT 过期时间（Unix 秒，来自顶层 `exp` claim）。
    pub exp: Option<u64>,
}

/// 解码 JWT payload，提取 `chatgpt_account_id`、`email`、`chatgpt_plan_type` 与 `exp`。
pub fn decode_jwt_claims(jwt: &str) -> JwtClaims {
    let mut parts = jwt.trim().split('.');
    let Some(_header) = parts.next() else {
        return JwtClaims::default();
    };
    let Some(payload_b64) = parts.next() else {
        return JwtClaims::default();
    };
    let Some(raw) = b64url_decode(payload_b64) else {
        return JwtClaims::default();
    };
    let Ok(payload) = serde_json::from_slice::<Value>(&raw) else {
        return JwtClaims::default();
    };
    let auth_ns = payload.get("https://api.openai.com/auth");
    let profile_ns = payload.get("https://api.openai.com/profile");

    let account_id = non_empty_string(auth_ns.and_then(|a| a.get("chatgpt_account_id")))
        .or_else(|| non_empty_string(auth_ns.and_then(|a| a.get("chatgpt_account_user_id"))))
        .or_else(|| non_empty_string(payload.get("chatgpt_account_id")))
        .or_else(|| non_empty_string(payload.get("account_id")));
    let email = non_empty_string(profile_ns.and_then(|p| p.get("email")))
        .or_else(|| non_empty_string(payload.get("email")));
    let plan_type = non_empty_string(auth_ns.and_then(|a| a.get("chatgpt_plan_type")))
        .or_else(|| non_empty_string(payload.get("chatgpt_plan_type")));
    let exp = parse_positive_unix_secs(payload.get("exp"));

    JwtClaims {
        account_id,
        email,
        plan_type,
        exp,
    }
}

fn parse_positive_unix_secs(v: Option<&Value>) -> Option<u64> {
    let raw = v?;
    if let Some(n) = raw.as_u64() {
        return (n > 0).then_some(n);
    }
    if let Some(n) = raw.as_i64() {
        return (n > 0).then_some(n as u64);
    }
    if let Some(f) = raw.as_f64()
        && f.is_finite()
        && f > 0.0
    {
        return Some(f as u64);
    }
    if let Some(s) = raw.as_str() {
        let trimmed = s.trim();
        if let Ok(n) = trimmed.parse::<u64>() {
            return (n > 0).then_some(n);
        }
        return parse_utc_datetime_to_unix_secs(trimmed)
            .filter(|&ts| ts > 0)
            .map(|ts| ts as u64);
    }
    None
}

/// 合并两个 JWT claim 源（优先取主源非空字段）。
fn merge_claims(primary: JwtClaims, fallback: JwtClaims) -> JwtClaims {
    JwtClaims {
        account_id: primary.account_id.or(fallback.account_id),
        email: primary.email.or(fallback.email),
        plan_type: primary.plan_type.or(fallback.plan_type),
        exp: primary.exp.or(fallback.exp),
    }
}

/// 保存在 KeyPool 里的 Codex OAuth 凭据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCredential {
    /// 短期 OAuth 访问令牌（JWT）。
    pub access_token: String,
    /// 用于自动刷新的长期刷新令牌（手动粘贴裸 access_token 时可为空）。
    pub refresh_token: Option<String>,
    /// `ChatGPT-Account-ID` 账号标识。
    pub account_id: Option<String>,
    /// 账号邮箱。
    pub email: Option<String>,
    /// 订阅类型。
    pub plan_type: Option<String>,
    /// 访问令牌过期时间戳（Unix 秒，优先取 JWT `exp`）。
    pub expires_at: Option<u64>,
    /// 最近一次刷新或登录时间戳（Unix 秒）。
    pub last_refresh: Option<u64>,
}

impl StoredCredential {
    /// 计算凭据指纹，用于判断存储中的刷新令牌缓存是否属于当前 KeyPool 条目。
    pub fn seed_hash(&self) -> String {
        let seed = self
            .refresh_token
            .as_deref()
            .unwrap_or(self.access_token.as_str());
        sha256_hex_prefix(seed)
    }

    /// 获取有效的访问令牌过期时间（Unix 秒），缺失时实时解码 JWT `exp`。
    pub fn effective_exp(&self) -> Option<u64> {
        self.expires_at
            .or_else(|| decode_jwt_claims(&self.access_token).exp)
    }

    /// 判断当前凭据是否需要主动刷新：必须有 `refresh_token`、宿主提供了有效时钟，且 `exp <= now + 300`。
    pub fn needs_proactive_refresh(&self, now_unix_secs: u64) -> bool {
        if now_unix_secs == 0 || self.refresh_token.is_none() {
            return false;
        }
        self.effective_exp()
            .is_some_and(|exp| exp <= now_unix_secs.saturating_add(PROACTIVE_REFRESH_LEAD_SECS))
    }

    /// 序列化为写入 KeyPool 的规范 JSON。
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("auth_type".into(), Value::String("oauth".into()));
        obj.insert(
            "access_token".into(),
            Value::String(self.access_token.clone()),
        );
        if let Some(rt) = &self.refresh_token {
            obj.insert("refresh_token".into(), Value::String(rt.clone()));
        }
        if let Some(aid) = &self.account_id {
            obj.insert("account_id".into(), Value::String(aid.clone()));
        }
        if let Some(email) = &self.email {
            obj.insert("email".into(), Value::String(email.clone()));
        }
        if let Some(plan) = &self.plan_type {
            obj.insert("plan_type".into(), Value::String(plan.clone()));
        }
        if let Some(exp) = self.effective_exp() {
            obj.insert("expires_at".into(), Value::from(exp));
        }
        if let Some(lr) = self.last_refresh.filter(|&t| t > 0) {
            obj.insert("last_refresh".into(), Value::from(lr));
        }
        Value::Object(obj)
    }
}

fn validate_token_str(raw: &str, field: &str) -> Result<String, PluginError> {
    check_ascii_token(raw, &format!("ChatGPT Codex 凭据字段 `{field}`"))
}

/// 从 JSON 对象解析凭据（兼容本插件格式与 Codex CLI `~/.codex/auth.json` 格式）。
pub fn parse_credential_json(v: &Value) -> Result<StoredCredential, PluginError> {
    let root = v.get("tokens").filter(|t| t.is_object()).unwrap_or(v);
    let access_raw = non_empty_string(root.get("access_token"))
        .or_else(|| non_empty_string(v.get("access_token")))
        .or_else(|| non_empty_string(root.get("token")))
        .ok_or_else(|| {
            PluginError::new(
                "needs-reauth",
                "ChatGPT Codex 凭据缺少 access_token，请重新通过 OAuth 登录",
            )
        })?;
    let access_token = validate_token_str(&access_raw, "access_token")?;
    let refresh_token = match non_empty_string(root.get("refresh_token"))
        .or_else(|| non_empty_string(v.get("refresh_token")))
    {
        Some(rt) => Some(validate_token_str(&rt, "refresh_token")?),
        None => None,
    };

    let access_claims = decode_jwt_claims(&access_token);
    let access_exp = access_claims.exp;
    let id_claims = non_empty_string(root.get("id_token"))
        .or_else(|| non_empty_string(v.get("id_token")))
        .map(|jwt| decode_jwt_claims(&jwt))
        .unwrap_or_default();
    let claims = merge_claims(access_claims, id_claims);

    let account_id = non_empty_string(root.get("account_id"))
        .or_else(|| non_empty_string(v.get("account_id")))
        .or(claims.account_id);
    let email = non_empty_string(root.get("email"))
        .or_else(|| non_empty_string(v.get("email")))
        .or(claims.email);
    let plan_type = non_empty_string(root.get("plan_type"))
        .or_else(|| non_empty_string(v.get("plan_type")))
        .or(claims.plan_type);
    let expires_at = access_exp
        .or_else(|| parse_positive_unix_secs(root.get("expires_at")))
        .or_else(|| parse_positive_unix_secs(v.get("expires_at")));
    let last_refresh = parse_positive_unix_secs(root.get("last_refresh"))
        .or_else(|| parse_positive_unix_secs(v.get("last_refresh")));

    Ok(StoredCredential {
        access_token,
        refresh_token,
        account_id,
        email,
        plan_type,
        expires_at,
        last_refresh,
    })
}

/// 解析 KeyPool 取出的凭据字符串（支持规范 OAuth JSON、Codex `auth.json` 或裸 Bearer 令牌）。
pub fn parse_credential(secret: &str) -> Result<StoredCredential, PluginError> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err(PluginError::new(
            "needs-reauth",
            "尚未配置 ChatGPT Codex OAuth 凭据，请先完成账号登录",
        ));
    }
    if trimmed.starts_with('{') {
        let v: Value = serde_json::from_str(trimmed)
            .map_err(|_| PluginError::new("unauthorized", "ChatGPT Codex OAuth 凭据 JSON 损坏"))?;
        return parse_credential_json(&v);
    }
    let access_token = validate_token_str(trimmed, "access_token")?;
    let claims = decode_jwt_claims(&access_token);
    Ok(StoredCredential {
        access_token,
        refresh_token: None,
        account_id: claims.account_id,
        email: claims.email,
        plan_type: claims.plan_type,
        expires_at: claims.exp,
        last_refresh: None,
    })
}

/// 申请设备码端点。
pub fn device_usercode_url(auth_base: &str) -> String {
    format!(
        "{}/api/accounts/deviceauth/usercode",
        auth_base.trim_end_matches('/')
    )
}

/// 轮询设备码授权状态端点。
pub fn device_token_url(auth_base: &str) -> String {
    format!(
        "{}/api/accounts/deviceauth/token",
        auth_base.trim_end_matches('/')
    )
}

/// 设备码授权确认回调 URI（换取 OAuth token 时固定传递）。
pub fn device_callback_uri(auth_base: &str) -> String {
    format!("{}/deviceauth/callback", auth_base.trim_end_matches('/'))
}

/// 浏览器设备码输入页面地址。
pub fn device_verification_uri(auth_base: &str) -> String {
    format!("{}/codex/device", auth_base.trim_end_matches('/'))
}

/// 标准 OAuth Token 交换与刷新端点。
pub fn oauth_token_url(auth_base: &str) -> String {
    format!("{}/oauth/token", auth_base.trim_end_matches('/'))
}

/// 设备码流程启动解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStart {
    /// 设备授权会话 ID（作为 `auth_id`）。
    pub device_auth_id: String,
    /// 展示给用户的一次性设备验证码。
    pub user_code: String,
    /// 返回给宿主登录弹窗的公开载荷。
    pub public_payload: Value,
}

/// 解释 `POST /api/accounts/deviceauth/usercode` 响应。
pub fn interpret_device_start(
    auth_base: &str,
    status: u16,
    body: &Value,
) -> Result<DeviceStart, PluginError> {
    if status == 404 {
        return Err(PluginError::new(
            "unsupported",
            "当前 ChatGPT 工作区未开启设备码登录，请切换至「浏览器账号登录」方式",
        ));
    }
    if status >= 400 {
        let detail = extract_oauth_error_detail(body)
            .unwrap_or_else(|| format!("申请 ChatGPT 设备码失败：HTTP {status}"));
        return Err(PluginError::internal(detail));
    }
    let device_auth_id = non_empty_string(body.get("device_auth_id"))
        .ok_or_else(|| PluginError::internal("ChatGPT 设备码响应缺少 device_auth_id"))?;
    let user_code = non_empty_string(body.get("user_code"))
        .or_else(|| non_empty_string(body.get("usercode")))
        .ok_or_else(|| PluginError::internal("ChatGPT 设备码响应缺少 user_code"))?;
    let interval = parse_interval_secs(body.get("interval"), 5);
    let verification_uri = device_verification_uri(auth_base);
    let public_payload = json!({
        "auth_id": device_auth_id,
        "user_code": user_code,
        "verification_uri": verification_uri,
        "interval": interval,
        "instructions": "请在浏览器打开上方登录页并输入一次性设备码完成 ChatGPT 登录，完成后 ZenPie 会自动拉取凭据。若账号未开启设备码登录，请切换至「浏览器账号登录」。",
    });
    Ok(DeviceStart {
        device_auth_id,
        user_code,
        public_payload,
    })
}

/// 设备码轮询状态解释结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceTokenPoll {
    /// 用户尚未完成浏览器授权，宿主应继续轮询。
    Pending,
    /// 用户已完成授权，拿到用于换取 OAuth Token 的授权码与 PKCE verifier。
    Authorized {
        authorization_code: String,
        code_verifier: String,
    },
    /// 授权会话已失效或被拒绝。
    Expired(String),
    /// 临时服务端错误。
    Transient(String),
}

/// 解释 `POST /api/accounts/deviceauth/token` 轮询响应。
pub fn interpret_device_poll(status: u16, body: &Value) -> DeviceTokenPoll {
    if status == 403 || status == 404 {
        return DeviceTokenPoll::Pending;
    }
    if status == 429 {
        return DeviceTokenPoll::Pending;
    }
    if status == 410 {
        return DeviceTokenPoll::Expired("ChatGPT 设备码已过期，请重新获取验证码".into());
    }
    if status >= 400 {
        let err_code = body
            .get("error")
            .and_then(|e| {
                e.as_str()
                    .or_else(|| e.get("code").and_then(Value::as_str))
                    .or_else(|| e.get("type").and_then(Value::as_str))
            })
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(err_code.as_str(), "authorization_pending" | "slow_down") {
            return DeviceTokenPoll::Pending;
        }
        if matches!(
            err_code.as_str(),
            "expired_token" | "access_denied" | "invalid_grant"
        ) {
            return DeviceTokenPoll::Expired(format!(
                "ChatGPT 授权未通过（{err_code}），请重新登录"
            ));
        }
        let detail = extract_oauth_error_detail(body)
            .unwrap_or_else(|| format!("轮询 ChatGPT 设备码状态失败：HTTP {status}"));
        return DeviceTokenPoll::Transient(detail);
    }
    let Some(authorization_code) = non_empty_string(body.get("authorization_code")) else {
        return DeviceTokenPoll::Transient("ChatGPT 设备码确认响应缺少 authorization_code".into());
    };
    let Some(code_verifier) = non_empty_string(body.get("code_verifier")) else {
        return DeviceTokenPoll::Transient("ChatGPT 设备码确认响应缺少 code_verifier".into());
    };
    DeviceTokenPoll::Authorized {
        authorization_code,
        code_verifier,
    }
}

/// PKCE 浏览器登录启动参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkceAuthRequest {
    /// `state` 参数（同时作为 `auth_id`）。
    pub state: String,
    /// PKCE `code_verifier`。
    pub code_verifier: String,
    /// 回调地址。
    pub redirect_uri: String,
    /// 完整浏览器登录 URL。
    pub authorize_url: String,
}

pub fn build_host_pkce_authorization_url(auth_base: &str, client_id: &str) -> String {
    let query = [
        ("response_type", "code"),
        ("client_id", client_id),
        (
            "scope",
            "openid profile email offline_access api.connectors.read api.connectors.invoke",
        ),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", DEFAULT_ORIGINATOR),
    ]
    .iter()
    .map(|(k, v)| format!("{k}={}", percent_encode(v)))
    .collect::<Vec<_>>()
    .join("&");
    format!(
        "{}/oauth/authorize?{query}",
        auth_base.trim_end_matches('/')
    )
}

pub fn build_pkce_authorize_url(
    auth_base: &str,
    client_id: &str,
    verifier_seed: &[u8; 32],
    state_seed: &[u8; 16],
) -> PkceAuthRequest {
    let code_verifier = b64url_encode(verifier_seed);
    let challenge_digest = sha256_digest(code_verifier.as_bytes());
    let code_challenge = b64url_encode(&challenge_digest);
    let state = b64url_encode(state_seed);
    let redirect_uri = DEFAULT_PKCE_REDIRECT_URI.to_string();
    let query = [
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri.as_str()),
        (
            "scope",
            "openid profile email offline_access api.connectors.read api.connectors.invoke",
        ),
        ("code_challenge", code_challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", DEFAULT_ORIGINATOR),
        ("state", state.as_str()),
    ]
    .iter()
    .map(|(k, v)| format!("{k}={}", percent_encode(v)))
    .collect::<Vec<_>>()
    .join("&");
    let authorize_url = format!(
        "{}/oauth/authorize?{query}",
        auth_base.trim_end_matches('/')
    );
    PkceAuthRequest {
        state,
        code_verifier,
        redirect_uri,
        authorize_url,
    }
}

/// 解析用户回填的浏览器回调链接、查询串或裸授权码，并在存在 `state` 时校验一致性。
pub fn parse_pkce_callback_input(
    raw_input: &str,
    expected_state: &str,
) -> Result<String, PluginError> {
    kit_parse_pkce_callback_input(raw_input, expected_state, "ChatGPT")
}

/// 构造 `authorization_code` 换取 OAuth Token 的表单请求体。
pub fn build_pkce_token_exchange_body(
    client_id: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> String {
    form_urlencoded(&[
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id),
        ("code_verifier", code_verifier),
    ])
}

/// 解析 `provider#refresh` 入参中的 `reason`（优先取顶层 `reason`，次取 `cred.reason`，缺省为 `"forced"`）。
pub fn resolve_refresh_reason(args: &Value) -> String {
    non_empty_string(args.get("reason"))
        .or_else(|| non_empty_string(args.get("cred").and_then(|c| c.get("reason"))))
        .unwrap_or_else(|| REFRESH_REASON_FORCED.to_string())
}

/// 构造 `refresh_token` 刷新 OAuth Token 的 JSON 请求载荷（对齐 `codex-rs`，不传 `scope`）。
pub fn build_refresh_payload(client_id: &str, refresh_token: &str, reason: &str) -> Value {
    let reason = {
        let trimmed = reason.trim();
        if trimmed.is_empty() {
            REFRESH_REASON_FORCED
        } else {
            trimmed
        }
    };
    json!({
        "client_id": client_id,
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "refresh_reason": reason,
    })
}

/// 按 `codex-rs` 规则提取 `/oauth/token` 错误码：依次读取 `error` 字符串、`error.code` 与顶层 `code`。
pub fn extract_token_error_code(body: &Value) -> String {
    body.get("error")
        .and_then(|e| e.as_str().or_else(|| e.get("code").and_then(Value::as_str)))
        .or_else(|| body.get("code").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// 判断 `/oauth/token` 错误响应是否属于 OpenAI 永久拒签（需要用户重新登录）。
///
/// 对齐 `codex-rs`：仅永久错误码（`refresh_token_expired`、`refresh_token_reused`、
/// `refresh_token_invalidated`、`invalid_token`、`access_denied`）、`400` + `invalid_grant`，
/// 或带非空错误码的 `401` 才视为永久失效；无错误码的裸 `401`（如代理 HTML 页）、`403`、`429`、`5xx` 均为临时错误。
pub fn is_permanent_token_error(status: u16, body: &Value) -> bool {
    let code = extract_token_error_code(body);
    matches!(
        code.as_str(),
        "refresh_token_expired"
            | "refresh_token_reused"
            | "refresh_token_invalidated"
            | "invalid_token"
            | "access_denied"
    ) || (status == 400 && code == "invalid_grant")
        || (status == 401 && !code.is_empty())
}

/// 解释 `POST /oauth/token` 响应（授权码换令牌与刷新令牌共用），并按宿主时钟补全 `expires_at` 与 `last_refresh`。
pub fn interpret_token_exchange_with_now(
    status: u16,
    body: &Value,
    fallback: Option<&StoredCredential>,
    now_unix_secs: u64,
) -> Result<StoredCredential, PluginError> {
    if status >= 400 {
        let detail = extract_oauth_error_detail(body)
            .unwrap_or_else(|| format!("ChatGPT OAuth 令牌请求失败：HTTP {status}"));
        if is_permanent_token_error(status, body) {
            return Err(PluginError::new(
                "needs-reauth",
                format!("ChatGPT 登录凭据已失效（{detail}），请重新通过 OAuth 登录"),
            ));
        }
        if status == 429 {
            return Err(PluginError::quota_exhausted(detail, None));
        }
        return Err(PluginError::internal(detail));
    }

    let access_raw = non_empty_string(body.get("access_token"))
        .ok_or_else(|| PluginError::internal("ChatGPT OAuth 响应缺少 access_token"))?;
    let access_token = validate_token_str(&access_raw, "access_token")?;
    let refresh_token = match non_empty_string(body.get("refresh_token")) {
        Some(rt) => Some(validate_token_str(&rt, "refresh_token")?),
        None => fallback.and_then(|f| f.refresh_token.clone()),
    };

    let access_claims = decode_jwt_claims(&access_token);
    let access_exp = access_claims.exp;
    let id_claims = non_empty_string(body.get("id_token"))
        .map(|jwt| decode_jwt_claims(&jwt))
        .unwrap_or_default();
    let claims = merge_claims(access_claims, id_claims);

    let account_id = claims
        .account_id
        .or_else(|| fallback.and_then(|f| f.account_id.clone()));
    let email = claims
        .email
        .or_else(|| fallback.and_then(|f| f.email.clone()));
    let plan_type = claims
        .plan_type
        .or_else(|| fallback.and_then(|f| f.plan_type.clone()));
    let expires_at = access_exp.or_else(|| {
        if now_unix_secs > 0 {
            parse_positive_unix_secs(body.get("expires_in"))
                .map(|secs| now_unix_secs.saturating_add(secs))
        } else {
            None
        }
    });
    let last_refresh = (now_unix_secs > 0).then_some(now_unix_secs);

    Ok(StoredCredential {
        access_token,
        refresh_token,
        account_id,
        email,
        plan_type,
        expires_at,
        last_refresh,
    })
}
