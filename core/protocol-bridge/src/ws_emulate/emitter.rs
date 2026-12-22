//! 模拟联网搜索的多协议流式 SSE 包装器与终态响应构建器（直接复用 `codecs::{StreamEncoder, encode_response}`）。

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::codecs::{self, StreamEncoder};
use crate::ir::{
    CanonicalError, CanonicalPart, CanonicalResponse, CanonicalStreamEvent, CanonicalUsage,
    FinishReason, LossyMode, ProtocolKind, RequestMeta, ResponsesToolShape, SealedThinking,
    WarningSink, decode_responses_tools_map, encode_responses_tools_map,
};
use crate::web_search::CanonicalSearchHit;

/// 单轮内部工具调用记录（替身搜索或穿透给客户端的函数调用）。
#[derive(Debug, Clone, Default)]
pub struct RoundToolCall {
    pub id: String,
    pub name: String,
    pub args_raw: String,
    pub thought_signature: Option<String>,
}

impl RoundToolCall {
    #[inline(never)]
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("name".into(), json!(self.name));
        obj.insert("args_raw".into(), json!(self.args_raw));
        if let Some(sig) = &self.thought_signature {
            obj.insert("thought_signature".into(), json!(sig));
        }
        Value::Object(obj)
    }

    #[inline(never)]
    pub fn from_json(v: &Value) -> Self {
        Self {
            id: v
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            name: v
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            args_raw: v
                .get("args_raw")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            thought_signature: v
                .get("thought_signature")
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }
}

/// 累计 Token 与搜索调用计数。
#[derive(Debug, Clone, Default)]
pub struct RoundUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub web_search_requests: u32,
}

