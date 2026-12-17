//! ChatGPT Codex 路径路由、请求头构造、`/v1/responses` 载荷规整与非流式 SSE 终态聚合。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::key_outcome_with_default_retry;
use zenpie_plugins_kit::{
    STRIPPED_HEADERS, header, header_value, sha256_digest, sha256_hex, uuid_v4_from_seed,
    without_headers,
};

pub use zenpie_plugins_kit::provider::is_post_only as is_allowed_inference_method;

use crate::{
    DEFAULT_CLIENT_VERSION, DEFAULT_ORIGINATOR, RATE_LIMIT_RETRY_MS, RESPONSES_COMPACT_PATH,
    RESPONSES_PATH,
};

const DEFAULT_INSTRUCTIONS: &str = "You are a helpful coding assistant.";

/// Codex 后端不支持且会触发 HTTP 400 的请求顶层字段。
const UNSUPPORTED_FIELDS: &[&str] = &[
    "max_output_tokens",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "top_p",
    "previous_response_id",
    "truncation",
    "metadata",
    "user",
    "safety_identifier",
    "prompt_cache_retention",
    "prompt_cache_options",
    "context_management",
    "session_id",
    "conversation_id",
];

/// 发往 Codex 后端前额外需要覆盖/剥离的请求头。
const CODEX_OVERRIDDEN_HEADERS: &[&str] = &[
    "chatgpt-account-id",
    "openai-beta",
    "originator",
    "user-agent",
    "version",
    "session-id",
    "thread-id",
    "x-codex-routing-hint",
    "accept",
    "content-type",
];

/// 构造 Codex CLI 风格 `User-Agent`（避免最新模型返回 404 Model not found）。
pub fn codex_user_agent(client_version: &str) -> String {
    let ver = client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    format!("{DEFAULT_ORIGINATOR}/{ver} (Linux; x86_64) Terminal")
}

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

/// 组装发往 ChatGPT Codex 后端的完整上下文参数。
#[derive(Debug, Clone, Copy)]
pub struct CodexHeaderCtx<'a> {
    pub access_token: &'a str,
    pub account_id: Option<&'a str>,
    pub client_version: &'a str,
    pub expect_sse: bool,
    pub prompt_cache_key: Option<&'a str>,
    pub model: Option<&'a str>,
    pub service_tier: Option<&'a str>,
}

/// 组装发往 ChatGPT Codex 后端的鉴权、版本、缓存会话与路由提示请求头。
pub fn auth_headers_with_context(client_headers: &Value, ctx: &CodexHeaderCtx<'_>) -> Vec<Value> {
    let caller_ua = header_value(client_headers, "user-agent");
    let caller_is_codex_ua = caller_ua
        .as_deref()
        .is_some_and(|ua| ua.trim().to_ascii_lowercase().starts_with("codex"));
    let caller_originator = header_value(client_headers, "originator");
    let preserved_originator = caller_originator
        .as_deref()
        .map(str::trim)
        .filter(|s| s.to_ascii_lowercase().starts_with("codex"))
        .map(str::to_string);

    let stripped = without_headers(client_headers, STRIPPED_HEADERS);
    let mut headers = without_headers(&Value::Array(stripped), CODEX_OVERRIDDEN_HEADERS);
    headers.push(header(
        "authorization",
        &format!("Bearer {}", ctx.access_token),
    ));
    if let Some(aid) = ctx.account_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("chatgpt-account-id", aid));
    }
    let ver = ctx.client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    headers.push(header(
        "originator",
        preserved_originator
            .as_deref()
            .unwrap_or(DEFAULT_ORIGINATOR),
    ));
    let ua = if caller_is_codex_ua {
        caller_ua.unwrap_or_else(|| codex_user_agent(ver))
    } else {
        codex_user_agent(ver)
    };
    headers.push(header("user-agent", &ua));
    headers.push(header("version", ver));
    headers.push(header("openai-beta", "responses=experimental"));
    if let Some(key) = ctx
        .prompt_cache_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        headers.push(header("session-id", key));
        headers.push(header("thread-id", key));
    }
    if let Some(model) = ctx.model.map(str::trim).filter(|s| !s.is_empty()) {
        let hint = match ctx.service_tier.map(str::trim).filter(|s| !s.is_empty()) {
            Some(tier) => format!("model={model};tier={tier}"),
            None => format!("model={model}"),
        };
        headers.push(header("x-codex-routing-hint", &hint));
    }
    headers.push(header("content-type", "application/json"));
    headers.push(header(
        "accept",
        if ctx.expect_sse {
            "text/event-stream"
        } else {
            "application/json"
        },
    ));
    headers
}

