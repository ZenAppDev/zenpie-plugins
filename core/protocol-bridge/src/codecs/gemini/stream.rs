use super::response::{
    encode_finish_reason, encode_gemini_grounding, encode_usage, parse_finish_reason,
    parse_gemini_grounding, parse_usage_raw,
};
use super::{decode_gemini_func_name, gemini_func_name, synth_gemini_call_id};
use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalSearchHit, CanonicalStreamEvent, CanonicalUsage, FinishReason, PromptUsageTracker,
    ProtocolKind, RequestMeta, arguments_to_string, get_non_empty_str_val, parse_arguments_object,
    wrap_foreign_signature,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Google Gemini 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    started: bool,
    finished: bool,
    had_tool: bool,
    emitted_grounding: bool,
    resp_id: String,
    next_tool_index: usize,
    pending_finish: Option<FinishReason>,
    usage_tracker: PromptUsageTracker,
    last_usage: Option<CanonicalUsage>,
}

impl StreamDecoder {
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
        let mut events = Vec::new();

        // 解包数组包裹 `[{"error":...}]` 与 Code Assist `{response: {...}}` 信封
        let unwrapped = match &v {
            Value::Array(arr) if !arr.is_empty() => &arr[0],
            other => other,
        };
        let root = unwrapped
            .get("response")
            .filter(|x| x.is_object())
            .unwrap_or(unwrapped);

        // 识别流内 JSON 错误（含数组包裹与 Code Assist 嵌套错误）
        if let Some(err) = unwrapped
            .get("error")
            .filter(|e| !e.is_null())
            .or_else(|| root.get("error").filter(|e| !e.is_null()))
        {
            self.finished = true;
            let error_type = get_non_empty_str_val(err, &["status", "type", "code"])
                .unwrap_or("api_error")
                .to_string();
            let message = get_non_empty_str_val(err, &["message"])
                .or_else(|| err.as_str())
                .unwrap_or("upstream error")
                .to_string();
            events.push(CanonicalStreamEvent::Error {
                error_type,
                message,
            });
            return events;
        }

        if let Some(rid) = get_non_empty_str_val(root, &["responseId", "response_id"])
            && self.resp_id.is_empty()
        {
            self.resp_id = rid.to_string();
        }

