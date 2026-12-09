//! ZCode 浏览器 OAuth 登录、项目密钥签发、403 `CopyRefused` 短期 PAT 降级与凭据解析
//! （与 `magpie-community/plugins/packages/zcode/index.mjs` 对齐）。
//!
//! 流程概要：
//! 1. `authorize`：`POST https://zcode.z.ai/api/v1/oauth/cli/init` 发起浏览器登录流程，
//!    重写 `authorize_url` 的 `redirect` / `redirect_uri` 参数，并将 `{poll, device, login, site, on_team}`
//!    暂存在插件隔离存储中，返回 `{auth_id, verification_uri, interval, expires_at, instructions}`。
//! 2. `finish`：轮询 `GET https://zcode.z.ai/api/v1/oauth/cli/poll/{flow_id}`；
//!    `pending` 时返回 `refused` 让宿主继续轮询；`ready` 后按站点换取业务令牌
//!    （Z.ai 走 `POST https://api.z.ai/api/auth/z/login`，BigModel 直接使用令牌），
//!    读取 `getCustomerInfo` 定位个人默认项目或团队项目（`projectType == 2`），
//!    查找或创建 `zcode-api-key`（`usageScene: 1`）并读取密钥；
//!    若服务端对 `/api_keys/copy/{id}` 返回 `403`（BigModel 策略变更），自动切换为 ZCode 4.0
//!    短期项目访问令牌模式（`POST .../api_keys/{id}/access_tokens`），存储键位与刷新令牌，不保存明文短 Token。
//! 3. `refresh` / `call`：PAT 模式下按需签发短期令牌并缓存于存储，遇到 `401` 自动刷新重发一次。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::header;

use crate::{BIGMODEL_CODING, ProviderSpec, Site, ZAI_CODING};

/// ZCode OAuth 服务端点根地址。
pub const ZCODE_ORIGIN: &str = "https://zcode.z.ai";
/// ZCode 客户端版本（与 `magpie-community/plugins/packages/zcode` `FALLBACK_APP_VERSION` 对齐）。
pub const ZCODE_APP_VERSION: &str = "4.0.0";
/// 创建 Coding Plan API Key 的 `usageScene` 常量（1 = Coding Plan，2 = PAYG）。
pub const CODING_PLAN_SCENE: u64 = 1;

/// OAuth 登录入口标识（对应 `cli/init` 的 `provider` 字段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthLogin {
    /// Z.ai 国际站（`chat.z.ai`）。
    Zai,
    /// BigModel 智谱国内站（`bigmodel.cn`）。
    BigModel,
    /// Z.ai 中国站（`zchat.z.ai`，按手机号关联 BigModel 账号）。
    ZaiCn,
}

impl OAuthLogin {
    /// `cli/init` 的 `provider` 字段值。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Zai => "zai",
            Self::BigModel => "bigmodel",
            Self::ZaiCn => "zai_cn",
        }
    }

    /// 解析存储字符串。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "zai" => Some(Self::Zai),
            "bigmodel" => Some(Self::BigModel),
            "zai_cn" => Some(Self::ZaiCn),
            _ => None,
        }
    }

    /// 对应的底层 GLM 站点。
    pub const fn site(self) -> Site {
        match self {
            Self::Zai => Site::Zai,
            Self::BigModel | Self::ZaiCn => Site::BigModel,
        }
    }

    /// 展示名。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zai => "Z.ai",
            Self::BigModel => "BigModel (智谱)",
            Self::ZaiCn => "Z.ai China (国内)",
        }
    }

    /// 浏览器登录页域名提示。
    pub const fn login_host(self) -> &'static str {
        match self {
            Self::Zai => "chat.z.ai",
            Self::BigModel => "bigmodel.cn",
            Self::ZaiCn => "zchat.z.ai",
        }
    }
}

