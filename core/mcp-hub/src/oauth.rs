//! MCP OAuth 2.1 纯 Rust 核心逻辑（RFC 9728 / RFC 8414 / OIDC / RFC 7591 / RFC 8707 / PKCE S256）。
//!
//! 职责边界：
//! - 零宿主 I/O、零 `SystemTime::now()`、零明文密钥落盘；
//! - `settings.servers[].oauth` 仅保存非敏感元数据与 KeyPool 名称引用；
//! - 令牌回调、编码、解析与退避分类拆分在 `oauth/token.rs`。

#[cfg(test)]
mod tests;
mod token;

pub use token::*;

use std::collections::BTreeSet;

use serde_json::{Map, Value};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::net::{ParsedUrl, clean_text, is_forbidden_endpoint_host, parse_http_url};
use zenpie_plugins_kit::provider::oauth::percent_decode_form;
use zenpie_plugins_kit::{b64_decode, percent_encode, sha256_hex_prefix};

use crate::{
    cat2, cat3, cat4, del_fields, err_code, opt_bool, opt_str_trimmed, opt_str_val, opt_u64_pos,
    parse_json_bytes, put_opt_str, put_opt_u64, set_field, strs_to_json, u_str,
};

/// DCR 客户端名称。
pub const OAUTH_CLIENT_NAME: &str = "ZenPie";

/// 清除登录会话时需移除的运行时字段（保留 `enabled` 与静态 OAuth App 配置）。
pub const RUNTIME_OAUTH_KEYS: &[&str] = &[
    "pool",
    "issuer",
    "token_endpoint",
    "resource",
    "scope",
    "auth_method",
    "signed_in_at",
    "expires_at",
    "retry_at",
    "rate_limits",
];

/// HTTP MCP 运行时所需的精简 OAuth 字段（仅 32 字节，避免枚举变体膨胀）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthRuntimeConfig {
    pub pool: Option<String>,
    pub has_refresh_token: bool,
    pub dead: bool,
}

/// 仅当 `record.oauth.enabled == true` 时提取运行时精简 OAuth 配置。
#[inline(never)]
pub fn parse_oauth_runtime(record: &Value) -> Option<OAuthRuntimeConfig> {
    let obj = record.get("oauth").filter(|v| v.is_object())?;
    if !opt_bool(obj, "enabled") {
        return None;
    }
    Some(OAuthRuntimeConfig {
        pool: opt_str_trimmed(obj, "pool").map(str::to_string),
        has_refresh_token: opt_bool(obj, "has_refresh_token"),
        dead: opt_bool(obj, "dead"),
    })
}

/// 归一化 `record.oauth` 为规范非敏感元数据对象（仅当 `enabled == true` 时返回 `Some`）。
#[inline(never)]
pub fn normalized_oauth_json(record: &Value) -> Option<Value> {
    let obj = record.get("oauth").filter(|v| v.is_object())?;
    if !opt_bool(obj, "enabled") {
        return None;
    }
    let mut out = jobj!(
        "enabled": true,
        "has_refresh_token": opt_bool(obj, "has_refresh_token"),
        "retry_unavailable": opt_bool(obj, "retry_unavailable"),
        "dead": opt_bool(obj, "dead"),
    );
    for key in [
        "pool",
        "client_id",
        "client_secret_pool",
        "issuer",
        "token_endpoint",
        "resource",
        "scope",
        "auth_method",
    ] {
        put_opt_str(&mut out, key, opt_str_trimmed(obj, key));
    }
    put_opt_str(
        &mut out,
        "custom_scopes",
        opt_str_trimmed(obj, "custom_scopes").or_else(|| opt_str_trimmed(obj, "scopes")),
    );
    if let Some(p) = opt_u64_pos(obj, "callback_port").and_then(|n| u16::try_from(n).ok()) {
        set_field(&mut out, "callback_port", Value::from(p));
    }
    for key in ["signed_in_at", "expires_at", "retry_at", "rate_limits"] {
        put_opt_u64(&mut out, key, opt_u64_pos(obj, key));
    }
    Some(out)
}

