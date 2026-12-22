use super::models::bound_chat_call_id;
use super::request_decode::extract_google_thought_signature;
use super::response::{
    MdCodeTracker, encode_chat_annotation, encode_finish_reason, encode_usage,
    parse_chat_annotation, parse_finish_reason, parse_usage_raw, select_primary_choice,
};
use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalStreamEvent, CanonicalUsage, FinishReason, JsonWholeTracker, LineCiter,
    PromptUsageTracker, ProtocolKind, RequestMeta, ensure_id_prefix, get_non_empty_str_val,
    is_foreign_signature_envelope, wrap_foreign_signature,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug)]
struct ActiveChatTool {
    wire_index: usize,
    out_index: usize,
    id: String,
    id_synthesized: bool,
    name: String,
    thought_signature: Option<String>,
    late_thought_signature: Option<String>,
    pending_args: String,
    started: bool,
    whole: JsonWholeTracker,
    is_complete: bool,
}

#[derive(Debug)]
struct HeldChatTool {
    wire_index: usize,
    id: String,
    name: String,
    thought_signature: Option<String>,
    args: String,
}

/// OpenAI Chat Completions 增量 SSE 解码器（支持交错并行工具调用缓冲、流内错误识别与前导 `<think>` 标签切分）。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    started: bool,
    finished: bool,
    had_tool: bool,
    active_tool: Option<ActiveChatTool>,
    held_tools: Vec<HeldChatTool>,
    next_out_tool_index: usize,
    pending_finish: Option<FinishReason>,
    usage_tracker: PromptUsageTracker,
    last_usage: Option<CanonicalUsage>,
    // 前导 <think> / <thought> / <thinking> 增量切分状态
    lead_buf: String,
    in_thought_tag: bool,
    thought_close_tag: &'static str,
    thought_code_tracker: MdCodeTracker,
    past_lead: bool,
    trim_after_thought: bool,
}

impl StreamDecoder {
    fn feed_text(&mut self, s: &str, events: &mut Vec<CanonicalStreamEvent>) {
        let mut piece = s.to_string();
        if !self.past_lead && !self.in_thought_tag {
            self.lead_buf.push_str(&piece);
            let trimmed = self.lead_buf.trim_start_matches([' ', '\t', '\r', '\n']);
            let tags = [
                ("<think>", "</think>"),
                ("<thought>", "</thought>"),
                ("<thinking>", "</thinking>"),
            ];
            if tags
                .iter()
                .any(|(open, _)| trimmed.len() < open.len() && open.starts_with(trimmed))
            {
                return;
            }
            if let Some(&(open, close)) = tags.iter().find(|(open, _)| trimmed.starts_with(open)) {
                piece = trimmed[open.len()..].to_string();
                self.lead_buf.clear();
                self.in_thought_tag = true;
                self.thought_close_tag = close;
                self.thought_code_tracker = MdCodeTracker::default();
            } else {
                self.past_lead = true;
                let flushed = std::mem::take(&mut self.lead_buf);
                if !flushed.is_empty() {
                    events.push(CanonicalStreamEvent::TextDelta(flushed));
                }
                return;
            }
        }
        if self.in_thought_tag {
            let combined = if self.lead_buf.is_empty() {
                piece
            } else {
                let mut tmp = std::mem::take(&mut self.lead_buf);
                tmp.push_str(&piece);
                tmp
            };
            let (found, hold) = self.thought_code_tracker.find_outside_code(
                &combined,
                self.thought_close_tag,
                false,
            );
            if let Some(pos) = found {
                if pos > 0 {
                    events.push(CanonicalStreamEvent::ThinkingDelta(
                        combined[..pos].to_string(),
                    ));
                }
                self.in_thought_tag = false;
                self.past_lead = true;
                self.trim_after_thought = true;
                piece = combined[pos + self.thought_close_tag.len()..].to_string();
            } else {
                // 仅保留尾部可能跨块闭合的反引号序列或标签前缀，其余已推进状态机的文本立即作为 ThinkingDelta 刷出
                let split = combined.len().saturating_sub(hold);
                if split > 0 {
                    events.push(CanonicalStreamEvent::ThinkingDelta(
                        combined[..split].to_string(),
                    ));
                }
                self.lead_buf = combined[split..].to_string();
                return;
            }
        }
        if self.trim_after_thought {
            let trimmed = piece.trim_start_matches(['\r', '\n']);
            if !trimmed.is_empty() {
                self.trim_after_thought = false;
            }
            piece = trimmed.to_string();
        }
        if !piece.is_empty() {
            events.push(CanonicalStreamEvent::TextDelta(piece));
        }
    }

