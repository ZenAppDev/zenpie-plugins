//! AWS EventStream 二进制事件 -> 标准 Anthropic `/v1/messages`（SSE 与非流式 JSON）转译器。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use super::thinking::{Piece, ThinkParser};
use crate::eventstream::{EventFrame, EventStreamDecoder};

pub fn format_anthropic_sse_error(err_type: &str, message: &str) -> Vec<u8> {
    let payload = json!({
        "type": "error",
        "error": {
            "type": err_type,
            "message": message,
        },
    });
    format!("event: error\ndata: {payload}\n\n").into_bytes()
}

pub fn key_outcome_for_stream_error(message: &str) -> Option<(&'static str, Option<u64>)> {
    let lower = message.to_ascii_lowercase();
    if zenpie_plugins_kit::is_confirmed_quota_exhaustion_text(&lower)
        || lower.contains("servicequotaexceeded")
        || lower.contains("monthly_request_count")
        || lower.contains("temporarily_suspended")
    {
        return Some(("quota-exhausted", None));
    }
    if lower.contains("throttling") || lower.contains("rate") {
        return Some(("rate-limited", Some(crate::RATE_LIMIT_RETRY_MS)));
    }
    if lower.contains("expiredtoken")
        || lower.contains("invalidtoken")
        || lower.contains("unauthorized")
    {
        return Some(("unauthorized", None));
    }
    if lower.contains("internalserver")
        || lower.contains("serviceunavailable")
        || lower.contains("modelstreamerror")
    {
        return Some(("transient-error", None));
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveBlock {
    None,
    Thinking {
        index: usize,
    },
    Text {
        index: usize,
    },
    ToolUse {
        index: usize,
        id: String,
        name: String,
    },
}

#[derive(Debug, Clone)]
enum RecordedBlock {
    Thinking {
        text: String,
        signature: Option<String>,
    },
    RedactedThinking {
        data: String,
    },
    Text(String),
    ToolUse {
        id: String,
        name: String,
        input_buf: String,
    },
}

/// 增量将 Kiro AWS EventStream 二进制事件转换为标准 Anthropic SSE 及非流式 JSON。
pub struct AnthropicStreamConverter {
    message_id: String,
    model: String,
    started: bool,
    finished: bool,
    next_index: usize,
    active: ActiveBlock,
    saw_tool_use: bool,
    stop_reason: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    recorded: Vec<RecordedBlock>,
    /// 提示词预算开启思考时，拆分正文开头 `<thinking>…</thinking>` 的解析器。
    think_tags: Option<ThinkParser>,
}

impl AnthropicStreamConverter {
    /// 创建转换状态机。
    pub fn new(message_id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            message_id: message_id.into(),
            model: model.into(),
            started: false,
            finished: false,
            next_index: 0,
            active: ActiveBlock::None,
            saw_tool_use: false,
            stop_reason: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            recorded: Vec::new(),
            think_tags: None,
        }
    }

    /// 把正文开头的 `<thinking>…</thinking>` 拆成 `thinking` 块（请求以提示词预算开启思考时）。
    #[must_use]
    pub fn with_think_tags(mut self, enabled: bool) -> Self {
        self.think_tags = enabled.then(ThinkParser::default);
        self
    }

    fn push_text(&mut self, out: &mut Vec<u8>, text: &str) {
        self.ensure_started(out);
        let idx = self.open_text(out);
        if let Some(RecordedBlock::Text(buf)) = self.recorded.last_mut() {
            buf.push_str(text);
        }
        Self::emit_sse(
            out,
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": idx,
                "delta": { "type": "text_delta", "text": text },
            }),
        );
    }

    fn push_thinking(&mut self, out: &mut Vec<u8>, text: &str) {
        self.ensure_started(out);
        let idx = self.open_thinking(out);
        if let Some(RecordedBlock::Thinking { text: buf, .. }) = self.recorded.last_mut() {
            buf.push_str(text);
        }
        Self::emit_sse(
            out,
            "content_block_delta",
            &json!({
                "type": "content_block_delta",
                "index": idx,
                "delta": { "type": "thinking_delta", "thinking": text },
            }),
        );
    }

    fn push_piece(&mut self, out: &mut Vec<u8>, piece: Piece) {
        match piece {
            Piece::Think(t) => self.push_thinking(out, &t),
            Piece::Text(t) => self.push_text(out, &t),
        }
    }

    fn emit_sse(out: &mut Vec<u8>, event: &str, data: &Value) {
        out.extend_from_slice(b"event: ");
        out.extend_from_slice(event.as_bytes());
        out.extend_from_slice(b"\ndata: ");
        if let Ok(bytes) = serde_json::to_vec(data) {
            out.extend_from_slice(&bytes);
        }
        out.extend_from_slice(b"\n\n");
    }

    fn ensure_started(&mut self, out: &mut Vec<u8>) {
        if self.started {
            return;
        }
        self.started = true;
        Self::emit_sse(
            out,
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.message_id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": {
                        "input_tokens": self.input_tokens,
                        "output_tokens": 0,
                        "cache_read_input_tokens": self.cache_read_tokens,
                        "cache_creation_input_tokens": self.cache_write_tokens,
                    }
                }
            }),
        );
    }

    fn close_active_block(&mut self, out: &mut Vec<u8>) {
        let idx = match &self.active {
            ActiveBlock::None => return,
            ActiveBlock::Thinking { index }
            | ActiveBlock::Text { index }
            | ActiveBlock::ToolUse { index, .. } => *index,
        };
        Self::emit_sse(
            out,
            "content_block_stop",
            &json!({
                "type": "content_block_stop",
                "index": idx,
            }),
        );
        self.active = ActiveBlock::None;
    }

    fn open_thinking(&mut self, out: &mut Vec<u8>) -> usize {
        if let ActiveBlock::Thinking { index } = self.active {
            return index;
        }
        self.close_active_block(out);
        let idx = self.next_index;
        self.next_index += 1;
        self.active = ActiveBlock::Thinking { index: idx };
        self.recorded.push(RecordedBlock::Thinking {
            text: String::new(),
            signature: None,
        });
        Self::emit_sse(
            out,
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": { "type": "thinking", "thinking": "" },
            }),
        );
        idx
    }

    fn open_text(&mut self, out: &mut Vec<u8>) -> usize {
        if let ActiveBlock::Text { index } = self.active {
            return index;
        }
        self.close_active_block(out);
        let idx = self.next_index;
        self.next_index += 1;
        self.active = ActiveBlock::Text { index: idx };
        self.recorded.push(RecordedBlock::Text(String::new()));
        Self::emit_sse(
            out,
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": { "type": "text", "text": "" },
            }),
        );
        idx
    }

    fn open_tool_use(&mut self, out: &mut Vec<u8>, id: &str, name: &str) -> usize {
        if let ActiveBlock::ToolUse {
            index, id: cur_id, ..
        } = &self.active
            && cur_id == id
        {
            return *index;
        }
        self.close_active_block(out);
        let idx = self.next_index;
        self.next_index += 1;
        self.saw_tool_use = true;
        self.active = ActiveBlock::ToolUse {
            index: idx,
            id: id.to_string(),
            name: name.to_string(),
        };
        self.recorded.push(RecordedBlock::ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            input_buf: String::new(),
        });
        Self::emit_sse(
            out,
            "content_block_start",
            &json!({
                "type": "content_block_start",
                "index": idx,
                "content_block": {
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": {},
                },
            }),
        );
        idx
    }

    pub fn push_frame(&mut self, frame: &EventFrame) -> Result<Vec<u8>, PluginError> {
        let mut out = Vec::new();
        if frame.message_type() == Some("exception") || frame.header(":exception-type").is_some() {
            let exc = frame
                .header(":exception-type")
                .or_else(|| frame.event_type())
                .unwrap_or("KiroStreamException");
            let detail = String::from_utf8_lossy(&frame.payload);
            return Err(PluginError::internal(format!(
                "Kiro 推理流返回异常 `{exc}`：{detail}"
            )));
        }

        let Some(event_type) = frame.event_type() else {
            return Ok(out);
        };
        let payload: Value = if frame.payload.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&frame.payload).unwrap_or(Value::Null)
        };

        match event_type {
            "assistantResponseEvent" => {
                if let Some(text) = payload.get("content").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    match self.think_tags.as_mut().map(|p| p.feed(text)) {
                        Some(pieces) => {
                            for piece in pieces {
                                self.push_piece(&mut out, piece);
                            }
                        }
                        None => self.push_text(&mut out, text),
                    }
                }
            }
            "reasoningContentEvent" => {
                self.ensure_started(&mut out);
                if let Some(redacted) = payload.get("redactedContent").and_then(Value::as_str)
                    && !redacted.is_empty()
                {
                    self.close_active_block(&mut out);
                    let idx = self.next_index;
                    self.next_index += 1;
                    self.recorded.push(RecordedBlock::RedactedThinking {
                        data: redacted.to_string(),
                    });
                    Self::emit_sse(
                        &mut out,
                        "content_block_start",
                        &json!({
                            "type": "content_block_start",
                            "index": idx,
                            "content_block": { "type": "redacted_thinking", "data": redacted },
                        }),
                    );
                    Self::emit_sse(
                        &mut out,
                        "content_block_stop",
                        &json!({ "type": "content_block_stop", "index": idx }),
                    );
                    return Ok(out);
                }
                if let Some(text) = payload.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    self.push_thinking(&mut out, text);
                }
                if let Some(sig) = payload.get("signature").and_then(Value::as_str)
                    && !sig.is_empty()
                {
                    let idx = self.open_thinking(&mut out);
                    if let Some(RecordedBlock::Thinking { signature, .. }) =
                        self.recorded.last_mut()
                    {
                        *signature = Some(sig.to_string());
                    }
                    Self::emit_sse(
                        &mut out,
                        "content_block_delta",
                        &json!({
                            "type": "content_block_delta",
                            "index": idx,
                            "delta": { "type": "signature_delta", "signature": sig },
                        }),
                    );
                }
            }
            "toolUseEvent" => {
                self.ensure_started(&mut out);
                let tool_id = payload
                    .get("toolUseId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| match &self.active {
                        ActiveBlock::ToolUse { id, .. } => Some(id.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| format!("toolu_{}", self.next_index));
                let tool_name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| match &self.active {
                        ActiveBlock::ToolUse { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "tool".to_string());

                let idx = self.open_tool_use(&mut out, &tool_id, &tool_name);
                if let Some(input_val) = payload.get("input") {
                    let partial = match input_val {
                        Value::String(s) => s.clone(),
                        other if !other.is_null() => {
                            serde_json::to_string(other).unwrap_or_default()
                        }
                        _ => String::new(),
                    };
                    if !partial.is_empty() {
                        if let Some(RecordedBlock::ToolUse { input_buf, .. }) =
                            self.recorded.last_mut()
                        {
                            input_buf.push_str(&partial);
                        }
                        Self::emit_sse(
                            &mut out,
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": idx,
                                "delta": {
                                    "type": "input_json_delta",
                                    "partial_json": partial,
                                },
                            }),
                        );
                    }
                }
                if payload.get("stop") == Some(&Value::Bool(true)) {
                    self.close_active_block(&mut out);
                }
            }
            "metadataEvent" | "messageMetadataEvent" => {
                if let Some(usage) = payload.get("tokenUsage").filter(|v| v.is_object()) {
                    if let Some(n) = usage.get("inputTokens").and_then(Value::as_u64) {
                        self.input_tokens = n;
                    }
                    if let Some(n) = usage.get("outputTokens").and_then(Value::as_u64) {
                        self.output_tokens = n;
                    }
                    if let Some(n) = usage.get("cacheReadInputTokens").and_then(Value::as_u64) {
                        self.cache_read_tokens = n;
                    }
                    if let Some(n) = usage.get("cacheWriteInputTokens").and_then(Value::as_u64) {
                        self.cache_write_tokens = n;
                    }
                }
                if let Some(reason) = payload.get("stopReason").and_then(Value::as_str) {
                    self.stop_reason = Some(map_stop_reason(reason).to_string());
                }
            }
            _ => {}
        }
        Ok(out)
    }

    /// 结束流并输出收尾 SSE 事件（`content_block_stop` + `message_delta` + `message_stop`）。
    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        self.finished = true;
        if let Some(piece) = self.think_tags.as_mut().and_then(ThinkParser::end) {
            self.push_piece(&mut out, piece);
        }
        self.ensure_started(&mut out);
        self.close_active_block(&mut out);
        let stop_reason = self.effective_stop_reason();
        Self::emit_sse(
            &mut out,
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason,
                    "stop_sequence": Value::Null,
                },
                "usage": {
                    "input_tokens": self.input_tokens,
                    "output_tokens": self.output_tokens,
                    "cache_read_input_tokens": self.cache_read_tokens,
                    "cache_creation_input_tokens": self.cache_write_tokens,
                },
            }),
        );
        Self::emit_sse(&mut out, "message_stop", &json!({ "type": "message_stop" }));
        out
    }

    fn effective_stop_reason(&self) -> &str {
        if let Some(r) = self.stop_reason.as_deref() {
            return r;
        }
        if self.saw_tool_use {
            "tool_use"
        } else {
            "end_turn"
        }
    }

    /// 将当前已消费的全部事件聚合为非流式 Anthropic `/v1/messages` JSON 响应。
    pub fn into_message_json(mut self) -> Value {
        let _ = self.finish();
        let stop_reason = self.effective_stop_reason().to_string();
        let content: Vec<Value> = self
            .recorded
            .into_iter()
            .map(|b| match b {
                RecordedBlock::Thinking { text, signature } => {
                    let mut obj = Map::new();
                    obj.insert("type".into(), json!("thinking"));
                    obj.insert("thinking".into(), json!(text));
                    if let Some(sig) = signature {
                        obj.insert("signature".into(), json!(sig));
                    }
                    Value::Object(obj)
                }
                RecordedBlock::RedactedThinking { data } => {
                    json!({ "type": "redacted_thinking", "data": data })
                }
                RecordedBlock::Text(text) => json!({ "type": "text", "text": text }),
                RecordedBlock::ToolUse {
                    id,
                    name,
                    input_buf,
                } => {
                    let input: Value = serde_json::from_str(&input_buf)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input,
                    })
                }
            })
            .collect();

        json!({
            "id": self.message_id,
            "type": "message",
            "role": "assistant",
            "model": self.model,
            "content": content,
            "stop_reason": stop_reason,
            "stop_sequence": Value::Null,
            "usage": {
                "input_tokens": self.input_tokens,
                "output_tokens": self.output_tokens,
                "cache_read_input_tokens": self.cache_read_tokens,
                "cache_creation_input_tokens": self.cache_write_tokens,
            },
        })
    }
}

