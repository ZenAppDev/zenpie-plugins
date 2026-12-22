//! Anthropic `/v1/messages` ↔ AWS Kiro `generateAssistantResponse` 双向转译器。
//!
//! - 请求侧：将标准 Anthropic Messages 请求规整为 Kiro `conversationState`
//!   （剥离 `x-anthropic-billing-header` 保护前缀缓存、将 `system` 折入首轮对话、
//!   合并同角色相邻消息、校验 `toolUse`/`toolResult` 配对、映射 `tools` 与 `images`）；
//! - 响应侧：增量消费 [`EventFrame`]，实时生成标准 Anthropic SSE（或非流式聚合 JSON），
//!   完整覆盖正文、思考过程（`thinking` / `signature` / `redacted_thinking`）、增量 `tool_use` 与用量元数据；
//! - 思考强度：见 [`thinking`]。

mod response;
pub mod thinking;

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{header, is_confirmed_quota_exhaustion};

use crate::RATE_LIMIT_RETRY_MS;
use crate::oauth::AuthKind;

pub use response::{
    AnthropicStreamConverter, TRUNCATED_SSE_ERROR, aggregate_eventstream_to_anthropic_json,
    format_anthropic_sse_error, key_outcome_for_stream_error,
};
pub use thinking::NativeEffort;

/// 转换完成待发往 Kiro Runtime 的请求快照。
#[derive(Debug, Clone)]
pub struct PreparedKiroRequest {
    /// 序列化后的 Kiro `generateAssistantResponse` JSON 字节。
    pub body: Vec<u8>,
    /// 客户端是否要求流式 SSE（`stream != Some(false)`）。
    pub client_wants_stream: bool,
    /// 请求模型 ID（用于生成 Anthropic 响应头 `message_start`）。
    pub model: String,
    /// 是否以提示词预算开启思考：回复开头的 `<thinking>…</thinking>` 需拆回 `thinking` 块。
    pub think_tags: bool,
}

/// 仅允许 `POST` 推理调用。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST")
}

fn kiro_body_text(body: &Value) -> String {
    let mut parts = Vec::new();
    for ptr in [
        "/message",
        "/Message",
        "/reason",
        "/error/message",
        "/error/code",
        "/__type",
        "/code",
    ] {
        if let Some(s) = body.pointer(ptr).and_then(Value::as_str) {
            parts.push(s);
        }
    }
    if let Some(s) = body.as_str() {
        parts.push(s);
    }
    parts.join(" ").to_ascii_lowercase()
}

pub fn key_outcome_for_body(
    status: u16,
    retry_after: Option<u64>,
    body: Option<&Value>,
) -> (&'static str, Option<u64>) {
    match status {
        200..=299 => ("ok", None),
        401 => ("unauthorized", None),
        402 => ("quota-exhausted", retry_after),
        403 => {
            if let Some(v) = body {
                if is_confirmed_quota_exhaustion(v) {
                    return ("quota-exhausted", retry_after);
                }
                let lower = kiro_body_text(v);
                if lower.contains("monthly_request_count")
                    || lower.contains("temporarily_suspended")
                    || lower.contains("servicequotaexceeded")
                    || lower.contains("quota")
                    || lower.contains("limit exceeded")
                    || lower.contains("credit")
                {
                    return ("quota-exhausted", retry_after);
                }
                if lower.contains("expiredtoken")
                    || lower.contains("invalidtoken")
                    || lower.contains("unauthorized")
                    || lower.contains("invalidsignature")
                    || lower.contains("unrecognizedclient")
                {
                    return ("unauthorized", None);
                }
            }
            ("ok", None)
        }
        400 if body.is_some_and(is_confirmed_quota_exhaustion) => ("quota-exhausted", retry_after),
        429 if body.is_some_and(is_confirmed_quota_exhaustion) => ("quota-exhausted", retry_after),
        429 => (
            "rate-limited",
            Some(retry_after.unwrap_or(RATE_LIMIT_RETRY_MS)),
        ),
        500..=599 => ("transient-error", retry_after),
        _ => ("ok", None),
    }
}

pub fn key_outcome(status: u16, retry_after: Option<u64>) -> (&'static str, Option<u64>) {
    key_outcome_for_body(status, retry_after, None)
}

