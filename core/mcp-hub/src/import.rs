//! MCP 粘贴导入解析、明文密钥脱敏与表单提交前校验（纯 Rust，零原生依赖）。
//!
//! 承接 `ui-decl#invoke-action` 的两项动作：
//! - `parse_mcp_import`：解析 `mcpServers`/`servers` JSON、单对象 JSON、裸 HTTP(S)/回环 URL、
//!   `curl -H` 与 `claude mcp add` CLI 片段，校验安全边界并即时剥离明文密钥；
//! - `prepare_mcp_server`：在**不接触明文密钥**的前提下校验手动添加/编辑表单的非敏感字段与密钥元数据。

mod cli;
mod json;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Component, Path};

use serde_json::Value;

use crate::net::{clean_text, parse_http_url, validate_user_http_url};
use crate::registry::safe_header;
use crate::{PEER_PREFIX, TOOL_PREFIX, cat2, cat3, cat4, is_valid_env_name, u_str};

use self::cli::{looks_like_github_skill_repo, parse_claude_mcp_add, parse_curl_or_raw_url};
use self::json::parse_json_import;

/// 脱敏后回填到粘贴预览框中的占位符（再次解析时绝不得被当成真实密钥提取）。
pub const SCRUBBED_PLACEHOLDER: &str = "<已移入下方加密密钥栏>";

const MAX_URL_BYTES: usize = 2048;
const MAX_COMMAND_BYTES: usize = 4096;
const MAX_ARGS: usize = 128;
pub(crate) const MAX_ENV_VARS: usize = 64;
pub(crate) const MAX_HEADERS: usize = 16;
pub(super) const MAX_TEXT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedSecret {
    pub(super) kind: &'static str,
    pub(super) name: String,
    pub(super) bearer: bool,
    pub(super) value: String,
}

impl ParsedSecret {
    fn to_json(&self) -> Value {
        jobj!(
            "kind": self.kind,
            "name": self.name.as_str(),
            "bearer": self.bearer,
            "value": self.value.as_str(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedServer {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) transport: &'static str,
    pub(super) url: String,
    pub(super) command: String,
    pub(super) args: Vec<String>,
    pub(super) secrets: Vec<ParsedSecret>,
}

impl ParsedServer {
    fn to_json(&self) -> Value {
        jobj!(
            "id": self.id.as_str(),
            "label": self.label.as_str(),
            "transport": self.transport,
            "url": self.url.as_str(),
            "command": self.command.as_str(),
            "args": self.args.iter().cloned().map(Value::String).collect::<Vec<_>>(),
            "secrets": self.secrets.iter().map(ParsedSecret::to_json).collect::<Vec<_>>(),
        )
    }
}

/// 校验 MCP HTTP(S) 端点 URL：
/// 允许任意合法的 `http://` 与 `https://` 地址（含公网、企业内网域名、RFC1918、CGNAT/Tailscale、IPv6 ULA、`localhost` 与回环地址）；
/// 拒绝 `0.0.0.0`、组播、链路本地/云元数据地址（`169.254.0.0/16`、`fe80::/10`）、内联凭据、`#fragment` 与 `{...}` 占位符。
pub fn validate_mcp_endpoint_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let _ = validate_user_http_url(trimmed, MAX_URL_BYTES, "MCPs 端点 URL")?;
    Ok(trimmed.to_string())
}

/// 校验 stdio 启动命令（非空、`<= 4096` 字节、无控制字符、无 `..` 路径穿越）。
pub fn validate_stdio_command(raw: &str) -> Result<String, String> {
    let cmd = raw.trim();
    if cmd.is_empty() || cmd.len() > MAX_COMMAND_BYTES {
        return Err("stdio 启动命令不能为空且长度不超过 4096 字节".into());
    }
    if cmd.chars().any(char::is_control) {
        return Err("stdio 启动命令不能包含控制字符".into());
    }
    if Path::new(cmd)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("stdio 启动命令不能包含 `..` 路径穿越片段".into());
    }
    Ok(cmd.to_string())
}

fn is_windows_batch_command(command: &str) -> bool {
    let lower = command.trim().to_ascii_lowercase();
    lower.ends_with(".bat") || lower.ends_with(".cmd")
}

pub(crate) fn validate_stdio_args(
    command: &str,
    args: &[String],
    scope: &str,
) -> Result<(), String> {
    if args.len() > MAX_ARGS {
        return Err(cat4(
            scope,
            "的 args 数量不能超过 ",
            &u_str(MAX_ARGS),
            " 个",
        ));
    }
    let reject_newlines = is_windows_batch_command(command);
    for arg in args {
        if arg.len() > MAX_TEXT_BYTES || arg.contains('\0') {
            return Err(cat2(scope, "的 args 包含非法字符或过长"));
        }
        if reject_newlines && arg.contains(['\r', '\n']) {
            return Err(cat2(scope, "的批处理命令参数不能包含换行符"));
        }
    }
    Ok(())
}

pub(crate) fn valid_server_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != "."
        && id != ".."
        && !id.starts_with(PEER_PREFIX)
        && !id.starts_with(TOOL_PREFIX)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_secret_query_key(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "api_key"
            | "apikey"
            | "api-key"
            | "token"
            | "access_token"
            | "auth_token"
            | "key"
            | "secret"
            | "authorization"
    )
}