/// 解析 `(provider, method)` → `(OAuthLogin, on_team)`。
pub fn resolve_oauth_method(
    spec: &ProviderSpec,
    method: &str,
) -> Result<(OAuthLogin, bool), PluginError> {
    if !spec.supports_oauth() {
        return Err(PluginError::unsupported(format!(
            "`{}` 是按量付费（PAYG）provider，请直接使用 API Key；OAuth 登录请使用 `{}` 或 `{}`",
            spec.id, BIGMODEL_CODING.id, ZAI_CODING.id
        )));
    }
    let m = method.trim().to_ascii_lowercase();
    match (spec.site, m.as_str()) {
        (Site::Zai, "" | "oauth" | "zai") => Ok((OAuthLogin::Zai, false)),
        (Site::Zai, "team" | "zai_team") => Ok((OAuthLogin::Zai, true)),
        (Site::BigModel, "" | "oauth" | "bigmodel") => Ok((OAuthLogin::BigModel, false)),
        (Site::BigModel, "team" | "bigmodel_team") => Ok((OAuthLogin::BigModel, true)),
        (Site::BigModel, "zai_cn") => Ok((OAuthLogin::ZaiCn, false)),
        (Site::BigModel, "zai_cn_team") => Ok((OAuthLogin::ZaiCn, true)),
        (Site::Zai, other) => Err(PluginError::invalid_input(format!(
            "`{}` 不支持授权方式 `{other}`（可用：oauth / zai / team）",
            spec.id
        ))),
        (Site::BigModel, other) => Err(PluginError::invalid_input(format!(
            "`{}` 不支持授权方式 `{other}`（可用：oauth / bigmodel / zai_cn / team / zai_cn_team）",
            spec.id
        ))),
    }
}

/// RFC 3986 URI 组件百分号编码（纯 Rust，零外部依赖）。
pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// 构造 ZCode 浏览器登录页地址：校验 `https://`，并把 `redirect`（BigModel）或 `redirect_uri`（Z.ai / Z.ai China）
/// 重写为 ZCode 回调地址（与 `zcode/index.mjs:1803-1807` 一致）。
pub fn build_authorize_url(raw: &str, login: OAuthLogin) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("https://") || trimmed.contains('#') {
        return Err(PluginError::internal("ZCode 返回的登录地址无效"));
    }
    let mut back = format!(
        "{ZCODE_ORIGIN}/app/oauth/login?redirect={}&app_version={}",
        percent_encode("zcode://oauth/callback"),
        percent_encode(ZCODE_APP_VERSION),
    );
    if login == OAuthLogin::ZaiCn {
        back.push_str("&provider=zai_cn");
    }
    let param_name = if login == OAuthLogin::BigModel {
        "redirect"
    } else {
        "redirect_uri"
    };
    let (base, query_opt) = match trimmed.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (trimmed, None),
    };
    let mut pairs: Vec<String> = query_opt
        .map(|q| {
            q.split('&')
                .filter(|pair| !pair.is_empty())
                .filter(|pair| pair.split_once('=').map_or(*pair, |(k, _)| k) != param_name)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    pairs.push(format!("{param_name}={}", percent_encode(&back)));
    Ok(format!("{base}?{}", pairs.join("&")))
}

/// 解析 ZCode / 智谱 / Z.ai 业务 JSON 信封 `{code, msg, data}`：
/// `code` 为 `0` 或 `200`（或省略）且 `success != false` 视为成功。
pub fn unwrap_biz_envelope(status: u16, body: &[u8]) -> Result<Value, PluginError> {
    let v: Value = serde_json::from_slice(body)
        .map_err(|_| PluginError::internal(format!("上游返回非 JSON 响应（HTTP {status}）")))?;
    let Some(obj) = v.as_object() else {
        return Err(PluginError::internal(format!(
            "上游响应格式无效（HTTP {status}）"
        )));
    };
    let code_str = match obj.get("code") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.trim().to_string(),
        _ => String::new(),
    };
    let msg = obj
        .get("msg")
        .or_else(|| obj.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if status >= 400 {
        let detail = if !msg.is_empty() && !code_str.is_empty() && code_str != "0" {
            format!("{msg}（HTTP {status}，code {code_str}）")
        } else if !msg.is_empty() {
            format!("{msg}（HTTP {status}）")
        } else {
            format!("上游返回 HTTP {status}")
        };
        let err_code = match status {
            401 | 403 => "unauthorized",
            429 => "quota-exhausted",
            _ => "internal",
        };
        return Err(PluginError::new(err_code, detail));
    }
    let failed_flag = obj.get("success") == Some(&Value::Bool(false));
    let failed_code = !code_str.is_empty() && code_str != "0" && code_str != "200";
    if failed_flag || failed_code {
        let code_num = code_str.parse::<i64>().unwrap_or(0);
        let detail = if msg.is_empty() {
            format!("业务错误 {code_str}")
        } else {
            msg.to_string()
        };
        let err_code = if (1000..=1005).contains(&code_num) || code_num == 1220 {
            "unauthorized"
        } else if code_num == 1113 || (1302..=1399).contains(&code_num) {
            "quota-exhausted"
        } else {
            "internal"
        };
        return Err(PluginError::new(err_code, detail));
    }
    Ok(obj.get("data").cloned().unwrap_or(Value::Null))
}

/// 轮询 `/api/v1/oauth/cli/poll/{flow_id}` 的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    /// 用户尚未完成浏览器登录，宿主应继续轮询。
    Pending,
    /// 登录被用户拒绝。
    Declined,
    /// 登录流程已过期。
    Expired,
    /// 登录成功，返回 OAuth 令牌与账号展示名。
    Ready {
        /// 站点 OAuth 访问令牌（Z.ai 需换业务令牌，BigModel 直接使用）。
        oauth_token: String,
        /// 账号展示名（邮箱 / 用户名）。
        account: String,
    },
}