/// 组装发往 ChatGPT Codex 后端的鉴权与协议请求头（默认版本便捷入口）。
pub fn auth_headers(
    client_headers: &Value,
    access_token: &str,
    account_id: Option<&str>,
    expect_sse: bool,
) -> Vec<Value> {
    auth_headers_with_context(
        client_headers,
        &CodexHeaderCtx {
            access_token,
            account_id,
            client_version: DEFAULT_CLIENT_VERSION,
            expect_sse,
            prompt_cache_key: None,
            model: None,
            service_tier: None,
        },
    )
}

/// 构造元数据（`/models`、`/wham/usage`）与设备码接口请求头。
pub fn metadata_headers(
    access_token: &str,
    account_id: Option<&str>,
    client_version: &str,
) -> Vec<Value> {
    let ver = client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    let mut headers = vec![
        header("accept", "application/json"),
        header("authorization", &format!("Bearer {access_token}")),
        header("originator", DEFAULT_ORIGINATOR),
        header("user-agent", &codex_user_agent(ver)),
        header("version", ver),
    ];
    if let Some(aid) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
        headers.push(header("chatgpt-account-id", aid));
    }
    headers
}

/// 构造设备码授权控制面请求头（携带 Codex `User-Agent` / `version` / `originator`）。
pub fn device_auth_headers(client_version: &str) -> Vec<Value> {
    let ver = client_version.trim();
    let ver = if ver.is_empty() {
        DEFAULT_CLIENT_VERSION
    } else {
        ver
    };
    vec![
        header("originator", DEFAULT_ORIGINATOR),
        header("user-agent", &codex_user_agent(ver)),
        header("version", ver),
    ]
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// 403 常见于 Cloudflare/WAF 临时风控，按 `transient-error` 处理以免永久毒化 KeyPool 槽位。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    if status == 403 {
        return ("transient-error", None);
    }
    key_outcome_with_default_retry(status, retry_after_ms, RATE_LIMIT_RETRY_MS)
}

/// 规整后的 `/v1/responses` 请求载荷及客户端流式/缓存元信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRequest {
    /// 序列化后的请求体 JSON 字节。
    pub body: Vec<u8>,
    /// 客户端原始请求是否希望接收 SSE 流式响应。
    pub client_wants_stream: bool,
    /// 稳定提示词缓存键（同时下发到 `session-id` 与 `thread-id` 头）。
    pub prompt_cache_key: Option<String>,
    /// 请求模型 ID（用于 `X-Codex-Routing-Hint`）。
    pub model: Option<String>,
    /// 归一化后的 `service_tier`（`priority` / `ultrafast`）。
    pub service_tier: Option<String>,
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
                    .or_else(|| p.get("output_text").and_then(Value::as_str))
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

fn is_call_item_type(ty: &str) -> bool {
    ty.ends_with("_call")
}

fn is_call_output_item_type(ty: &str) -> bool {
    ty.ends_with("_call_output")
}

fn normalize_call_id(raw: &str) -> String {
    if raw.len() > 64 {
        sha256_hex(raw.as_bytes())
    } else {
        raw.to_string()
    }
}

fn output_item_to_text(item: &Map<String, Value>) -> String {
    match item.get("output") {
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
        None => String::new(),
    }
}