/// 构造发往 Kiro Runtime / Management 接口的标准请求头。
pub fn kiro_headers(
    access_token: &str,
    auth_kind: AuthKind,
    accept: &str,
    amz_target: Option<&str>,
) -> Vec<Value> {
    let mut hdrs = vec![
        header("authorization", &format!("Bearer {access_token}")),
        header("accept", accept),
        header("x-amzn-kiro-agent-mode", "vibe"),
        header("x-amzn-kiro-client-attribution", "kiro-ide"),
        header(
            "user-agent",
            "aws-sdk-js/1.0.0 ua/2.1 os/macos lang/js md/nodejs#22.0.0 api/codewhispererstreaming#1.0.0 KiroIDE-1.4.121-zenpie",
        ),
    ];
    if let Some(token_type) = auth_kind.token_type_header() {
        hdrs.push(header("tokentype", token_type));
    }
    if let Some(target) = amz_target {
        hdrs.push(header("content-type", "application/x-amz-json-1.0"));
        hdrs.push(header("x-amz-target", target));
    } else {
        hdrs.push(header("content-type", "application/json"));
    }
    hdrs
}

/// 剥离 Claude Code 注入的 `x-anthropic-billing-header:...` 行，防止破坏 Kiro 提示词缓存前缀。
pub fn strip_billing_header(text: &str) -> String {
    let mut kept = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed
            .to_ascii_lowercase()
            .starts_with("x-anthropic-billing-header:")
        {
            continue;
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_string()
}

fn extract_system_prompt(req: &Value) -> Option<String> {
    let raw = match req.get("system") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|b| b.as_str().or_else(|| b.get("text").and_then(Value::as_str)))
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => return None,
    };
    let cleaned = strip_billing_header(&raw);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn parse_data_image(block: &Value) -> Option<Value> {
    let source = block.get("source")?;
    if source.get("type").and_then(Value::as_str) != Some("base64") {
        return None;
    }
    let data = source.get("data").and_then(Value::as_str)?;
    let media = source
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("image/png")
        .to_ascii_lowercase();
    let format = match media.as_str() {
        "image/jpeg" | "image/jpg" => "jpeg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    Some(json!({
        "format": format,
        "source": { "bytes": data },
    }))
}

fn extract_tool_result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => {
            let parts: Vec<String> = arr
                .iter()
                .filter_map(|item| {
                    if let Some(s) = item.as_str() {
                        Some(s.to_string())
                    } else if let Some(t) = item.get("text").and_then(Value::as_str) {
                        Some(t.to_string())
                    } else {
                        serde_json::to_string(item).ok()
                    }
                })
                .collect();
            parts.join("\n")
        }
        Some(other) if !other.is_null() => serde_json::to_string(other).unwrap_or_default(),
        _ => String::new(),
    }
}

#[derive(Default)]
struct UserTurn {
    text_parts: Vec<String>,
    images: Vec<Value>,
    tool_results: Vec<Value>,
}

