//! 四协议编解码分发层与共享 SSE 帧解析器。

pub mod anthropic;
pub mod gemini;
pub mod openai_chat;
pub mod openai_responses;

use serde_json::Value;
use zenpie_plugin::PluginError;

use crate::ir::{
    CanonicalError, CanonicalRequest, CanonicalResponse, CanonicalStreamEvent, ProtocolKind,
    RequestMeta, WarningSink,
};

/// 单条解析后的 SSE 事件帧。
#[derive(Debug, Clone, Default)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
}

/// 提取消息 `content` 中的纯文本（字符串直接返回，分片数组拼接各段 `text`）。
pub(crate) fn extract_text_content(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

const BARE_JSON_LIMIT: usize = 4 << 20;

#[derive(Debug, Default)]
struct SseLineState {
    event: Option<String>,
    data_lines: Vec<String>,
    saw_sse: bool,
    bare_buf: String,
    bare_depth: i32,
    bare_in_str: bool,
    bare_esc: bool,
    bare_json: Vec<Value>,
}

#[derive(Debug, Default)]
pub struct SseParser {
    line_buf: Vec<u8>,
    state: SseLineState,
}

impl SseParser {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.line_buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut cursor = 0usize;
        while let Some(rel) = self.line_buf[cursor..].iter().position(|&b| b == b'\n') {
            let end = cursor + rel;
            let trimmed_end = if end > cursor && self.line_buf[end - 1] == b'\r' {
                end - 1
            } else {
                end
            };
            let slice = &self.line_buf[cursor..trimmed_end];
            if let Ok(line) = std::str::from_utf8(slice) {
                self.state.process_line(line, &mut out);
            } else {
                let line = String::from_utf8_lossy(slice);
                self.state.process_line(&line, &mut out);
            }
            cursor = end + 1;
        }
        if cursor > 0 {
            self.line_buf.drain(..cursor);
        }
        out
    }

    pub fn finish(&mut self) -> Vec<SseFrame> {
        let mut out = Vec::new();
        if !self.line_buf.is_empty() {
            let mut raw = std::mem::take(&mut self.line_buf);
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            if let Ok(line) = std::str::from_utf8(&raw) {
                self.state.process_line(line, &mut out);
            } else {
                let line = String::from_utf8_lossy(&raw);
                self.state.process_line(&line, &mut out);
            }
        }
        self.state.flush_bare(&mut out);
        self.state.flush_frame(&mut out);
        out
    }

    pub fn take_bare_json(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.state.bare_json)
    }
}

impl SseLineState {
    fn process_line(&mut self, line: &str, out: &mut Vec<SseFrame>) {
        if line.is_empty() {
            if self.bare_depth <= 0 {
                self.flush_bare(out);
            }
            self.flush_frame(out);
            return;
        }
        if line.starts_with(':') {
            self.saw_sse = true;
            self.flush_bare(out);
            return;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            self.saw_sse = true;
            self.flush_bare(out);
            self.event = Some(rest.trim().to_string());
            return;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            self.saw_sse = true;
            self.flush_bare(out);
            let trimmed = rest.strip_prefix(' ').unwrap_or(rest);
            self.data_lines.push(trimmed.to_string());
            return;
        }
        if line.starts_with("id:") || line.starts_with("retry:") {
            self.saw_sse = true;
            self.flush_bare(out);
            return;
        }

        let trimmed = line.trim();
        if !self.bare_buf.is_empty() || trimmed.starts_with('{') || trimmed.starts_with('[') {
            if self.bare_buf.len() + line.len() <= BARE_JSON_LIMIT {
                if self.bare_buf.is_empty() {
                    self.bare_depth = 0;
                    self.bare_in_str = false;
                    self.bare_esc = false;
                }
                self.bare_buf.push_str(line);
                self.bare_buf.push('\n');
                for b in line.bytes() {
                    if self.bare_in_str {
                        if self.bare_esc {
                            self.bare_esc = false;
                        } else if b == b'\\' {
                            self.bare_esc = true;
                        } else if b == b'"' {
                            self.bare_in_str = false;
                        }
                    } else {
                        match b {
                            b'"' => self.bare_in_str = true,
                            b'{' | b'[' => self.bare_depth += 1,
                            b'}' | b']' => self.bare_depth -= 1,
                            _ => {}
                        }
                    }
                }
                if self.bare_depth <= 0 && !self.bare_in_str {
                    let raw = std::mem::take(&mut self.bare_buf);
                    self.reset_bare();
                    self.emit_bare_payload(&raw, out);
                }
            } else {
                self.reset_bare();
            }
        }
    }