/// 清洗 `input[]`（按上游 Codex Responses 校验规范）：
/// - 丢弃 `type == "item_reference"`；
/// - 将所有残留 `role == "system"` 转为 `role == "developer"`；
/// - 剥离 `id`（仅保留无 `call_id` 的独立 notification）与 `message`/`reasoning` 的 `status`；
/// - 对超 64 字节的 `call_id` 统一做 SHA-256 64 字符映射（call 与 output 成对一致）；
/// - 将缺少配对 call 的孤儿 `*_call_output` 转为 assistant 文本消息，防止 400。
fn sanitize_input_items(obj: &mut Map<String, Value>) {
    let Some(Value::Array(items)) = obj.get_mut("input") else {
        return;
    };

    // Pass 1: collect valid call_ids and long-id remapping
    let mut call_ids: BTreeSet<String> = BTreeSet::new();
    let mut id_remap: BTreeMap<String, String> = BTreeMap::new();
    for item in items.iter() {
        let Some(m) = item.as_object() else {
            continue;
        };
        let ty = m.get("type").and_then(Value::as_str).unwrap_or_default();
        if is_call_item_type(ty)
            && let Some(cid) = m
                .get("call_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let norm = normalize_call_id(cid);
            if norm != cid {
                id_remap.insert(cid.to_string(), norm.clone());
            }
            call_ids.insert(norm);
        }
    }

    // Pass 2: sanitize each item in place
    let mut cleaned = Vec::with_capacity(items.len());
    for mut item in items.drain(..) {
        let Some(m) = item.as_object_mut() else {
            cleaned.push(item);
            continue;
        };
        let ty = m
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if ty == "item_reference" {
            continue;
        }
        if m.get("role")
            .and_then(Value::as_str)
            .is_some_and(|r| r.eq_ignore_ascii_case("system"))
        {
            m.insert("role".into(), json!("developer"));
        }

        // Strip `id` except standalone notification items without `call_id`
        let keep_id = ty == "notification" && !m.contains_key("call_id");
        if !keep_id {
            m.remove("id");
        }
        // Strip `status` on message / reasoning items (400 under store: false)
        if matches!(ty.as_str(), "message" | "reasoning") || m.contains_key("role") {
            m.remove("status");
        }

        if is_call_item_type(&ty)
            && let Some(cid) = m.get("call_id").and_then(Value::as_str).map(str::to_string)
            && let Some(mapped) = id_remap.get(cid.trim())
        {
            m.insert("call_id".into(), json!(mapped));
        } else if is_call_output_item_type(&ty) {
            let cid = m
                .get("call_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_string();
            let mapped = id_remap
                .get(&cid)
                .cloned()
                .unwrap_or_else(|| normalize_call_id(&cid));
            if cid.is_empty() || !call_ids.contains(&mapped) {
                let text = output_item_to_text(m);
                let label = if cid.is_empty() {
                    text
                } else {
                    format!("[tool output for {cid}]\n{text}")
                };
                cleaned.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": label }]
                }));
                continue;
            }
            if mapped != cid {
                m.insert("call_id".into(), json!(mapped));
            }
        }

        cleaned.push(item);
    }
    *items = cleaned;
}

fn derive_prompt_cache_key(obj: &Map<String, Value>) -> String {
    let instructions = obj
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut first_user = String::new();
    if let Some(items) = obj.get("input").and_then(Value::as_array) {
        for item in items {
            let role = item.get("role").and_then(Value::as_str).unwrap_or_default();
            if role.eq_ignore_ascii_case("user") {
                first_user = extract_message_text(item);
                break;
            }
        }
    }
    let material = format!("{instructions}\0{first_user}");
    uuid_v4_from_seed(&sha256_digest(material.as_bytes()))
}

fn normalize_service_tier(obj: &mut Map<String, Value>) -> Option<String> {
    let raw = obj.remove("service_tier")?;
    let tier = raw.as_str()?.trim().to_ascii_lowercase();
    let mapped = match tier.as_str() {
        "fast" | "priority" => "priority",
        "ultrafast" => "ultrafast",
        _ => return None,
    };
    obj.insert("service_tier".into(), json!(mapped));
    Some(mapped.to_string())
}