fn first_non_empty(candidates: &[Option<&str>]) -> String {
    candidates
        .iter()
        .flatten()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// 解析 `/api/v1/oauth/cli/poll/{flow_id}` 的 `data` 字段（与 `zcode/index.mjs:1828-1833` 及 `oauth.test.mjs` 一致）。
pub fn parse_poll_data(login: OAuthLogin, data: &Value) -> Result<PollOutcome, PluginError> {
    let status = data
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    match status {
        "" | "pending" => Ok(PollOutcome::Pending),
        "failed" | "declined" => Ok(PollOutcome::Declined),
        "expired" => Ok(PollOutcome::Expired),
        "ready" => {
            let oauth_token = match login {
                OAuthLogin::Zai => {
                    first_non_empty(&[data.pointer("/zai/access_token").and_then(Value::as_str)])
                }
                OAuthLogin::BigModel | OAuthLogin::ZaiCn => first_non_empty(&[
                    data.pointer("/bigmodel/access_token")
                        .and_then(Value::as_str),
                    data.pointer("/bigmodel/accessToken")
                        .and_then(Value::as_str),
                ]),
            };
            if oauth_token.is_empty() {
                if login == OAuthLogin::ZaiCn {
                    return Err(PluginError::new(
                        "needs-reauth",
                        "该 Z.ai China 账号未绑定 BigModel（智谱）账号，请使用同一手机号在 bigmodel.cn/glm-coding 开通 GLM Coding Plan 后重新登录",
                    ));
                }
                return Err(PluginError::new(
                    "needs-reauth",
                    format!(
                        "{} 登录轮询返回 ready 但缺少 OAuth access token，请重新登录",
                        login.label()
                    ),
                ));
            }
            let email = data
                .pointer("/user/email")
                .and_then(Value::as_str)
                .map(|e| e.trim().trim_end_matches("@phone.local"));
            let account = first_non_empty(&[
                email,
                data.pointer("/user/name").and_then(Value::as_str),
                data.pointer("/user/displayName").and_then(Value::as_str),
                data.pointer("/user/username").and_then(Value::as_str),
                data.pointer("/user/user_id").and_then(Value::as_str),
                data.pointer("/user/id").and_then(Value::as_str),
                Some("GLM"),
            ]);
            Ok(PollOutcome::Ready {
                oauth_token,
                account,
            })
        }
        other => Err(PluginError::internal(format!(
            "ZCode 授权轮询返回未知状态 `{other}`"
        ))),
    }
}

/// 组织与项目标识。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRef {
    pub org_id: String,
    pub project_id: String,
}

fn is_team_project(project: &Value) -> bool {
    match project.get("projectType") {
        Some(Value::Number(n)) => n.as_i64() == Some(2),
        Some(Value::String(s)) => s.trim() == "2",
        _ => false,
    }
}