fn map_stop_reason(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tool_use" | "tool_calls" => "tool_use",
        "max_tokens" | "length" => "max_tokens",
        "stop_sequence" => "stop_sequence",
        _ => "end_turn",
    }
}

/// 流式解析在 EOF 发现残余未完成 EventStream 帧时输出的 Anthropic SSE 错误事件。
pub const TRUNCATED_SSE_ERROR: &[u8] = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"Kiro EventStream stream truncated mid-frame\"}}\n\n";

/// 一次性将完整的 AWS EventStream 响应字节聚合为非流式 Anthropic JSON。
///
/// `think_tags` 见 [`AnthropicStreamConverter::with_think_tags`]。
pub fn aggregate_eventstream_to_anthropic_json(
    bytes: &[u8],
    message_id: &str,
    model: &str,
    think_tags: bool,
) -> Result<Value, PluginError> {
    let mut decoder = EventStreamDecoder::new();
    let mut conv = AnthropicStreamConverter::new(message_id, model).with_think_tags(think_tags);
    for frame in decoder.push(bytes)? {
        let _ = conv.push_frame(&frame)?;
    }
    if decoder.has_pending_bytes() {
        return Err(PluginError::internal(
            "Kiro EventStream 响应被截断（尾部存在未完成帧）",
        ));
    }
    Ok(conv.into_message_json())
}