impl UserTurn {
    fn absorb(&mut self, content: Option<&Value>) {
        match content {
            Some(Value::String(s)) => {
                if !s.is_empty() {
                    self.text_parts.push(s.clone());
                }
            }
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    let btype = b.get("type").and_then(Value::as_str).unwrap_or("");
                    match btype {
                        "text" => {
                            if let Some(t) = b.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                self.text_parts.push(t.to_string());
                            }
                        }
                        "image" => {
                            if let Some(img) = parse_data_image(b) {
                                self.images.push(img);
                            }
                        }
                        "tool_result" => {
                            if let Some(id) = b.get("tool_use_id").and_then(Value::as_str) {
                                let is_err =
                                    b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                                let text = extract_tool_result_text(b.get("content"));
                                let display = if text.is_empty() {
                                    "ok".to_string()
                                } else {
                                    text
                                };
                                self.tool_results.push(json!({
                                    "toolUseId": id,
                                    "status": if is_err { "error" } else { "success" },
                                    "content": [{ "text": display }],
                                }));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn into_kiro(self, model_id: &str, tools: Option<Vec<Value>>) -> Value {
        let content = if self.text_parts.is_empty() {
            if !self.tool_results.is_empty() {
                "Tool results provided.".to_string()
            } else {
                " ".to_string()
            }
        } else {
            self.text_parts.join("\n")
        };
        let mut msg = Map::new();
        msg.insert("content".into(), json!(content));
        msg.insert("modelId".into(), json!(model_id));
        msg.insert("origin".into(), json!("AI_EDITOR"));
        if !self.images.is_empty() {
            msg.insert("images".into(), Value::Array(self.images));
        }
        let mut ctx = Map::new();
        if let Some(t) = tools
            && !t.is_empty()
        {
            ctx.insert("tools".into(), Value::Array(t));
        }
        if !self.tool_results.is_empty() {
            ctx.insert("toolResults".into(), Value::Array(self.tool_results));
        }
        if !ctx.is_empty() {
            msg.insert("userInputMessageContext".into(), Value::Object(ctx));
        }
        json!({ "userInputMessage": Value::Object(msg) })
    }
}

#[derive(Default)]
struct AssistantTurn {
    text_parts: Vec<String>,
    /// 最近一个可回放的 `reasoningContent`：带签名的 `reasoningText` 或 `redactedContent`。
    /// Kiro 后端会把它重建为 Anthropic `thinking` 块，缺签名会被拒
    /// （`messages.N.content.0.thinking.signature: Field required`），因此无签名的思考整段丢弃。
    reasoning: Option<Value>,
    tool_uses: Vec<Value>,
}

impl AssistantTurn {
    fn absorb(&mut self, content: Option<&Value>) {
        match content {
            Some(Value::String(s)) => {
                if !s.is_empty() {
                    self.text_parts.push(s.clone());
                }
            }
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    let btype = b.get("type").and_then(Value::as_str).unwrap_or("");
                    match btype {
                        "text" => {
                            if let Some(t) = b.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                self.text_parts.push(t.to_string());
                            }
                        }
                        "thinking" => {
                            let signature = b
                                .get("signature")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty());
                            if let Some(signature) = signature {
                                let text = b
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                self.reasoning = Some(json!({
                                    "reasoningText": { "text": text, "signature": signature }
                                }));
                            }
                        }
                        "redacted_thinking" => {
                            if let Some(data) = b
                                .get("data")
                                .and_then(Value::as_str)
                                .filter(|d| !d.is_empty())
                            {
                                self.reasoning = Some(json!({ "redactedContent": data }));
                            }
                        }
                        "tool_use" => {
                            if let (Some(id), Some(name)) = (
                                b.get("id").and_then(Value::as_str),
                                b.get("name").and_then(Value::as_str),
                            ) {
                                let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                                self.tool_uses.push(json!({
                                    "toolUseId": id,
                                    "name": name,
                                    "input": input,
                                }));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn tool_use_ids(&self) -> Vec<String> {
        self.tool_uses
            .iter()
            .filter_map(|u| {
                u.get("toolUseId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    fn into_kiro(self) -> Value {
        let mut msg = Map::new();
        msg.insert("content".into(), json!(self.text_parts.join("\n")));
        if !self.tool_uses.is_empty() {
            msg.insert("toolUses".into(), Value::Array(self.tool_uses));
        }
        if let Some(reasoning) = self.reasoning {
            msg.insert("reasoningContent".into(), reasoning);
        }
        json!({ "assistantResponseMessage": Value::Object(msg) })
    }
}

enum Turn {
    User(UserTurn),
    Assistant(AssistantTurn),
}

fn convert_tools(req: &Value) -> Vec<Value> {
    let Some(arr) = req.get("tools").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tool in arr {
        let Some(name) = tool
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let description = tool
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(name);
        let schema = tool
            .get("input_schema")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
        out.push(json!({
            "toolSpecification": {
                "name": name,
                "description": description,
                "inputSchema": { "json": schema },
            }
        }));
    }
    out
}

/// 将标准 Anthropic `/v1/messages` JSON 请求转换为 Kiro `generateAssistantResponse` 载荷。
///
/// `natives` 为上次 `ListAvailableModels` 记下的各模型原生思考字段（[`NativeEffort::to_json`]，按模型 ID）。
pub fn build_kiro_request(
    raw_body: &[u8],
    profile_arn: Option<&str>,
    conversation_id: &str,
    natives: &Map<String, Value>,
) -> Result<PreparedKiroRequest, PluginError> {
    let req: Value = serde_json::from_slice(raw_body)
        .map_err(|_| PluginError::invalid_input("Anthropic /v1/messages 请求体不是合法 JSON"))?;
    let model = req
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid_input("缺少 `model` 字段"))?
        .to_string();
    let client_wants_stream = req.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let native = natives.get(&model).and_then(NativeEffort::from_json);
    let budget = thinking::thinking_budget(&req, &model);
    let fields = thinking::native_fields(&req, native.as_ref());
    // 原生字段已承载的档位不再叠加提示词预算
    let think_tags = budget > 0 && fields.is_none();
    let system = extract_system_prompt(&req);
    let system = if think_tags {
        let tags = thinking::budget_prompt(budget);
        Some(match system {
            Some(s) => format!("{tags}\n{s}"),
            None => tags,
        })
    } else {
        system
    };

    let mut turns: Vec<Turn> = Vec::new();
    if let Some(sys) = system {
        let mut sys_user = UserTurn::default();
        sys_user.text_parts.push(sys);
        turns.push(Turn::User(sys_user));
        let mut ack = AssistantTurn::default();
        ack.text_parts
            .push("I will follow these instructions.".to_string());
        turns.push(Turn::Assistant(ack));
    }

    if let Some(msgs) = req.get("messages").and_then(Value::as_array) {
        for m in msgs {
            let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
            if role.eq_ignore_ascii_case("assistant") {
                if let Some(Turn::Assistant(prev)) = turns.last_mut() {
                    prev.absorb(m.get("content"));
                } else {
                    let mut a = AssistantTurn::default();
                    a.absorb(m.get("content"));
                    turns.push(Turn::Assistant(a));
                }
            } else if let Some(Turn::User(prev)) = turns.last_mut() {
                prev.absorb(m.get("content"));
            } else {
                let mut u = UserTurn::default();
                u.absorb(m.get("content"));
                turns.push(Turn::User(u));
            }
        }
    }

    if turns.is_empty() {
        return Err(PluginError::invalid_input(
            "Anthropic /v1/messages 请求的 `messages` 不能为空",
        ));
    }
    if matches!(turns.last(), Some(Turn::Assistant(_))) {
        let mut cont = UserTurn::default();
        cont.text_parts.push("Continue.".to_string());
        turns.push(Turn::User(cont));
    }

    for idx in 0..turns.len() {
        let expected_ids: Vec<String> = if idx > 0
            && let Turn::Assistant(prev) = &turns[idx - 1]
        {
            prev.tool_use_ids()
        } else {
            Vec::new()
        };
        if let Turn::User(u) = &mut turns[idx] {
            if expected_ids.is_empty() {
                u.tool_results.clear();
            } else {
                let expected_set: BTreeSet<&str> =
                    expected_ids.iter().map(String::as_str).collect();
                u.tool_results.retain(|tr| {
                    tr.get("toolUseId")
                        .and_then(Value::as_str)
                        .is_some_and(|id| expected_set.contains(id))
                });
                let present: BTreeSet<String> = u
                    .tool_results
                    .iter()
                    .filter_map(|tr| {
                        tr.get("toolUseId")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .collect();
                for id in expected_ids {
                    if !present.contains(&id) {
                        u.tool_results.push(json!({
                            "toolUseId": id,
                            "status": "error",
                            "content": [{ "text": "Tool call was cancelled or did not return a result." }],
                        }));
                    }
                }
            }
        }
    }

    let Some(Turn::User(current_user)) = turns.pop() else {
        return Err(PluginError::invalid_input(
            "Anthropic /v1/messages 请求的 `messages` 不能为空",
        ));
    };

    let history: Vec<Value> = turns
        .into_iter()
        .map(|t| match t {
            Turn::User(u) => u.into_kiro(&model, None),
            Turn::Assistant(a) => a.into_kiro(),
        })
        .collect();

    let tools = convert_tools(&req);
    let current_message = current_user.into_kiro(&model, Some(tools));

    let mut conv = Map::new();
    conv.insert("chatTriggerType".into(), json!("MANUAL"));
    conv.insert("agentTaskType".into(), json!("vibe"));
    conv.insert("conversationId".into(), json!(conversation_id));
    conv.insert("currentMessage".into(), current_message);
    if !history.is_empty() {
        conv.insert("history".into(), Value::Array(history));
    }

    let mut payload = Map::new();
    payload.insert("conversationState".into(), Value::Object(conv));
    if let Some(arn) = profile_arn.map(str::trim).filter(|s| !s.is_empty()) {
        payload.insert("profileArn".into(), json!(arn));
    }
    if let Some(fields) = fields {
        payload.insert("additionalModelRequestFields".into(), fields);
    }

    let body = serde_json::to_vec(&Value::Object(payload))
        .map_err(|e| PluginError::internal(format!("序列化 Kiro 请求失败：{e}")))?;

    Ok(PreparedKiroRequest {
        body,
        client_wants_stream,
        model,
        think_tags,
    })
}