/// 将标准 OpenAI Responses JSON 规整为 ChatGPT Codex 后端接受的格式（可选注入缓存的 `base_instructions`）。
pub fn normalize_responses_body_with_instructions(
    raw: &[u8],
    cached_base_instructions: Option<&str>,
) -> Result<PreparedRequest, PluginError> {
    let mut v: Value = serde_json::from_slice(raw)
        .map_err(|_| PluginError::invalid_input("ChatGPT Codex 请求体必须是合法 JSON"))?;
    let Some(obj) = v.as_object_mut() else {
        return Err(PluginError::invalid_input(
            "ChatGPT Codex 请求体必须是 JSON 对象",
        ));
    };

    let client_wants_stream = obj.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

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

    let caller_instructions = obj
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let base_instr = cached_base_instructions
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (caller_instructions, base_instr) {
        (Some(caller), Some(base)) if caller != base => {
            // 非 Codex 客户端提供了自定义 instructions：下沉为 input[0] developer 消息，顶层使用模型官方 base_instructions
            if let Some(Value::Array(items)) = obj.get_mut("input") {
                items.insert(
                    0,
                    json!({
                        "type": "message",
                        "role": "developer",
                        "content": [{ "type": "input_text", "text": caller }]
                    }),
                );
            } else {
                obj.insert(
                    "input".into(),
                    json!([{
                        "type": "message",
                        "role": "developer",
                        "content": [{ "type": "input_text", "text": caller }]
                    }]),
                );
            }
            obj.insert("instructions".into(), json!(base));
        }
        (Some(_), _) => {}
        (None, Some(base)) => {
            if let Some(promoted) = promote_system_messages(obj)
                && let Some(Value::Array(items)) = obj.get_mut("input")
            {
                items.insert(
                    0,
                    json!({
                        "type": "message",
                        "role": "developer",
                        "content": [{ "type": "input_text", "text": promoted }]
                    }),
                );
            }
            obj.insert("instructions".into(), json!(base));
        }
        (None, None) => {
            let promoted = promote_system_messages(obj);
            obj.insert(
                "instructions".into(),
                json!(promoted.as_deref().unwrap_or(DEFAULT_INSTRUCTIONS)),
            );
        }
    }

    // 无论 instructions 是否已存在，始终清洗 input[]（含残留 system -> developer、id/status、call_id 长度与孤儿输出）
    sanitize_input_items(obj);

    let service_tier = normalize_service_tier(obj);

    let missing_tool_choice = match obj.get("tool_choice") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    };
    if missing_tool_choice {
        obj.insert("tool_choice".into(), json!("auto"));
    }

    let prompt_cache_key = obj
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let derived = derive_prompt_cache_key(obj);
            obj.insert("prompt_cache_key".into(), json!(derived));
            derived
        });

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
        prompt_cache_key: Some(prompt_cache_key),
        model,
        service_tier,
    })
}

/// 将标准 OpenAI Responses JSON 规整为 ChatGPT Codex 后端接受的格式。
pub fn normalize_responses_body(raw: &[u8]) -> Result<PreparedRequest, PluginError> {
    normalize_responses_body_with_instructions(raw, None)
}

/// 从 ChatGPT Codex SSE 响应流中提取终态 Responses JSON（供 `stream: false` 客户端使用）。
///
/// ChatGPT 后端的 `response.completed` 经常省略已在 `response.output_item.done` 下发的 `output[]`，
/// 此处自动收集所有 `response.output_item.done` 条目并在 `completed.output` 为空时回填。
pub fn extract_completed_response_from_sse(raw_sse: &[u8]) -> Result<Value, PluginError> {
    let text = String::from_utf8_lossy(raw_sse);
    let mut event_name = String::new();
    let mut data_lines: Vec<&str> = Vec::new();
    let mut completed: Option<Value> = None;
    let mut done_items: Vec<Value> = Vec::new();
    let mut last_error: Option<String> = None;

    let flush = |ev: &mut String,
                 lines: &mut Vec<&str>,
                 done: &mut Option<Value>,
                 collected_items: &mut Vec<Value>,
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
                "response.output_item.done" => {
                    if let Some(item) = val.get("item").filter(|i| i.is_object()) {
                        collected_items.push(item.clone());
                    }
                }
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
                &mut done_items,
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
        &mut done_items,
        &mut last_error,
    );

    if let Some(mut resp) = completed {
        if !done_items.is_empty()
            && let Some(obj) = resp.as_object_mut()
        {
            let empty_output = obj
                .get("output")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty);
            if empty_output {
                obj.insert("output".into(), Value::Array(done_items));
            }
        }
        return Ok(resp);
    }
    if let Some(msg) = last_error {
        return Err(PluginError::internal(msg));
    }
    Err(PluginError::internal(
        "ChatGPT Codex 流式响应未包含终态 response.completed 事件",
    ))
}
