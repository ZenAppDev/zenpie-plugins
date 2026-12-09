//! Open Design 凭据解析、OAuth 设备码流程与敏感信息脱敏。
//!
//! Open Design Cloud（`open-design.ai`）采用双平面凭据模型（与 Magpie
//! `@magpie-community/opencode-opendesign-auth` 对齐）：
//! - **控制面**（`amr-api.open-design.ai`）：签发与消费 `vela_ctrl_…` 控制 Key，用于设备码授权、
//!   工作区查询、Design Plan 额度与重置卡统计；
//! - **模型面**（`amr-link.open-design.ai/v1`）：消费 `sk-amr-…` 运行时 Key，用于模型目录与推理请求。
//!
//! 两种登录方式共用同一个 KeyPool（缺省池名 `opendesign`）：
//! 1. **OAuth 设备码登录**（`authorize` → `finish`）：向控制面发起 CLI 设备授权，用户审批后换回
//!    `runtime_key` + `control_key` JSON，由宿主加密存进 KeyPool；
//! 2. **API Key**：用户直接将 `sk-amr-…` 明文放入 KeyPool，可完成推理与模型列举（但不含 `control_key`，
//!    因此无法查询 Design Plan 额度）。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

/// 控制面默认根地址（设备授权、工作区、额度、重置卡）。
pub const DEFAULT_CONTROL_BASE: &str = "https://amr-api.open-design.ai";
/// 模型面默认根地址（`/models`、`/chat/completions`、`/responses`、`/messages`）。
pub const DEFAULT_API_BASE: &str = "https://amr-link.open-design.ai/v1";
/// 设备授权上报的 CLI 版本（与 Open Design 官方 CLI / Magpie 插件一致）。
pub const CLI_VERSION: &str = "0.1.4";
/// 设备授权上报的默认主机名（Wasm 沙箱无宿主机 hostname，可通过设置 `device_host` 覆盖）。
pub const DEFAULT_DEVICE_HOST: &str = "zenpie";
/// 控制面设备授权入口路径。
pub const DEVICE_AUTH_PATH: &str = "/api/v1/cli/device-authorizations";
/// 控制面 Key 前缀（只用于 `amr-api`，绝不发往 `amr-link` 推理端点）。
pub const CONTROL_KEY_PREFIX: &str = "vela_ctrl_";
/// 模型面运行时 Key 常见前缀（用于日志/错误信息脱敏）。
pub const RUNTIME_KEY_PREFIX: &str = "sk-amr-";

/// 业务错误码到可读中英文说明的映射（与 Magpie `SAID_CODES` 对齐）。
const SAID_CODES: &[(&str, &str, &str)] = &[
    (
        "subscription_inactive",
        "the subscription is inactive",
        "订阅未生效",
    ),
    (
        "reset_busy",
        "another reset is already running",
        "另一笔重置正在进行",
    ),
    (
        "reset_card_use_limit_reached",
        "this reset card has reached its use limit",
        "这张重置卡已达到使用上限",
    ),
];

/// 控制面返回的终态设备授权状态（需要重新发起登录）。
const TERMINAL_DEVICE_STATUSES: &[&str] =
    &["expired", "canceled", "cancelled", "denied", "rejected"];

/// 已解析的 Open Design 凭据（兼容 OAuth JSON、Magpie JSON 与裸 API Key）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    /// 模型面运行时 Key（如 `sk-amr-…`）；控制 Key 绝不会被当作运行时 Key。
    pub runtime_key: Option<String>,
    /// 控制面 Key（`vela_ctrl_…`）；纯 API Key 模式下为 `None`。
    pub control_key: Option<String>,
    /// OAuth 账号邮箱（可选）。
    pub email: Option<String>,
    /// OAuth 账号标识（可选）。
    pub account_id: Option<String>,
    /// OAuth 用户 UID（可选）。
    pub uid: Option<String>,
    /// 是否由 OAuth 设备码登录产生（含控制面与运行时双 Key）。
    pub is_oauth: bool,
}

impl Credential {
    /// 取出用于推理与 `/v1/models` 的运行时 Key。
    pub fn require_runtime_key(&self) -> Result<&str, PluginError> {
        self.runtime_key.as_deref().ok_or_else(|| {
            PluginError::new(
                "unauthorized",
                "Open Design 模型请求需要运行时 Key（sk-amr-…），不能使用控制面 Key（vela_ctrl_…）",
            )
        })
    }

    /// 取出用于 `amr-api` 额度查询与状态核验的控制面 Key。
    pub fn require_control_key(&self) -> Result<&str, PluginError> {
        self.control_key.as_deref().ok_or_else(|| {
            PluginError::invalid_input(
                "当前使用的是 API Key，无法读取 Design Plan 额度（amr-api 需要通过 OAuth 设备码登录获得的控制面凭据）",
            )
        })
    }

