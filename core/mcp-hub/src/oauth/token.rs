//! OAuth 2.1 回调校验、令牌请求构造、响应解析（含 GitHub 兼容）、`Retry-After` 与刷新退避分类。

use serde_json::{Map, Value};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::net::clean_text;
use zenpie_plugins_kit::provider::oauth::percent_decode_form;
use zenpie_plugins_kit::{b64_encode, days_from_civil};

use crate::{
    cat2, cat3, cat4, cat5, err_code, err_input, opt_str_trimmed, parse_json_bytes, u_str,
};

use super::check_ascii_tok;

/// 刷新瞬时失败指数退避基准（30 秒）。
pub const RETRY_BASE_SECS: u64 = 30;
/// 刷新瞬时失败指数退避上限（15 分钟）。
pub const RETRY_MAX_SECS: u64 = 15 * 60;
/// `Retry-After` 单次等待上限（24 小时）。
pub const MAX_RETRY_AFTER_SECS: u64 = 24 * 60 * 60;

/// RFC 6749 §2.3.1 `application/x-www-form-urlencoded` 单段编码。
#[inline(never)]
pub fn form_encode_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

#[inline(never)]
fn push_form_param(body: &mut String, k: &str, v: &str) {
    if !body.is_empty() {
        body.push('&');
    }
    body.push_str(&form_encode_component(k));
    body.push('=');
    body.push_str(&form_encode_component(v));
}

#[inline(never)]
fn form_to_json_obj(raw: &str) -> Value {
    let mut map = Map::new();
    for pair in raw.trim().split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let decoded = percent_decode_form(v);
            let val = decoded.trim();
            if !val.is_empty() {
                map.insert(k.to_string(), Value::String(val.to_string()));
            }
        }
    }
    Value::Object(map)
}

/// 严格校验 OAuth 回调地址（要求 `expected_state` 非空时 `state` 必须存在且一致）。
#[inline(never)]
pub fn parse_oauth_callback(
    callback_url: &str,
    expected_state: &str,
) -> Result<String, PluginError> {
    let trimmed = callback_url.trim();
    if trimmed.is_empty() {
        return Err(err_code("refused", "等待浏览器授权回调"));
    }
    let query_part = if let Some((_, q)) = trimmed.split_once('?') {
        Some(q.split('#').next().unwrap_or(q))
    } else if trimmed.contains("code=") || trimmed.contains("error=") || trimmed.contains("state=")
    {
        Some(trimmed.split('#').next().unwrap_or(trimmed))
    } else {
        None
    };

    let Some(query) = query_part else {
        if !expected_state.is_empty() {
            return Err(err_code(
                "state-mismatch",
                "请粘贴含 state 与 code 的完整回调链接",
            ));
        }
        if trimmed.chars().any(char::is_whitespace) {
            return Err(err_input("授权码格式无效"));
        }
        return Ok(trimmed.to_string());
    };

    let parsed = form_to_json_obj(query);
    if let Some(err) = opt_str_trimmed(&parsed, "error") {
        let msg = match opt_str_trimmed(&parsed, "error_description") {
            Some(desc) => cat5("授权被拒绝：", err, "（", desc, "）"),
            None => cat2("授权被拒绝：", err),
        };
        return Err(err_code("needs-reauth", &msg));
    }
    if !expected_state.is_empty() && opt_str_trimmed(&parsed, "state") != Some(expected_state) {
        return Err(err_code(
            "state-mismatch",
            "回调 state 缺失或不匹配，请重新发起授权",
        ));
    }
    opt_str_trimmed(&parsed, "code")
        .map(str::to_string)
        .ok_or_else(|| err_input("回调链接缺少 code 参数"))
}

/// 构造令牌端点请求头与表单体（支持 `none` / `client_secret_post` / `client_secret_basic`）。
#[inline(never)]
pub fn build_token_request(
    client_id: &str,
    client_secret: Option<&str>,
    auth_method: &str,
    extra_params: &[(&str, &str)],
) -> (Vec<Value>, String) {
    let mut headers = vec![
        zenpie_plugins_kit::header("content-type", "application/x-www-form-urlencoded"),
        zenpie_plugins_kit::header("accept", "application/json"),
    ];
    let mut body = String::new();
    for &(k, v) in extra_params {
        push_form_param(&mut body, k, v);
    }
    if auth_method == "client_secret_basic" {
        let user = form_encode_component(client_id);
        let pass = form_encode_component(client_secret.unwrap_or_default());
        let basic = b64_encode(cat3(&user, ":", &pass).as_bytes());
        headers.push(zenpie_plugins_kit::header(
            "authorization",
            &cat2("Basic ", &basic),
        ));
    } else {
        push_form_param(&mut body, "client_id", client_id);
        if auth_method == "client_secret_post"
            && let Some(sec) = client_secret.filter(|s| !s.is_empty())
        {
            push_form_param(&mut body, "client_secret", sec);
        }
    }
    (headers, body)
}

