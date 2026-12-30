//! 路径映射、请求头身份（诚实 UA 与稳定 `x-opencode-session`）与 KeyPool 状态判定。

use serde_json::Value;
use zenpie_plugins_kit::provider::{
    is_anthropic_path, is_gemini_native_path, key_outcome_with_default_retry,
};
use zenpie_plugins_kit::{header, header_value, without_headers};

use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, COUNT_TOKENS_PATH, Channel, EMBEDDINGS_PATH, MESSAGES_PATH,
    RATE_LIMIT_RETRY_MS, RESPONSES_PATH, SYSTEMONE_PATH,
};

pub const USER_AGENT: &str = concat!("zenpie-opencode/", env!("CARGO_PKG_VERSION"));
pub const DEFAULT_USER_AGENT: &str = USER_AGENT;

pub fn is_allowed_gateway_path(gateway_path: &str) -> bool {
    if gateway_path.contains('#') {
        return false;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    matches!(
        path,
        CHAT_PATH
            | RESPONSES_PATH
            | MESSAGES_PATH
            | COUNT_TOKENS_PATH
            | EMBEDDINGS_PATH
            | SYSTEMONE_PATH
    ) || (path.starts_with("/v1beta/models/") || path.starts_with("/v1/models/"))
        && (path.ends_with(":generateContent") || path.ends_with(":streamGenerateContent"))
}

pub fn upstream_url(channel: Channel, gateway_path: &str) -> Option<String> {
    if !is_allowed_gateway_path(gateway_path) {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    let root = channel.inference_root();
    let inf = channel
        .inference_root()
        .replace("https://opencode.ai/zen", "https://opencode.ai/inference");
    let mapped = match path {
        CHAT_PATH => format!("{root}/v1/chat/completions"),
        RESPONSES_PATH => format!("{root}/v1/responses"),
        MESSAGES_PATH => format!("{root}/v1/messages"),
        COUNT_TOKENS_PATH => format!("{inf}/anthropic/v1/messages/count_tokens"),
        EMBEDDINGS_PATH => format!("{inf}/openai/v1/embeddings"),
        SYSTEMONE_PATH => format!("{inf}/systemone/v1/systemone"),
        _ if path.starts_with("/v1beta/models/") => format!("{inf}/google{path}"),
        _ if path.starts_with("/v1/models/") => {
            format!("{inf}/google/v1beta{}", &path["/v1".len()..])
        }
        _ => return None,
    };
    if let Some((_, query)) = gateway_path.split_once('?')
        && !query.is_empty()
    {
        return Some(format!("{mapped}?{query}"));
    }
    Some(mapped)
}

const STRIP_EXTRA: &[&str] = &[
    "x-api-key",
    "x-goog-api-key",
    "x-org-id",
    "x-opencode-session",
    "user-agent",
];

fn first_user_content(v: &Value) -> Option<String> {
    let list = v
        .get("messages")
        .or_else(|| v.get("input"))
        .and_then(Value::as_array)?;
    for item in list {
        if item.get("role").and_then(Value::as_str) == Some("user") {
            if let Some(s) = item.get("content").and_then(Value::as_str) {
                return Some(s.chars().take(512).collect());
            }
            if let Some(parts) = item.get("content").and_then(Value::as_array) {
                let text: String = parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    return Some(text.chars().take(512).collect());
                }
            }
        }
    }
    None
}

pub fn session_id_for(
    client_headers: &Value,
    body_bytes: Option<&[u8]>,
    pool: &str,
    key_id: &str,
) -> String {
    if let Some(raw) = header_value(client_headers, "x-opencode-session") {
        let t = raw.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    let mut signal = String::new();
    for h in [
        "x-session-affinity",
        "x-session-id",
        "session_id",
        "conversation-id",
    ] {
        if let Some(v) = header_value(client_headers, h) {
            let t = v.trim();
            if !t.is_empty() {
                signal = t.to_string();
                break;
            }
        }
    }
    if signal.is_empty()
        && let Some(bytes) = body_bytes
        && let Ok(v) = serde_json::from_slice::<Value>(bytes)
    {
        for key in [
            "session_id",
            "sessionId",
            "conversation_id",
            "conversationId",
        ] {
            if let Some(s) = v
                .pointer(&format!("/metadata/{key}"))
                .and_then(Value::as_str)
                && !s.trim().is_empty()
            {
                signal = s.trim().to_string();
                break;
            }
        }
        if signal.is_empty()
            && let Some(first) = first_user_content(&v)
        {
            signal = first;
        }
    }
    if signal.is_empty() {
        signal = format!("{pool}:{key_id}");
    }
    format!(
        "zenpie-{}",
        &zenpie_plugins_kit::sha256_hex(signal.as_bytes())[..32]
    )
}

pub fn resolve_user_agent(client_headers: &Value, custom_ua: Option<&str>) -> String {
    if let Some(cu) = custom_ua.map(str::trim).filter(|s| !s.is_empty()) {
        return cu.to_string();
    }
    let incoming = header_value(client_headers, "user-agent").unwrap_or_default();
    let trimmed = incoming.trim();
    if is_generic_user_agent(trimmed) {
        DEFAULT_USER_AGENT.to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_generic_user_agent(ua: &str) -> bool {
    let lower = ua.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    [
        "openai/",
        "python-",
        "httpx",
        "axios",
        "node-fetch",
        "undici",
        "go-http-client",
        "reqwest",
        "curl/",
        "okhttp",
        "aiohttp",
        "bun/",
        "java/",
        "apache-httpclient",
        "fetch/",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
}

pub fn auth_headers_with_identity(
    client_headers: &Value,
    token: &str,
    gateway_path: &str,
    org_id: Option<&str>,
    session_id: &str,
    custom_ua: Option<&str>,
) -> Vec<Value> {
    let mut stripped = zenpie_plugins_kit::STRIPPED_HEADERS.to_vec();
    stripped.extend_from_slice(STRIP_EXTRA);
    let mut headers = without_headers(client_headers, &stripped);

    if is_gemini_native_path(gateway_path) {
        headers.push(header("x-goog-api-key", token));
    } else if is_anthropic_path(gateway_path) {
        headers.push(header("x-api-key", token));
        if header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", ANTHROPIC_VERSION));
        }
    }
    headers.push(header("authorization", &format!("Bearer {token}")));
    if let Some(org) = org_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("x-org-id", org));
    }
    let ua = resolve_user_agent(client_headers, custom_ua);
    headers.push(header("user-agent", &ua));

    let is_meta = matches!(
        gateway_path.split('?').next().unwrap_or(gateway_path),
        EMBEDDINGS_PATH | SYSTEMONE_PATH
    );
    if !is_meta && !session_id.is_empty() {
        headers.push(header("x-opencode-session", session_id));
    }
    headers
}

pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    key_outcome_with_default_retry(status, retry_after_ms, RATE_LIMIT_RETRY_MS)
}
