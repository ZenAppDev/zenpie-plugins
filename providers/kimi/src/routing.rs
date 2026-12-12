//! Moonshot Kimi 路径路由、鉴权头构建（API Key 与 OAuth）与 KeyPool 健康判定。

use serde_json::Value;
use zenpie_plugins_kit::provider::{auth_headers_for_path, key_outcome_with_default_retry};
pub use zenpie_plugins_kit::provider::{
    is_anthropic_path, is_post_only as is_allowed_inference_method,
};
use zenpie_plugins_kit::{STRIPPED_HEADERS, header, header_value, without_headers};

use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, COUNT_TOKENS_PATH, MESSAGES_PATH, ProviderSpec,
    RATE_LIMIT_RETRY_MS, msh_headers,
};

const OAUTH_OVERRIDDEN_HEADERS: &[&str] = &[
    "user-agent",
    "x-msh-platform",
    "x-msh-version",
    "x-msh-device-name",
    "x-msh-device-model",
    "x-msh-os-version",
    "x-msh-device-id",
];

/// 网关路径 → Kimi 指定渠道的上游 URL。
pub fn upstream_url(spec: &ProviderSpec, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    match gateway_path {
        CHAT_PATH => Some(format!("{}/chat/completions", spec.openai_base)),
        MESSAGES_PATH => Some(format!("{}/v1/messages", spec.anthropic_base)),
        COUNT_TOKENS_PATH => Some(format!("{}/v1/messages/count_tokens", spec.anthropic_base)),
        _ => None,
    }
}

/// API Key 模式：组装转发给 Kimi 上游的请求头（保留原生 `User-Agent`，剥离客户端凭据与逐跳头）。
pub fn auth_headers(client_headers: &Value, key: &str, gateway_path: &str) -> Vec<Value> {
    auth_headers_for_path(client_headers, key, gateway_path, ANTHROPIC_VERSION)
}

/// OAuth 模式：组装转发给 Kimi Coding 上游的请求头（使用 Bearer 令牌并附带 `X-Msh-*` 设备标识头）。
pub fn oauth_auth_headers(
    client_headers: &Value,
    access_token: &str,
    device_id: &str,
    gateway_path: &str,
) -> Vec<Value> {
    let stripped = without_headers(client_headers, STRIPPED_HEADERS);
    let mut headers = without_headers(&Value::Array(stripped), OAUTH_OVERRIDDEN_HEADERS);
    headers.push(header("authorization", &format!("Bearer {access_token}")));
    if is_anthropic_path(gateway_path)
        && header_value(client_headers, "anthropic-version").is_none()
    {
        headers.push(header("anthropic-version", ANTHROPIC_VERSION));
    }
    headers.extend(msh_headers(device_id));
    headers
}

/// OAuth 模式元数据请求头（`/models`、`/usages`）。
pub fn oauth_metadata_headers(access_token: &str, device_id: &str) -> Vec<Value> {
    let mut headers = vec![
        header("accept", "application/json"),
        header("authorization", &format!("Bearer {access_token}")),
    ];
    headers.extend(msh_headers(device_id));
    headers
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    key_outcome_with_default_retry(status, retry_after_ms, RATE_LIMIT_RETRY_MS)
}