pub(super) fn derive_label_from_url(url: &str) -> String {
    if let Ok(parsed) = parse_http_url(url.trim()) {
        let bare = parsed.host_lower();
        if bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
            return match parsed.port {
                Some(port) => cat3("Local MCP (", &u_str(port as usize), ")"),
                None => "Local MCP".to_string(),
            };
        }
        let parts: Vec<&str> = bare
            .split('.')
            .filter(|p| {
                !matches!(
                    *p,
                    "" | "www"
                        | "mcp"
                        | "api"
                        | "docs"
                        | "com"
                        | "io"
                        | "ai"
                        | "dev"
                        | "app"
                        | "org"
                        | "net"
                        | "tech"
                        | "co"
                )
            })
            .collect();
        if let Some(core) = parts.first() {
            let mut chars = core.chars();
            if let Some(first) = chars.next() {
                let mut out = String::with_capacity(core.len());
                out.push(first.to_ascii_uppercase());
                out.push_str(chars.as_str());
                return out;
            }
        }
        return parsed.host;
    }
    "MCP Server".to_string()
}

pub(super) fn derive_label_from_command(command: &str) -> String {
    let base = Path::new(command.trim())
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Local MCP");
    clean_text(base, 80)
}

pub(super) fn scrub_url_secrets(raw_url: &str) -> (String, Vec<ParsedSecret>) {
    let trimmed = raw_url.trim().trim_matches(['"', '\'']);
    let (without_frag, frag) = match trimmed.split_once('#') {
        Some((u, f)) => (u, Some(f)),
        None => (trimmed, None),
    };
    let Some((base, query)) = without_frag.split_once('?') else {
        return (trimmed.to_string(), Vec::new());
    };

    let mut kept_params = Vec::new();
    let mut extracted = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            let val = v.trim();
            if is_secret_query_key(k) && !val.is_empty() && val != SCRUBBED_PLACEHOLDER {
                extracted.push(ParsedSecret {
                    kind: "header",
                    name: "authorization".into(),
                    bearer: true,
                    value: val.to_string(),
                });
                continue;
            }
        }
        kept_params.push(pair);
    }

    let mut clean = base.to_string();
    if !kept_params.is_empty() {
        clean.push('?');
        clean.push_str(&kept_params.join("&"));
    }
    if let Some(f) = frag
        && !f.is_empty()
    {
        clean.push('#');
        clean.push_str(f);
    }
    (clean, extracted)
}

fn import_result_json(
    scrubbed_text: String,
    had_inline_secrets: bool,
    servers: Vec<ParsedServer>,
) -> Value {
    jobj!(
        "scrubbed_text": scrubbed_text,
        "had_inline_secrets": had_inline_secrets,
        "servers": servers.iter().map(ParsedServer::to_json).collect::<Vec<_>>(),
    )
}

/// `ui-decl#invoke-action("parse_mcp_import")` 的纯函数实现。
pub fn parse_mcp_import(input: &Value) -> Result<Value, String> {
    let raw = input
        .get("raw")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if raw.is_empty() {
        return Err(
            "请粘贴 HTTP/stdio mcpServers JSON 配置、HTTP(S) MCPs 地址、curl 或 claude mcp add 命令"
                .into(),
        );
    }

    if raw.starts_with('{') {
        let (servers, scrubbed_text, had_inline_secrets) = parse_json_import(raw)?;
        return Ok(import_result_json(
            scrubbed_text,
            had_inline_secrets,
            servers,
        ));
    }

    if looks_like_github_skill_repo(raw) {
        return Err("这是技能仓库地址，请切换到「技能库」页导入".into());
    }

    if let Some(res) = parse_claude_mcp_add(raw) {
        let (server, scrubbed_text, had_inline_secrets) = res?;
        return Ok(import_result_json(
            scrubbed_text,
            had_inline_secrets,
            vec![server],
        ));
    }

    if let Some((clean_url, secrets)) = parse_curl_or_raw_url(raw) {
        let clean_url = validate_mcp_endpoint_url(&clean_url)?;
        let had_inline_secrets = !secrets.is_empty();
        let server = ParsedServer {
            id: String::new(),
            label: derive_label_from_url(&clean_url),
            transport: "http",
            url: clean_url.clone(),
            command: String::new(),
            args: Vec::new(),
            secrets,
        };
        return Ok(import_result_json(
            clean_url,
            had_inline_secrets,
            vec![server],
        ));
    }

    Err(
        "未识别的 MCP 配置：请粘贴 mcpServers JSON、https:// 或回环 http://127.0.0.1 地址、curl 或 claude mcp add 命令"
            .into(),
    )
}

