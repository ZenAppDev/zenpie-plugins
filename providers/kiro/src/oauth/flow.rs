//! Kiro 登录流程与令牌响应解释：Kiro Portal 浏览器 PKCE、AWS OIDC 设备码授权，
//! 以及令牌交换和三类凭据（Builder ID / IdC、社交登录、External IdP）的刷新结果。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::oauth::percent_decode_form;
use zenpie_plugins_kit::{b64url_encode, percent_encode, sha256_digest};

use crate::{DEFAULT_REGION, DEFAULT_START_URL};

use super::{
    AuthKind, DevicePollOutcome, DeviceStart, KIRO_PKCE_PORT, KIRO_PORTAL_URL, KiroCredential,
    KiroPkceSession, KiroPortalCallback, OidcClient, default_profile_arn,
    extract_region_from_profile_arn, normalize_kiro_region, normalize_login_provider, pick_str,
    sanitize_profile_arn,
};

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