/// 令牌端点成功回包。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: u64,
    pub scope: Option<String>,
}

/// 令牌端点 HTTP / 业务错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenHttpError {
    pub status: u16,
    pub code: String,
    pub description: String,
    pub retry_after_secs: Option<u64>,
}

impl TokenHttpError {
    #[inline(never)]
    pub fn display_message(&self) -> String {
        let mut msg = cat2("令牌端点返回 ", &u_str(self.status as usize));
        if !self.code.is_empty() {
            msg = cat3(&msg, "：", &self.code);
        }
        if !self.description.is_empty() {
            msg = cat4(&msg, "（", &clean_text(&self.description, 120), "）");
        }
        msg
    }
}

#[inline(never)]
fn parse_uint_ascii(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let mut n = 0i64;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
    }
    Some(n)
}

#[inline(never)]
fn parse_month_abbr(mon: &str) -> Option<i64> {
    const TABLE: &[u8; 36] = b"janfebmaraprmayjunjulaugsepoctnovdec";
    let b = mon.as_bytes();
    if b.len() != 3 {
        return None;
    }
    let c = [
        b[0].to_ascii_lowercase(),
        b[1].to_ascii_lowercase(),
        b[2].to_ascii_lowercase(),
    ];
    for idx in 0..12 {
        let off = idx * 3;
        if TABLE.get(off..off + 3) == Some(&c) {
            return Some((idx + 1) as i64);
        }
    }
    None
}

#[inline(never)]
fn parse_http_date_unix_secs(raw: &str) -> Option<u64> {
    let mut it = raw.split_whitespace();
    let _dow = it.next()?;
    let p1 = it.next()?;
    let p2 = it.next()?;
    let p3 = it.next()?;
    let p4 = it.next();
    let p5 = it.next();
    if it.next().is_some() {
        return None;
    }
    let (y, m, d, hms) = match (p4, p5) {
        // IMF-fixdate: Sun, 06 Nov 1994 08:49:37 GMT
        (Some(hms), Some(tz)) if tz.eq_ignore_ascii_case("gmt") => (
            parse_uint_ascii(p3)?,
            parse_month_abbr(p2)?,
            parse_uint_ascii(p1)?,
            hms,
        ),
        // RFC 850: Sunday, 06-Nov-94 08:49:37 GMT
        (None, None) if p3.eq_ignore_ascii_case("gmt") => {
            let mut dp = p1.split('-');
            let d = parse_uint_ascii(dp.next()?)?;
            let m = parse_month_abbr(dp.next()?)?;
            let ys = parse_uint_ascii(dp.next()?)?;
            if dp.next().is_some() {
                return None;
            }
            (if ys < 70 { 2000 + ys } else { 1900 + ys }, m, d, p2)
        }
        // asctime: Sun Nov  6 08:49:37 1994
        (Some(year), None) => (
            parse_uint_ascii(year)?,
            parse_month_abbr(p1)?,
            parse_uint_ascii(p2)?,
            p3,
        ),
        _ => return None,
    };
    if !(1970..=9999).contains(&y) || !(1..=31).contains(&d) {
        return None;
    }
    let mut hp = hms.split(':');
    let hh = parse_uint_ascii(hp.next()?)?;
    let mm = parse_uint_ascii(hp.next()?)?;
    let ss = parse_uint_ascii(hp.next()?)?;
    if hp.next().is_some() || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    u64::try_from(days_from_civil(y, m, d) * 86_400 + hh * 3_600 + mm * 60 + ss.min(59)).ok()
}

/// 解析 `Retry-After`（整数秒或 RFC 9110 HTTP-date），钳制到 `0..=MAX_RETRY_AFTER_SECS`。
#[inline(never)]
pub fn parse_retry_after_secs(raw: &str, now_unix_secs: u64) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(neg) = trimmed.strip_prefix('-') {
        return parse_uint_ascii(neg).map(|_| 0);
    }
    if let Some(secs) = parse_uint_ascii(trimmed) {
        return Some((secs as u64).min(MAX_RETRY_AFTER_SECS));
    }
    let target = parse_http_date_unix_secs(trimmed)?;
    Some(
        target
            .saturating_sub(now_unix_secs)
            .min(MAX_RETRY_AFTER_SECS),
    )
}

#[inline(never)]
fn tok_err(status: u16, code: &str, desc: &str, retry_after_secs: Option<u64>) -> TokenHttpError {
    TokenHttpError {
        status,
        code: code.to_string(),
        description: desc.to_string(),
        retry_after_secs,
    }
}