/// 清除 `oauth` JSON 对象上的运行时会话字段，保留静态 OAuth App 配置与 `enabled`。
#[inline(never)]
pub fn clear_oauth_runtime_fields(oauth_obj: &mut Value) {
    del_fields(oauth_obj, RUNTIME_OAUTH_KEYS);
    set_field(oauth_obj, "has_refresh_token", Value::Bool(false));
    set_field(oauth_obj, "retry_unavailable", Value::Bool(false));
    set_field(oauth_obj, "dead", Value::Bool(false));
}

/// 提取一条服务记录上的所有 OAuth KeyPool 引用（`pool` 与 `client_secret_pool`）。
#[inline(never)]
pub fn oauth_pools_in_record(record: &Value) -> Vec<String> {
    let mut pools = Vec::new();
    if let Some(obj) = record.get("oauth").filter(|v| v.is_object()) {
        if let Some(p) = opt_str_trimmed(obj, "pool") {
            pools.push(p.to_string());
        }
        if let Some(p) = opt_str_trimmed(obj, "client_secret_pool")
            && !pools.iter().any(|x| x == p)
        {
            pools.push(p.to_string());
        }
    }
    pools
}

/// 校验 ASCII 可见字符令牌（不含空白与控制字符）。
#[inline(never)]
pub(crate) fn check_ascii_tok(raw: &str, label: &str) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(err_code("unauthorized", &cat2(label, " 格式无效")));
    }
    Ok(trimmed.to_string())
}

/// 计算 `access_token` 的 16 字符小写 SHA-256 十六进制前缀（用于 401 单飞刷新去重）。
#[inline(never)]
pub fn token_hash16(access_token: &str) -> String {
    let full = sha256_hex_prefix(access_token);
    full[..full.len().min(16)].to_string()
}

/// 从 KeyPool 凭据 JSON 字符串提取 `(access_token, has_refresh_token)`（供 `rpc_http` 热路径使用）。
#[inline(never)]
pub fn parse_runtime_access_token(raw: &str) -> Result<(String, bool), PluginError> {
    let val = parse_json_bytes(raw.as_bytes())
        .ok_or_else(|| err_code("needs-reauth", "MCP OAuth 凭据格式无效，请重新登录"))?;
    let access_raw = opt_str_trimmed(&val, "access_token")
        .ok_or_else(|| err_code("needs-reauth", "MCP OAuth 凭据缺少 access_token"))?;
    let access = check_ascii_tok(access_raw, "access_token")?;
    let has_rt = opt_str_trimmed(&val, "refresh_token").is_some();
    Ok((access, has_rt))
}

/// 校验并解析 OAuth 可选回环端口（空/`0`/`null` 返回 `None`，合法范围 `1..=65535`）。
#[inline(never)]
pub(crate) fn parse_oauth_port(v: Option<&Value>) -> Result<Option<u16>, String> {
    let Some(val) = v.filter(|x| !x.is_null()) else {
        return Ok(None);
    };
    let err = || "OAuth 回调端口须为 1~65535 整数".to_string();
    match val {
        Value::Number(n) => match n.as_u64() {
            Some(0) => Ok(None),
            Some(raw) => u16::try_from(raw).map(Some).map_err(|_| err()),
            None => Err(err()),
        },
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed == "0" {
                return Ok(None);
            }
            let p = trimmed.parse::<u16>().map_err(|_| err())?;
            Ok((p > 0).then_some(p))
        }
        _ => Err(err()),
    }
}

/// 校验可选 OAuth 文本参数（拒绝控制字符与超长文本）。
#[inline(never)]
pub(crate) fn parse_oauth_opt_text(
    v: &Value,
    max_len: usize,
    label: &str,
) -> Result<Option<String>, String> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.len() > max_len || trimmed.chars().any(char::is_control) {
                return Err(cat2(label, " 格式无效或过长"));
            }
            Ok(Some(trimmed.to_string()))
        }
        _ => Err(cat2(label, " 必须是字符串")),
    }
}

/// 结构化 OAuth 发现 / 注册错误类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthErrorKind {
    NoSignIn,
    NoRegistration,
    ClientRefused,
    FirewallBlocked,
    UnsupportedPkce,
    DiscoveryFailed,
}

impl OAuthErrorKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoSignIn => "no_sign_in",
            Self::NoRegistration => "no_registration",
            Self::ClientRefused => "client_refused",
            Self::FirewallBlocked => "firewall_blocked",
            Self::UnsupportedPkce => "unsupported_pkce",
            Self::DiscoveryFailed => "discovery_failed",
        }
    }
}

