use super::response::{
    parse_anthropic_citation, parse_stop_reason, parse_usage, parse_web_search_result_content,
};
use super::thinking_cache::record_tool_turn_thinking;
use crate::codecs::SseFrame;
use crate::ir::{
    CanonicalPart, CanonicalStreamEvent, CanonicalUsage, FinishReason, ProtocolKind,
    SealedThinking, arguments_to_string, decode_safe_anthropic_id, get_non_empty_str_val,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_STREAM_CACHED_THINKING_BYTES: usize = 32 * 1024;

/// Anthropic Messages 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    finished: bool,
    had_tool: bool,
    usage: CanonicalUsage,
    block_to_tool_index: BTreeMap<usize, usize>,
    block_had_full_input: BTreeSet<usize>,
    block_sent_args: BTreeSet<usize>,
    server_blocks: BTreeSet<usize>,
    /// 正在流式接收 query JSON 的 `server_tool_use`（`web_search` / `deepseek_web_search`）块。
    server_search_blocks: BTreeMap<usize, (String, String)>,
    /// 已闭合 `server_tool_use` 的 `id -> query` 映射，等待紧随其后的 `web_search_tool_result`。
    search_queries: BTreeMap<String, String>,
    /// 正在流式接收的思考块 `block_idx -> (thinking_text, signature, overflowed)`。
    active_thinking: BTreeMap<usize, (String, String, bool)>,
    /// 已完成的思考块（若本回合含 `tool_use`，在结束时写入有界缓存）。
    completed_thinking: Vec<CanonicalPart>,
    /// 本回合出现的 `tool_use` ID 列表。
    tool_call_ids: Vec<String>,
    next_tool_index: usize,
    stop_reason: FinishReason,
}

