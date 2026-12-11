//! Alibaba Qwen 路径路由、鉴权头构建与 KeyPool 健康判定。

use serde_json::Value;
use zenpie_plugins_kit::{header, header_value, without_headers};

use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, COUNT_TOKENS_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, ProviderSpec,
    RATE_LIMIT_RETRY_MS, RERANK_PATH, STRIPPED_HEADERS, SYSTEMONE_PATH,
};

/// 判断是否为 Anthropic 兼容接口路径。
pub fn is_anthropic_path(gateway_path: &str) -> bool {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    matches!(path, MESSAGES_PATH | COUNT_TOKENS_PATH)
}

/// 推理与媒体接口允许 `POST` 与 `GET`（具体路径方法合法性由路由表校验）。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 网关路径 → Alibaba Qwen 指定渠道的上游 URL。
pub fn upstream_url(spec: &ProviderSpec, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    match gateway_path {
        CHAT_PATH => Some(format!("{}/chat/completions", spec.openai_base())),
        MESSAGES_PATH => Some(format!("{}/v1/messages", spec.anthropic_base())),
        COUNT_TOKENS_PATH => Some(format!(
            "{}/v1/messages/count_tokens",
            spec.anthropic_base()
        )),
        EMBEDDINGS_PATH if spec.supports_embeddings => {
            Some(format!("{}/embeddings", spec.openai_base()))
        }
        RERANK_PATH if spec.supports_rerank => Some(format!("{}/rerank", spec.openai_base())),
        SYSTEMONE_PATH if spec.supports_systemone => {
            Some(format!("{}/systemone", spec.openai_base()))
        }
        _ => None,
    }
}

/// 组装转发给 Alibaba Qwen 上游的请求头（保留原生 `User-Agent`，剥离客户端凭据与逐跳头）。
pub fn auth_headers(client_headers: &Value, key: &str, gateway_path: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    if is_anthropic_path(gateway_path) {
        headers.push(header("x-api-key", key));
        if header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", ANTHROPIC_VERSION));
        }
    } else {
        headers.push(header("authorization", &format!("Bearer {key}")));
    }
    headers
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    match status {
        401 | 403 => ("unauthorized", None),
        402 => ("quota-exhausted", retry_after_ms),
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
        ),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}