/// 构造 `needs_host_grant` 响应。
#[inline(never)]
pub fn needs_host_grant_json(hosts: &[String], stage: &str, message: &str) -> Value {
    jobj!(
        "status": "needs_host_grant",
        "hosts": strs_to_json(hosts),
        "stage": stage,
        "message": message,
    )
}

/// 构造结构化 `error` 响应。
#[inline(never)]
pub fn oauth_error_json(kind: OAuthErrorKind, message: &str) -> Value {
    jobj!(
        "status": "error",
        "error_kind": kind.as_str(),
        "message": message,
    )
}

/// 从 WIT HTTP 响应头数组提取某个头名的**全部**值（大小写不敏感）。
#[inline(never)]
pub fn header_values(headers: &Value, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for h in headers.as_array().into_iter().flatten() {
        if h.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
            && let Some(raw_b64) = h.get("value").and_then(Value::as_str)
            && let Some(raw) = b64_decode(raw_b64)
            && let Ok(text) = String::from_utf8(raw)
        {
            out.push(text);
        }
    }
    out
}

/// 解析多条 `WWW-Authenticate` 中的 Bearer 挑战，提取 `(resource_metadata, scope)`。
#[inline(never)]
pub fn parse_www_authenticate_bearer(values: &[String]) -> (Option<String>, Option<String>) {
    let mut metadata: Option<String> = None;
    let mut scope: Option<String> = None;
    for raw in values {
        let Some(mut s) = find_bearer_params(raw) else {
            continue;
        };
        loop {
            s = s.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
            let Some(eq) = s.find('=') else {
                break;
            };
            let key = s[..eq].trim();
            if key.is_empty() || key.chars().any(char::is_whitespace) {
                break;
            }
            s = s[eq + 1..].trim_start();
            let val = if let Some(after_q) = s.strip_prefix('"') {
                let mut buf = String::new();
                let mut chars = after_q.char_indices();
                let mut next_idx = after_q.len();
                while let Some((idx, ch)) = chars.next() {
                    if ch == '\\' {
                        if let Some((_, esc)) = chars.next() {
                            buf.push(esc);
                        }
                    } else if ch == '"' {
                        next_idx = idx + 1;
                        break;
                    } else {
                        buf.push(ch);
                    }
                }
                s = &after_q[next_idx..];
                buf
            } else {
                let end = s.find(',').unwrap_or(s.len());
                let v = s[..end].trim().to_string();
                s = &s[end..];
                v
            };
            if !val.is_empty() {
                if key.eq_ignore_ascii_case("resource_metadata") {
                    metadata = Some(val);
                } else if key.eq_ignore_ascii_case("scope") {
                    scope = Some(val);
                }
            }
        }
    }
    (metadata, scope)
}

fn find_bearer_params(header_val: &str) -> Option<&str> {
    let trimmed = header_val.trim();
    if let Some(tail) = strip_bearer_prefix(trimmed) {
        return Some(tail);
    }
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, &b) in trimmed.as_bytes().iter().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
        } else if b == b'"' {
            in_quotes = true;
        } else if b == b','
            && let Some(tail) = strip_bearer_prefix(trimmed[i + 1..].trim_start())
        {
            return Some(tail);
        }
    }
    None
}

fn strip_bearer_prefix(s: &str) -> Option<&str> {
    if s.len() >= 6 && s[..6].eq_ignore_ascii_case("bearer") {
        let rest = &s[6..];
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return Some(rest.trim());
        }
    }
    None
}

/// 判定是否为前置防火墙/WAF 拦截的 403。
pub fn is_firewall_403(
    status: u16,
    content_type: Option<&str>,
    cf_mitigated: Option<&str>,
) -> bool {
    status == 403
        && (content_type
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("text/html")
            || cf_mitigated.is_some_and(|v| !v.trim().is_empty()))
}

/// 判断 URL 是否可安全交给系统浏览器或出站请求（仅 `http://` / `https://`、无 userinfo、非禁用主机）。
#[inline(never)]
pub fn is_web_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return false;
    }
    parse_http_url(trimmed).is_ok_and(|p| {
        !p.has_userinfo && !p.host.is_empty() && !is_forbidden_endpoint_host(&p.host_lower())
    })
}

