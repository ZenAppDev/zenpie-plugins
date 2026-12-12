//! Volcengine Ark 路径路由、鉴权头构建与 KeyPool 健康判定。

use serde_json::Value;
pub use zenpie_plugins_kit::provider::is_anthropic_path;
use zenpie_plugins_kit::provider::{auth_headers_for_path, key_outcome_with_default_retry};

use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, COUNT_TOKENS_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, ProviderSpec,
    RATE_LIMIT_RETRY_MS, RESPONSES_PATH,
};

/// 推理与媒体接口允许 `POST` 与 `GET`（具体路径方法合法性由路由表校验）。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 网关路径 → Volcengine Ark 指定渠道的上游 URL。
pub fn upstream_url(spec: &ProviderSpec, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    match gateway_path {
        CHAT_PATH => Some(format!("{}/chat/completions", spec.openai_base)),
        RESPONSES_PATH => Some(format!("{}/responses", spec.openai_base)),
        MESSAGES_PATH => spec
            .anthropic_base
            .map(|base| format!("{base}/v1/messages")),
        COUNT_TOKENS_PATH => spec
            .anthropic_base
            .map(|base| format!("{base}/v1/messages/count_tokens")),
        EMBEDDINGS_PATH if spec.supports_embeddings => {
            Some(format!("{}/embeddings", spec.openai_base))
        }
        _ => None,
    }
}

/// 组装转发给 Volcengine Ark 上游的请求头（保留原生 `User-Agent`，剥离客户端凭据与逐跳头）。
pub fn auth_headers(client_headers: &Value, key: &str, gateway_path: &str) -> Vec<Value> {
    auth_headers_for_path(client_headers, key, gateway_path, ANTHROPIC_VERSION)
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    key_outcome_with_default_retry(status, retry_after_ms, RATE_LIMIT_RETRY_MS)
}