    /// 规范化为持久化 JSON（供 `finish` / `refresh` 返回给宿主加密落盘）。
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert(
            "auth_type".into(),
            json!(if self.is_oauth { "oauth" } else { "api_key" }),
        );
        if let Some(k) = &self.runtime_key {
            obj.insert("runtime_key".into(), json!(k));
        }
        if let Some(k) = &self.control_key {
            obj.insert("control_key".into(), json!(k));
        }
        if let Some(email) = &self.email {
            obj.insert("email".into(), json!(email));
        }
        if let Some(account_id) = &self.account_id {
            obj.insert("account_id".into(), json!(account_id));
        }
        if let Some(uid) = &self.uid {
            obj.insert("uid".into(), json!(uid));
        }
        Value::Object(obj)
    }
}

/// 去除首尾空白；空白串返回 `None`。
pub fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 校验 HTTP 鉴权头中使用的 Key 不含空白或控制字符（防 CRLF / 头注入）。
pub fn is_safe_header_token(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b > 0x20 && b != 0x7f && !b.is_ascii_whitespace())
}

/// 脱敏字符串中所有 `vela_ctrl_...` 与 `sk-amr-...` 片段，防止上游回显凭据进入报错或日志。
///
/// 始终在截断之前执行，避免截断把半截 Key 留在文本尾部。
pub fn scrub(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let next_ctrl = rest.find(CONTROL_KEY_PREFIX);
        let next_rt = rest.find(RUNTIME_KEY_PREFIX);
        let hit = match (next_ctrl, next_rt) {
            (Some(a), Some(b)) => {
                if a <= b {
                    Some((a, CONTROL_KEY_PREFIX))
                } else {
                    Some((b, RUNTIME_KEY_PREFIX))
                }
            }
            (Some(a), None) => Some((a, CONTROL_KEY_PREFIX)),
            (None, Some(b)) => Some((b, RUNTIME_KEY_PREFIX)),
            (None, None) => None,
        };
        let Some((pos, prefix)) = hit else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        let after_prefix = &rest[pos + prefix.len()..];
        let token_len = after_prefix
            .find(char::is_whitespace)
            .unwrap_or(after_prefix.len());
        if token_len == 0 {
            out.push_str(prefix);
            rest = after_prefix;
        } else {
            out.push_str(prefix);
            out.push('…');
            rest = &after_prefix[token_len..];
        }
    }
    out
}

/// 从上游 JSON / 文本响应提取可展示的简短错误说明，绝不透出 HTML 页面或凭据明文。
pub fn said(body: &Value, fallback: &str) -> String {
    let raw = body
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| body.get("message").and_then(Value::as_str))
        .or_else(|| body.get("error").and_then(Value::as_str))
        .or_else(|| body.as_str());
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback.to_string();
    };
    let scrubbed = scrub(text);
    if scrubbed.is_empty() || scrubbed.starts_with('<') {
        return fallback.to_string();
    }
    for &(code, en, zh) in SAID_CODES {
        if scrubbed == code {
            return format!("{en} · {zh} ({code})");
        }
    }
    if scrubbed.chars().count() > 300 {
        let head: String = scrubbed.chars().take(300).collect();
        format!("{head}…")
    } else {
        scrubbed
    }
}

/// 解析 KeyPool 中的凭据字符串（支持 OAuth JSON、Magpie JSON 与裸 API Key）。
pub fn parse_credential(secret: &str) -> Result<Credential, PluginError> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err(PluginError::new("unauthorized", "Open Design 凭据为空"));
    }
    if trimmed.starts_with('{') {
        let v: Value = serde_json::from_str(trimmed)
            .map_err(|_| PluginError::new("unauthorized", "Open Design JSON 凭据格式无效"))?;
        return parse_credential_json(&v);
    }
    if !is_safe_header_token(trimmed) {
        return Err(PluginError::new(
            "unauthorized",
            "Open Design API Key 含空白或非法控制字符",
        ));
    }
    if trimmed.starts_with(CONTROL_KEY_PREFIX) {
        return Ok(Credential {
            runtime_key: None,
            control_key: Some(trimmed.to_string()),
            email: None,
            account_id: None,
            uid: None,
            is_oauth: false,
        });
    }
    Ok(Credential {
        runtime_key: Some(trimmed.to_string()),
        control_key: None,
        email: None,
        account_id: None,
        uid: None,
        is_oauth: false,
    })
}

