use super::qualify_tool_name;
use super::request_decode::extract_reasoning_text;
use super::response::{parse_responses_annotation, parse_responses_web_search_item, parse_usage};
use crate::codecs::SseFrame;
use crate::ir::{CanonicalStreamEvent, FinishReason, ProtocolKind, get_non_empty_str_val};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// OpenAI Responses API 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    started: bool,
    finished: bool,
    had_tool: bool,
    thought_has_text: bool,
    item_streamed_text: BTreeSet<String>,
    item_streamed_reasoning: BTreeSet<String>,
    item_to_tool_index: BTreeMap<String, usize>,
    output_index_to_tool: BTreeMap<usize, usize>,
    tool_streamed_args: BTreeSet<usize>,
    tool_ended: BTreeSet<usize>,
    next_tool_index: usize,
}

impl StreamDecoder {
    fn text_part_key(v: &Value) -> String {
        let content_idx = v.get("content_index").and_then(Value::as_u64).unwrap_or(0);
        if let Some(iid) = get_non_empty_str_val(v, &["item_id"]) {
            format!("id:{iid}:{content_idx}")
        } else {
            let oi = v.get("output_index").and_then(Value::as_u64).unwrap_or(0);
            format!("oi:{oi}:{content_idx}")
        }
    }

    fn mark_reasoning_streamed(&mut self, v: &Value, item: Option<&Value>) {
        if let Some(iid) = item
            .and_then(|it| get_non_empty_str_val(it, &["id"]))
            .or_else(|| get_non_empty_str_val(v, &["item_id"]))
        {
            self.item_streamed_reasoning.insert(format!("id:{iid}"));
        }
        if let Some(oi) = v.get("output_index").and_then(Value::as_u64) {
            self.item_streamed_reasoning.insert(format!("oi:{oi}"));
        }
    }

    fn has_reasoning_streamed(&self, v: &Value, item: &Value) -> bool {
        if let Some(iid) =
            get_non_empty_str_val(item, &["id"]).or_else(|| get_non_empty_str_val(v, &["item_id"]))
            && self.item_streamed_reasoning.contains(&format!("id:{iid}"))
        {
            return true;
        }
        if let Some(oi) = v.get("output_index").and_then(Value::as_u64)
            && self.item_streamed_reasoning.contains(&format!("oi:{oi}"))
        {
            return true;
        }
        false
    }

    fn resolve_tool_index(&self, v: &Value) -> Option<usize> {
        if let Some(id) = v.get("item_id").and_then(Value::as_str)
            && !id.is_empty()
            && let Some(&idx) = self.item_to_tool_index.get(id)
        {
            return Some(idx);
        }
        if let Some(oi) = v.get("output_index").and_then(Value::as_u64)
            && let Some(&idx) = self.output_index_to_tool.get(&(oi as usize))
        {
            return Some(idx);
        }
        None
    }