/// 从 `getCustomerInfo` 选出个人默认项目（优先「默认机构」/「默认项目」，排除 `projectType == 2` 的团队项目）。
pub fn select_personal_project(info: &Value) -> Option<ProjectRef> {
    let mut chosen: Option<ProjectRef> = None;
    for org in info.get("organizations").and_then(Value::as_array)? {
        let Some(org_id) = org
            .get("organizationId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let personal_projects: Vec<&Value> = org
            .get("projects")
            .and_then(Value::as_array)
            .map(|ps| {
                ps.iter()
                    .filter(|p| {
                        p.get("projectId")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty())
                            && !is_team_project(p)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if personal_projects.is_empty() {
            continue;
        }
        let default_proj = personal_projects
            .iter()
            .find(|p| {
                p.get("projectName")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.contains("默认项目"))
            })
            .copied()
            .unwrap_or(personal_projects[0]);
        let proj_id = default_proj["projectId"]
            .as_str()
            .unwrap_or_default()
            .trim();
        let is_default_org = org
            .get("organizationName")
            .and_then(Value::as_str)
            .is_some_and(|n| n.contains("默认机构"));
        if chosen.is_none() || is_default_org {
            chosen = Some(ProjectRef {
                org_id: org_id.to_string(),
                project_id: proj_id.to_string(),
            });
            if is_default_org {
                break;
            }
        }
    }
    chosen
}

/// 从 `getCustomerInfo` 选出所有团队项目（`projectType == 2`）。
pub fn select_team_projects(info: &Value) -> Vec<ProjectRef> {
    let mut out = Vec::new();
    let Some(orgs) = info.get("organizations").and_then(Value::as_array) else {
        return out;
    };
    for org in orgs {
        let Some(org_id) = org
            .get("organizationId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        for p in org
            .get("projects")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if !is_team_project(p) {
                continue;
            }
            if let Some(proj_id) = p
                .get("projectId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push(ProjectRef {
                    org_id: org_id.to_string(),
                    project_id: proj_id.to_string(),
                });
            }
        }
    }
    out
}

/// 项目 API Keys 接口地址。
pub fn project_keys_url(biz_root: &str, org: &str, project: &str) -> String {
    format!(
        "{}/api/biz/v1/organization/{}/projects/{}/api_keys",
        biz_root.trim_end_matches('/'),
        percent_encode(org),
        percent_encode(project),
    )
}

/// 团队业务接口附加头（与 `zcode/index.mjs:426-433` 一致）。
pub fn team_biz_headers(site: Site, org: &str, project: &str) -> Vec<Value> {
    vec![
        header("Bigmodel-Organization", org),
        header("Bigmodel-Project", project),
        header(
            "Set-Language",
            if site == Site::BigModel { "zh" } else { "en" },
        ),
        header("Accept-Language", "en-US,en"),
    ]
}

/// 在项目密钥列表里查找同名（及同 `keyType`）密钥的 `apiKey` id。
pub fn find_project_key_id(
    list: &Value,
    want_name: &str,
    want_key_type: Option<u64>,
) -> Option<String> {
    let mut found = None;
    for item in list.as_array()? {
        if item.get("name").and_then(Value::as_str) != Some(want_name) {
            continue;
        }
        if let Some(kt) = want_key_type {
            let matches_type = match item.get("keyType") {
                Some(Value::Number(n)) => n.as_u64() == Some(kt),
                Some(Value::String(s)) => s.trim().parse::<u64>().ok() == Some(kt),
                _ => false,
            };
            if !matches_type {
                continue;
            }
        }
        if let Some(id) = item
            .get("apiKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            found = Some(id.to_string());
        }
    }
    found
}

/// 解析 `POST .../api_keys/{id}/access_tokens` 返回的短期项目访问令牌。
pub fn parse_project_token(data: &Value) -> Result<String, PluginError> {
    if data.get("enable") == Some(&Value::Bool(false)) {
        return Err(PluginError::new(
            "needs-reauth",
            "该项目的短期访问令牌已被关闭，请检查智谱 / Z.ai 控制台设置",
        ));
    }
    data.get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| PluginError::internal("项目访问令牌响应缺少 accessToken"))
}

/// 去掉可选的 `"Bearer "` 前缀。
pub fn strip_bearer(token: &str) -> &str {
    let trimmed = token.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        trimmed[7..].trim()
    } else {
        trimmed
    }
}

/// KeyPool 中一条已解析的凭据：既支持用户粘贴的纯 API Key，也支持 `finish` 写入的 OAuth JSON。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredCredential {
    /// 用户直接配置的纯 API Key（如 `<id>.<secret>`）。
    ApiKey(String),
    /// OAuth 流程签发的持久化 API Key。
    OAuthKey { api_key: String, site: Site },
    /// OAuth 流程在 `copy` 返回 403 时保存的键位与业务令牌，按需签发短期项目访问令牌（PAT）。
    OAuthPat {
        site: Site,
        biz_root: String,
        org: String,
        project: String,
        api_key_id: String,
        biz_token: String,
        team: bool,
    },
}

