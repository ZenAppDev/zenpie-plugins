//! ChatGPT Codex 路径路由、请求头构造、`/v1/responses` 载荷规整与非流式 SSE 终态聚合。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::key_outcome_with_default_retry;
use zenpie_plugins_kit::{STRIPPED_HEADERS, header, without_headers};

pub use zenpie_plugins_kit::provider::is_post_only as is_allowed_inference_method;

use crate::{DEFAULT_ORIGINATOR, RATE_LIMIT_RETRY_MS, RESPONSES_COMPACT_PATH, RESPONSES_PATH};

const DEFAULT_INSTRUCTIONS: &str = "You are a helpful coding assistant.";

/// Codex 后端不支持且会触发 HTTP 400 的请求顶层字段。
const UNSUPPORTED_FIELDS: &[&str] = &[
    "max_output_tokens",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "top_p",
    "previous_response_id",
    "service_tier",
    "truncation",
    "metadata",
    "user",
    "safety_identifier",
    "prompt_cache_retention",
    "context_management",
];

/// 发往 Codex 后端前额外需要覆盖/剥离的请求头。
const CODEX_OVERRIDDEN_HEADERS: &[&str] = &[
    "chatgpt-account-id",
    "openai-beta",
    "originator",
    "accept",
    "content-type",
];

/// 网关路径 → ChatGPT Codex 后端上游 URL。
pub fn upstream_url(codex_base: &str, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    let base = codex_base.trim_end_matches('/');
    match gateway_path {
        RESPONSES_PATH | "/responses" => Some(format!("{base}/responses")),
        RESPONSES_COMPACT_PATH | "/responses/compact" => Some(format!("{base}/responses/compact")),
        _ => None,
    }
}

/// 组装发往 ChatGPT Codex 后端的鉴权与协议请求头。
pub fn auth_headers(
    client_headers: &Value,
    access_token: &str,
    account_id: Option<&str>,
    expect_sse: bool,
) -> Vec<Value> {
    let stripped = without_headers(client_headers, STRIPPED_HEADERS);
    let mut headers = without_headers(&Value::Array(stripped), CODEX_OVERRIDDEN_HEADERS);
    headers.push(header("authorization", &format!("Bearer {access_token}")));
    if let Some(aid) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("chatgpt-account-id", aid));
    }
    headers.push(header("originator", DEFAULT_ORIGINATOR));
    headers.push(header("openai-beta", "responses=experimental"));
    headers.push(header("content-type", "application/json"));
    headers.push(header(
        "accept",
        if expect_sse {
            "text/event-stream"
        } else {
            "application/json"
        },
    ));
    headers
}

/// 构造元数据（`/models`、`/wham/usage`）请求头。
pub fn metadata_headers(access_token: &str, account_id: Option<&str>) -> Vec<Value> {
    let mut headers = vec![
        header("accept", "application/json"),
        header("authorization", &format!("Bearer {access_token}")),
        header("originator", DEFAULT_ORIGINATOR),
    ];
    if let Some(aid) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("chatgpt-account-id", aid));
    }
    headers
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    key_outcome_with_default_retry(status, retry_after_ms, RATE_LIMIT_RETRY_MS)
}

/// 规整后的 `/v1/responses` 请求载荷及客户端流式期望。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRequest {
    /// 序列化后的请求体 JSON 字节。
    pub body: Vec<u8>,
    /// 客户端原始请求是否希望接收 SSE 流式响应。
    pub client_wants_stream: bool,
}

fn extract_message_text(item: &Value) -> String {
    match item.get("content") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| {
                p.get("text")
                    .and_then(Value::as_str)
                    .or_else(|| p.get("input_text").and_then(Value::as_str))
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn promote_system_messages(obj: &mut Map<String, Value>) -> Option<String> {
    let Some(Value::Array(items)) = obj.get_mut("input") else {
        return None;
    };
    let mut collected = Vec::new();
    let mut remaining = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        let is_system = item
            .get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| r.eq_ignore_ascii_case("system"));
        if is_system {
            let text = extract_message_text(&item);
            if !text.is_empty() {
                collected.push(text);
            }
        } else {
            remaining.push(item);
        }
    }
    *items = remaining;
    (!collected.is_empty()).then(|| collected.join("\n\n"))
}