        if !self.started {
            self.started = true;
            events.push(CanonicalStreamEvent::Start {
                id: (!self.resp_id.is_empty()).then(|| self.resp_id.clone()),
                model: get_non_empty_str_val(root, &["modelVersion", "model_version"])
                    .map(str::to_string),
            });
        }
        if let Some(raw) = parse_usage_raw(
            root.get("usageMetadata")
                .or_else(|| root.get("usage_metadata")),
        ) {
            let u = self.usage_tracker.fit_split_output(
                raw.prompt,
                raw.candidates,
                raw.thoughts,
                raw.total_tokens,
                raw.cached,
            );
            if !u.is_empty() {
                self.last_usage = Some(u);
                events.push(CanonicalStreamEvent::Usage(u));
            }
        }
        if root
            .get("promptFeedback")
            .or_else(|| root.get("prompt_feedback"))
            .and_then(|pf| get_non_empty_str_val(pf, &["blockReason", "block_reason"]))
            .is_some_and(|r| r != "BLOCK_REASON_UNSPECIFIED")
        {
            self.pending_finish = Some(FinishReason::ContentFilter);
        }
        if let Some(cand) = root
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            if let Some(parts) = cand
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for p in parts {
                    let is_thought = p.get("thought").and_then(Value::as_bool).unwrap_or(false);
                    let part_sig =
                        get_non_empty_str_val(p, &["thoughtSignature", "thought_signature"])
                            .map(str::to_string);
                    if let Some(t) = p.get("text").and_then(Value::as_str) {
                        if is_thought {
                            if !t.is_empty() {
                                events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                            }
                            if let Some(sig) = part_sig {
                                events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                    protocol: ProtocolKind::Gemini,
                                    signature: sig,
                                });
                            }
                        } else {
                            if !t.is_empty() {
                                events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                            }
                            if let Some(sig) = part_sig {
                                events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                    protocol: ProtocolKind::Gemini,
                                    signature: sig,
                                });
                            }
                        }
                    } else if is_thought && let Some(sig) = part_sig {
                        events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                            protocol: ProtocolKind::Gemini,
                            signature: sig,
                        });
                    } else if let Some(inline) =
                        p.get("inlineData").or_else(|| p.get("inline_data"))
                    {
                        let media_type = inline
                            .get("mimeType")
                            .or_else(|| inline.get("mime_type"))
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        let data = inline
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !data.is_empty() && media_type.to_ascii_lowercase().starts_with("image/")
                        {
                            events.push(CanonicalStreamEvent::TextDelta(format!(
                                "![image](data:{media_type};base64,{data})"
                            )));
                        }
                    } else if let Some(fc) =
                        p.get("functionCall").or_else(|| p.get("function_call"))
                    {
                        self.had_tool = true;
                        let idx = self.next_tool_index;
                        self.next_tool_index += 1;
                        let id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| synth_gemini_call_id(&self.resp_id, idx));
                        let name = decode_gemini_func_name(
                            fc.get("name").and_then(Value::as_str).unwrap_or_default(),
                        );
                        let args = arguments_to_string(fc.get("args").unwrap_or(&json!({})));
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: idx,
                            id,
                            name,
                            thought_signature: part_sig,
                        });
                        if !args.is_empty() {
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: idx,
                                arguments_delta: args,
                            });
                        }
                        events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                    }
                }
            }
            if !self.emitted_grounding
                && let Some(gm) = cand
                    .get("groundingMetadata")
                    .or_else(|| cand.get("grounding_metadata"))
                && let Some((queries, hits)) = parse_gemini_grounding(gm)
            {
                self.emitted_grounding = true;
                let query = queries.first().cloned().unwrap_or_default();
                let count = queries.len().max(usize::from(!hits.is_empty())) as u64;
                if count > 0 {
                    let mut u = self.last_usage.unwrap_or_default();
                    u.web_search_requests =
                        Some(u.web_search_requests.map_or(count, |p| p.max(count)));
                    self.last_usage = Some(u);
                }
                events.push(CanonicalStreamEvent::WebSearch {
                    id: format!("srvtoolu_gm_{}", self.resp_id),
                    query,
                    hits,
                    error_code: None,
                });
            }
            if let Some(fr) = get_non_empty_str_val(cand, &["finishReason", "finish_reason"]) {
                // ProtoJSON 尾部 usage 帧常带默认 FINISH_REASON_UNSPECIFIED，不得覆写已捕获的真实结束原因
                if fr != "FINISH_REASON_UNSPECIFIED" || self.pending_finish.is_none() {
                    let mut reason = parse_finish_reason(Some(fr));
                    if self.had_tool && reason == FinishReason::Stop {
                        reason = FinishReason::ToolCalls;
                    }
                    self.pending_finish = Some(reason);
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
        let mut reason = self.pending_finish.take().unwrap_or(FinishReason::Stop);
        if self.had_tool && reason == FinishReason::Stop {
            reason = FinishReason::ToolCalls;
        }
        vec![CanonicalStreamEvent::Finish {
            reason,
            usage: self.last_usage,
        }]
    }
}

struct PendingGeminiTool {
    id: String,
    name: String,
    thought_signature: Option<String>,
    args_buf: String,
}