/// 校验单个 API Key 字符串（非空且不含空白/控制字符，防止头注入）。
pub fn validate_api_key(raw: &str) -> Result<String, PluginError> {
    let key = raw.trim();
    if key.is_empty() || key.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(PluginError::new(
            "unauthorized",
            "GLM API Key 格式无效（不能为空或包含空白/控制字符）",
        ));
    }
    Ok(key.to_string())
}

/// 解析 KeyPool 中的凭据字符串，并校验站点是否与当前 provider 匹配（防止跨站点串用凭据）。
pub fn parse_stored_credential(
    spec: &ProviderSpec,
    raw: &str,
) -> Result<StoredCredential, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::new("unauthorized", "KeyPool 中的凭据为空"));
    }
    if trimmed.starts_with('{')
        && let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed)
        && let Some(auth_type) = obj.get("auth_type").and_then(Value::as_str)
    {
        let cred_site = match obj.get("site").and_then(Value::as_str) {
            Some("bigmodel") => Site::BigModel,
            Some("zai") => Site::Zai,
            _ => {
                return Err(PluginError::new(
                    "unauthorized",
                    "OAuth 凭据缺少有效的 site 字段",
                ));
            }
        };
        if cred_site != spec.site {
            return Err(PluginError::new(
                "unauthorized",
                format!(
                    "OAuth 凭据属于 {}，不能用于 `{}`",
                    cred_site.label(),
                    spec.id
                ),
            ));
        }
        return match auth_type {
            "oauth" => {
                let api_key = obj
                    .get("api_key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| PluginError::new("unauthorized", "OAuth 凭据缺少 api_key"))?;
                Ok(StoredCredential::OAuthKey {
                    api_key: validate_api_key(api_key)?,
                    site: cred_site,
                })
            }
            "oauth_pat" => {
                let req_str = |k: &str| -> Result<String, PluginError> {
                    obj.get(k)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| {
                            PluginError::new("unauthorized", format!("OAuth PAT 凭据缺少 `{k}`"))
                        })
                };
                let biz_root = req_str("biz_root")?;
                if biz_root != cred_site.biz_origin() {
                    return Err(PluginError::new(
                        "unauthorized",
                        "OAuth PAT 凭据的 biz_root 与站点不匹配",
                    ));
                }
                Ok(StoredCredential::OAuthPat {
                    site: cred_site,
                    biz_root,
                    org: req_str("org")?,
                    project: req_str("project")?,
                    api_key_id: req_str("api_key_id")?,
                    biz_token: strip_bearer(&req_str("biz_token")?).to_string(),
                    team: obj.get("team").and_then(Value::as_bool).unwrap_or(false),
                })
            }
            other => Err(PluginError::new(
                "unauthorized",
                format!("未知的凭据类型 `{other}`"),
            )),
        };
    }

    Ok(StoredCredential::ApiKey(validate_api_key(trimmed)?))
}

/// 组装持久化 OAuth 密钥凭据 JSON（宿主将加密写入 KeyPool）。
pub fn make_oauth_key_cred(
    site: Site,
    api_key: &str,
    account: &str,
    plan: Option<&str>,
    device: &str,
    team: bool,
) -> Value {
    json!({
        "auth_type": "oauth",
        "site": site.as_str(),
        "api_key": api_key,
        "account": account,
        "plan": plan,
        "device": device,
        "team": team,
    })
}

/// 组装短期 PAT 模式 OAuth 凭据 JSON（不保存明文短 Token，运行时按需签发与刷新）。
#[allow(clippy::too_many_arguments)]
pub fn make_oauth_pat_cred(
    site: Site,
    biz_root: &str,
    org: &str,
    project: &str,
    api_key_id: &str,
    biz_token: &str,
    account: &str,
    plan: Option<&str>,
    device: &str,
    team: bool,
) -> Value {
    json!({
        "auth_type": "oauth_pat",
        "site": site.as_str(),
        "biz_root": biz_root,
        "org": org,
        "project": project,
        "api_key_id": api_key_id,
        "biz_token": strip_bearer(biz_token),
        "account": account,
        "plan": plan,
        "device": device,
        "team": team,
    })
}