    fn emit_bare_payload(&mut self, raw: &str, out: &mut Vec<SseFrame>) {
        if let Some(compact) = parse_bare_json_error(raw) {
            self.flush_frame(out);
            out.push(SseFrame {
                event: None,
                data: compact,
            });
            return;
        }
        if !self.saw_sse
            && let Ok(val) = serde_json::from_str::<Value>(raw.trim())
            && matches!(val, Value::Object(_) | Value::Array(_))
        {
            self.bare_json.push(val);
        }
    }

    fn reset_bare(&mut self) {
        self.bare_buf.clear();
        self.bare_depth = 0;
        self.bare_in_str = false;
        self.bare_esc = false;
    }

    fn flush_bare(&mut self, out: &mut Vec<SseFrame>) {
        if self.bare_buf.is_empty() {
            return;
        }
        let raw = std::mem::take(&mut self.bare_buf);
        self.reset_bare();
        self.emit_bare_payload(&raw, out);
    }

    fn flush_frame(&mut self, out: &mut Vec<SseFrame>) {
        if self.event.is_none() && self.data_lines.is_empty() {
            return;
        }
        let event = self.event.take();
        let data = if self.data_lines.len() == 1 {
            self.data_lines.pop().unwrap_or_default()
        } else {
            std::mem::take(&mut self.data_lines).join("\n")
        };
        out.push(SseFrame { event, data });
    }
}

