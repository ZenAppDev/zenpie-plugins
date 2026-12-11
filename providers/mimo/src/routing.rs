//! 小米 MiMo 路径路由、鉴权头构建、请求体安全裁剪与 KeyPool 健康判定。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::{header, header_value, without_headers};

use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, COUNT_TOKENS_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, ProviderSpec,
    RATE_LIMIT_RETRY_MS, RESPONSES_PATH, STRIPPED_HEADERS, model_max_output,
};

/// 判断是否为 Anthropic 兼容接口路径。
pub fn is_anthropic_path(gateway_path: &str) -> bool {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    matches!(path, MESSAGES_PATH | COUNT_TOKENS_PATH)
}

/// 推理接口仅允许 `POST`。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST")
}

/// 网关路径 → 小米 MiMo 指定站点的上游地址。
pub fn upstream_url(spec: &ProviderSpec, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    let suffix = match gateway_path {
        CHAT_PATH => "/v1/chat/completions",
        RESPONSES_PATH => "/v1/responses",
        MESSAGES_PATH => "/anthropic/v1/messages",
        COUNT_TOKENS_PATH => "/anthropic/v1/messages/count_tokens",
        EMBEDDINGS_PATH if !spec.is_plan => "/v1/embeddings",
        _ => return None,
    };
    Some(format!("https://{}{suffix}", spec.host))
}

/// 组装转发给 MiMo 上游的请求头（保留原生 `User-Agent`，剥离客户端凭据与逐跳头）。
///
/// - Anthropic 路径（`/v1/messages`、`/v1/messages/count_tokens`）使用 `x-api-key` + `anthropic-version`；
/// - OpenAI / Embeddings 路径使用 `Authorization: Bearer`。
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

/// 判断该推理路径是否需要解析并裁剪生成请求体。
pub fn should_sanitize_inference_body(gateway_path: &str) -> bool {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    matches!(path, CHAT_PATH | RESPONSES_PATH | MESSAGES_PATH)
}

fn clamp_u64_field(obj: &mut Map<String, Value>, key: &str, cap: u64) -> bool {
    if let Some(current) = obj.get(key).and_then(Value::as_u64)
        && current > cap
    {
        obj.insert(key.to_string(), json!(cap));
        return true;
    }
    false
}

/// 裁剪出站推理请求体：
/// - 统一遵循「谁小为准」：将 `max_completion_tokens` / `max_tokens` / `max_output_tokens`
///   裁剪至 `min(requested, model_max_output(model))`，避免客户端传 `232000` 触发 MiMo HTTP 400，
///   同时绝不放大客户端原本更小的输出预算；
/// - Anthropic Messages 路径下若 `thinking.budget_tokens` 超出上限或 `>= max_tokens`，同步裁剪；
/// - OpenAI Chat Completions 路径下把 `reasoning_effort` 转为 MiMo 原生 `thinking.type`
///   （`"none"`/`"off"` → `"disabled"`，其余档位 → `"enabled"`），不覆盖显式传入的 `thinking`；
/// - OpenAI Responses 路径下把 `reasoning.effort = "off"` 归一化为 `"none"`。
///
/// 若无需修改则返回 `None`，调用方可保持原字节转发。
pub fn sanitize_inference_body(gateway_path: &str, raw: &[u8]) -> Option<Vec<u8>> {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if !should_sanitize_inference_body(path) || raw.is_empty() {
        return None;
    }
    let Value::Object(mut obj) = serde_json::from_slice::<Value>(raw).ok()? else {
        return None;
    };

    let model_id = obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let cap = model_max_output(&model_id);
    let mut changed = false;

    changed |= clamp_u64_field(&mut obj, "max_completion_tokens", cap);
    changed |= clamp_u64_field(&mut obj, "max_tokens", cap);
    changed |= clamp_u64_field(&mut obj, "max_output_tokens", cap);

    if path == MESSAGES_PATH {
        let budget_cap = obj
            .get("max_tokens")
            .and_then(Value::as_u64)
            .filter(|&m| m > 1)
            .map_or(cap, |m| (m - 1).min(cap));
        if let Some(thinking) = obj.get_mut("thinking").and_then(Value::as_object_mut) {
            changed |= clamp_u64_field(thinking, "budget_tokens", budget_cap);
        }
    }

    if path == CHAT_PATH
        && let Some(raw_effort) = obj
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
    {
        obj.remove("reasoning_effort");
        changed = true;
        if !obj.contains_key("thinking") && !raw_effort.is_empty() {
            let mode = if matches!(raw_effort.as_str(), "none" | "off") {
                "disabled"
            } else {
                "enabled"
            };
            obj.insert("thinking".to_string(), json!({"type": mode}));
        }
    }

    if path == RESPONSES_PATH
        && let Some(reasoning) = obj.get_mut("reasoning").and_then(Value::as_object_mut)
        && reasoning
            .get("effort")
            .and_then(Value::as_str)
            .is_some_and(|e| e.trim().eq_ignore_ascii_case("off"))
    {
        reasoning.insert("effort".to_string(), json!("none"));
        changed = true;
    }

    if !changed {
        return None;
    }
    serde_json::to_vec(&Value::Object(obj)).ok()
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