/// 提取规范化的 URL `origin`（`scheme://host[:port]`）。
pub fn url_origin(parsed: &ParsedUrl) -> String {
    cat3(&parsed.scheme, "://", &parsed.authority_no_userinfo())
}

/// 提取 URL 路径部分（去掉 `?query` 及末尾 `/`；根路径返回空串）。
pub fn url_path_trimmed(parsed: &ParsedUrl) -> &str {
    parsed
        .path_and_query
        .split_once('?')
        .map_or(parsed.path_and_query.as_str(), |(p, _)| p)
        .trim_end_matches('/')
}

/// 构造 RFC 9728 Protected Resource Metadata 候选 URL 列表。
#[inline(never)]
pub fn prm_candidate_urls(
    server_url: &str,
    resource_metadata_hint: Option<&str>,
) -> Result<Vec<String>, String> {
    let parsed = parse_http_url(server_url.trim())?;
    let origin = url_origin(&parsed);
    let path = url_path_trimmed(&parsed);
    let mut out = Vec::with_capacity(3);
    if let Some(hint) = resource_metadata_hint
        .map(str::trim)
        .filter(|h| is_web_url(h))
    {
        out.push(hint.to_string());
    }
    if !path.is_empty() {
        let with_path = cat3(&origin, "/.well-known/oauth-protected-resource", path);
        if !out.contains(&with_path) {
            out.push(with_path);
        }
    }
    let root = cat2(&origin, "/.well-known/oauth-protected-resource");
    if !out.contains(&root) {
        out.push(root);
    }
    Ok(out)
}

/// 构造 RFC 8414 / OIDC Authorization Server Metadata 候选 URL 列表（兼容路径型 Issuer）。
#[inline(never)]
pub fn as_metadata_candidate_urls(issuer: &str) -> Result<Vec<String>, String> {
    let trimmed = issuer.trim().trim_end_matches('/');
    let parsed = parse_http_url(trimmed)?;
    if parsed.has_userinfo || is_forbidden_endpoint_host(&parsed.host_lower()) {
        return Err(cat3("授权服务器地址不合法（", issuer, "）"));
    }
    let origin = url_origin(&parsed);
    let path = url_path_trimmed(&parsed);
    Ok(if !path.is_empty() {
        vec![
            cat3(&origin, "/.well-known/oauth-authorization-server", path),
            cat3(&origin, "/.well-known/openid-configuration", path),
            cat2(trimmed, "/.well-known/openid-configuration"),
            cat2(trimmed, "/.well-known/oauth-authorization-server"),
        ]
    } else {
        vec![
            cat2(trimmed, "/.well-known/oauth-authorization-server"),
            cat2(trimmed, "/.well-known/openid-configuration"),
        ]
    })
}

/// RFC 9728 受保护资源元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrmMetadata {
    pub resource: Option<String>,
    pub issuer: String,
    pub scopes_joined: String,
}

/// 解析 RFC 9728 PRM JSON（要求至少包含 1 个非空 `authorization_servers`）。
#[inline(never)]
pub fn parse_prm(body: &Value) -> Option<PrmMetadata> {
    let issuer = body
        .get("authorization_servers")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().trim_end_matches('/'))
        .find(|s| !s.is_empty())?
        .to_string();
    let scopes_joined = string_array(body.get("scopes_supported")).join(" ");
    Some(PrmMetadata {
        resource: opt_str_trimmed(body, "resource").map(str::to_string),
        issuer,
        scopes_joined,
    })
}

/// 汇总后的 OAuth 发现元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthMeta {
    pub resource: String,
    pub issuer: String,
    pub authorize_url: String,
    pub token_url: String,
    pub register_url: Option<String>,
    pub scope: String,
    pub auth_methods: Vec<String>,
    pub offline_supported: bool,
}

