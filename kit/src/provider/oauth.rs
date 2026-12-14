//! Pure OAuth helpers shared by subscription provider plugins (PKCE callback parsing,
//! error extraction, interval clamping, and ASCII token validation).

use serde_json::Value;
use zenpie_plugin::PluginError;

/// Validate a non-empty ASCII graphic token (no whitespace or control characters).
pub fn check_ascii_token(raw: &str, label: &str) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::new(
            "unauthorized",
            format!("{label} 无效（不能为空或包含空白或控制字符）"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Extract a non-empty trimmed string from an optional JSON value.
pub fn non_empty_value_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extract a concise human-readable error message from a standard OAuth JSON error payload.
pub fn extract_oauth_error_detail(body: &Value) -> Option<String> {
    let err_desc = non_empty_value_str(body.get("error_description"))
        .or_else(|| non_empty_value_str(body.pointer("/error/message")))
        .or_else(|| non_empty_value_str(body.get("message")))
        .or_else(|| non_empty_value_str(body.get("detail")));
    let err_code = non_empty_value_str(body.get("error"))
        .or_else(|| non_empty_value_str(body.pointer("/error/code")));
    match (err_code, err_desc) {
        (Some(c), Some(d)) if c != d => Some(format!("{d}（{c}）")),
        (Some(c), _) => Some(c),
        (None, Some(d)) => Some(d),
        (None, None) => body
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(160).collect()),
    }
}

/// Parse an OAuth device-flow polling interval (number or numeric string) clamped to `[2, 15]`s.
pub fn parse_interval_secs(v: Option<&Value>, default: u64) -> u64 {
    v.and_then(|raw| {
        raw.as_u64()
            .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    })
    .unwrap_or(default)
    .clamp(2, 15)
}

/// Decode `application/x-www-form-urlencoded` values (`+` -> space, `%XX` -> byte).
pub fn percent_decode_form(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a user-pasted PKCE callback URL, query string, or raw authorization code,
/// validating `state` against `expected_state` when present.
pub fn parse_pkce_callback_input(
    raw_input: &str,
    expected_state: &str,
    provider_label: &str,
) -> Result<String, PluginError> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(PluginError::new(
            "refused",
            "等待浏览器登录完成并粘贴回调链接或授权码",
        ));
    }

    let query_part = if let Some((_, q)) = trimmed.split_once('?') {
        Some(q.split('#').next().unwrap_or(q))
    } else if trimmed.contains("code=") || trimmed.contains("error=") {
        Some(trimmed.split('#').next().unwrap_or(trimmed))
    } else {
        None
    };

    if let Some(query) = query_part {
        let mut code: Option<String> = None;
        let mut state: Option<String> = None;
        let mut oauth_err: Option<String> = None;
        let mut oauth_err_desc: Option<String> = None;
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let decoded = percent_decode_form(v);
            match k {
                "code" if !decoded.trim().is_empty() => code = Some(decoded.trim().to_string()),
                "state" if !decoded.trim().is_empty() => state = Some(decoded.trim().to_string()),
                "error" if !decoded.trim().is_empty() => {
                    oauth_err = Some(decoded.trim().to_string())
                }
                "error_description" if !decoded.trim().is_empty() => {
                    oauth_err_desc = Some(decoded.trim().to_string())
                }
                _ => {}
            }
        }
        if let Some(err) = oauth_err {
            let msg = match oauth_err_desc {
                Some(desc) => format!("{provider_label} 授权被拒绝：{err}（{desc}）"),
                None => format!("{provider_label} 授权被拒绝：{err}"),
            };
            return Err(PluginError::new("needs-reauth", msg));
        }
        if let Some(actual_state) = state
            && !expected_state.is_empty()
            && actual_state != expected_state
        {
            return Err(PluginError::new(
                "state-mismatch",
                "回调链接中的 state 与本次登录会话不匹配，请重新发起登录",
            ));
        }
        return code.ok_or_else(|| {
            PluginError::invalid_input("回调链接中缺少 `code` 参数，请粘贴完整回调地址或授权码")
        });
    }

    if trimmed.chars().any(char::is_whitespace) {
        return Err(PluginError::invalid_input(
            "授权码格式无效（不能包含空白字符）",
        ));
    }
    Ok(trimmed.to_string())
}