impl RoundUsage {
    pub fn to_json(&self) -> Value {
        json!({
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "cache_read_tokens": self.cache_read_tokens,
            "cache_write_tokens": self.cache_write_tokens,
            "reasoning_tokens": self.reasoning_tokens,
            "web_search_requests": self.web_search_requests,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        Self {
            input_tokens: v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
            cache_read_tokens: v
                .get("cache_read_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_write_tokens: v
                .get("cache_write_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            reasoning_tokens: v
                .get("reasoning_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            web_search_requests: v
                .get("web_search_requests")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
        }
    }

    fn to_canonical(&self) -> CanonicalUsage {
        CanonicalUsage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            total_tokens: None,
            cached_tokens: (self.cache_read_tokens > 0).then_some(self.cache_read_tokens),
            cache_write_tokens: (self.cache_write_tokens > 0).then_some(self.cache_write_tokens),
            reasoning_tokens: (self.reasoning_tokens > 0).then_some(self.reasoning_tokens),
            web_search_requests: (self.web_search_requests > 0)
                .then_some(self.web_search_requests as u64),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RoundParsed {
    pub thinking: String,
    pub thinking_signature: Option<String>,
    pub responses_reasoning_items: Vec<Value>,
    pub redacted_thinking: Vec<Value>,
    pub text: String,
    pub standin_calls: Vec<RoundToolCall>,
    pub client_calls: Vec<RoundToolCall>,
    pub finish_reason: String,
    pub usage: RoundUsage,
    pub error: Option<(String, String)>,
}

impl RoundParsed {
    #[inline(never)]
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("thinking".into(), json!(self.thinking));
        if let Some(sig) = &self.thinking_signature {
            obj.insert("thinking_signature".into(), json!(sig));
        }
        if !self.responses_reasoning_items.is_empty() {
            obj.insert(
                "responses_reasoning_items".into(),
                Value::Array(self.responses_reasoning_items.clone()),
            );
        }
        if !self.redacted_thinking.is_empty() {
            obj.insert(
                "redacted_thinking".into(),
                Value::Array(self.redacted_thinking.clone()),
            );
        }
        obj.insert("text".into(), json!(self.text));
        obj.insert(
            "standin_calls".into(),
            Value::Array(
                self.standin_calls
                    .iter()
                    .map(RoundToolCall::to_json)
                    .collect(),
            ),
        );
        obj.insert(
            "client_calls".into(),
            Value::Array(
                self.client_calls
                    .iter()
                    .map(RoundToolCall::to_json)
                    .collect(),
            ),
        );
        obj.insert("finish_reason".into(), json!(self.finish_reason));
        obj.insert("usage".into(), self.usage.to_json());
        if let Some((ty, msg)) = &self.error {
            obj.insert("error".into(), json!({"type": ty, "message": msg}));
        }
        Value::Object(obj)
    }

    #[inline(never)]
    pub fn from_json(v: &Value) -> Self {
        let parse_calls = |key: &str| -> Vec<RoundToolCall> {
            v.get(key)
                .and_then(Value::as_array)
                .map(|arr| arr.iter().map(RoundToolCall::from_json).collect())
                .unwrap_or_default()
        };
        let error = v.get("error").and_then(Value::as_object).map(|m| {
            (
                m.get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("api_error")
                    .to_string(),
                m.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("upstream error")
                    .to_string(),
            )
        });
        Self {
            thinking: v
                .get("thinking")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            thinking_signature: v
                .get("thinking_signature")
                .and_then(Value::as_str)
                .map(str::to_string),
            responses_reasoning_items: v
                .get("responses_reasoning_items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            redacted_thinking: v
                .get("redacted_thinking")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            text: v
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            standin_calls: parse_calls("standin_calls"),
            client_calls: parse_calls("client_calls"),
            finish_reason: v
                .get("finish_reason")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            usage: v
                .get("usage")
                .map(RoundUsage::from_json)
                .unwrap_or_default(),
            error,
        }
    }
}

fn push_encoded_frames(frames: Vec<Vec<u8>>, out: &mut Vec<String>) {
    for f in frames {
        if let Ok(s) = String::from_utf8(f) {
            out.push(s);
        }
    }
}

fn parse_round_finish_reason(has_client_tools: bool, finish_reason: &str) -> FinishReason {
    if has_client_tools {
        return FinishReason::ToolCalls;
    }
    match finish_reason.trim().to_ascii_lowercase().as_str() {
        "max_tokens" | "length" => FinishReason::Length,
        "content_filter" | "content-filter" | "refusal" => FinishReason::ContentFilter,
        "tool_calls" | "tool_use" => FinishReason::ToolCalls,
        _ => FinishReason::Stop,
    }
}

pub struct EmulatedClientEmitter {
    pub protocol: ProtocolKind,
    pub model: String,
    pub response_id: String,
    responses_tools: BTreeMap<String, ResponsesToolShape>,
    encoder: StreamEncoder,
    next_tool_idx: usize,
    all_thinking: String,
    all_redacted_thinking: Vec<Value>,
    all_text: String,
    emitted_searches: Vec<(String, String, Vec<CanonicalSearchHit>, Option<String>)>,
    emitted_client_calls: Vec<RoundToolCall>,
    error: Option<(String, String)>,
    need_paragraph_sep: bool,
    has_emitted_text: bool,
}

impl EmulatedClientEmitter {
    #[inline(never)]
    pub fn new(protocol: ProtocolKind, model: String, request_id: &str) -> Self {
        Self::new_with_tools(protocol, model, request_id, BTreeMap::new())
    }

    #[inline(never)]
    pub fn new_with_tools(
        protocol: ProtocolKind,
        model: String,
        request_id: &str,
        responses_tools: BTreeMap<String, ResponsesToolShape>,
    ) -> Self {
        let clean_id: String = request_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(32)
            .collect();
        let response_id = if clean_id.is_empty() {
            "zp_zenpie".to_string()
        } else {
            format!("zp_{clean_id}")
        };
        let meta = RequestMeta {
            inbound_model: model.clone(),
            target_model: model.clone(),
            stream: true,
            response_id: response_id.clone(),
            responses_tools: responses_tools.clone(),
            ..RequestMeta::default()
        };
        Self {
            protocol,
            model,
            response_id,
            responses_tools,
            encoder: StreamEncoder::new(protocol, meta),
            next_tool_idx: 0,
            all_thinking: String::new(),
            all_redacted_thinking: Vec::new(),
            all_text: String::new(),
            emitted_searches: Vec::new(),
            emitted_client_calls: Vec::new(),
            error: None,
            need_paragraph_sep: false,
            has_emitted_text: false,
        }
    }

    #[inline(never)]
    pub fn to_json(&self) -> Value {
        let searches: Vec<Value> = self
            .emitted_searches
            .iter()
            .map(|(id, q, hits, err)| {
                json!({
                    "id": id,
                    "query": q,
                    "hits": hits.iter().map(CanonicalSearchHit::to_json).collect::<Vec<_>>(),
                    "error_code": err,
                })
            })
            .collect();
        let mut out = json!({
            "encoder": self.encoder.snapshot(self.protocol),
            "model": self.model,
            "response_id": self.response_id,
            "next_tool_idx": self.next_tool_idx,
            "all_thinking": self.all_thinking,
            "all_text": self.all_text,
            "emitted_searches": searches,
            "emitted_client_calls": self.emitted_client_calls.iter().map(RoundToolCall::to_json).collect::<Vec<_>>(),
            "need_paragraph_sep": self.need_paragraph_sep,
            "has_emitted_text": self.has_emitted_text,
        });
        if !self.responses_tools.is_empty() {
            out["responses_tools"] = encode_responses_tools_map(&self.responses_tools);
        }
        if !self.all_redacted_thinking.is_empty() {
            out["all_redacted_thinking"] = Value::Array(self.all_redacted_thinking.clone());
        }
        if let Some((ty, msg)) = &self.error {
            out["error"] = json!({"type": ty, "message": msg});
        }
        out
    }

    #[inline(never)]
    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let (protocol, encoder) = StreamEncoder::from_snapshot(obj.get("encoder")?)?;
        let emitted_searches = obj
            .get("emitted_searches")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|item| {
                        let hits = item
                            .get("hits")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().map(CanonicalSearchHit::from_json).collect())
                            .unwrap_or_default();
                        (
                            item.get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            item.get("query")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            hits,
                            item.get("error_code")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let error = obj.get("error").and_then(Value::as_object).map(|m| {
            (
                m.get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("api_error")
                    .to_string(),
                m.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("upstream error")
                    .to_string(),
            )
        });
        Some(Self {
            protocol,
            model: obj
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            response_id: obj
                .get("response_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            responses_tools: decode_responses_tools_map(obj.get("responses_tools")),
            encoder,
            next_tool_idx: obj
                .get("next_tool_idx")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            all_thinking: obj
                .get("all_thinking")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            all_redacted_thinking: obj
                .get("all_redacted_thinking")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            all_text: obj
                .get("all_text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            emitted_searches,
            emitted_client_calls: obj
                .get("emitted_client_calls")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(RoundToolCall::from_json).collect())
                .unwrap_or_default(),
            error,
            need_paragraph_sep: obj
                .get("need_paragraph_sep")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            has_emitted_text: obj
                .get("has_emitted_text")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    #[inline(never)]
    pub fn push_redacted_thinking(&mut self, raw: Value, out: &mut Vec<String>) {
        self.all_redacted_thinking.push(raw.clone());
        push_encoded_frames(
            self.encoder
                .encode_event(CanonicalStreamEvent::RedactedThinking {
                    protocol: ProtocolKind::Anthropic,
                    raw,
                }),
            out,
        );
    }

    #[inline(never)]
    pub fn push_error(&mut self, error_type: &str, message: &str, out: &mut Vec<String>) {
        self.error = Some((error_type.to_string(), message.to_string()));
        push_encoded_frames(
            self.encoder.encode_event(CanonicalStreamEvent::Error {
                error_type: error_type.to_string(),
                message: message.to_string(),
            }),
            out,
        );
    }

    #[inline(never)]
    pub fn push_thinking(&mut self, delta: &str, out: &mut Vec<String>) {
        if delta.is_empty() {
            return;
        }
        self.all_thinking.push_str(delta);
        push_encoded_frames(
            self.encoder
                .encode_event(CanonicalStreamEvent::ThinkingDelta(delta.to_string())),
            out,
        );
    }

    #[inline(never)]
    pub fn push_text(&mut self, delta: &str, out: &mut Vec<String>) {
        if delta.is_empty() {
            return;
        }
        if self.need_paragraph_sep {
            self.need_paragraph_sep = false;
            if self.has_emitted_text && !delta.starts_with("\n\n") {
                self.all_text.push_str("\n\n");
                push_encoded_frames(
                    self.encoder
                        .encode_event(CanonicalStreamEvent::TextDelta("\n\n".into())),
                    out,
                );
            }
        }
        self.has_emitted_text = true;
        self.all_text.push_str(delta);
        push_encoded_frames(
            self.encoder
                .encode_event(CanonicalStreamEvent::TextDelta(delta.to_string())),
            out,
        );
    }

    #[inline(never)]
    pub fn push_web_search(
        &mut self,
        id: String,
        query: String,
        hits: Vec<CanonicalSearchHit>,
        error_code: Option<String>,
        out: &mut Vec<String>,
    ) {
        self.need_paragraph_sep = true;
        self.emitted_searches
            .push((id.clone(), query.clone(), hits.clone(), error_code.clone()));
        push_encoded_frames(
            self.encoder.encode_event(CanonicalStreamEvent::WebSearch {
                id,
                query,
                hits,
                error_code,
            }),
            out,
        );
    }

    #[inline(never)]
    pub fn push_client_tool_calls(&mut self, calls: &[RoundToolCall], out: &mut Vec<String>) {
        if calls.is_empty() {
            return;
        }
        self.emitted_client_calls.extend(calls.iter().cloned());
        for tc in calls {
            let idx = self.next_tool_idx;
            self.next_tool_idx += 1;
            let args = if tc.args_raw.trim().is_empty() {
                "{}".to_string()
            } else {
                tc.args_raw.clone()
            };
            push_encoded_frames(
                self.encoder
                    .encode_event(CanonicalStreamEvent::ToolCallStart {
                        index: idx,
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        thought_signature: tc.thought_signature.clone(),
                    }),
                out,
            );
            push_encoded_frames(
                self.encoder
                    .encode_event(CanonicalStreamEvent::ToolCallArgsDelta {
                        index: idx,
                        arguments_delta: args,
                    }),
                out,
            );
            push_encoded_frames(
                self.encoder
                    .encode_event(CanonicalStreamEvent::ToolCallEnd { index: idx }),
                out,
            );
        }
    }

    #[inline(never)]
    pub fn finish_sse(
        &mut self,
        has_client_tools: bool,
        finish_reason: &str,
        usage: &RoundUsage,
        out: &mut Vec<String>,
    ) {
        if self.error.is_some() {
            return;
        }
        let reason = parse_round_finish_reason(has_client_tools, finish_reason);
        push_encoded_frames(
            self.encoder.encode_event(CanonicalStreamEvent::Finish {
                reason,
                usage: Some(usage.to_canonical()),
            }),
            out,
        );
        push_encoded_frames(self.encoder.finish(), out);
    }

    #[inline(never)]
    pub fn build_json_response(
        &mut self,
        has_client_tools: bool,
        finish_reason: &str,
        usage: &RoundUsage,
    ) -> Value {
        if let Some((code, message)) = &self.error {
            return codecs::encode_error(
                self.protocol,
                &CanonicalError {
                    status: 502,
                    code: code.clone(),
                    message: message.clone(),
                },
            );
        }
        let mut parts = Vec::new();
        if !self.all_thinking.is_empty() {
            parts.push(CanonicalPart::Thinking {
                text: self.all_thinking.clone(),
                signature: None,
                signature_protocol: Some(self.protocol),
                sealed: None,
            });
        }
        for raw in &self.all_redacted_thinking {
            parts.push(CanonicalPart::Thinking {
                text: String::new(),
                signature: None,
                signature_protocol: Some(ProtocolKind::Anthropic),
                sealed: Some(SealedThinking {
                    protocol: ProtocolKind::Anthropic,
                    raw: raw.clone(),
                }),
            });
        }
        let mut all_hits: Vec<CanonicalSearchHit> = Vec::new();
        for (id, query, hits, error_code) in &self.emitted_searches {
            all_hits.extend(hits.iter().cloned());
            parts.push(CanonicalPart::WebSearch {
                id: id.clone(),
                query: query.clone(),
                hits: hits.clone(),
                error_code: error_code.clone(),
            });
        }
        if !self.all_text.is_empty() {
            parts.push(CanonicalPart::Text(self.all_text.clone()));
            for cit in crate::web_search::match_text_citations(&self.all_text, &all_hits) {
                parts.push(CanonicalPart::Citation(cit));
            }
        }
        for tc in &self.emitted_client_calls {
            let args: Value = serde_json::from_str(&tc.args_raw)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| Value::Object(Map::new()));
            parts.push(CanonicalPart::ToolCall {
                id: tc.id.clone(),
                name: tc.name.clone(),
                arguments: args,
                thought_signature: tc.thought_signature.clone(),
            });
        }
        let fr = parse_round_finish_reason(has_client_tools, finish_reason);
        let resp = CanonicalResponse {
            id: self.response_id.clone(),
            model: self.model.clone(),
            parts,
            finish_reason: fr,
            usage: usage.to_canonical(),
        };
        let meta = RequestMeta {
            inbound_model: self.model.clone(),
            target_model: self.model.clone(),
            stream: false,
            response_id: self.response_id.clone(),
            responses_tools: self.responses_tools.clone(),
            ..RequestMeta::default()
        };
        let mut warnings = WarningSink::new(LossyMode::BestEffort);
        codecs::encode_response(self.protocol, &resp, &meta, &mut warnings)
    }
}