/// 解析并校验 AS Metadata；若声明了 `code_challenge_methods_supported` 但不含 `S256` 则报错。
#[inline(never)]
pub fn parse_as_metadata(
    body: &Value,
    fallback_issuer: &str,
    resource: &str,
) -> Result<Option<OAuthMeta>, (OAuthErrorKind, String)> {
    let Some(authorize) = opt_str_trimmed(body, "authorization_endpoint") else {
        return Ok(None);
    };
    let Some(token) = opt_str_trimmed(body, "token_endpoint") else {
        return Ok(None);
    };
    let challenges = string_array(body.get("code_challenge_methods_supported"));
    if !challenges.is_empty() && !challenges.iter().any(|m| m == "S256") {
        return Err((
            OAuthErrorKind::UnsupportedPkce,
            "授权服务器不支持 PKCE (S256)".to_string(),
        ));
    }
    if !is_web_url(authorize) || !is_web_url(token) {
        return Err((
            OAuthErrorKind::DiscoveryFailed,
            "授权或令牌端点不是合法 HTTP(S) URL".to_string(),
        ));
    }
    let scopes_supported = string_array(body.get("scopes_supported"));
    Ok(Some(OAuthMeta {
        resource: resource.to_string(),
        issuer: opt_str_trimmed(body, "issuer")
            .unwrap_or(fallback_issuer)
            .to_string(),
        authorize_url: authorize.to_string(),
        token_url: token.to_string(),
        register_url: opt_str_trimmed(body, "registration_endpoint")
            .filter(|u| is_web_url(u))
            .map(str::to_string),
        scope: String::new(),
        auth_methods: string_array(body.get("token_endpoint_auth_methods_supported")),
        offline_supported: scopes_supported.iter().any(|s| s == "offline_access"),
    }))
}

/// 2025-03-26 旧规范回退（当 PRM 与 AS 元数据均缺失且上游返回 401 时使用）。
#[inline(never)]
pub fn fallback_2025_03_26_meta(
    server_url: &str,
    resource: &str,
    scope: &str,
) -> Result<OAuthMeta, String> {
    let origin = url_origin(&parse_http_url(server_url.trim())?);
    Ok(OAuthMeta {
        resource: resource.to_string(),
        issuer: origin.clone(),
        authorize_url: cat2(&origin, "/authorize"),
        token_url: cat2(&origin, "/token"),
        register_url: Some(cat2(&origin, "/register")),
        scope: scope.to_string(),
        auth_methods: Vec::new(),
        offline_supported: false,
    })
}

/// 当授权服务器声明支持 `offline_access` 时自动补齐。
#[inline(never)]
pub fn with_offline_scope(scope: &str, offline_supported: bool, static_app: bool) -> String {
    let trimmed = scope.trim();
    if !offline_supported {
        return trimmed.to_string();
    }
    if trimmed.is_empty() {
        return if static_app {
            "offline_access".to_string()
        } else {
            String::new()
        };
    }
    if trimmed.split_whitespace().any(|t| t == "offline_access") {
        trimmed.to_string()
    } else {
        cat2(trimmed, " offline_access")
    }
}

#[inline(never)]
fn push_query_param(query: &mut String, k: &str, v: &str) {
    if !query.is_empty() {
        query.push('&');
    }
    query.push_str(&percent_encode(k));
    query.push('=');
    query.push_str(&percent_encode(v));
}

/// 构造交给宿主 `host_pkce` 拼接 `state` / `code_challenge` / `redirect_uri` 的授权 URL 模板。
#[inline(never)]
pub fn build_authorize_url_template(meta: &OAuthMeta, client_id: &str) -> Result<String, String> {
    if !is_web_url(&meta.authorize_url) {
        return Err("授权页地址不是合法 HTTP(S) URL".to_string());
    }
    let parsed = parse_http_url(meta.authorize_url.trim())?;
    let (base_path, raw_query) = match parsed.path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (parsed.path_and_query.as_str(), None),
    };
    let is_google = parsed.scheme == "https" && parsed.host_lower() == "accounts.google.com";

    let mut query = String::new();
    let mut google_prompts: Vec<String> = Vec::new();
    if let Some(q) = raw_query {
        for pair in q.split('&').filter(|p| !p.is_empty()) {
            let (kr, vr) = pair.split_once('=').unwrap_or((pair, ""));
            let k = percent_decode_form(kr);
            let v = percent_decode_form(vr);
            if matches!(
                k.as_str(),
                "response_type"
                    | "client_id"
                    | "resource"
                    | "scope"
                    | "state"
                    | "code_challenge"
                    | "code_challenge_method"
                    | "redirect_uri"
            ) || (is_google && k == "access_type")
            {
                continue;
            }
            if is_google && k == "prompt" {
                for tok in v.split_whitespace() {
                    if tok != "none" && !google_prompts.iter().any(|p| p == tok) {
                        google_prompts.push(tok.to_string());
                    }
                }
                continue;
            }
            push_query_param(&mut query, &k, &v);
        }
    }

    push_query_param(&mut query, "response_type", "code");
    push_query_param(&mut query, "client_id", client_id);
    if !meta.resource.is_empty() {
        push_query_param(&mut query, "resource", &meta.resource);
    }
    if !meta.scope.is_empty() {
        push_query_param(&mut query, "scope", &meta.scope);
    }
    if is_google {
        push_query_param(&mut query, "access_type", "offline");
        if !google_prompts.iter().any(|p| p == "consent") {
            google_prompts.push("consent".to_string());
        }
        push_query_param(&mut query, "prompt", &google_prompts.join(" "));
    }
    Ok(cat4(&url_origin(&parsed), base_path, "?", &query))
}

