use super::response::{
    encode_anthropic_citation, encode_stop_reason, encode_usage, encode_web_search_result_content,
};
use crate::codecs::format_sse;
use crate::ir::{
    CanonicalCitation, CanonicalStreamEvent, CanonicalUsage, FinishReason, LineCiter, ProtocolKind,
    RequestMeta, encode_safe_anthropic_id, ensure_id_prefix, wrap_foreign_signature,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveBlock {
    Text(usize),
    Thinking(usize),
    Tool {
        block_idx: usize,
        tool_idx: usize,
        sent_args: bool,
    },
}

struct QueuedTool {
    id: String,
    name: String,
    args: String,
    ended: bool,
}

pub struct StreamEncoder {
    id: String,
    model: String,
    started: bool,
    finished: bool,
    had_tool: bool,
    next_block_idx: usize,
    active_block: Option<ActiveBlock>,
    queued_tools: BTreeMap<usize, QueuedTool>,
    citer: LineCiter,
    pending_citations: Vec<CanonicalCitation>,
    last_gemini_sig: Option<String>,
    search_count: u64,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: ensure_id_prefix(&meta.response_id, "msg_", "msg_zenpie"),
            model: meta.inbound_model,
            started: false,
            finished: false,
            had_tool: false,
            next_block_idx: 0,
            active_block: None,
            queued_tools: BTreeMap::new(),
            citer: LineCiter::default(),
            pending_citations: Vec::new(),
            last_gemini_sig: None,
            search_count: 0,
            usage: CanonicalUsage::default(),
        }
    }

    fn emit_text_chunk_with_citations(
        &mut self,
        chunk: String,
        cits: Vec<CanonicalCitation>,
        out: &mut Vec<Vec<u8>>,
    ) {
        if chunk.is_empty() {
            return;
        }
        self.ensure_started(out);
        if !chunk.trim().is_empty() {
            let mut all_cits = std::mem::take(&mut self.pending_citations);
            all_cits.extend(cits);
            if !all_cits.is_empty() {
                self.close_active_block(out);
                self.flush_queued_tools(out);
                let i = self.next_block_idx;
                self.next_block_idx += 1;
                let start = json!({
                    "type": "content_block_start",
                    "index": i,
                    "content_block": {"type": "text", "text": ""},
                });
                out.push(format_sse(Some("content_block_start"), &start.to_string()));
                for cit in &all_cits {
                    let cdelta = json!({
                        "type": "content_block_delta",
                        "index": i,
                        "delta": {
                            "type": "citations_delta",
                            "citation": encode_anthropic_citation(cit),
                        },
                    });
                    out.push(format_sse(Some("content_block_delta"), &cdelta.to_string()));
                }
                let tdelta = json!({
                    "type": "content_block_delta",
                    "index": i,
                    "delta": {"type": "text_delta", "text": chunk},
                });
                out.push(format_sse(Some("content_block_delta"), &tdelta.to_string()));
                let stop = json!({"type": "content_block_stop", "index": i});
                out.push(format_sse(Some("content_block_stop"), &stop.to_string()));
                return;
            }
        } else if !cits.is_empty() {
            self.pending_citations.extend(cits);
        }
        let idx = match self.active_block {
            Some(ActiveBlock::Text(i)) => i,
            _ => {
                self.close_active_block(out);
                self.flush_queued_tools(out);
                let i = self.next_block_idx;
                self.next_block_idx += 1;
                self.active_block = Some(ActiveBlock::Text(i));
                let start = json!({
                    "type": "content_block_start",
                    "index": i,
                    "content_block": {"type": "text", "text": ""},
                });
                out.push(format_sse(Some("content_block_start"), &start.to_string()));
                i
            }
        };
        let delta = json!({
            "type": "content_block_delta",
            "index": idx,
            "delta": {"type": "text_delta", "text": chunk},
        });
        out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
    }

    fn flush_citer(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some((chunk, cits)) = self.citer.flush() {
            self.emit_text_chunk_with_citations(chunk, cits, out);
        }
    }

    fn ensure_started(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.started {
            self.started = true;
            let mut u = json!({
                "input_tokens": self.usage.input_tokens,
                "output_tokens": 0,
            });
            if let Some(c) = self.usage.cached_tokens {
                u["cache_read_input_tokens"] = json!(c);
            }
            if let Some(w) = self.usage.cache_write_tokens {
                u["cache_creation_input_tokens"] = json!(w);
            }
            let payload = json!({
                "type": "message_start",
                "message": {
                    "id": self.id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": u,
                }
            });
            out.push(format_sse(Some("message_start"), &payload.to_string()));
        }
    }

    fn close_active_block(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some(active) = self.active_block.take() {
            let idx = match active {
                ActiveBlock::Text(i) | ActiveBlock::Thinking(i) => i,
                ActiveBlock::Tool {
                    block_idx,
                    sent_args,
                    ..
                } => {
                    if !sent_args {
                        let empty_args = json!({
                            "type": "content_block_delta",
                            "index": block_idx,
                            "delta": {"type": "input_json_delta", "partial_json": "{}"},
                        });
                        out.push(format_sse(
                            Some("content_block_delta"),
                            &empty_args.to_string(),
                        ));
                    }
                    block_idx
                }
            };
            let payload = json!({"type": "content_block_stop", "index": idx});
            out.push(format_sse(Some("content_block_stop"), &payload.to_string()));
        }
    }

    fn open_tool_block(
        &mut self,
        tool_idx: usize,
        id: &str,
        name: &str,
        out: &mut Vec<Vec<u8>>,
    ) -> usize {
        self.close_active_block(out);
        let b_idx = self.next_block_idx;
        self.next_block_idx += 1;
        self.active_block = Some(ActiveBlock::Tool {
            block_idx: b_idx,
            tool_idx,
            sent_args: false,
        });
        let start = json!({
            "type": "content_block_start",
            "index": b_idx,
            "content_block": {
                "type": "tool_use",
                "id": encode_safe_anthropic_id(id),
                "name": name,
                "input": {},
            },
        });
        out.push(format_sse(Some("content_block_start"), &start.to_string()));
        b_idx
    }

    fn flush_queued_tools(&mut self, out: &mut Vec<Vec<u8>>) {
        let keys: Vec<usize> = self.queued_tools.keys().copied().collect();
        for tool_idx in keys {
            if let Some(qt) = self.queued_tools.remove(&tool_idx) {
                let b_idx = self.open_tool_block(tool_idx, &qt.id, &qt.name, out);
                if !qt.args.is_empty() {
                    if let Some(ActiveBlock::Tool { sent_args, .. }) = self.active_block.as_mut() {
                        *sent_args = true;
                    }
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": b_idx,
                        "delta": {"type": "input_json_delta", "partial_json": qt.args},
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                }
                self.close_active_block(out);
            }
        }
    }

    fn ensure_thinking_block(&mut self, out: &mut Vec<Vec<u8>>) -> usize {
        match self.active_block {
            Some(ActiveBlock::Thinking(i)) => i,
            _ => {
                self.close_active_block(out);
                self.flush_queued_tools(out);
                let i = self.next_block_idx;
                self.next_block_idx += 1;
                self.active_block = Some(ActiveBlock::Thinking(i));
                // Anthropic 规范：thinking content_block_start 始终包含 "signature": ""
                let start = json!({
                    "type": "content_block_start",
                    "index": i,
                    "content_block": {"type": "thinking", "thinking": "", "signature": ""},
                });
                out.push(format_sse(Some("content_block_start"), &start.to_string()));
                i
            }
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                // 延迟到首条内容/工具/结束事件再发 message_start，以便把首帧 Usage 写入 message_start.message.usage
                if !self.started {
                    if let Some(i) = id.filter(|s| !s.is_empty()) {
                        self.id = ensure_id_prefix(&i, "msg_", &self.id);
                    }
                    if self.model.is_empty()
                        && let Some(m) = model
                    {
                        self.model = m;
                    }
                }
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                self.flush_citer(&mut out);
                self.last_gemini_sig = None;
                self.ensure_started(&mut out);
                let idx = self.ensure_thinking_block(&mut out);
                let delta = json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {"type": "thinking_delta", "thinking": t},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
            }
            CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if signature.is_empty() {
                    return out;
                }
                let is_foreign = protocol != ProtocolKind::Anthropic;
                let wire_sig = if is_foreign {
                    if protocol == ProtocolKind::Gemini {
                        self.last_gemini_sig = Some(signature.clone());
                    }
                    wrap_foreign_signature(protocol, &signature)
                } else {
                    signature
                };
                let idx = if let Some(ActiveBlock::Thinking(i)) = self.active_block {
                    i
                } else if is_foreign {
                    self.flush_citer(&mut out);
                    self.ensure_started(&mut out);
                    self.ensure_thinking_block(&mut out)
                } else {
                    return out;
                };
                let delta = json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {"type": "signature_delta", "signature": wire_sig},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                if is_foreign {
                    self.close_active_block(&mut out);
                }
            }
            CanonicalStreamEvent::RedactedThinking { protocol, raw } => {
                if protocol == ProtocolKind::Anthropic {
                    self.flush_citer(&mut out);
                    self.ensure_started(&mut out);
                    self.close_active_block(&mut out);
                    self.flush_queued_tools(&mut out);
                    let idx = self.next_block_idx;
                    self.next_block_idx += 1;
                    let start = json!({
                        "type": "content_block_start",
                        "index": idx,
                        "content_block": raw,
                    });
                    out.push(format_sse(Some("content_block_start"), &start.to_string()));
                    let stop = json!({"type": "content_block_stop", "index": idx});
                    out.push(format_sse(Some("content_block_stop"), &stop.to_string()));
                }
            }
            CanonicalStreamEvent::TextDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                for (chunk, cits) in self.citer.feed(&t) {
                    self.emit_text_chunk_with_citations(chunk, cits, &mut out);
                }
            }
            CanonicalStreamEvent::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                self.flush_citer(&mut out);
                self.ensure_started(&mut out);
                self.close_active_block(&mut out);
                self.flush_queued_tools(&mut out);
                self.search_count += 1;
                self.citer.arm(&hits);
                let sid = ensure_id_prefix(&id, "srvtoolu_", "srvtoolu_zp_0");
                let use_idx = self.next_block_idx;
                self.next_block_idx += 1;
                let use_start = json!({
                    "type": "content_block_start",
                    "index": use_idx,
                    "content_block": {
                        "type": "server_tool_use",
                        "id": sid,
                        "name": "web_search",
                        "input": {},
                    },
                });
                out.push(format_sse(
                    Some("content_block_start"),
                    &use_start.to_string(),
                ));
                let use_delta = json!({
                    "type": "content_block_delta",
                    "index": use_idx,
                    "delta": {
                        "type": "input_json_delta",
                        "partial_json": json!({"query": query}).to_string(),
                    },
                });
                out.push(format_sse(
                    Some("content_block_delta"),
                    &use_delta.to_string(),
                ));
                let use_stop = json!({"type": "content_block_stop", "index": use_idx});
                out.push(format_sse(
                    Some("content_block_stop"),
                    &use_stop.to_string(),
                ));

                let res_idx = self.next_block_idx;
                self.next_block_idx += 1;
                let res_start = json!({
                    "type": "content_block_start",
                    "index": res_idx,
                    "content_block": {
                        "type": "web_search_tool_result",
                        "tool_use_id": sid,
                        "content": encode_web_search_result_content(&hits, error_code.as_deref()),
                    },
                });
                out.push(format_sse(
                    Some("content_block_start"),
                    &res_start.to_string(),
                ));
                let res_stop = json!({"type": "content_block_stop", "index": res_idx});
                out.push(format_sse(
                    Some("content_block_stop"),
                    &res_stop.to_string(),
                ));
            }
            CanonicalStreamEvent::Citation(cit) => {
                self.pending_citations.push(cit);
            }
            CanonicalStreamEvent::ToolCallStart {
                index,
                id,
                name,
                thought_signature,
            } => {
                self.flush_citer(&mut out);
                self.ensure_started(&mut out);
                if let Some(gem_sig) = thought_signature.as_deref().filter(|s| !s.is_empty())
                    && !matches!(self.active_block, Some(ActiveBlock::Tool { .. }))
                    && self.last_gemini_sig.as_deref() != Some(gem_sig)
                {
                    let tidx = self.ensure_thinking_block(&mut out);
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": tidx,
                        "delta": {
                            "type": "signature_delta",
                            "signature": wrap_foreign_signature(ProtocolKind::Gemini, gem_sig),
                        },
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                    self.last_gemini_sig = Some(gem_sig.to_string());
                    self.close_active_block(&mut out);
                }
                self.had_tool = true;
                let same_active_idx = matches!(
                    self.active_block,
                    Some(ActiveBlock::Tool { tool_idx, .. }) if tool_idx == index
                );
                if same_active_idx {
                    self.close_active_block(&mut out);
                    self.open_tool_block(index, &id, &name, &mut out);
                } else if matches!(self.active_block, Some(ActiveBlock::Tool { .. })) {
                    self.queued_tools.insert(
                        index,
                        QueuedTool {
                            id,
                            name,
                            args: String::new(),
                            ended: false,
                        },
                    );
                } else {
                    self.open_tool_block(index, &id, &name, &mut out);
                }
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if arguments_delta.is_empty() {
                    return out;
                }
                self.ensure_started(&mut out);
                if let Some(ActiveBlock::Tool {
                    block_idx,
                    tool_idx,
                    sent_args,
                }) = self.active_block.as_mut()
                    && *tool_idx == index
                {
                    *sent_args = true;
                    let b_idx = *block_idx;
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": b_idx,
                        "delta": {"type": "input_json_delta", "partial_json": arguments_delta},
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                } else if let Some(qt) = self.queued_tools.get_mut(&index) {
                    qt.args.push_str(&arguments_delta);
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                if let Some(ActiveBlock::Tool { tool_idx, .. }) = self.active_block
                    && tool_idx == index
                {
                    self.close_active_block(&mut out);
                    while let Some((&next_idx, _)) = self.queued_tools.iter().next() {
                        let Some(qt) = self.queued_tools.remove(&next_idx) else {
                            break;
                        };
                        let b_idx = self.open_tool_block(next_idx, &qt.id, &qt.name, &mut out);
                        if !qt.args.is_empty() {
                            if let Some(ActiveBlock::Tool { sent_args, .. }) =
                                self.active_block.as_mut()
                            {
                                *sent_args = true;
                            }
                            let delta = json!({
                                "type": "content_block_delta",
                                "index": b_idx,
                                "delta": {"type": "input_json_delta", "partial_json": qt.args},
                            });
                            out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                        }
                        if qt.ended {
                            self.close_active_block(&mut out);
                        } else {
                            break;
                        }
                    }
                } else if let Some(qt) = self.queued_tools.get_mut(&index) {
                    qt.ended = true;
                }
            }
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                if self.search_count > 0 {
                    self.usage.web_search_requests = Some(
                        self.usage
                            .web_search_requests
                            .map_or(self.search_count, |prev| prev.max(self.search_count)),
                    );
                }
                self.flush_citer(&mut out);
                self.finished = true;
                self.ensure_started(&mut out);
                self.close_active_block(&mut out);
                self.flush_queued_tools(&mut out);
                let final_reason = if self.had_tool && reason == FinishReason::Stop {
                    FinishReason::ToolCalls
                } else {
                    reason
                };
                let md = json!({
                    "type": "message_delta",
                    "delta": {
                        "stop_reason": encode_stop_reason(final_reason),
                        "stop_sequence": Value::Null,
                    },
                    "usage": encode_usage(self.usage),
                });
                out.push(format_sse(Some("message_delta"), &md.to_string()));
                let ms = json!({"type": "message_stop"});
                out.push(format_sse(Some("message_stop"), &ms.to_string()));
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                // 中断报错时不再给半成品 tool_use 补发 "{}" 或伪造闭合块
                self.active_block = None;
                self.queued_tools.clear();
                let payload = json!({
                    "type": "error",
                    "error": {"type": error_type, "message": message},
                });
                out.push(format_sse(Some("error"), &payload.to_string()));
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        self.encode_event(CanonicalStreamEvent::Finish {
            reason: if self.had_tool {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            },
            usage: None,
        })
    }

    #[inline(never)]
    pub(crate) fn snapshot(&self) -> Value {
        let active = match self.active_block {
            Some(ActiveBlock::Text(i)) => json!(["t", i]),
            Some(ActiveBlock::Thinking(i)) => json!(["th", i]),
            Some(ActiveBlock::Tool {
                block_idx,
                tool_idx,
                sent_args,
            }) => json!(["tool", block_idx, tool_idx, sent_args]),
            None => Value::Null,
        };
        json!({
            "id": self.id,
            "model": self.model,
            "started": self.started,
            "finished": self.finished,
            "had_tool": self.had_tool,
            "next_idx": self.next_block_idx,
            "active": active,
            "citer": self.citer.to_json(),
            "search_count": self.search_count,
            "usage": self.usage.to_json(),
        })
    }

    #[inline(never)]
    pub(crate) fn from_snapshot(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let active_block = obj.get("active").and_then(Value::as_array).and_then(|a| {
            match a.first()?.as_str()? {
                "t" => Some(ActiveBlock::Text(a.get(1)?.as_u64()? as usize)),
                "th" => Some(ActiveBlock::Thinking(a.get(1)?.as_u64()? as usize)),
                "tool" => Some(ActiveBlock::Tool {
                    block_idx: a.get(1)?.as_u64()? as usize,
                    tool_idx: a.get(2)?.as_u64()? as usize,
                    sent_args: a.get(3)?.as_bool()?,
                }),
                _ => None,
            }
        });
        Some(Self {
            id: obj.get("id")?.as_str()?.to_string(),
            model: obj.get("model")?.as_str()?.to_string(),
            started: obj.get("started")?.as_bool()?,
            finished: obj.get("finished")?.as_bool()?,
            had_tool: obj.get("had_tool")?.as_bool()?,
            next_block_idx: obj.get("next_idx")?.as_u64()? as usize,
            active_block,
            queued_tools: BTreeMap::new(),
            citer: obj
                .get("citer")
                .map(LineCiter::from_json)
                .unwrap_or_default(),
            pending_citations: Vec::new(),
            last_gemini_sig: None,
            search_count: obj.get("search_count").and_then(Value::as_u64).unwrap_or(0),
            usage: obj
                .get("usage")
                .map(CanonicalUsage::from_json)
                .unwrap_or_default(),
        })
    }
}