/// 解析令牌端点响应（统一支持 JSON、GitHub HTTP-200 错误与 `application/x-www-form-urlencoded`）。
#[inline(never)]
pub fn parse_token_response(
    status: u16,
    headers: &Value,
    raw_body: &[u8],
    now_unix_secs: u64,
) -> Result<TokenResponse, TokenHttpError> {
    let retry_after_secs = if status == 429 || (500..=599).contains(&status) {
        zenpie_plugins_kit::header_value(headers, "retry-after")
            .and_then(|v| parse_retry_after_secs(&v, now_unix_secs))
    } else {
        None
    };

    let payload = parse_json_bytes(raw_body).or_else(|| {
        std::str::from_utf8(raw_body)
            .ok()
            .filter(|t| t.contains('='))
            .map(form_to_json_obj)
    });

    if !(200..300).contains(&status) {
        let code = payload
            .as_ref()
            .and_then(|v| opt_str_trimmed(v, "error"))
            .unwrap_or_default();
        let desc = payload
            .as_ref()
            .and_then(|v| {
                opt_str_trimmed(v, "error_description").or_else(|| opt_str_trimmed(v, "message"))
            })
            .unwrap_or_default();
        return Err(tok_err(status, code, desc, retry_after_secs));
    }

    let Some(obj) = payload else {
        return Err(tok_err(status, "", "令牌响应格式无效", None));
    };
    if let Some(code) = opt_str_trimmed(&obj, "error") {
        let desc = opt_str_trimmed(&obj, "error_description").unwrap_or_default();
        return Err(tok_err(status, code, desc, None));
    }
    let access_raw = opt_str_trimmed(&obj, "access_token")
        .ok_or_else(|| tok_err(status, "", "令牌响应缺少 access_token", None))?;
    let access_token = check_ascii_tok(access_raw, "access_token")
        .map_err(|e| tok_err(status, "", &e.message, None))?;
    let refresh_token = match opt_str_trimmed(&obj, "refresh_token") {
        Some(rt) => Some(
            check_ascii_tok(rt, "refresh_token")
                .map_err(|e| tok_err(status, "", &e.message, None))?,
        ),
        None => None,
    };
    let expires_in = obj
        .get("expires_in")
        .and_then(|v| {
            v.as_u64().or_else(|| {
                v.as_str()
                    .and_then(|s| parse_uint_ascii(s.trim()).map(|n| n as u64))
            })
        })
        .filter(|&n| n > 0);
    let expires_at = expires_in.map_or(0, |secs| {
        if now_unix_secs > 0 {
            now_unix_secs.saturating_add(secs)
        } else {
            0
        }
    });
    Ok(TokenResponse {
        access_token,
        refresh_token,
        expires_at,
        scope: opt_str_trimmed(&obj, "scope").map(str::to_string),
    })
}

/// 令牌刷新失败分类结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshDecision {
    RetryLater {
        retry_at: u64,
        rate_limits: u32,
        retry_unavailable: bool,
        message: String,
    },
    Dead(String),
    OtherError(String),
}

/// 判断令牌端点错误码是否代表授权已永久失效（含 GitHub 专有错误码）。
pub fn is_dead_error_code(code: &str) -> bool {
    matches!(
        code.trim().to_ascii_lowercase().as_str(),
        "invalid_grant" | "invalid_client" | "bad_refresh_token" | "incorrect_client_credentials"
    )
}

/// 指数退避等待秒数（30s..=900s）。
pub fn refresh_backoff_secs(prev_rate_limits: u32) -> u64 {
    let mut d = RETRY_BASE_SECS;
    for _ in 0..prev_rate_limits.min(8) {
        d = d.saturating_mul(2).min(RETRY_MAX_SECS);
    }
    d
}

/// 将令牌刷新 HTTP 错误分类为 `RetryLater` / `Dead` / `OtherError`。
#[inline(never)]
pub fn classify_refresh_failure(
    err: &TokenHttpError,
    prev_rate_limits: u32,
    now_unix_secs: u64,
) -> RefreshDecision {
    if err.status == 429 || (500..=599).contains(&err.status) {
        let wait_secs = match err.retry_after_secs {
            Some(s) if s > 0 => s.min(MAX_RETRY_AFTER_SECS),
            _ => refresh_backoff_secs(prev_rate_limits),
        }
        .max(1);
        return RefreshDecision::RetryLater {
            retry_at: now_unix_secs.saturating_add(wait_secs),
            rate_limits: prev_rate_limits.saturating_add(1),
            retry_unavailable: (500..=599).contains(&err.status),
            message: err.display_message(),
        };
    }
    if err.status == 401 || is_dead_error_code(&err.code) {
        return RefreshDecision::Dead(err.display_message());
    }
    RefreshDecision::OtherError(err.display_message())
}

/// 分类传输层失败（网络超时/断连）。
#[inline(never)]
pub fn classify_refresh_transport_failure(
    prev_rate_limits: u32,
    now_unix_secs: u64,
    detail: &str,
) -> RefreshDecision {
    RefreshDecision::RetryLater {
        retry_at: now_unix_secs.saturating_add(refresh_backoff_secs(prev_rate_limits).max(1)),
        rate_limits: prev_rate_limits.saturating_add(1),
        retry_unavailable: true,
        message: cat2("刷新令牌网络异常：", detail),
    }
}