/// 将标准 OpenAI Responses JSON 规整为 ChatGPT Codex 后端接受的格式：
/// - 强制 `store: false`、`stream: true`；
/// - 保证顶层 `instructions` 非空（缺失时优先提取 `input` 里的 `system` 消息，否则回退默认指令）；
/// - 字符串 `input` 自动包装为标准消息数组；
/// - 移除后端不支持的顶层字段，避免 `400 Unsupported parameter`。
pub fn normalize_responses_body(raw: &[u8]) -> Result<PreparedRequest, PluginError> {
    let mut v: Value = serde_json::from_slice(raw)
        .map_err(|_| PluginError::invalid_input("ChatGPT Codex 请求体必须是合法 JSON"))?;
    let Some(obj) = v.as_object_mut() else {
        return Err(PluginError::invalid_input(
            "ChatGPT Codex 请求体必须是 JSON 对象",
        ));
    };

    let client_wants_stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);

    if let Some(Value::String(text)) = obj.get("input").cloned() {
        obj.insert(
            "input".into(),
            json!([{
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": text }]
            }]),
        );
    }

    let has_instructions = obj
        .get("instructions")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !has_instructions {
        let promoted = promote_system_messages(obj);
        obj.insert(
            "instructions".into(),
            json!(promoted.as_deref().unwrap_or(DEFAULT_INSTRUCTIONS)),
        );
    }

    obj.insert("store".into(), Value::Bool(false));
    obj.insert("stream".into(), Value::Bool(true));

    for key in UNSUPPORTED_FIELDS {
        obj.remove(*key);
    }

    let body = serde_json::to_vec(&v)
        .map_err(|_| PluginError::internal("序列化 ChatGPT Codex 请求体失败"))?;
    Ok(PreparedRequest {
        body,
        client_wants_stream,
    })
}

/// 从 ChatGPT Codex SSE 响应流中提取终态 Responses JSON（供 `stream: false` 客户端使用）。
pub fn extract_completed_response_from_sse(raw_sse: &[u8]) -> Result<Value, PluginError> {
    let text = String::from_utf8_lossy(raw_sse);
    let mut event_name = String::new();
    let mut data_lines: Vec<&str> = Vec::new();
    let mut completed: Option<Value> = None;
    let mut last_error: Option<String> = None;

    let flush = |ev: &mut String,
                 lines: &mut Vec<&str>,
                 done: &mut Option<Value>,
                 err_out: &mut Option<String>| {
        if lines.is_empty() {
            ev.clear();
            return;
        }
        let payload = lines.join("\n");
        lines.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            ev.clear();
            return;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            let kind = val
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or(ev.as_str());
            match kind {
                "response.completed" | "response.incomplete" | "response.failed" => {
                    if let Some(resp) = val.get("response").filter(|r| r.is_object()) {
                        *done = Some(resp.clone());
                    }
                }
                "error" => {
                    let msg = val
                        .pointer("/error/message")
                        .or_else(|| val.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("ChatGPT Codex 流式响应返回错误");
                    *err_out = Some(msg.to_string());
                }
                _ => {}
            }
        }
        ev.clear();
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            flush(
                &mut event_name,
                &mut data_lines,
                &mut completed,
                &mut last_error,
            );
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    flush(
        &mut event_name,
        &mut data_lines,
        &mut completed,
        &mut last_error,
    );

    if let Some(resp) = completed {
        return Ok(resp);
    }
    if let Some(msg) = last_error {
        return Err(PluginError::internal(msg));
    }
    Err(PluginError::internal(
        "ChatGPT Codex 流式响应未包含终态 response.completed 事件",
    ))
}