/// 解析 JSON 对象形态的凭据（支持本插件格式与 Magpie `access`/`control` 格式）。
pub fn parse_credential_json(v: &Value) -> Result<Credential, PluginError> {
    if !v.is_object() {
        return Err(PluginError::new(
            "unauthorized",
            "Open Design 凭据 JSON 必须是对象",
        ));
    }
    let raw_runtime = non_empty_str(v.get("runtime_key"))
        .or_else(|| non_empty_str(v.get("runtimeKey")))
        .or_else(|| non_empty_str(v.get("access")))
        .or_else(|| non_empty_str(v.get("api_key")))
        .or_else(|| non_empty_str(v.get("key")));
    let runtime_key = raw_runtime.filter(|k| !k.starts_with(CONTROL_KEY_PREFIX));

    let control_key = non_empty_str(v.get("control_key"))
        .or_else(|| non_empty_str(v.get("controlKey")))
        .or_else(|| non_empty_str(v.get("control")))
        .or_else(|| non_empty_str(v.pointer("/metadata/control")))
        .or_else(|| non_empty_str(v.get("key")).filter(|k| k.starts_with(CONTROL_KEY_PREFIX)));

    if let Some(ref k) = runtime_key
        && !is_safe_header_token(k)
    {
        return Err(PluginError::new(
            "unauthorized",
            "Open Design runtime_key 含空白或非法控制字符",
        ));
    }
    if let Some(ref k) = control_key
        && !is_safe_header_token(k)
    {
        return Err(PluginError::new(
            "unauthorized",
            "Open Design control_key 含空白或非法控制字符",
        ));
    }
    if runtime_key.is_none() && control_key.is_none() {
        return Err(PluginError::new(
            "unauthorized",
            "Open Design 凭据缺少 runtime_key 或 control_key",
        ));
    }
    let email = non_empty_str(v.get("email"));
    let account_id = non_empty_str(v.get("account_id"))
        .or_else(|| non_empty_str(v.get("accountId")))
        .or_else(|| email.clone());
    let uid = non_empty_str(v.get("uid"))
        .or_else(|| non_empty_str(v.get("id")))
        .or_else(|| non_empty_str(v.get("appUserId")));
    let is_oauth = v
        .get("auth_type")
        .and_then(Value::as_str)
        .is_some_and(|t| t == "oauth")
        || (runtime_key.is_some() && control_key.is_some());

    Ok(Credential {
        runtime_key,
        control_key,
        email,
        account_id,
        uid,
        is_oauth,
    })
}

/// 校验 `authorize` 的 `method` 参数：空、`oauth`、`device_code`、`device-code` 均走设备码流程。
pub fn validate_authorize_method(method: &str) -> Result<(), PluginError> {
    let m = method.trim();
    if m.is_empty()
        || m.eq_ignore_ascii_case("oauth")
        || m.eq_ignore_ascii_case("device_code")
        || m.eq_ignore_ascii_case("device-code")
    {
        Ok(())
    } else {
        Err(PluginError::invalid_input(format!(
            "provider-opendesign 不支持 `{m}` 授权方式（支持 OAuth 设备码 `device_code` / `oauth`，或直接在 KeyPool 添加 API Key）"
        )))
    }
}

/// URL 路径段百分号编码（RFC 3986 非保留字符直接保留）。
pub fn encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 控制面设备授权发起 URL。
pub fn device_start_url(control_base: &str) -> String {
    format!("{}{DEVICE_AUTH_PATH}", control_base.trim_end_matches('/'))
}

/// 控制面设备授权轮询 URL。
pub fn device_token_url(control_base: &str, device_id: &str) -> String {
    format!(
        "{}{DEVICE_AUTH_PATH}/{}/token",
        control_base.trim_end_matches('/'),
        encode_path_segment(device_id)
    )
}

/// 设备授权启动请求体（与 `vela login` / Magpie 一致）。
pub fn device_start_body(device_host: &str) -> Value {
    let host = device_host.trim();
    let host = if host.is_empty() {
        DEFAULT_DEVICE_HOST
    } else {
        host
    };
    json!({
        "cliVersion": CLI_VERSION,
        "host": host,
        "profile": "prod",
    })
}

/// 将 `device_id` 映射为符合宿主存储键规范（`[A-Za-z0-9._-]`、不以 `.` 开头、<= 128 字节）的隔离存储键。
///
/// 使用两路域分离 64 位 FNV-1a 拼接成 128 位十六进制摘要，零外部依赖且不在文件名暴露原始 `device_id`。
pub fn device_storage_key(device_id: &str) -> String {
    fn fnv1a64(seed: u64, data: &[u8]) -> u64 {
        let mut h = seed;
        for &b in data {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        h
    }
    let h1 = fnv1a64(0xcbf2_9ce4_8422_2325, device_id.as_bytes());
    let mut second = Vec::with_capacity(device_id.len() + 12);
    second.extend_from_slice(b"opendesign:");
    second.extend_from_slice(device_id.as_bytes());
    let h2 = fnv1a64(0x8422_2325_cbf2_9ce4, &second);
    format!("dev-{h1:016x}{h2:016x}")
}

/// 设备授权发起的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStart {
    /// 设备授权会话 ID（作为 `auth_id` 返回给宿主）。
    pub device_id: String,
    /// 轮询密钥（只存于插件隔离存储，不暴露在 `auth_id` 中）。
    pub device_secret: String,
    /// 给宿主展示的授权对象（兼容 `provider-copilot` 与桌面端展示字段）。
    pub public_payload: Value,
}

