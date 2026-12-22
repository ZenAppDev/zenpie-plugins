mod snapshot;

use super::request_decode::extract_custom_tool_input_from_str;
use super::response::{
    encode_responses_annotation, encode_responses_web_search_item, encode_usage,
};
use crate::codecs::format_sse;
use crate::ir::{
    CanonicalCitation, CanonicalStreamEvent, CanonicalUsage, FinishReason, LineCiter, ProtocolKind,
    RequestMeta, ResponsesToolShape, bound_call_id, ensure_id_prefix, get_non_empty_str_val,
    wrap_foreign_signature,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

enum ActiveItem {
    Thinking {
        output_index: usize,
        item_id: String,
        text: String,
        encrypted_content: Option<String>,
    },
    Message {
        output_index: usize,
        item_id: String,
        text: String,
        annotations: Vec<Value>,
    },
    ToolCall {
        output_index: usize,
        item_id: String,
        tool_idx: usize,
        call_id: String,
        name: String,
        namespace: Option<String>,
        is_custom: bool,
        args: String,
    },
}

struct PendingTool {
    call_id: String,
    name: String,
    args: String,
    ended: bool,
}

pub struct StreamEncoder {
    id: String,
    model: String,
    responses_tools: BTreeMap<String, ResponsesToolShape>,
    seq: u64,
    created: bool,
    finished: bool,
    next_output_index: usize,
    active: Option<ActiveItem>,
    queued_tools: BTreeMap<usize, PendingTool>,
    pending_anth_sig: String,
    pending_citations: Vec<CanonicalCitation>,
    completed_output: Vec<Value>,
    all_text: String,
    had_tool: bool,
    citer: LineCiter,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        let id = ensure_id_prefix(&meta.response_id, "resp_", "resp_zenpie");
        Self {
            id,
            model: meta.inbound_model,
            responses_tools: meta.responses_tools,
            seq: 0,
            created: false,
            finished: false,
            next_output_index: 0,
            active: None,
            queued_tools: BTreeMap::new(),
            pending_anth_sig: String::new(),
            pending_citations: Vec::new(),
            completed_output: Vec::new(),
            all_text: String::new(),
            had_tool: false,
            citer: LineCiter::default(),
            usage: CanonicalUsage::default(),
        }
    }

    fn flush_pending_anth_sig(&mut self, out: &mut Vec<Vec<u8>>) {
        if self.pending_anth_sig.is_empty() {
            return;
        }
        if matches!(self.active, Some(ActiveItem::Thinking { .. })) {
            self.close_active(out);
            return;
        }
        let raw_sig = std::mem::take(&mut self.pending_anth_sig);
        let enc = wrap_foreign_signature(ProtocolKind::Anthropic, &raw_sig);
        self.ensure_created(out);
        self.close_active(out);
        self.flush_queued_tools(out);
        let output_index = self.next_output_index;
        self.next_output_index += 1;
        let item_id = format!("rs_{output_index}");
        self.emit_event(
            out,
            "response.output_item.added",
            json!({
                "output_index": output_index,
                "item": {
                    "id": item_id,
                    "type": "reasoning",
                    "status": "in_progress",
                    "summary": [],
                }
            }),
        );
        let done_item = json!({
            "id": item_id,
            "type": "reasoning",
            "status": "completed",
            "summary": [],
            "encrypted_content": enc,
        });
        self.emit_event(
            out,
            "response.output_item.done",
            json!({"output_index": output_index, "item": done_item}),
        );
        self.completed_output.push(done_item);
    }

    fn emit_message_text(
        &mut self,
        chunk: String,
        cits: Vec<CanonicalCitation>,
        out: &mut Vec<Vec<u8>>,
    ) {
        if chunk.is_empty() {
            return;
        }
        self.ensure_created(out);
        if !matches!(self.active, Some(ActiveItem::Message { .. })) {
            self.close_active(out);
            self.flush_pending_anth_sig(out);
            self.flush_queued_tools(out);
            let output_index = self.next_output_index;
            self.next_output_index += 1;
            let item_id = format!("msg_{output_index}");
            self.emit_event(
                out,
                "response.output_item.added",
                json!({
                    "output_index": output_index,
                    "item": {
                        "id": item_id,
                        "type": "message",
                        "status": "in_progress",
                        "role": "assistant",
                        "content": [],
                    }
                }),
            );
            self.emit_event(
                out,
                "response.content_part.added",
                json!({
                    "item_id": item_id,
                    "output_index": output_index,
                    "content_index": 0,
                    "part": {"type": "output_text", "text": "", "annotations": [], "logprobs": []},
                }),
            );
            self.active = Some(ActiveItem::Message {
                output_index,
                item_id,
                text: String::new(),
                annotations: Vec::new(),
            });
        }
        let mut all_cits = std::mem::take(&mut self.pending_citations);
        all_cits.extend(cits);
        self.all_text.push_str(&chunk);
        let (oi, iid, added_anns) = if let Some(ActiveItem::Message {
            output_index,
            item_id,
            text,
            annotations,
        }) = self.active.as_mut()
        {
            text.push_str(&chunk);
            let mut added = Vec::new();
            for c in &all_cits {
                let idx = annotations.len();
                let ann = encode_responses_annotation(c);
                annotations.push(ann.clone());
                added.push((idx, ann));
            }
            (*output_index, item_id.clone(), added)
        } else {
            return;
        };
        self.emit_event(
            out,
            "response.output_text.delta",
            json!({
                "item_id": iid,
                "output_index": oi,
                "content_index": 0,
                "delta": chunk,
                "logprobs": [],
            }),
        );
        for (ann_idx, ann) in added_anns {
            self.emit_event(
                out,
                "response.output_text.annotation.added",
                json!({
                    "item_id": iid,
                    "output_index": oi,
                    "content_index": 0,
                    "annotation_index": ann_idx,
                    "annotation": ann,
                }),
            );
        }
    }

    fn flush_citer(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some((chunk, cits)) = self.citer.flush() {
            self.emit_message_text(chunk, cits, out);
        }
    }

    fn emit_event(&mut self, out: &mut Vec<Vec<u8>>, ev_name: &str, mut payload: Value) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("type".into(), json!(ev_name));
            obj.insert("sequence_number".into(), json!(self.seq));
        }
        self.seq += 1;
        out.push(format_sse(Some(ev_name), &payload.to_string()));
    }

    fn response_envelope(
        &self,
        status: &str,
        output: Vec<Value>,
        incomplete_details: Value,
        usage: Option<Value>,
        error: Value,
    ) -> Value {
        let mut resp = json!({
            "id": self.id,
            "object": "response",
            "created_at": 0,
            "status": status,
            "model": self.model,
            "output": output,
            "output_text": self.all_text,
            "incomplete_details": incomplete_details,
            "parallel_tool_calls": true,
            "tool_choice": "auto",
            "tools": [],
            "error": error,
        });
        if let Some(u) = usage {
            resp["usage"] = u;
        }
        resp
    }

    fn ensure_created(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.created {
            self.created = true;
            let env =
                self.response_envelope("in_progress", Vec::new(), Value::Null, None, Value::Null);
            self.emit_event(out, "response.created", json!({"response": env}));
            let env2 =
                self.response_envelope("in_progress", Vec::new(), Value::Null, None, Value::Null);
            self.emit_event(out, "response.in_progress", json!({"response": env2}));
        }
    }

    fn close_active(&mut self, out: &mut Vec<Vec<u8>>) {
        let Some(active) = self.active.take() else {
            return;
        };
        match active {
            ActiveItem::Thinking {
                output_index,
                item_id,
                text,
                mut encrypted_content,
            } => {
                if encrypted_content.is_none() && !self.pending_anth_sig.is_empty() {
                    let raw_sig = std::mem::take(&mut self.pending_anth_sig);
                    encrypted_content =
                        Some(wrap_foreign_signature(ProtocolKind::Anthropic, &raw_sig));
                }
                self.emit_event(
                    out,
                    "response.reasoning_summary_text.done",
                    json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "summary_index": 0,
                        "text": text,
                    }),
                );
                let part = json!({"type": "summary_text", "text": text});
                self.emit_event(
                    out,
                    "response.reasoning_summary_part.done",
                    json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "summary_index": 0,
                        "part": part,
                    }),
                );
                let mut item = json!({
                    "id": item_id,
                    "type": "reasoning",
                    "status": "completed",
                    "summary": [part],
                });
                if let Some(enc) = encrypted_content {
                    item["encrypted_content"] = json!(enc);
                }
                self.emit_event(
                    out,
                    "response.output_item.done",
                    json!({"output_index": output_index, "item": item}),
                );
                self.completed_output.push(item);
            }
            ActiveItem::Message {
                output_index,
                item_id,
                text,
                annotations,
            } => {
                self.emit_event(
                    out,
                    "response.output_text.done",
                    json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": 0,
                        "text": text,
                        "logprobs": [],
                    }),
                );
                let part = json!({
                    "type": "output_text",
                    "text": text,
                    "annotations": annotations,
                    "logprobs": [],
                });
                self.emit_event(
                    out,
                    "response.content_part.done",
                    json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": 0,
                        "part": part,
                    }),
                );
                let item = json!({
                    "id": item_id,
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [part],
                });
                self.emit_event(
                    out,
                    "response.output_item.done",
                    json!({"output_index": output_index, "item": item}),
                );
                self.completed_output.push(item);
            }
            ActiveItem::ToolCall {
                output_index,
                item_id,
                call_id,
                name,
                namespace,
                is_custom,
                args,
                ..
            } => {
                if is_custom {
                    let input_str = extract_custom_tool_input_from_str(&args);
                    if !input_str.is_empty() {
                        self.emit_event(
                            out,
                            "response.custom_tool_call_input.delta",
                            json!({
                                "item_id": item_id,
                                "output_index": output_index,
                                "delta": input_str,
                            }),
                        );
                    }
                    let mut done_ev = json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "call_id": call_id,
                        "name": name,
                        "input": input_str,
                    });
                    if let Some(ns) = &namespace {
                        done_ev["namespace"] = json!(ns);
                    }
                    self.emit_event(out, "response.custom_tool_call_input.done", done_ev);
                    let mut item = json!({
                        "id": item_id,
                        "type": "custom_tool_call",
                        "status": "completed",
                        "call_id": call_id,
                        "name": name,
                        "input": input_str,
                    });
                    if let Some(ns) = &namespace {
                        item["namespace"] = json!(ns);
                    }
                    self.emit_event(
                        out,
                        "response.output_item.done",
                        json!({"output_index": output_index, "item": item}),
                    );
                    self.completed_output.push(item);
                } else {
                    let final_args = if args.trim().is_empty() {
                        if args.is_empty() {
                            self.emit_event(
                                out,
                                "response.function_call_arguments.delta",
                                json!({
                                    "item_id": item_id,
                                    "output_index": output_index,
                                    "delta": "{}",
                                }),
                            );
                        }
                        "{}".to_string()
                    } else {
                        args
                    };
                    let mut done_ev = json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "call_id": call_id,
                        "name": name,
                        "arguments": final_args,
                    });
                    if let Some(ns) = &namespace {
                        done_ev["namespace"] = json!(ns);
                        done_ev["encrypted_function_args"] = json!([]);
                    }
                    self.emit_event(out, "response.function_call_arguments.done", done_ev);
                    let mut item = json!({
                        "id": item_id,
                        "type": "function_call",
                        "status": "completed",
                        "call_id": call_id,
                        "name": name,
                        "arguments": final_args,
                    });
                    if let Some(ns) = &namespace {
                        item["namespace"] = json!(ns);
                        item["encrypted_function_args"] = json!([]);
                    }
                    self.emit_event(
                        out,
                        "response.output_item.done",
                        json!({"output_index": output_index, "item": item}),
                    );
                    self.completed_output.push(item);
                }
            }
        }
    }

    fn activate_pending_tool(
        &mut self,
        tool_idx: usize,
        pending: PendingTool,
        out: &mut Vec<Vec<u8>>,
    ) -> bool {
        self.open_tool_item(tool_idx, pending.call_id, pending.name, out);
        if !pending.args.is_empty()
            && let Some(ActiveItem::ToolCall {
                output_index,
                item_id,
                is_custom,
                args,
                ..
            }) = self.active.as_mut()
        {
            args.push_str(&pending.args);
            if !*is_custom {
                let oi = *output_index;
                let iid = item_id.clone();
                self.emit_event(
                    out,
                    "response.function_call_arguments.delta",
                    json!({
                        "item_id": iid,
                        "output_index": oi,
                        "delta": pending.args,
                    }),
                );
            }
        }
        pending.ended
    }

    fn flush_queued_tools(&mut self, out: &mut Vec<Vec<u8>>) {
        let keys: Vec<usize> = self.queued_tools.keys().copied().collect();
        for tool_idx in keys {
            if let Some(pending) = self.queued_tools.remove(&tool_idx) {
                self.activate_pending_tool(tool_idx, pending, out);
                self.close_active(out);
            }
        }
    }

    fn open_tool_item(
        &mut self,
        tool_idx: usize,
        call_id: String,
        ir_name: String,
        out: &mut Vec<Vec<u8>>,
    ) {
        self.close_active(out);
        let call_id = bound_call_id(&call_id);
        let output_index = self.next_output_index;
        self.next_output_index += 1;
        let shape = self.responses_tools.get(&ir_name).cloned();
        let is_custom = shape.as_ref().is_some_and(|s| s.is_custom);
        let namespace = shape.as_ref().and_then(|s| s.namespace.clone());
        let wire_name = shape.map(|s| s.raw_name).unwrap_or(ir_name);
        let item_id = if is_custom {
            format!("ct_{output_index}")
        } else {
            format!("fc_{output_index}")
        };
        let mut added_item = if is_custom {
            json!({
                "id": item_id,
                "type": "custom_tool_call",
                "status": "in_progress",
                "call_id": call_id,
                "name": wire_name,
                "input": "",
            })
        } else {
            json!({
                "id": item_id,
                "type": "function_call",
                "status": "in_progress",
                "call_id": call_id,
                "name": wire_name,
                "arguments": "",
            })
        };
        if let Some(ns) = &namespace {
            added_item["namespace"] = json!(ns);
            if !is_custom {
                added_item["encrypted_function_args"] = json!([]);
            }
        }
        self.emit_event(
            out,
            "response.output_item.added",
            json!({
                "output_index": output_index,
                "item": added_item,
            }),
        );
        self.active = Some(ActiveItem::ToolCall {
            output_index,
            item_id,
            tool_idx,
            call_id,
            name: wire_name,
            namespace,
            is_custom,
            args: String::new(),
        });
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                if !self.created {
                    if let Some(i) = id.filter(|s| !s.is_empty()) {
                        self.id = ensure_id_prefix(&i, "resp_", &self.id);
                    }
                    if self.model.is_empty()
                        && let Some(m) = model
                    {
                        self.model = m;
                    }
                }
                self.ensure_created(&mut out);
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                self.flush_citer(&mut out);
                if !self.pending_anth_sig.is_empty() {
                    self.flush_pending_anth_sig(&mut out);
                }
                self.ensure_created(&mut out);
                if !matches!(self.active, Some(ActiveItem::Thinking { .. })) {
                    self.close_active(&mut out);
                    self.flush_queued_tools(&mut out);
                    let output_index = self.next_output_index;
                    self.next_output_index += 1;
                    let item_id = format!("rs_{output_index}");
                    self.emit_event(
                        &mut out,
                        "response.output_item.added",
                        json!({
                            "output_index": output_index,
                            "item": {
                                "id": item_id,
                                "type": "reasoning",
                                "status": "in_progress",
                                "summary": [],
                            }
                        }),
                    );
                    self.emit_event(
                        &mut out,
                        "response.reasoning_summary_part.added",
                        json!({
                            "item_id": item_id,
                            "output_index": output_index,
                            "summary_index": 0,
                            "part": {"type": "summary_text", "text": ""},
                        }),
                    );
                    self.active = Some(ActiveItem::Thinking {
                        output_index,
                        item_id,
                        text: String::new(),
                        encrypted_content: None,
                    });
                }
                if let Some(ActiveItem::Thinking {
                    output_index,
                    item_id,
                    text,
                    ..
                }) = self.active.as_mut()
                {
                    text.push_str(&t);
                    let oi = *output_index;
                    let iid = item_id.clone();
                    self.emit_event(
                        &mut out,
                        "response.reasoning_summary_text.delta",
                        json!({
                            "item_id": iid,
                            "output_index": oi,
                            "summary_index": 0,
                            "delta": t,
                        }),
                    );
                }
            }
            CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if signature.is_empty() {
                    return out;
                }
                if protocol == ProtocolKind::Anthropic {
                    self.pending_anth_sig.push_str(&signature);
                    return out;
                }
                self.flush_pending_anth_sig(&mut out);
                if signature.trim().is_empty() {
                    return out;
                }
                let (parsed, enc) = if protocol == ProtocolKind::OpenAiResponses {
                    let parsed = serde_json::from_str::<Value>(&signature).ok();
                    let enc = if let Some(ref obj) = parsed {
                        obj.get("encrypted_content")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    } else if !signature.trim().starts_with('{') {
                        Some(signature.trim().to_string())
                    } else {
                        None
                    };
                    (parsed, enc)
                } else {
                    (None, Some(wrap_foreign_signature(protocol, &signature)))
                };
                let Some(enc) = enc else {
                    return out;
                };
                if let Some(ActiveItem::Thinking {
                    encrypted_content, ..
                }) = self.active.as_mut()
                {
                    *encrypted_content = Some(enc);
                    self.close_active(&mut out);
                } else {
                    self.ensure_created(&mut out);
                    self.close_active(&mut out);
                    self.flush_queued_tools(&mut out);
                    let output_index = self.next_output_index;
                    self.next_output_index += 1;
                    let item_id = parsed
                        .as_ref()
                        .and_then(|v| get_non_empty_str_val(v, &["id"]))
                        .filter(|id| id.starts_with("rs_"))
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("rs_{output_index}"));
                    let summary = parsed
                        .as_ref()
                        .and_then(|v| v.get("summary"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    self.emit_event(
                        &mut out,
                        "response.output_item.added",
                        json!({
                            "output_index": output_index,
                            "item": {
                                "id": item_id,
                                "type": "reasoning",
                                "status": "in_progress",
                                "summary": [],
                            }
                        }),
                    );
                    let done_item = json!({
                        "id": item_id,
                        "type": "reasoning",
                        "status": "completed",
                        "summary": summary,
                        "encrypted_content": enc,
                    });
                    self.emit_event(
                        &mut out,
                        "response.output_item.done",
                        json!({"output_index": output_index, "item": done_item}),
                    );
                    self.completed_output.push(done_item);
                }
            }
            CanonicalStreamEvent::RedactedThinking { .. } => {}
            CanonicalStreamEvent::TextDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                for (chunk, cits) in self.citer.feed(&t) {
                    self.emit_message_text(chunk, cits, &mut out);
                }
            }
            CanonicalStreamEvent::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                self.flush_citer(&mut out);
                self.ensure_created(&mut out);
                self.close_active(&mut out);
                self.flush_pending_anth_sig(&mut out);
                self.flush_queued_tools(&mut out);
                self.citer.arm(&hits);
                let output_index = self.next_output_index;
                self.next_output_index += 1;
                let ws_id = ensure_id_prefix(&id, "ws_", &format!("ws_zp_{output_index}"));
                let in_prog = json!({
                    "id": ws_id,
                    "type": "web_search_call",
                    "status": "in_progress",
                });
                self.emit_event(
                    &mut out,
                    "response.output_item.added",
                    json!({"output_index": output_index, "item": in_prog}),
                );
                self.emit_event(
                    &mut out,
                    "response.web_search_call.in_progress",
                    json!({"output_index": output_index, "item_id": ws_id}),
                );
                self.emit_event(
                    &mut out,
                    "response.web_search_call.searching",
                    json!({"output_index": output_index, "item_id": ws_id}),
                );
                self.emit_event(
                    &mut out,
                    "response.web_search_call.completed",
                    json!({"output_index": output_index, "item_id": ws_id}),
                );
                let done_item =
                    encode_responses_web_search_item(&ws_id, &query, &hits, error_code.as_deref());
                self.emit_event(
                    &mut out,
                    "response.output_item.done",
                    json!({"output_index": output_index, "item": done_item}),
                );
                self.completed_output.push(done_item);
            }
            CanonicalStreamEvent::Citation(cit) => {
                if let Some(ActiveItem::Message {
                    output_index,
                    item_id,
                    annotations,
                    ..
                }) = self.active.as_mut()
                {
                    let ann_idx = annotations.len();
                    let ann = encode_responses_annotation(&cit);
                    annotations.push(ann.clone());
                    let oi = *output_index;
                    let iid = item_id.clone();
                    self.emit_event(
                        &mut out,
                        "response.output_text.annotation.added",
                        json!({
                            "item_id": iid,
                            "output_index": oi,
                            "content_index": 0,
                            "annotation_index": ann_idx,
                            "annotation": ann,
                        }),
                    );
                } else {
                    self.pending_citations.push(cit);
                }
            }
            CanonicalStreamEvent::ToolCallStart {
                index,
                id,
                name,
                thought_signature,
            } => {
                self.flush_citer(&mut out);
                self.flush_pending_anth_sig(&mut out);
                self.ensure_created(&mut out);
                if let Some(gem_sig) = thought_signature.as_deref().filter(|s| !s.is_empty())
                    && !matches!(self.active, Some(ActiveItem::ToolCall { .. }))
                {
                    let enc = wrap_foreign_signature(ProtocolKind::Gemini, gem_sig);
                    if let Some(ActiveItem::Thinking {
                        encrypted_content, ..
                    }) = self.active.as_mut()
                    {
                        *encrypted_content = Some(enc);
                        self.close_active(&mut out);
                    } else {
                        self.close_active(&mut out);
                        self.flush_queued_tools(&mut out);
                        let oi = self.next_output_index;
                        self.next_output_index += 1;
                        let item_id = format!("rs_{oi}");
                        self.emit_event(
                            &mut out,
                            "response.output_item.added",
                            json!({"output_index": oi, "item": {"id": item_id, "type": "reasoning", "status": "in_progress", "summary": []}}),
                        );
                        let done_item = json!({"id": item_id, "type": "reasoning", "status": "completed", "summary": [], "encrypted_content": enc});
                        self.emit_event(
                            &mut out,
                            "response.output_item.done",
                            json!({"output_index": oi, "item": done_item}),
                        );
                        self.completed_output.push(done_item);
                    }
                }
                self.had_tool = true;
                let same_active_idx = matches!(
                    self.active,
                    Some(ActiveItem::ToolCall { tool_idx, .. }) if tool_idx == index
                );
                if same_active_idx {
                    // 同一 index 复用时先关闭旧工具调用，避免参数串台
                    self.close_active(&mut out);
                    self.open_tool_item(index, id, name, &mut out);
                } else if matches!(self.active, Some(ActiveItem::ToolCall { .. })) {
                    // 若已有进行中的工具调用，将并行到达的后续调用入队等待，避免过早关闭前一个调用
                    self.queued_tools.insert(
                        index,
                        PendingTool {
                            call_id: id,
                            name,
                            args: String::new(),
                            ended: false,
                        },
                    );
                } else {
                    self.open_tool_item(index, id, name, &mut out);
                }
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if arguments_delta.is_empty() {
                    return out;
                }
                self.ensure_created(&mut out);
                if let Some(ActiveItem::ToolCall {
                    output_index,
                    item_id,
                    tool_idx,
                    is_custom,
                    args,
                    ..
                }) = self.active.as_mut()
                    && *tool_idx == index
                {
                    args.push_str(&arguments_delta);
                    if !*is_custom {
                        let oi = *output_index;
                        let iid = item_id.clone();
                        self.emit_event(
                            &mut out,
                            "response.function_call_arguments.delta",
                            json!({
                                "item_id": iid,
                                "output_index": oi,
                                "delta": arguments_delta,
                            }),
                        );
                    }
                } else if let Some(pending) = self.queued_tools.get_mut(&index) {
                    pending.args.push_str(&arguments_delta);
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                let is_active = matches!(
                    self.active,
                    Some(ActiveItem::ToolCall { tool_idx, .. }) if tool_idx == index
                );
                if is_active {
                    self.close_active(&mut out);
                    // 若队列中有等待中的并行工具调用，依次激活；若队头已收到 ToolCallEnd 则立即冲刷并继续推进
                    while let Some((&next_idx, _)) = self.queued_tools.iter().next() {
                        let Some(pending) = self.queued_tools.remove(&next_idx) else {
                            break;
                        };
                        if self.activate_pending_tool(next_idx, pending, &mut out) {
                            self.close_active(&mut out);
                        } else {
                            break;
                        }
                    }
                } else if let Some(pending) = self.queued_tools.get_mut(&index) {
                    pending.ended = true;
                }
            }
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                if !self.finished {
                    self.flush_citer(&mut out);
                    self.finished = true;
                    self.ensure_created(&mut out);
                    self.close_active(&mut out);
                    self.flush_pending_anth_sig(&mut out);
                    self.flush_queued_tools(&mut out);
                    let (status, ev_name, incomplete_details) = match reason {
                        FinishReason::Length => (
                            "incomplete",
                            "response.incomplete",
                            json!({"reason": "max_output_tokens"}),
                        ),
                        FinishReason::ContentFilter => (
                            "incomplete",
                            "response.incomplete",
                            json!({"reason": "content_filter"}),
                        ),
                        _ => ("completed", "response.completed", Value::Null),
                    };
                    let usage_val = (!self.usage.is_empty()).then(|| encode_usage(self.usage));
                    let resp_obj = self.response_envelope(
                        status,
                        self.completed_output.clone(),
                        incomplete_details,
                        usage_val,
                        Value::Null,
                    );
                    self.emit_event(&mut out, ev_name, json!({"response": resp_obj}));
                }
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                self.ensure_created(&mut out);
                self.active = None;
                self.pending_anth_sig.clear();
                self.pending_citations.clear();
                self.queued_tools.clear();
                let err_val = json!({"code": error_type, "message": message});
                let resp_obj = self.response_envelope(
                    "failed",
                    self.completed_output.clone(),
                    Value::Null,
                    None,
                    err_val,
                );
                self.emit_event(&mut out, "response.failed", json!({"response": resp_obj}));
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
}
