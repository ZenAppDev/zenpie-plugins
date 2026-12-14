//! Kiro 凭据解析：号池密钥与多工具导出 JSON 的归一化，以及本机导入
//! （Kiro CLI `auth_kv` / Kiro IDE 令牌文件）的声明与载荷解析。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::{BUILDER_ID_PROFILE_ARN, DEFAULT_START_URL};

use super::{
    AuthKind, KiroCredential, OidcClient, extract_email, is_valid_aws_region,
    normalize_kiro_region, normalize_login_provider, parse_expires_at, pick_str,
    sanitize_profile_arn, squash_ascii_letters, validate_external_idp_endpoint,
};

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