/// 协商 RFC 7591 动态客户端注册使用的令牌端点认证方式。
#[inline(never)]
pub fn negotiate_dcr_auth_method(supported: &[String]) -> Result<&'static str, String> {
    if supported.is_empty() || supported.iter().any(|m| m == "none") {
        Ok("none")
    } else if supported.iter().any(|m| m == "client_secret_post") {
        Ok("client_secret_post")
    } else if supported.iter().any(|m| m == "client_secret_basic") {
        Ok("client_secret_basic")
    } else {
        Err(cat2("不支持的令牌认证方式：", &supported.join(", ")))
    }
}

/// 协商用户自建静态 OAuth App 的令牌端点认证方式。
pub fn negotiate_static_app_method(supported: &[String], has_secret: bool) -> &'static str {
    if !has_secret {
        "none"
    } else if supported.iter().any(|m| m == "client_secret_basic")
        && !supported.iter().any(|m| m == "client_secret_post")
    {
        "client_secret_basic"
    } else {
        "client_secret_post"
    }
}

/// 构造 RFC 7591 动态客户端注册请求体。
#[inline(never)]
pub fn build_dcr_body(redirect_uri: &str, auth_method: &str, scope: Option<&str>) -> Value {
    let mut body = jobj!(
        "client_name": OAUTH_CLIENT_NAME,
        "redirect_uris": vec![Value::String(redirect_uri.to_string())],
        "grant_types": vec![
            Value::String("authorization_code".to_string()),
            Value::String("refresh_token".to_string()),
        ],
        "response_types": vec![Value::String("code".to_string())],
        "token_endpoint_auth_method": auth_method,
    );
    put_opt_str(&mut body, "scope", scope);
    body
}

/// 解析 RFC 7591 动态客户端注册响应。
#[inline(never)]
pub fn interpret_dcr_response(
    status: u16,
    raw_body: &[u8],
    requested_method: &str,
) -> Result<(String, Option<String>, String), (OAuthErrorKind, String)> {
    if status == 401 || status == 403 {
        return Err((
            OAuthErrorKind::ClientRefused,
            "授权服务器拒绝动态客户端注册（仅允许白名单客户端），请改填自有 OAuth App 或 API Key"
                .to_string(),
        ));
    }
    if !(200..300).contains(&status) {
        let detail = parse_json_bytes(raw_body)
            .and_then(|v| {
                let c = opt_str_trimmed(&v, "error");
                let d = opt_str_trimmed(&v, "error_description");
                match (c, d) {
                    (Some(c), Some(d)) => Some(cat4(c, " (", &clean_text(d, 120), ")")),
                    (Some(c), None) | (None, Some(c)) => Some(clean_text(c, 120)),
                    (None, None) => None,
                }
            })
            .unwrap_or_else(|| cat2("HTTP ", &u_str(status as usize)));
        return Err((
            OAuthErrorKind::DiscoveryFailed,
            cat3("动态客户端注册失败（", &detail, "）"),
        ));
    }
    let body = parse_json_bytes(raw_body).ok_or_else(|| {
        (
            OAuthErrorKind::DiscoveryFailed,
            "动态客户端注册响应不是合法 JSON".to_string(),
        )
    })?;
    let client_id = opt_str_trimmed(&body, "client_id")
        .ok_or_else(|| {
            (
                OAuthErrorKind::DiscoveryFailed,
                "动态客户端注册响应缺少 client_id".to_string(),
            )
        })?
        .to_string();
    let client_secret = opt_str_trimmed(&body, "client_secret").map(str::to_string);
    let mut method = requested_method.to_string();
    if let Some(assigned) = opt_str_trimmed(&body, "token_endpoint_auth_method") {
        if !matches!(
            assigned,
            "none" | "client_secret_post" | "client_secret_basic"
        ) {
            return Err((
                OAuthErrorKind::DiscoveryFailed,
                cat2("不支持的令牌认证方式：", assigned),
            ));
        }
        method = assigned.to_string();
    }
    if client_secret.is_none() {
        method = "none".to_string();
    } else if method == "none" {
        method = "client_secret_post".to_string();
    }
    Ok((client_id, client_secret, method))
}