    fn close_open_tools(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        for idx in 0..self.next_tool_index {
            if self.tool_ended.insert(idx) {
                events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
            }
        }
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        let data = frame.data.trim();
        if data.is_empty() || data == "[DONE]" {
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
            "response.created" | "response.in_progress" => {
                if !self.started {
                    self.started = true;
                    let r = v.get("response").unwrap_or(&Value::Null);
                    events.push(CanonicalStreamEvent::Start {
                        id: get_non_empty_str_val(r, &["id"]).map(str::to_string),
                        model: get_non_empty_str_val(r, &["model"]).map(str::to_string),
                    });
                }
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    self.item_streamed_text.insert(Self::text_part_key(&v));
                    events.push(CanonicalStreamEvent::TextDelta(d.to_string()));
                }
            }
            "response.output_text.done" | "response.refusal.done" => {
                let key = Self::text_part_key(&v);
                if !self.item_streamed_text.contains(&key)
                    && let Some(t) = get_non_empty_str_val(&v, &["text", "refusal"])
                {
                    self.item_streamed_text.insert(key);
                    events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                }
            }
            "response.reasoning_summary_part.added" => {
                if self.thought_has_text {
                    self.thought_has_text = false;
                    events.push(CanonicalStreamEvent::ThinkingDelta("\n\n".into()));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    self.mark_reasoning_streamed(&v, None);
                    if ev_type == "response.reasoning_summary_text.delta" {
                        self.thought_has_text = true;
                    }
                    events.push(CanonicalStreamEvent::ThinkingDelta(d.to_string()));
                }
            }
            "response.output_item.added" => {
                let item = v.get("item").unwrap_or(&Value::Null);
                let item_ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                if item_ty == "reasoning" {
                    self.thought_has_text = false;
                } else if matches!(item_ty, "function_call" | "custom_tool_call") {
                    self.had_tool = true;
                    let item_id = get_non_empty_str_val(item, &["id"])
                        .unwrap_or("")
                        .to_string();
                    let call_id = get_non_empty_str_val(item, &["call_id", "id"])
                        .unwrap_or("")
                        .to_string();
                    let name = qualify_tool_name(item);
                    let idx = self.next_tool_index;
                    self.next_tool_index += 1;
                    if !item_id.is_empty() {
                        self.item_to_tool_index.insert(item_id, idx);
                    }
                    if let Some(oi) = v.get("output_index").and_then(Value::as_u64) {
                        self.output_index_to_tool.insert(oi as usize, idx);
                    }
                    events.push(CanonicalStreamEvent::ToolCallStart {
                        index: idx,
                        id: if call_id.is_empty() {
                            format!("call_{idx}")
                        } else {
                            call_id
                        },
                        name,
                        thought_signature: None,
                    });
                }
            }
            "response.custom_tool_call_input.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                    && let Some(idx) = self.resolve_tool_index(&v)
                {
                    let first = self.tool_streamed_args.insert(idx);
                    let encoded = serde_json::to_string(d).unwrap_or_else(|_| "\"\"".into());
                    let inner = &encoded[1..encoded.len() - 1];
                    let frag = if first {
                        format!("{{\"input\":\"{inner}")
                    } else {
                        inner.to_string()
                    };
                    events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                        index: idx,
                        arguments_delta: frag,
                    });
                }
            }
            "response.custom_tool_call_input.done" => {
                if let Some(idx) = self.resolve_tool_index(&v) {
                    if self.tool_streamed_args.contains(&idx) {
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: idx,
                            arguments_delta: "\"}".into(),
                        });
                    } else if let Some(inp) = v.get("input").and_then(Value::as_str) {
                        self.tool_streamed_args.insert(idx);
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: idx,
                            arguments_delta: json!({"input": inp}).to_string(),
                        });
                    }
                    if self.tool_ended.insert(idx) {
                        events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                    && let Some(idx) = self.resolve_tool_index(&v)
                {
                    self.tool_streamed_args.insert(idx);
                    events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                        index: idx,
                        arguments_delta: d.to_string(),
                    });
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(idx) = self.resolve_tool_index(&v) {
                    if !self.tool_streamed_args.contains(&idx)
                        && let Some(args) = v.get("arguments").and_then(Value::as_str)
                        && !args.is_empty()
                    {
                        self.tool_streamed_args.insert(idx);
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: idx,
                            arguments_delta: args.to_string(),
                        });
                    }
                    if self.tool_ended.insert(idx) {
                        events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                    }
                }
            }
            "response.output_text.annotation.added" => {
                if let Some(cit) = v.get("annotation").and_then(parse_responses_annotation) {
                    events.push(CanonicalStreamEvent::Citation(cit));
                }
            }
            "response.output_item.done" => {
                let item = v.get("item").unwrap_or(&Value::Null);
                let ity = item.get("type").and_then(Value::as_str).unwrap_or("");
                if ity == "web_search_call" {
                    let (id, query, hits, error_code) = parse_responses_web_search_item(item);
                    events.push(CanonicalStreamEvent::WebSearch {
                        id,
                        query,
                        hits,
                        error_code,
                    });
                } else if ity == "reasoning" {
                    if !self.has_reasoning_streamed(&v, item) {
                        let text = extract_reasoning_text(item);
                        if !text.is_empty() {
                            self.mark_reasoning_streamed(&v, Some(item));
                            events.push(CanonicalStreamEvent::ThinkingDelta(text));
                        }
                    }
                    if item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                    {
                        let mut clean_item = item.clone();
                        if let Some(m) = clean_item.as_object_mut() {
                            m.remove("content");
                            m.remove("status");
                        }
                        events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                            protocol: ProtocolKind::OpenAiResponses,
                            signature: clean_item.to_string(),
                        });
                    }
                } else if matches!(ity, "function_call" | "custom_tool_call") {
                    let existing = get_non_empty_str_val(item, &["id"])
                        .and_then(|id| self.item_to_tool_index.get(id).copied())
                        .or_else(|| self.resolve_tool_index(&v));
                    let idx = if let Some(i) = existing {
                        i
                    } else {
                        // 上游跳过 output_item.added 直接发 output_item.done 时补发 ToolCallStart
                        self.had_tool = true;
                        let i = self.next_tool_index;
                        self.next_tool_index += 1;
                        if let Some(iid) = get_non_empty_str_val(item, &["id"]) {
                            self.item_to_tool_index.insert(iid.to_string(), i);
                        }
                        if let Some(oi) = v.get("output_index").and_then(Value::as_u64) {
                            self.output_index_to_tool.insert(oi as usize, i);
                        }
                        let call_id = get_non_empty_str_val(item, &["call_id", "id"])
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_{i}"));
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: i,
                            id: call_id,
                            name: qualify_tool_name(item),
                            thought_signature: None,
                        });
                        i
                    };
                    if !self.tool_streamed_args.contains(&idx) {
                        if ity == "custom_tool_call" {
                            if let Some(inp) = item.get("input").and_then(Value::as_str) {
                                self.tool_streamed_args.insert(idx);
                                events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                    index: idx,
                                    arguments_delta: json!({"input": inp}).to_string(),
                                });
                            }
                        } else if let Some(args) = item.get("arguments").and_then(Value::as_str)
                            && !args.is_empty()
                        {
                            self.tool_streamed_args.insert(idx);
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: idx,
                                arguments_delta: args.to_string(),
                            });
                        }
                    } else if ity == "custom_tool_call" && !self.tool_ended.contains(&idx) {
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: idx,
                            arguments_delta: "\"}".into(),
                        });
                    }
                    if self.tool_ended.insert(idx) {
                        events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                let r = v.get("response").unwrap_or(&Value::Null);
                if r.get("status").and_then(Value::as_str) == Some("failed")
                    || r.get("error").is_some_and(|e| !e.is_null())
                {
                    let err_obj = r.get("error").unwrap_or(&Value::Null);
                    let err_type = get_non_empty_str_val(err_obj, &["code", "type"])
                        .unwrap_or("api_error")
                        .to_string();
                    let msg = get_non_empty_str_val(err_obj, &["message"])
                        .or_else(|| err_obj.as_str())
                        .unwrap_or("upstream error")
                        .to_string();
                    self.finished = true;
                    events.push(CanonicalStreamEvent::Error {
                        error_type: err_type,
                        message: msg,
                    });
                    return events;
                }
                self.close_open_tools(&mut events);
                let usage = parse_usage(r.get("usage"));
                let output_has_tool =
                    r.get("output")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|it| {
                                matches!(
                                    it.get("type").and_then(Value::as_str),
                                    Some("function_call" | "custom_tool_call")
                                )
                            })
                        });
                let is_incomplete = ev_type == "response.incomplete"
                    || r.get("status").and_then(Value::as_str) == Some("incomplete");
                let reason = if is_incomplete {
                    match r
                        .get("incomplete_details")
                        .and_then(|d| d.get("reason"))
                        .and_then(Value::as_str)
                    {
                        Some("content_filter") => FinishReason::ContentFilter,
                        _ => FinishReason::Length,
                    }
                } else if self.had_tool || output_has_tool {
                    FinishReason::ToolCalls
                } else {
                    FinishReason::Stop
                };
                self.finished = true;
                events.push(CanonicalStreamEvent::Finish {
                    reason,
                    usage: (!usage.is_empty()).then_some(usage),
                });
            }
            "response.failed" | "error" => {
                let err_obj = v
                    .get("response")
                    .and_then(|r| r.get("error"))
                    .filter(|e| !e.is_null())
                    .or_else(|| v.get("error").filter(|e| !e.is_null()))
                    .unwrap_or(&Value::Null);
                let error_type = get_non_empty_str_val(err_obj, &["code", "type"])
                    .or_else(|| get_non_empty_str_val(&v, &["code"]))
                    .unwrap_or("api_error")
                    .to_string();
                let msg = get_non_empty_str_val(err_obj, &["message"])
                    .or_else(|| err_obj.as_str())
                    .or_else(|| get_non_empty_str_val(&v, &["message"]))
                    .unwrap_or("upstream error")
                    .to_string();
                self.finished = true;
                events.push(CanonicalStreamEvent::Error {
                    error_type,
                    message: msg,
                });
            }
            _ => {
                // 裸 JSON 错误帧兜底（ev_type 为空但含 error 字段）
                if let Some(err_obj) = v.get("error").filter(|e| !e.is_null()) {
                    let error_type = get_non_empty_str_val(err_obj, &["code", "type"])
                        .unwrap_or("api_error")
                        .to_string();
                    let msg = get_non_empty_str_val(err_obj, &["message"])
                        .or_else(|| err_obj.as_str())
                        .unwrap_or("upstream error")
                        .to_string();
                    self.finished = true;
                    events.push(CanonicalStreamEvent::Error {
                        error_type,
                        message: msg,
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
        let mut events = Vec::new();
        self.close_open_tools(&mut events);
        events.push(CanonicalStreamEvent::Finish {
            reason: if self.had_tool {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            },
            usage: None,
        });
        events
    }
}