pub struct StreamEncoder {
    id: String,
    model: String,
    finished: bool,
    pending_anth_sig: String,
    pending_tools: BTreeMap<usize, PendingGeminiTool>,
    grounding_queries: Vec<String>,
    grounding_hits: Vec<CanonicalSearchHit>,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: if meta.response_id.is_empty() {
                "resp_zenpie".into()
            } else {
                meta.response_id
            },
            model: meta.inbound_model,
            finished: false,
            pending_anth_sig: String::new(),
            pending_tools: BTreeMap::new(),
            grounding_queries: Vec::new(),
            grounding_hits: Vec::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn flush_pending_anth_sig(&mut self, out: &mut Vec<Vec<u8>>) {
        if self.pending_anth_sig.is_empty() {
            return;
        }
        let raw_sig = std::mem::take(&mut self.pending_anth_sig);
        let wire_sig = wrap_foreign_signature(ProtocolKind::Anthropic, &raw_sig);
        let chunk = json!({
            "candidates": [{
                "index": 0,
                "content": {
                    "role": "model",
                    "parts": [{"text": "", "thought": true, "thoughtSignature": wire_sig}]
                },
            }],
            "modelVersion": self.model,
            "responseId": self.id,
        });
        out.push(format_sse(None, &chunk.to_string()));
    }