/// 按基准名称分配不与现有池冲突的 KeyPool 名。
#[inline(never)]
pub fn allocate_named_pool(base: &str, used: &BTreeSet<String>) -> String {
    if !used.contains(base) {
        return base.to_string();
    }
    for n in 2.. {
        let cand = cat3(base, "-", &u_str(n));
        if !used.contains(&cand) {
            return cand;
        }
    }
    unreachable!("无限递增序号必有可用 pool 名")
}

#[inline(never)]
fn find_server_oauth_mut<'a>(
    settings: &'a mut Value,
    server_id: &str,
) -> Result<&'a mut Value, String> {
    let srv = settings
        .get_mut("servers")
        .and_then(Value::as_array_mut)
        .and_then(|arr| {
            arr.iter_mut()
                .find(|s| s.get("id").and_then(Value::as_str) == Some(server_id))
        })
        .ok_or_else(|| cat3("未知 MCP 服务 `", server_id, "`"))?;
    let has_obj = srv.get("oauth").is_some_and(Value::is_object);
    if !has_obj {
        set_field(srv, "oauth", Value::Object(Map::new()));
    }
    srv.get_mut("oauth")
        .ok_or_else(|| "MCP 服务缺少 oauth 对象".to_string())
}

/// 登录后把非敏感 OAuth 元数据写回 `settings.servers[]`，返回 `(pool, updated_settings, oauth_meta)`。
#[inline(never)]
pub fn apply_oauth_login_to_settings(
    settings: &Value,
    server_id: &str,
    existing_pools: &BTreeSet<String>,
    cred: &Value,
    client_secret_pool: Option<&str>,
) -> Result<(String, Value, Value), String> {
    let mut updated = settings.clone();
    let obj = find_server_oauth_mut(&mut updated, server_id)?;
    let pool = match opt_str_trimmed(obj, "pool") {
        Some(existing) => existing.to_string(),
        None => allocate_named_pool(&cat3("mcp-", server_id, "-oauth"), existing_pools),
    };
    del_fields(obj, RUNTIME_OAUTH_KEYS);
    set_field(obj, "enabled", Value::Bool(true));
    set_field(obj, "pool", Value::String(pool.clone()));
    put_opt_str(obj, "client_secret_pool", client_secret_pool);
    for key in [
        "issuer",
        "token_endpoint",
        "resource",
        "scope",
        "auth_method",
    ] {
        put_opt_str(obj, key, opt_str_trimmed(cred, key));
    }
    put_opt_u64(obj, "signed_in_at", opt_u64_pos(cred, "signed_in_at"));
    put_opt_u64(obj, "expires_at", opt_u64_pos(cred, "expires_at"));
    let has_rt = opt_str_trimmed(cred, "refresh_token").is_some();
    set_field(obj, "has_refresh_token", Value::Bool(has_rt));
    set_field(obj, "retry_unavailable", Value::Bool(false));
    set_field(obj, "dead", Value::Bool(false));

    let oauth_meta = jobj!(
        "issuer": opt_str_val(opt_str_trimmed(cred, "issuer")),
        "scope": opt_str_val(opt_str_trimmed(cred, "scope")),
        "signed_in_at": opt_u64_pos(cred, "signed_in_at"),
        "expires_at": opt_u64_pos(cred, "expires_at"),
        "has_refresh_token": has_rt,
    );
    Ok((pool, updated, oauth_meta))
}