/// 解释 `POST /api/v1/cli/device-authorizations` 响应。
pub fn interpret_device_start(status: u16, body: &Value) -> Result<DeviceStart, PluginError> {
    let device_id = non_empty_str(body.get("deviceId"));
    let device_secret = non_empty_str(body.get("deviceSecret"));
    if !(200..300).contains(&status) || device_id.is_none() || device_secret.is_none() {
        return Err(PluginError::internal(format!(
            "Open Design 设备登录启动失败：控制面返回 {status}（{}）",
            said(body, "缺少 deviceId 或 deviceSecret")
        )));
    }
    let device_id = device_id.unwrap_or_default();
    let device_secret = device_secret.unwrap_or_default();
    let user_code = non_empty_str(body.get("userCode")).unwrap_or_default();
    let verification_uri = non_empty_str(body.get("activationUrl")).unwrap_or_default();
    let interval = body
        .get("pollIntervalSeconds")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(2);
    let expires_at = non_empty_str(body.get("expiresAt"));
    let instructions = if user_code.is_empty() {
        "在打开的 Open Design 页面确认 CLI 登录授权，完成后自动写入凭据。".to_string()
    } else {
        format!(
            "在打开的 Open Design 页面确认 CLI 登录授权（验证码 {user_code}），完成后自动写入凭据。"
        )
    };
    let mut payload = json!({
        "auth_id": device_id,
        "user_code": user_code,
        "verification_uri": verification_uri,
        "interval": interval,
        "instructions": instructions,
    });
    if let Some(exp) = expires_at {
        payload["expires_at"] = json!(exp);
    }
    Ok(DeviceStart {
        device_id,
        device_secret,
        public_payload: payload,
    })
}

/// 单次轮询 `POST /api/v1/cli/device-authorizations/{id}/token` 的判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicePoll {
    /// 审批完成：拿到双 Key 凭据，清理暂存并交给宿主加密入池。
    Approved(Credential),
    /// 用户尚未审批：保留暂存，返回 `refused` (`authorization_pending`) 等下次轮询。
    Pending,
    /// 会话已过期 / 拒绝 / 取消 / 无效：清理暂存，返回 `needs-reauth`。
    Expired(String),
    /// 暂时性或上游异常：保留暂存，返回错误以便重试。
    Transient(String),
}

/// 解释 `POST /api/v1/cli/device-authorizations/{id}/token` 响应。
pub fn interpret_device_poll(status: u16, body: &Value) -> DevicePoll {
    if (200..300).contains(&status) {
        let user = body.get("user").unwrap_or(&Value::Null);
        let runtime_key = non_empty_str(body.get("runtimeKey"))
            .or_else(|| non_empty_str(user.get("runtimeKey")))
            .filter(|k| !k.starts_with(CONTROL_KEY_PREFIX));
        let control_key =
            non_empty_str(body.get("controlKey")).or_else(|| non_empty_str(user.get("controlKey")));
        if let (Some(rt), Some(ctrl)) = (runtime_key, control_key) {
            if !is_safe_header_token(&rt) || !is_safe_header_token(&ctrl) {
                return DevicePoll::Transient("控制面返回的凭据格式不合法".into());
            }
            let email = non_empty_str(user.get("email"));
            let account_id = email.clone();
            let uid =
                non_empty_str(user.get("id")).or_else(|| non_empty_str(user.get("appUserId")));
            return DevicePoll::Approved(Credential {
                runtime_key: Some(rt),
                control_key: Some(ctrl),
                email,
                account_id,
                uid,
                is_oauth: true,
            });
        }
    }

    let state = non_empty_str(body.get("status"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if status == 404 || TERMINAL_DEVICE_STATUSES.contains(&state.as_str()) {
        let reason = if state.is_empty() {
            "not_found"
        } else {
            state.as_str()
        };
        return DevicePoll::Expired(format!(
            "Open Design 登录请求已失效（{reason}），请重新发起登录"
        ));
    }
    if status == 401 {
        let why = non_empty_str(body.get("error")).unwrap_or_default();
        let detail = if why == "invalid_device_secret" {
            "授权验证码已失效".to_string()
        } else {
            said(body, "授权已失效")
        };
        return DevicePoll::Expired(format!("Open Design 登录失败：{detail}，请重新发起登录"));
    }
    if status >= 400 {
        return DevicePoll::Transient(format!(
            "Open Design 登录轮询返回 {status}（{}）",
            said(body, "上游暂时不可用")
        ));
    }
    DevicePoll::Pending
}