    fn flush_lead_text(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        if !self.lead_buf.is_empty() {
            let leftover = std::mem::take(&mut self.lead_buf);
            if self.in_thought_tag {
                events.push(CanonicalStreamEvent::ThinkingDelta(leftover));
            } else {
                events.push(CanonicalStreamEvent::TextDelta(leftover));
            }
        }
        self.in_thought_tag = false;
        self.past_lead = true;
    }

    fn close_active_tool(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        if let Some(active) = self.active_tool.take() {
            if !active.started {
                events.push(CanonicalStreamEvent::ToolCallStart {
                    index: active.out_index,
                    id: active.id,
                    name: active.name,
                    thought_signature: active.thought_signature,
                });
                if !active.pending_args.is_empty() {
                    events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                        index: active.out_index,
                        arguments_delta: active.pending_args,
                    });
                }
            }
            events.push(CanonicalStreamEvent::ToolCallEnd {
                index: active.out_index,
            });
            if let Some(late_sig) = active.late_thought_signature {
                events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                    protocol: ProtocolKind::Gemini,
                    signature: late_sig,
                });
            }
        }
    }

    fn flush_all_tools(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        self.close_active_tool(events);
        if self.held_tools.is_empty() {
            return;
        }
        self.held_tools.sort_by_key(|h| h.wire_index);
        let held = std::mem::take(&mut self.held_tools);
        for h in held {
            let out_idx = self.next_out_tool_index;
            self.next_out_tool_index += 1;
            events.push(CanonicalStreamEvent::ToolCallStart {
                index: out_idx,
                id: if h.id.is_empty() {
                    format!("call_{out_idx}")
                } else {
                    h.id
                },
                name: h.name,
                thought_signature: h.thought_signature,
            });
            if !h.args.is_empty() {
                events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                    index: out_idx,
                    arguments_delta: h.args,
                });
            }
            events.push(CanonicalStreamEvent::ToolCallEnd { index: out_idx });
        }
    }

    fn handle_tool_delta(
        &mut self,
        wire_index: usize,
        tc: &Value,
        events: &mut Vec<CanonicalStreamEvent>,
    ) {
        let tc_id = tc.get("id").and_then(Value::as_str).unwrap_or_default();
        let func = tc.get("function").unwrap_or(&Value::Null);
        let name = func.get("name").and_then(Value::as_str).unwrap_or_default();
        let args = func
            .get("arguments")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let thought_sig = extract_google_thought_signature(tc);

        // 忽略无任何有效载荷的尾部空 tool_calls 碎片，避免伪造幽灵工具
        if tc_id.is_empty() && name.is_empty() && args.is_empty() && thought_sig.is_none() {
            return;
        }
        self.had_tool = true;

        if let Some(active) = self.active_tool.as_mut() {
            let is_new_id = !tc_id.is_empty() && !active.id_synthesized && tc_id != active.id;
            if active.wire_index == wire_index && !is_new_id {
                if active.id_synthesized && !tc_id.is_empty() {
                    active.id = tc_id.to_string();
                    active.id_synthesized = false;
                }
                if !active.started {
                    if !name.is_empty() {
                        if active.name.is_empty() {
                            active.name = name.to_string();
                        } else if name != active.name {
                            active.name.push_str(name);
                        }
                    }
                    if active.thought_signature.is_none() && thought_sig.is_some() {
                        active.thought_signature = thought_sig;
                    }
                    if !args.is_empty() {
                        active.is_complete = active.whole.feed(args);
                        active.pending_args.push_str(args);
                    }
                    if !active.name.is_empty() && !active.pending_args.is_empty() {
                        let buffered_args = std::mem::take(&mut active.pending_args);
                        active.started = true;
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: active.out_index,
                            id: active.id.clone(),
                            name: active.name.clone(),
                            thought_signature: active.thought_signature.take(),
                        });
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: active.out_index,
                            arguments_delta: buffered_args,
                        });
                    }
                } else {
                    if active.late_thought_signature.is_none() && thought_sig.is_some() {
                        active.late_thought_signature = thought_sig;
                    }
                    if !args.is_empty() {
                        active.is_complete = active.whole.feed(args);
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: active.out_index,
                            arguments_delta: args.to_string(),
                        });
                    }
                }
                return;
            }
        }

        // 2. 匹配已缓冲的交错工具调用（从后往前找同 wire_index，补收后到达的 id / name / thought_signature）
        for h in self.held_tools.iter_mut().rev() {
            if h.wire_index == wire_index {
                let is_new_id = !tc_id.is_empty() && !h.id.is_empty() && tc_id != h.id;
                if !is_new_id {
                    if h.id.is_empty() && !tc_id.is_empty() {
                        h.id = tc_id.to_string();
                    }
                    if !name.is_empty() {
                        if h.name.is_empty() {
                            h.name = name.to_string();
                        } else if name != h.name {
                            h.name.push_str(name);
                        }
                    }
                    if h.thought_signature.is_none() && thought_sig.is_some() {
                        h.thought_signature = thought_sig;
                    }
                    if !args.is_empty() {
                        h.args.push_str(args);
                    }
                    return;
                }
                break;
            }
        }

        if let Some(active) = self.active_tool.as_ref() {
            if !active.is_complete || !self.held_tools.is_empty() {
                self.held_tools.push(HeldChatTool {
                    wire_index,
                    id: tc_id.to_string(),
                    name: name.to_string(),
                    thought_signature: thought_sig,
                    args: args.to_string(),
                });
                return;
            }
            self.close_active_tool(events);
        }

        let out_index = self.next_out_tool_index;
        self.next_out_tool_index += 1;
        let id_synthesized = tc_id.is_empty();
        let id = if id_synthesized {
            format!("call_{out_index}")
        } else {
            tc_id.to_string()
        };
        let mut whole = JsonWholeTracker::default();
        let is_complete = if !args.is_empty() {
            whole.feed(args)
        } else {
            false
        };
        let emit_now = !name.is_empty() && !args.is_empty();
        let (stored_sig, pending_args) = if emit_now {
            events.push(CanonicalStreamEvent::ToolCallStart {
                index: out_index,
                id: id.clone(),
                name: name.to_string(),
                thought_signature: thought_sig,
            });
            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                index: out_index,
                arguments_delta: args.to_string(),
            });
            (None, String::new())
        } else {
            (thought_sig, args.to_string())
        };
        self.active_tool = Some(ActiveChatTool {
            wire_index,
            out_index,
            id,
            id_synthesized,
            name: name.to_string(),
            thought_signature: stored_sig,
            late_thought_signature: None,
            pending_args,
            started: emit_now,
            whole,
            is_complete,
        });
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        let data = frame.data.trim();
        if data.is_empty() {
            return Vec::new();
        }
        if data == "[DONE]" {
            return self.finish();
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        let mut events = Vec::new();

        // 识别流中内嵌或裸 JSON 错误对象
        if let Some(err_obj) = v.get("error").filter(|e| !e.is_null()) {
            self.flush_lead_text(&mut events);
            self.flush_all_tools(&mut events);
            self.finished = true;
            let error_type = get_non_empty_str_val(err_obj, &["type", "code"])
                .unwrap_or("api_error")
                .to_string();
            let message = get_non_empty_str_val(err_obj, &["message"])
                .or_else(|| err_obj.as_str())
                .unwrap_or("upstream error")
                .to_string();
            events.push(CanonicalStreamEvent::Error {
                error_type,
                message,
            });
            return events;
        }

        if !self.started {
            self.started = true;
            events.push(CanonicalStreamEvent::Start {
                id: get_non_empty_str_val(&v, &["id"]).map(str::to_string),
                model: get_non_empty_str_val(&v, &["model"]).map(str::to_string),
            });
        }
        if let Some(raw) = parse_usage_raw(v.get("usage").filter(|u| !u.is_null())) {
            let prompt_total = if raw.total_prompt_includes_cache {
                raw.prompt_tokens
            } else {
                raw.prompt_tokens
                    .saturating_add(raw.cached_tokens.unwrap_or(0))
                    .saturating_add(raw.cache_write_tokens.unwrap_or(0))
            };
            let u = self.usage_tracker.fit(
                prompt_total,
                raw.output_tokens,
                raw.total_tokens,
                raw.cached_tokens,
                raw.cache_write_tokens,
                raw.reasoning_tokens,
            );
            if !u.is_empty() {
                self.last_usage = Some(u);
                events.push(CanonicalStreamEvent::Usage(u));
            }
        }
        if let Some(choice) = select_primary_choice(&v) {
            if let Some(delta) = choice.get("delta") {
                if let Some(r) = get_non_empty_str_val(
                    delta,
                    &["reasoning_content", "reasoning", "reasoning_text"],
                ) {
                    if !self.in_thought_tag {
                        self.flush_lead_text(&mut events);
                    }
                    events.push(CanonicalStreamEvent::ThinkingDelta(r.to_string()));
                }
                let is_google_thought = delta
                    .get("extra_content")
                    .and_then(|e| e.get("google"))
                    .and_then(|g| g.get("thought"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                match delta.get("content") {
                    Some(Value::String(c)) if !c.is_empty() => {
                        if is_google_thought {
                            self.flush_lead_text(&mut events);
                            events.push(CanonicalStreamEvent::ThinkingDelta(c.clone()));
                        } else {
                            self.feed_text(c, &mut events);
                        }
                    }
                    Some(Value::Array(arr)) => {
                        for item in arr {
                            let ty = item.get("type").and_then(Value::as_str).unwrap_or("text");
                            match ty {
                                "thinking" => {
                                    if let Some(t) =
                                        get_non_empty_str_val(item, &["thinking", "text"])
                                    {
                                        self.flush_lead_text(&mut events);
                                        events.push(CanonicalStreamEvent::ThinkingDelta(
                                            t.to_string(),
                                        ));
                                    }
                                }
                                _ => {
                                    if let Some(t) = item.get("text").and_then(Value::as_str)
                                        && !t.is_empty()
                                    {
                                        self.feed_text(t, &mut events);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                if let Some(refusal) = delta
                    .get("refusal")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    // refusal 直接作为文本输出，避免误入 <think> 缓冲
                    self.flush_lead_text(&mut events);
                    events.push(CanonicalStreamEvent::TextDelta(refusal.to_string()));
                }
                if let Some(anns) = delta.get("annotations").and_then(Value::as_array) {
                    for ann in anns {
                        if let Some(cit) = parse_chat_annotation(ann) {
                            events.push(CanonicalStreamEvent::Citation(cit));
                        }
                    }
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                    if !tcs.is_empty() {
                        self.flush_lead_text(&mut events);
                    }
                    for (pos, tc) in tcs.iter().enumerate() {
                        let idx = tc
                            .get("index")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize)
                            .unwrap_or(pos);
                        self.handle_tool_delta(idx, tc, &mut events);
                    }
                }
            }
            if let Some(fr) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.flush_lead_text(&mut events);
                self.flush_all_tools(&mut events);
                let mut parsed = parse_finish_reason(Some(fr));
                if self.had_tool && parsed == FinishReason::Stop {
                    parsed = FinishReason::ToolCalls;
                }
                // 延迟到尾部 usage 块或 [DONE] 再发 Finish，确保 stream_options.include_usage 不丢失
                self.pending_finish = Some(parsed);
            }
        }
        events
    }

    pub fn finish(&mut self) -> Vec<CanonicalStreamEvent> {
        let mut events = Vec::new();
        self.flush_lead_text(&mut events);
        self.flush_all_tools(&mut events);
        if !self.finished {
            self.finished = true;
            let mut reason = self.pending_finish.take().unwrap_or(FinishReason::Stop);
            if self.had_tool && reason == FinishReason::Stop {
                reason = FinishReason::ToolCalls;
            }
            events.push(CanonicalStreamEvent::Finish {
                reason,
                usage: self.last_usage,
            });
        }
        events
    }
}

/// OpenAI Chat Completions 增量 SSE 编码器。
pub struct StreamEncoder {
    id: String,
    model: String,
    sent_role: bool,
    had_tool: bool,
    finished: bool,
    tool_sent_args: BTreeMap<usize, bool>,
    pending_anth_sig: String,
    attached_anth_sig: bool,
    first_unsigned_tool_index: Option<usize>,
    citer: LineCiter,
    annotations: Vec<Value>,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: ensure_id_prefix(&meta.response_id, "chatcmpl-", "chatcmpl-zenpie"),
            model: meta.inbound_model,
            sent_role: false,
            had_tool: false,
            finished: false,
            tool_sent_args: BTreeMap::new(),
            pending_anth_sig: String::new(),
            attached_anth_sig: false,
            first_unsigned_tool_index: None,
            citer: LineCiter::default(),
            annotations: Vec::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn flush_citer(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some((chunk, cits)) = self.citer.flush() {
            if !chunk.is_empty() {
                self.ensure_role(out);
                out.push(self.chunk_json(json!({"content": chunk}), None));
            }
            for c in &cits {
                self.annotations.push(encode_chat_annotation(c));
            }
        }
    }

    fn flush_argless_tools(&mut self, out: &mut Vec<Vec<u8>>) {
        let open: Vec<usize> = self
            .tool_sent_args
            .iter()
            .filter_map(|(&idx, &sent)| (!sent).then_some(idx))
            .collect();
        for idx in open {
            self.tool_sent_args.insert(idx, true);
            out.push(self.chunk_json(
                json!({
                    "tool_calls": [{
                        "index": idx,
                        "function": {"arguments": "{}"},
                    }]
                }),
                None,
            ));
        }
    }

    fn chunk_json(&self, delta: Value, finish_reason: Option<&str>) -> Vec<u8> {
        let payload = json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": 0,
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }],
        });
        format_sse(None, &payload.to_string())
    }

    fn ensure_role(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.sent_role {
            self.sent_role = true;
            out.push(self.chunk_json(json!({"role": "assistant", "content": ""}), None));
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                if !self.sent_role {
                    if let Some(i) = id.filter(|s| !s.is_empty()) {
                        self.id = ensure_id_prefix(&i, "chatcmpl-", &self.id);
                    }
                    if self.model.is_empty()
                        && let Some(m) = model
                    {
                        self.model = m;
                    }
                }
                self.ensure_role(&mut out);
            }
            CanonicalStreamEvent::TextDelta(t) => {
                if !t.is_empty() {
                    for (chunk, cits) in self.citer.feed(&t) {
                        if !chunk.is_empty() {
                            self.ensure_role(&mut out);
                            out.push(self.chunk_json(json!({"content": chunk}), None));
                        }
                        for c in &cits {
                            self.annotations.push(encode_chat_annotation(c));
                        }
                    }
                }
            }
            CanonicalStreamEvent::WebSearch { hits, .. } => {
                self.flush_citer(&mut out);
                self.citer.arm(&hits);
            }
            CanonicalStreamEvent::Citation(cit) => {
                self.annotations.push(encode_chat_annotation(&cit));
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if !t.is_empty() {
                    self.flush_citer(&mut out);
                    self.ensure_role(&mut out);
                    out.push(self.chunk_json(json!({"reasoning_content": t}), None));
                }
            }
            CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if protocol == ProtocolKind::Anthropic
                    && !signature.is_empty()
                    && !is_foreign_signature_envelope(&signature)
                {
                    self.pending_anth_sig.push_str(&signature);
                }
            }
            CanonicalStreamEvent::RedactedThinking { .. } => {}
            CanonicalStreamEvent::ToolCallStart {
                index,
                id,
                name,
                thought_signature,
            } => {
                self.flush_citer(&mut out);
                self.had_tool = true;
                self.tool_sent_args.insert(index, false);
                self.ensure_role(&mut out);
                let mut tc = json!({
                    "index": index,
                    "id": bound_chat_call_id(&id),
                    "type": "function",
                    "function": {"name": name, "arguments": ""},
                });
                let effective_sig = match thought_signature.filter(|s| !s.is_empty()) {
                    Some(sig) => Some(sig),
                    None if !self.pending_anth_sig.is_empty() && !self.attached_anth_sig => {
                        self.attached_anth_sig = true;
                        Some(wrap_foreign_signature(
                            ProtocolKind::Anthropic,
                            &std::mem::take(&mut self.pending_anth_sig),
                        ))
                    }
                    None => {
                        if self.first_unsigned_tool_index.is_none() {
                            self.first_unsigned_tool_index = Some(index);
                        }
                        None
                    }
                };
                if let Some(sig) = effective_sig {
                    tc["extra_content"] = json!({"google": {"thought_signature": sig}});
                }
                out.push(self.chunk_json(json!({"tool_calls": [tc]}), None));
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if !arguments_delta.is_empty() {
                    self.tool_sent_args.insert(index, true);
                    self.ensure_role(&mut out);
                    out.push(self.chunk_json(
                        json!({
                            "tool_calls": [{
                                "index": index,
                                "function": {"arguments": arguments_delta},
                            }]
                        }),
                        None,
                    ));
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                if self.tool_sent_args.remove(&index) == Some(false) {
                    self.ensure_role(&mut out);
                    out.push(self.chunk_json(
                        json!({
                            "tool_calls": [{
                                "index": index,
                                "function": {"arguments": "{}"},
                            }]
                        }),
                        None,
                    ));
                }
            }
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                self.flush_citer(&mut out);
                self.finished = true;
                self.ensure_role(&mut out);
                self.flush_argless_tools(&mut out);
                if !self.pending_anth_sig.is_empty()
                    && !self.attached_anth_sig
                    && let Some(tool_idx) = self.first_unsigned_tool_index
                {
                    self.attached_anth_sig = true;
                    let wrapped = wrap_foreign_signature(
                        ProtocolKind::Anthropic,
                        &std::mem::take(&mut self.pending_anth_sig),
                    );
                    out.push(self.chunk_json(
                        json!({
                            "tool_calls": [{
                                "index": tool_idx,
                                "extra_content": {"google": {"thought_signature": wrapped}},
                            }]
                        }),
                        None,
                    ));
                }
                let final_reason = if self.had_tool && reason == FinishReason::Stop {
                    FinishReason::ToolCalls
                } else {
                    reason
                };
                let final_delta = if self.annotations.is_empty() {
                    json!({})
                } else {
                    json!({"annotations": std::mem::take(&mut self.annotations)})
                };
                out.push(self.chunk_json(final_delta, Some(encode_finish_reason(final_reason))));
                if !self.usage.is_empty() {
                    let u_chunk = json!({
                        "id": self.id,
                        "object": "chat.completion.chunk",
                        "created": 0,
                        "model": self.model,
                        "choices": [],
                        "usage": encode_usage(self.usage),
                    });
                    out.push(format_sse(None, &u_chunk.to_string()));
                }
                out.push(format_sse(None, "[DONE]"));
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                let payload = json!({"error": {"type": error_type, "message": message}});
                out.push(format_sse(None, &payload.to_string()));
                out.push(format_sse(None, "[DONE]"));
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
        json!({
            "id": self.id,
            "model": self.model,
            "sent_role": self.sent_role,
            "had_tool": self.had_tool,
            "finished": self.finished,
            "pending_anth_sig": self.pending_anth_sig,
            "attached_anth_sig": self.attached_anth_sig,
            "first_unsigned_tool_index": self.first_unsigned_tool_index,
            "citer": self.citer.to_json(),
            "annotations": self.annotations,
            "usage": self.usage.to_json(),
        })
    }

    #[inline(never)]
    pub(crate) fn from_snapshot(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        Some(Self {
            id: obj.get("id")?.as_str()?.to_string(),
            model: obj.get("model")?.as_str()?.to_string(),
            sent_role: obj.get("sent_role")?.as_bool()?,
            had_tool: obj.get("had_tool")?.as_bool()?,
            finished: obj.get("finished")?.as_bool()?,
            tool_sent_args: BTreeMap::new(),
            pending_anth_sig: obj
                .get("pending_anth_sig")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            attached_anth_sig: obj
                .get("attached_anth_sig")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            first_unsigned_tool_index: obj
                .get("first_unsigned_tool_index")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            citer: obj
                .get("citer")
                .map(LineCiter::from_json)
                .unwrap_or_default(),
            annotations: obj
                .get("annotations")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            usage: obj
                .get("usage")
                .map(CanonicalUsage::from_json)
                .unwrap_or_default(),
        })
    }
}