/// 刷新成功后更新 `settings.servers[].oauth` 并清空退避与失效标记。
#[inline(never)]
pub fn apply_oauth_refresh_to_settings(
    settings: &Value,
    server_id: &str,
    cred: &Value,
) -> Result<Value, String> {
    let mut updated = settings.clone();
    let obj = find_server_oauth_mut(&mut updated, server_id)?;
    del_fields(obj, &["retry_at", "rate_limits"]);
    if let Some(exp) = opt_u64_pos(cred, "expires_at") {
        set_field(obj, "expires_at", Value::from(exp));
    } else {
        del_fields(obj, &["expires_at"]);
    }
    put_opt_str(obj, "scope", opt_str_trimmed(cred, "scope"));
    set_field(
        obj,
        "has_refresh_token",
        Value::Bool(opt_str_trimmed(cred, "refresh_token").is_some()),
    );
    set_field(obj, "retry_unavailable", Value::Bool(false));
    set_field(obj, "dead", Value::Bool(false));
    Ok(updated)
}

/// 刷新遇限流/5xx 后在 `settings.servers[].oauth` 中记录退避窗口。
#[inline(never)]
pub fn apply_oauth_retry_to_settings(
    settings: &Value,
    server_id: &str,
    retry_at: u64,
    rate_limits: u32,
    retry_unavailable: bool,
) -> Result<Value, String> {
    let mut updated = settings.clone();
    let obj = find_server_oauth_mut(&mut updated, server_id)?;
    set_field(obj, "retry_at", Value::from(retry_at));
    set_field(obj, "rate_limits", Value::from(rate_limits));
    set_field(obj, "retry_unavailable", Value::Bool(retry_unavailable));
    Ok(updated)
}

/// 刷新永久失效后在 `settings.servers[].oauth` 中标记 `dead = true`。
#[inline(never)]
pub fn apply_oauth_dead_to_settings(settings: &Value, server_id: &str) -> Result<Value, String> {
    let mut updated = settings.clone();
    let obj = find_server_oauth_mut(&mut updated, server_id)?;
    del_fields(obj, &["retry_at", "rate_limits"]);
    set_field(obj, "retry_unavailable", Value::Bool(false));
    set_field(obj, "dead", Value::Bool(true));
    Ok(updated)
}

/// `ui-decl#invoke-action("mcp-oauth-prepare-logout")` 纯逻辑实现。
#[inline(never)]
pub fn prepare_logout_action(call: &Value) -> Result<Value, String> {
    let server_id = opt_str_trimmed(call, "server_id")
        .or_else(|| opt_str_trimmed(call, "id"))
        .ok_or_else(|| "缺少待登出的 MCP 服务 ID".to_string())?;
    let mut settings = match call.get("settings") {
        Some(v) if v.is_object() => v.clone(),
        _ => Value::Object(Map::new()),
    };
    let other_pools = crate::servers_crud::referenced_pools_in_settings(&settings, Some(server_id));
    let Some(srv) = settings
        .get_mut("servers")
        .and_then(Value::as_array_mut)
        .and_then(|arr| {
            arr.iter_mut()
                .find(|e| e.get("id").and_then(Value::as_str) == Some(server_id))
        })
    else {
        return Ok(jobj!(
            "ok": false,
            "not_found": true,
            "id": server_id,
            "settings": settings,
            "orphan_pools": Vec::<Value>::new(),
        ));
    };

    let mut orphan_pools = Vec::new();
    if let Some(oauth_obj) = srv.get_mut("oauth").filter(|v| v.is_object()) {
        if let Some(old_pool) = opt_str_trimmed(oauth_obj, "pool")
            && !other_pools.contains(old_pool)
        {
            orphan_pools.push(old_pool.to_string());
        }
        clear_oauth_runtime_fields(oauth_obj);
    }

    Ok(jobj!(
        "ok": true,
        "not_found": false,
        "id": server_id,
        "settings": settings,
        "orphan_pools": strs_to_json(&orphan_pools),
    ))
}

#[inline(never)]
fn string_array(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}
