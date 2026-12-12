//! StepFun 路径路由、鉴权头构建与 KeyPool 健康判定。

use serde_json::Value;
use zenpie_plugins_kit::provider::auth_headers_for_path;
pub use zenpie_plugins_kit::provider::{
    is_anthropic_path, is_post_only as is_allowed_inference_method,
};

use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, COUNT_TOKENS_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, ProviderSpec,
    RATE_LIMIT_RETRY_MS,
};

/// 网关路径 → StepFun 指定渠道的上游 URL。
pub fn upstream_url(spec: &ProviderSpec, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    match gateway_path {
        CHAT_PATH => Some(format!("{}/chat/completions", spec.openai_base)),
        MESSAGES_PATH => Some(format!("{}/v1/messages", spec.anthropic_base)),
        COUNT_TOKENS_PATH => Some(format!("{}/v1/messages/count_tokens", spec.anthropic_base)),
        EMBEDDINGS_PATH if !spec.is_plan => Some(format!("{}/embeddings", spec.openai_base)),
        _ => None,
    }
}

/// 组装转发给 StepFun 上游的请求头（保留原生 `User-Agent`，剥离客户端凭据与逐跳头）。
pub fn auth_headers(client_headers: &Value, key: &str, gateway_path: &str) -> Vec<Value> {
    auth_headers_for_path(client_headers, key, gateway_path, ANTHROPIC_VERSION)
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    match status {
        401 | 403 => ("unauthorized", None),
        402 => ("rate-limited", retry_after_ms),
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
        ),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}
