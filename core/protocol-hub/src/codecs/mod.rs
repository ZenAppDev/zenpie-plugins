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

/// 增量 SSE 帧切分器（兼容 `\n\n` 与 `\r\n\r\n`）。
#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
}

impl SseParser {
    /// 推入一段字节并吐出全部完整事件帧。
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some((pos, sep_len)) = find_frame_sep(&self.buf) {
            let raw: Vec<u8> = self.buf.drain(..pos + sep_len).collect();
            let block = &raw[..pos];
            if let Some(frame) = parse_frame(block) {
                out.push(frame);
            }
        }
        out
    }

    /// 流结束时刷出尾部未以空行结尾的残留帧。
    pub fn finish(&mut self) -> Vec<SseFrame> {
        if self.buf.is_empty() {
            return Vec::new();
        }
        let raw = std::mem::take(&mut self.buf);
        parse_frame(&raw).into_iter().collect()
    }
}

fn find_frame_sep(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < buf.len()
            && buf[i] == b'\r'
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

fn parse_frame(block: &[u8]) -> Option<SseFrame> {
    let text = String::from_utf8_lossy(block);
    let mut event: Option<String> = None;
    let mut data_lines: Vec<String> = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            let trimmed = rest.strip_prefix(' ').unwrap_or(rest);
            data_lines.push(trimmed.to_string());
        }
    }
    if event.is_none() && data_lines.is_empty() {
        return None;
    }
    Some(SseFrame {
        event,
        data: data_lines.join("\n"),
    })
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

/// 协议无关非 2xx 错误解码入口。
pub fn decode_error(proto: ProtocolKind, status: u16, raw: &[u8]) -> CanonicalError {
    let parsed = serde_json::from_slice::<Value>(raw).ok();
    match proto {
        ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses => {
            openai_chat::decode_error(status, parsed.as_ref(), raw)
        }
        ProtocolKind::Anthropic => anthropic::decode_error(status, parsed.as_ref(), raw),
        ProtocolKind::Gemini => gemini::decode_error(status, parsed.as_ref(), raw),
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
}