/// 判断一段裸 JSON 是否为上游错误对象（支持 `{error:...}` / `{type:"error",...}` / `[{error:...}]`）。
fn parse_bare_json_error(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let candidate = match &val {
        Value::Array(arr) if arr.len() == 1 => &arr[0],
        Value::Object(_) => &val,
        _ => return None,
    };
    let obj = candidate.as_object()?;
    let has_error = obj.get("error").is_some_and(|e| !e.is_null());
    let is_err_type = obj.get("type").and_then(Value::as_str) == Some("error");
    if has_error || is_err_type {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// 格式化一条 SSE 帧。
pub fn format_sse(event: Option<&str>, data: &str) -> Vec<u8> {
    let mut out = String::with_capacity(data.len() + 32);
    if let Some(ev) = event {
        out.push_str("event: ");
        out.push_str(ev);
        out.push('\n');
    }
    for line in data.split('\n') {
        out.push_str("data: ");
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
    out.into_bytes()
}

/// 协议无关请求解码入口。
pub fn decode_request(
    proto: ProtocolKind,
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    match proto {
        ProtocolKind::OpenAiChat => {
            openai_chat::decode_request(body, fallback_model, fallback_stream, warnings)
        }
        ProtocolKind::OpenAiResponses => {
            openai_responses::decode_request(body, fallback_model, fallback_stream, warnings)
        }
        ProtocolKind::Anthropic => {
            anthropic::decode_request(body, fallback_model, fallback_stream, warnings)
        }
        ProtocolKind::Gemini => {
            gemini::decode_request(body, fallback_model, fallback_stream, warnings)
        }
    }
}

/// 协议无关请求编码入口。
pub fn encode_request(
    proto: ProtocolKind,
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    match proto {
        ProtocolKind::OpenAiChat => openai_chat::encode_request(req, warnings),
        ProtocolKind::OpenAiResponses => openai_responses::encode_request(req, warnings),
        ProtocolKind::Anthropic => anthropic::encode_request(req, warnings),
        ProtocolKind::Gemini => gemini::encode_request(req, warnings),
    }
}

/// 协议无关非流式响应解码入口。
pub fn decode_response(
    proto: ProtocolKind,
    body: &Value,
    meta: &RequestMeta,
    warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    match proto {
        ProtocolKind::OpenAiChat => openai_chat::decode_response(body, meta, warnings),
        ProtocolKind::OpenAiResponses => openai_responses::decode_response(body, meta, warnings),
        ProtocolKind::Anthropic => anthropic::decode_response(body, meta, warnings),
        ProtocolKind::Gemini => gemini::decode_response(body, meta, warnings),
    }
}

/// 协议无关非流式响应编码入口。
pub fn encode_response(
    proto: ProtocolKind,
    resp: &CanonicalResponse,
    meta: &RequestMeta,
    warnings: &mut WarningSink,
) -> Value {
    match proto {
        ProtocolKind::OpenAiChat => openai_chat::encode_response(resp, meta, warnings),
        ProtocolKind::OpenAiResponses => openai_responses::encode_response(resp, meta, warnings),
        ProtocolKind::Anthropic => anthropic::encode_response(resp, meta, warnings),
        ProtocolKind::Gemini => gemini::encode_response(resp, meta, warnings),
    }
}

/// 协议无关非 2xx 错误解码入口（兼容上游以 `text/event-stream` SSE 帧返回错误体的场景）。
pub fn decode_error(proto: ProtocolKind, status: u16, raw: &[u8]) -> CanonicalError {
    let mut fallback_raw: Option<Vec<u8>> = None;
    let parsed = serde_json::from_slice::<Value>(raw).ok().or_else(|| {
        let mut parser = SseParser::default();
        let mut frames = parser.push(raw);
        frames.extend(parser.finish());
        let mut chosen: Option<Value> = None;
        let mut texts: Vec<String> = Vec::new();
        for f in frames {
            let trimmed = f.data.trim();
            if trimmed.is_empty() || trimmed == "[DONE]" {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                let normalized = if v.get("error").is_none()
                    && let Some(inner) = v.get("response").filter(|r| r.get("error").is_some())
                {
                    inner.clone()
                } else if v.get("error").is_none()
                    && v.get("type").and_then(Value::as_str) == Some("error")
                    && v.get("message").is_some()
                {
                    serde_json::json!({"error": v})
                } else {
                    v
                };
                let is_err_obj = normalized.get("error").is_some()
                    || normalized.get("type").and_then(Value::as_str) == Some("error");
                if is_err_obj || chosen.is_none() {
                    chosen = Some(normalized);
                }
            } else {
                texts.push(trimmed.to_string());
            }
        }
        if chosen.is_none() && !texts.is_empty() {
            fallback_raw = Some(texts.join("\n").into_bytes());
        }
        chosen
    });
    let effective_raw = fallback_raw.as_deref().unwrap_or(raw);
    match proto {
        ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses => {
            openai_chat::decode_error(status, parsed.as_ref(), effective_raw)
        }
        ProtocolKind::Anthropic => anthropic::decode_error(status, parsed.as_ref(), effective_raw),
        ProtocolKind::Gemini => gemini::decode_error(status, parsed.as_ref(), effective_raw),
    }
}

/// 协议无关非 2xx 错误编码入口。
pub fn encode_error(proto: ProtocolKind, err: &CanonicalError) -> Value {
    match proto {
        ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses => openai_chat::encode_error(err),
        ProtocolKind::Anthropic => anthropic::encode_error(err),
        ProtocolKind::Gemini => gemini::encode_error(err),
    }
}

/// 流式解码器封装。
pub enum StreamDecoder {
    OpenAiChat(openai_chat::StreamDecoder),
    OpenAiResponses(openai_responses::StreamDecoder),
    Anthropic(anthropic::StreamDecoder),
    Gemini(gemini::StreamDecoder),
}

impl StreamDecoder {
    pub fn new(proto: ProtocolKind) -> Self {
        match proto {
            ProtocolKind::OpenAiChat => Self::OpenAiChat(openai_chat::StreamDecoder::default()),
            ProtocolKind::OpenAiResponses => {
                Self::OpenAiResponses(openai_responses::StreamDecoder::default())
            }
            ProtocolKind::Anthropic => Self::Anthropic(anthropic::StreamDecoder::default()),
            ProtocolKind::Gemini => Self::Gemini(gemini::StreamDecoder::default()),
        }
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
        match self {
            Self::OpenAiChat(d) => d.decode_frame(frame),
            Self::OpenAiResponses(d) => d.decode_frame(frame),
            Self::Anthropic(d) => d.decode_frame(frame),
            Self::Gemini(d) => d.decode_frame(frame),
        }
    }

    pub fn finish(&mut self) -> Vec<CanonicalStreamEvent> {
        match self {
            Self::OpenAiChat(d) => d.finish(),
            Self::OpenAiResponses(d) => d.finish(),
            Self::Anthropic(d) => d.finish(),
            Self::Gemini(d) => d.finish(),
        }
    }
}

/// 流式编码器封装。
pub enum StreamEncoder {
    OpenAiChat(openai_chat::StreamEncoder),
    OpenAiResponses(openai_responses::StreamEncoder),
    Anthropic(anthropic::StreamEncoder),
    Gemini(gemini::StreamEncoder),
}

impl StreamEncoder {
    pub fn new(proto: ProtocolKind, meta: RequestMeta) -> Self {
        match proto {
            ProtocolKind::OpenAiChat => Self::OpenAiChat(openai_chat::StreamEncoder::new(meta)),
            ProtocolKind::OpenAiResponses => {
                Self::OpenAiResponses(openai_responses::StreamEncoder::new(meta))
            }
            ProtocolKind::Anthropic => Self::Anthropic(anthropic::StreamEncoder::new(meta)),
            ProtocolKind::Gemini => Self::Gemini(gemini::StreamEncoder::new(meta)),
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        match self {
            Self::OpenAiChat(e) => e.encode_event(ev),
            Self::OpenAiResponses(e) => e.encode_event(ev),
            Self::Anthropic(e) => e.encode_event(ev),
            Self::Gemini(e) => e.encode_event(ev),
        }
    }

    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        match self {
            Self::OpenAiChat(e) => e.finish(),
            Self::OpenAiResponses(e) => e.finish(),
            Self::Anthropic(e) => e.finish(),
            Self::Gemini(e) => e.finish(),
        }
    }

    pub(crate) fn snapshot(&self, proto: ProtocolKind) -> Value {
        let state = match self {
            Self::OpenAiChat(e) => e.snapshot(),
            Self::OpenAiResponses(e) => e.snapshot(),
            Self::Anthropic(e) => e.snapshot(),
            Self::Gemini(e) => e.snapshot(),
        };
        serde_json::json!({ "proto": proto.as_str(), "inner": state })
    }

    pub(crate) fn from_snapshot(v: &Value) -> Option<(ProtocolKind, Self)> {
        let proto = ProtocolKind::parse(v.get("proto")?.as_str()?).ok()?;
        let inner = v.get("inner")?;
        let enc = match proto {
            ProtocolKind::OpenAiChat => {
                Self::OpenAiChat(openai_chat::StreamEncoder::from_snapshot(inner)?)
            }
            ProtocolKind::OpenAiResponses => {
                Self::OpenAiResponses(openai_responses::StreamEncoder::from_snapshot(inner)?)
            }
            ProtocolKind::Anthropic => {
                Self::Anthropic(anthropic::StreamEncoder::from_snapshot(inner)?)
            }
            ProtocolKind::Gemini => Self::Gemini(gemini::StreamEncoder::from_snapshot(inner)?),
        };
        Some((proto, enc))
    }
}