fn extract_args_field(values: &Value) -> Result<Vec<String>, String> {
    match values.get("args") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "启动参数列表必须全部是字符串".to_string())
            })
            .collect(),
        Some(Value::String(text)) => Ok(text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()),
        Some(_) => Err("启动参数格式无效".into()),
    }
}

fn validate_declared_secrets(
    secrets: &[Value],
    is_env: bool,
    allow_oauth_secret: bool,
) -> Result<bool, String> {
    let limit = if is_env {
        MAX_ENV_VARS
    } else {
        MAX_HEADERS + usize::from(allow_oauth_secret)
    };
    if secrets.len() > limit {
        return Err(if is_env {
            "单个 stdio MCP 服务最多配置 64 个环境变量".into()
        } else {
            "单个 MCP 服务最多配置 16 个鉴权请求头".into()
        });
    }
    let mut seen = BTreeSet::new();
    let mut saw_oauth_secret = false;
    for item in secrets {
        let kind = item
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or(if is_env { "env" } else { "header" })
            .trim();
        if !is_env && kind == "oauth_client_secret" {
            if !allow_oauth_secret {
                return Err("仅在 OAuth 登录模式下允许配置 OAuth Client Secret".into());
            }
            if saw_oauth_secret {
                return Err("OAuth Client Secret 只能配置一项".into());
            }
            saw_oauth_secret = true;
            continue;
        }
        if kind != (if is_env { "env" } else { "header" }) {
            return Err(if is_env {
                "stdio MCP 仅支持环境变量（env），不支持 HTTP 请求头或 OAuth 密钥".into()
            } else {
                "HTTP MCP 仅支持请求头（header）或 OAuth Client Secret，不支持环境变量".into()
            });
        }
        let raw_name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        let name = if is_env {
            let trimmed = raw_name.trim();
            if !is_valid_env_name(trimmed) {
                return Err(cat3("环境变量名 `", raw_name, "` 不合法"));
            }
            trimmed.to_string()
        } else {
            let lower = raw_name.trim().to_ascii_lowercase();
            if !safe_header(&lower) {
                return Err(cat3(
                    "请求头名称 `",
                    raw_name,
                    "` 不合法或属于受保护的传输头",
                ));
            }
            lower
        };
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(cat3(
                if is_env {
                    "环境变量 `"
                } else {
                    "请求头 `"
                },
                &name,
                "` 重复声明",
            ));
        }
        let has_value = item
            .get("has_value")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let keep_existing = item
            .get("keep_existing")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !has_value && !keep_existing {
            return Err(if is_env {
                cat3("请填写环境变量 `", &name, "` 的值")
            } else {
                cat3("请填写请求头 `", raw_name.trim(), "` 的密钥")
            });
        }
    }
    Ok(saw_oauth_secret)
}