    fn flush_tool(&mut self, index: usize, out: &mut Vec<Vec<u8>>) {
        if let Some(tool) = self.pending_tools.remove(&index) {
            let args = parse_arguments_object(&Value::String(tool.args_buf));
            let mut fc = json!({
                "name": gemini_func_name(&tool.name),
                "args": args,
            });
            if !tool.id.is_empty() {
                fc["id"] = json!(tool.id);
            }
            let mut part = json!({ "functionCall": fc });
            if let Some(sig) = tool.thought_signature.filter(|s| !s.is_empty()) {
                part["thoughtSignature"] = json!(sig);
            }
            let chunk = json!({
                "candidates": [{
                    "index": 0,
                    "content": {
                        "role": "model",
                        "parts": [part],
                    }
                }],
                "modelVersion": self.model,
                "responseId": self.id,
            });
            out.push(format_sse(None, &chunk.to_string()));
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                if let Some(i) = id.filter(|s| !s.is_empty()) {
                    self.id = i;
                }
                if self.model.is_empty()
                    && let Some(m) = model
                {
                    self.model = m;
                }
            }
            CanonicalStreamEvent::TextDelta(t) => {
                if !t.is_empty() {
                    self.flush_pending_anth_sig(&mut out);
                    let chunk = json!({
                        "candidates": [{
                            "index": 0,
                            "content": {"role": "model", "parts": [{"text": t}]},
                        }],
                        "modelVersion": self.model,
                        "responseId": self.id,
                    });
                    out.push(format_sse(None, &chunk.to_string()));
                }
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if !t.is_empty() {
                    self.flush_pending_anth_sig(&mut out);
                    let chunk = json!({
                        "candidates": [{
                            "index": 0,
                            "content": {"role": "model", "parts": [{"text": t, "thought": true}]},
                        }],
                        "modelVersion": self.model,
                        "responseId": self.id,
                    });
                    out.push(format_sse(None, &chunk.to_string()));
                }
            }
            CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if !signature.is_empty() {
                    if protocol == ProtocolKind::Anthropic {
                        self.pending_anth_sig.push_str(&signature);
                    } else {
                        self.flush_pending_anth_sig(&mut out);
                        let wire_sig = if protocol == ProtocolKind::Gemini {
                            signature
                        } else {
                            wrap_foreign_signature(protocol, &signature)
                        };
                        let chunk = json!({
                            "candidates": [{
                                "index": 0,
                                "content": {
                                    "role": "model",
                                    "parts": [{"text": "", "thought": true, "thoughtSignature": wire_sig}]
                                },
                            }],
                            "modelVersion": self.model,
                            "responseId": self.id,
                        });
                        out.push(format_sse(None, &chunk.to_string()));
                    }
                }
            }
            CanonicalStreamEvent::RedactedThinking { .. } => {}
            CanonicalStreamEvent::ToolCallStart {
                index,
                id,
                name,
                thought_signature,
            } => {
                self.flush_pending_anth_sig(&mut out);
                if self.pending_tools.contains_key(&index) {
                    self.flush_tool(index, &mut out);
                }
                self.pending_tools.insert(
                    index,
                    PendingGeminiTool {
                        id,
                        name,
                        thought_signature,
                        args_buf: String::new(),
                    },
                );
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if let Some(entry) = self.pending_tools.get_mut(&index) {
                    entry.args_buf.push_str(&arguments_delta);
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                self.flush_tool(index, &mut out);
            }
            CanonicalStreamEvent::WebSearch { query, hits, .. } => {
                if !query.is_empty() && !self.grounding_queries.contains(&query) {
                    self.grounding_queries.push(query);
                }
                for h in hits {
                    if !h.url.is_empty()
                        && !self
                            .grounding_hits
                            .iter()
                            .any(|existing| existing.url == h.url)
                    {
                        self.grounding_hits.push(h);
                    }
                }
            }
            CanonicalStreamEvent::Citation(_) => {}
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                self.flush_pending_anth_sig(&mut out);
                let remaining: Vec<usize> = self.pending_tools.keys().copied().collect();
                for idx in remaining {
                    self.flush_tool(idx, &mut out);
                }
                self.finished = true;
                let mut cand = json!({
                    "index": 0,
                    "content": {"role": "model", "parts": []},
                    "finishReason": encode_finish_reason(reason),
                });
                if let Some(gm) =
                    encode_gemini_grounding(&self.grounding_queries, &self.grounding_hits)
                {
                    cand["groundingMetadata"] = gm;
                }
                let mut chunk = json!({
                    "candidates": [cand],
                    "modelVersion": self.model,
                    "responseId": self.id,
                });
                if !self.usage.is_empty() {
                    chunk["usageMetadata"] = encode_usage(self.usage);
                }
                out.push(format_sse(None, &chunk.to_string()));
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                self.pending_anth_sig.clear();
                self.pending_tools.clear();
                let (code, status) = match error_type.to_ascii_lowercase().as_str() {
                    "invalid_request_error" | "invalid_argument" => (400, "INVALID_ARGUMENT"),
                    "authentication_error" | "unauthenticated" => (401, "UNAUTHENTICATED"),
                    "permission_error" | "permission_denied" => (403, "PERMISSION_DENIED"),
                    "not_found_error" | "not_found" => (404, "NOT_FOUND"),
                    "rate_limit_error" | "rate_limit_exceeded" | "resource_exhausted" => {
                        (429, "RESOURCE_EXHAUSTED")
                    }
                    "overloaded_error" | "unavailable" => (503, "UNAVAILABLE"),
                    _ => (500, "INTERNAL"),
                };
                let chunk = json!({
                    "error": {"code": code, "message": message, "status": status}
                });
                out.push(format_sse(None, &chunk.to_string()));
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        self.encode_event(CanonicalStreamEvent::Finish {
            reason: FinishReason::Stop,
            usage: None,
        })
    }

    #[inline(never)]
    pub(crate) fn snapshot(&self) -> Value {
        json!({
            "id": self.id,
            "model": self.model,
            "finished": self.finished,
            "pending_anth_sig": self.pending_anth_sig,
            "queries": self.grounding_queries,
            "hits": self.grounding_hits.iter().map(CanonicalSearchHit::to_json).collect::<Vec<_>>(),
            "usage": self.usage.to_json(),
        })
    }

    #[inline(never)]
    pub(crate) fn from_snapshot(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        Some(Self {
            id: obj.get("id")?.as_str()?.to_string(),
            model: obj.get("model")?.as_str()?.to_string(),
            finished: obj.get("finished")?.as_bool()?,
            pending_anth_sig: obj
                .get("pending_anth_sig")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            pending_tools: BTreeMap::new(),
            grounding_queries: obj
                .get("queries")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            grounding_hits: obj
                .get("hits")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(CanonicalSearchHit::from_json).collect())
                .unwrap_or_default(),
            usage: obj
                .get("usage")
                .map(CanonicalUsage::from_json)
                .unwrap_or_default(),
        })
    }
}