impl StreamDecoder {
    fn finalize_thinking_cache(&mut self) {
        let open_thinking = std::mem::take(&mut self.active_thinking);
        for (_, (text, sig, overflowed)) in open_thinking {
            if !overflowed && (!text.is_empty() || !sig.is_empty()) {
                let signature = (!sig.is_empty()).then_some(sig);
                self.completed_thinking.push(CanonicalPart::Thinking {
                    text,
                    signature_protocol: signature.as_ref().map(|_| ProtocolKind::Anthropic),
                    signature,
                    sealed: None,
                });
            }
        }
        if !self.tool_call_ids.is_empty() && !self.completed_thinking.is_empty() {
            record_tool_turn_thinking(&self.tool_call_ids, &self.completed_thinking);
        }
        self.completed_thinking.clear();
        self.tool_call_ids.clear();
    }
    fn close_open_tools(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        let open: Vec<(usize, usize)> = self
            .block_to_tool_index
            .iter()
            .map(|(&b, &t)| (b, t))
            .collect();
        self.block_to_tool_index.clear();
        for (block_idx, tool_idx) in open {
            if !self.block_sent_args.remove(&block_idx) {
                events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                    index: tool_idx,
                    arguments_delta: "{}".into(),
                });
            }
            self.block_had_full_input.remove(&block_idx);
            events.push(CanonicalStreamEvent::ToolCallEnd { index: tool_idx });
        }
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        let data = frame.data.trim();
        if data.is_empty() {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        let ev_type = frame
            .event
            .as_deref()
            .filter(|e| !e.is_empty() && *e != "message")
            .or_else(|| v.get("type").and_then(Value::as_str))
            .unwrap_or("");
        let mut events = Vec::new();
        match ev_type {
            "message_start" => {
                let m = v.get("message").unwrap_or(&Value::Null);
                let u = parse_usage(m.get("usage"));
                self.usage.merge_from(u);
                events.push(CanonicalStreamEvent::Start {
                    id: get_non_empty_str_val(m, &["id"]).map(str::to_string),
                    model: get_non_empty_str_val(m, &["model"]).map(str::to_string),
                });
                if !u.is_empty() {
                    events.push(CanonicalStreamEvent::Usage(u));
                }
            }
            "content_block_start" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let block = v.get("content_block").unwrap_or(&Value::Null);
                let bty = block.get("type").and_then(Value::as_str).unwrap_or("");
                match bty {
                    "text" => {
                        if let Some(t) = block.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    "thinking" => {
                        let init_t = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let init_s = block
                            .get("signature")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let overflowed = init_t.len().saturating_add(init_s.len())
                            > MAX_STREAM_CACHED_THINKING_BYTES;
                        if !init_t.is_empty() {
                            events.push(CanonicalStreamEvent::ThinkingDelta(init_t.clone()));
                        }
                        if !init_s.is_empty() {
                            events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                protocol: ProtocolKind::Anthropic,
                                signature: init_s.clone(),
                            });
                        }
                        if overflowed {
                            self.active_thinking
                                .insert(block_idx, (String::new(), String::new(), true));
                        } else {
                            self.active_thinking
                                .insert(block_idx, (init_t, init_s, false));
                        }
                    }
                    "redacted_thinking" => {
                        if block.to_string().len() <= MAX_STREAM_CACHED_THINKING_BYTES {
                            self.completed_thinking.push(CanonicalPart::Thinking {
                                text: String::new(),
                                signature: None,
                                signature_protocol: Some(ProtocolKind::Anthropic),
                                sealed: Some(SealedThinking {
                                    protocol: ProtocolKind::Anthropic,
                                    raw: block.clone(),
                                }),
                            });
                        }
                        events.push(CanonicalStreamEvent::RedactedThinking {
                            protocol: ProtocolKind::Anthropic,
                            raw: block.clone(),
                        });
                    }
                    "tool_use" => {
                        self.had_tool = true;
                        let tool_idx = self.next_tool_index;
                        self.next_tool_index += 1;
                        self.block_to_tool_index.insert(block_idx, tool_idx);
                        let raw_id = block.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
                        let id = decode_safe_anthropic_id(raw_id);
                        self.tool_call_ids.push(raw_id.to_string());
                        if id != raw_id {
                            self.tool_call_ids.push(id.clone());
                        }
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: tool_idx,
                            id,
                            name,
                            thought_signature: None,
                        });
                        if let Some(inp) = block.get("input").and_then(Value::as_object)
                            && !inp.is_empty()
                        {
                            self.block_had_full_input.insert(block_idx);
                            self.block_sent_args.insert(block_idx);
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: tool_idx,
                                arguments_delta: arguments_to_string(&Value::Object(inp.clone())),
                            });
                        }
                    }
                    "server_tool_use" => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                        if matches!(name, "web_search" | "deepseek_web_search") {
                            let id = block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("srvtoolu_0")
                                .to_string();
                            let initial_json = block
                                .get("input")
                                .filter(|v| v.as_object().is_some_and(|m| !m.is_empty()))
                                .map(Value::to_string)
                                .unwrap_or_default();
                            self.server_search_blocks
                                .insert(block_idx, (id, initial_json));
                        } else {
                            self.server_blocks.insert(block_idx);
                        }
                    }
                    "web_search_tool_result" => {
                        let tid = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .unwrap_or("srvtoolu_0")
                            .to_string();
                        let query = self.search_queries.remove(&tid).unwrap_or_default();
                        let (hits, error_code) =
                            parse_web_search_result_content(block.get("content"));
                        events.push(CanonicalStreamEvent::WebSearch {
                            id: tid,
                            query,
                            hits,
                            error_code,
                        });
                        self.server_blocks.insert(block_idx);
                    }
                    other => {
                        // 其余服务端内置块（mcp_tool_use / code_execution_tool_use 等）统一隔离
                        if other.ends_with("_tool_use") || other.ends_with("_tool_result") {
                            self.server_blocks.insert(block_idx);
                        }
                    }
                }
            }
            "content_block_delta" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if self.server_blocks.contains(&block_idx) {
                    return events;
                }
                let delta = v.get("delta").unwrap_or(&Value::Null);
                let dty = delta.get("type").and_then(Value::as_str).unwrap_or("");
                if let Some((_, buf)) = self.server_search_blocks.get_mut(&block_idx) {
                    if dty == "input_json_delta"
                        && let Some(pj) = delta.get("partial_json").and_then(Value::as_str)
                    {
                        buf.push_str(pj);
                    }
                    return events;
                }
                match dty {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    "citations_delta" => {
                        if let Some(cit) = delta.get("citation").and_then(parse_anthropic_citation)
                        {
                            events.push(CanonicalStreamEvent::Citation(cit));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            if let Some((t_buf, s_buf, overflowed)) =
                                self.active_thinking.get_mut(&block_idx)
                                && !*overflowed
                            {
                                if t_buf.len() + s_buf.len() + t.len()
                                    <= MAX_STREAM_CACHED_THINKING_BYTES
                                {
                                    t_buf.push_str(t);
                                } else {
                                    t_buf.clear();
                                    s_buf.clear();
                                    *overflowed = true;
                                }
                            }
                            events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = delta.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            if let Some((t_buf, s_buf, overflowed)) =
                                self.active_thinking.get_mut(&block_idx)
                                && !*overflowed
                            {
                                if t_buf.len() + s_buf.len() + sig.len()
                                    <= MAX_STREAM_CACHED_THINKING_BYTES
                                {
                                    s_buf.push_str(sig);
                                } else {
                                    t_buf.clear();
                                    s_buf.clear();
                                    *overflowed = true;
                                }
                            }
                            events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                protocol: ProtocolKind::Anthropic,
                                signature: sig.to_string(),
                            });
                        }
                    }
                    "input_json_delta" => {
                        // 仅当 block_idx 已注册为真实 tool_use 才发射，彻底防止未识别服务端工具污染 tool 0
                        if !self.block_had_full_input.contains(&block_idx)
                            && let Some(&tool_idx) = self.block_to_tool_index.get(&block_idx)
                            && let Some(pj) = delta.get("partial_json").and_then(Value::as_str)
                            && !pj.is_empty()
                        {
                            self.block_sent_args.insert(block_idx);
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: tool_idx,
                                arguments_delta: pj.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some((text, sig, overflowed)) = self.active_thinking.remove(&block_idx)
                    && !overflowed
                    && (!text.is_empty() || !sig.is_empty())
                {
                    let signature = (!sig.is_empty()).then_some(sig);
                    self.completed_thinking.push(CanonicalPart::Thinking {
                        text,
                        signature_protocol: signature.as_ref().map(|_| ProtocolKind::Anthropic),
                        signature,
                        sealed: None,
                    });
                }
                if let Some((id, raw_json)) = self.server_search_blocks.remove(&block_idx) {
                    let query = serde_json::from_str::<Value>(&raw_json)
                        .ok()
                        .and_then(|v| v.get("query").and_then(Value::as_str).map(str::to_string))
                        .unwrap_or_default();
                    self.search_queries.insert(id, query);
                    return events;
                }
                self.server_blocks.remove(&block_idx);
                self.block_had_full_input.remove(&block_idx);
                let had_args = self.block_sent_args.remove(&block_idx);
                if let Some(tool_idx) = self.block_to_tool_index.remove(&block_idx) {
                    if !had_args {
                        // 无参 tool_use 块补发 "{}"，避免下游 OpenAI Chat 等协议拼接出非法空 arguments
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: tool_idx,
                            arguments_delta: "{}".into(),
                        });
                    }
                    events.push(CanonicalStreamEvent::ToolCallEnd { index: tool_idx });
                }
            }
            "message_delta" => {
                if let Some(sr) = v
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = parse_stop_reason(Some(sr));
                }
                let u = parse_usage(v.get("usage"));
                self.usage.merge_from(u);
                if !u.is_empty() {
                    events.push(CanonicalStreamEvent::Usage(self.usage));
                }
            }
            "message_stop" => {
                self.finished = true;
                self.finalize_thinking_cache();
                self.close_open_tools(&mut events);
                let reason = if self.had_tool && self.stop_reason == FinishReason::Stop {
                    FinishReason::ToolCalls
                } else {
                    self.stop_reason
                };
                events.push(CanonicalStreamEvent::Finish {
                    reason,
                    usage: (!self.usage.is_empty()).then_some(self.usage),
                });
            }
            "error" => {
                let err = v.get("error").unwrap_or(&Value::Null);
                self.finished = true;
                events.push(CanonicalStreamEvent::Error {
                    error_type: get_non_empty_str_val(err, &["type", "code"])
                        .unwrap_or("api_error")
                        .to_string(),
                    message: get_non_empty_str_val(err, &["message"])
                        .or_else(|| err.as_str())
                        .unwrap_or("upstream error")
                        .to_string(),
                });
            }
            _ => {
                if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                    self.finished = true;
                    events.push(CanonicalStreamEvent::Error {
                        error_type: get_non_empty_str_val(err, &["type", "status", "code"])
                            .unwrap_or("api_error")
                            .to_string(),
                        message: get_non_empty_str_val(err, &["message"])
                            .or_else(|| err.as_str())
                            .unwrap_or("upstream error")
                            .to_string(),
                    });
                }
            }
        }
        events
    }

    pub fn finish(&mut self) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        self.finalize_thinking_cache();
        let mut events = Vec::new();
        self.close_open_tools(&mut events);
        let reason = if self.had_tool && self.stop_reason == FinishReason::Stop {
            FinishReason::ToolCalls
        } else {
            self.stop_reason
        };
        events.push(CanonicalStreamEvent::Finish {
            reason,
            usage: (!self.usage.is_empty()).then_some(self.usage),
        });
        events
    }
}