#[inline(never)]
fn prepare_http_oauth(values: &Value, secrets: &[Value]) -> Result<(String, Value), String> {
    let secret_item = secrets
        .iter()
        .find(|s| crate::opt_str_trimmed(s, "kind") == Some("oauth_client_secret"));
    let cid = values
        .get("oauth_client_id")
        .map(|v| crate::oauth::parse_oauth_opt_text(v, 256, "OAuth Client ID"))
        .transpose()?
        .flatten();
    let scopes = values
        .get("oauth_scopes")
        .map(|v| crate::oauth::parse_oauth_opt_text(v, 1024, "OAuth Scopes"))
        .transpose()?
        .flatten();
    let clear_client_secret = crate::opt_bool(values, "clear_oauth_client_secret")
        || crate::opt_bool(values, "clear_client_secret");
    let has_oauth_fields = secret_item.is_some()
        || cid.is_some()
        || scopes.is_some()
        || clear_client_secret
        || values
            .get("oauth_callback_port")
            .is_some_and(|v| !v.is_null() && v.as_str().map(str::trim) != Some(""));

    let auth_mode = match crate::opt_str_trimmed(values, "auth_mode") {
        Some(m) if m.eq_ignore_ascii_case("none") => "none",
        Some(m) if m.eq_ignore_ascii_case("headers") => "headers",
        Some(m) if m.eq_ignore_ascii_case("oauth") => "oauth",
        Some(other) => return Err(cat3("不支持的认证方式 `", other, "`")),
        None if has_oauth_fields => "oauth",
        None if !secrets.is_empty() => "headers",
        None => "none",
    };

    let saw_oauth_secret = validate_declared_secrets(secrets, false, auth_mode == "oauth")?;
    if auth_mode != "oauth" {
        return Ok((auth_mode.to_string(), Value::Null));
    }

    let callback_port = crate::oauth::parse_oauth_port(values.get("oauth_callback_port"))?;
    let has_client_secret =
        !clear_client_secret && secret_item.is_some_and(|s| crate::opt_bool(s, "has_value"));
    let keep_client_secret = !clear_client_secret
        && saw_oauth_secret
        && secret_item.is_some_and(|s| crate::opt_bool(s, "keep_existing"))
        && !has_client_secret;
    if (has_client_secret || keep_client_secret) && cid.is_none() {
        return Err("填写 OAuth Client Secret 时必须同时填写 Client ID".into());
    }

    let mut oauth_obj = jobj!(
        "enabled": true,
        "has_client_secret": has_client_secret,
        "keep_client_secret": keep_client_secret,
        "clear_client_secret": clear_client_secret,
    );
    crate::put_opt_str(&mut oauth_obj, "client_id", cid.as_deref());
    crate::put_opt_u64(
        &mut oauth_obj,
        "callback_port",
        callback_port.map(u64::from),
    );
    crate::put_opt_str(&mut oauth_obj, "scopes", scopes.as_deref());
    Ok((auth_mode.to_string(), oauth_obj))
}

/// `ui-decl#invoke-action("prepare_mcp_server")` 的纯函数实现：
/// 仅校验非敏感字段与密钥元数据（`kind`/`name`/`bearer`/`has_value`/`keep_existing`），绝不接收或回显明文密钥。
pub fn prepare_mcp_server(input: &Value) -> Result<Value, String> {
    let mode = input
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("add");
    if mode != "add" && mode != "edit" {
        return Err(cat3("不支持的编辑模式 `", mode, "`"));
    }
    let values = input
        .get("values")
        .filter(|v| v.is_object())
        .ok_or_else(|| "缺少 values 表单字段对象".to_string())?;
    let transport = values
        .get("transport")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http".to_string());
    if transport != "http" && transport != "stdio" {
        return Err(cat3("不支持的传输方式 `", &transport, "`"));
    }

    let id = values
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if !id.is_empty() && !valid_server_id(&id) {
        return Err(cat3("服务 ID `", &id, "` 不合法：仅允许字母、数字与 - _ ."));
    }

    let raw_label = values
        .get("label")
        .and_then(Value::as_str)
        .map(|s| clean_text(s.trim(), 80))
        .unwrap_or_default();
    if mode == "edit" && values.get("label").is_some() && raw_label.is_empty() {
        return Err("服务名称不能为空".into());
    }

    let secrets = input
        .get("secrets")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if transport == "http" {
        let raw_url = values
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let url = validate_mcp_endpoint_url(raw_url)?;
        let (auth_mode, oauth) = prepare_http_oauth(values, secrets)?;
        let label = if raw_label.is_empty() {
            derive_label_from_url(&url)
        } else {
            raw_label
        };
        return Ok(jobj!(
            "id": id,
            "label": label,
            "transport": "http",
            "url": url,
            "command": "",
            "args": Vec::<Value>::new(),
            "auth_mode": auth_mode,
            "oauth": oauth,
        ));
    }

    let raw_cmd = values
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let command = validate_stdio_command(raw_cmd)?;
    let args = extract_args_field(values)?;
    validate_stdio_args(&command, &args, "stdio MCP ")?;
    let _ = validate_declared_secrets(secrets, true, false)?;

    let label = if raw_label.is_empty() {
        derive_label_from_command(&command)
    } else {
        raw_label
    };
    Ok(jobj!(
        "id": id,
        "label": label,
        "transport": "stdio",
        "url": "",
        "command": command,
        "args": args.into_iter().map(Value::String).collect::<Vec<_>>(),
    ))
}
