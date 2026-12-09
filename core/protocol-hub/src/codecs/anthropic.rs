//! Anthropic Messages (`POST /v1/messages`) 编解码器与增量 SSE 状态机。

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalError, CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse,
    CanonicalResponseFormat, CanonicalStreamEvent, CanonicalThinking, CanonicalTool,
    CanonicalToolChoice, CanonicalUsage, FinishReason, ImageSource, RequestMeta, Role, WarningSink,
    arguments_to_string, parse_arguments_object,
};

/// Anthropic 规范要求 `max_tokens` 为必填正整数；源请求缺省时使用的安全默认值。
const DEFAULT_ANTHROPIC_MAX_TOKENS: u64 = 4096;

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body
        .as_object()
        .ok_or_else(|| PluginError::invalid_input("anthropic request must be a JSON object"))?;

    if obj.get("cache_control").is_some() {
        warnings.warn_or_reject(
            "dropped:cache_control",
            "anthropic cache_control cannot be mapped losslessly",
        )?;
    }
    if obj.get("service_tier").is_some() {
        warnings.warn_or_reject(
            "dropped:service_tier",
            "anthropic service_tier is provider-specific",
        )?;
    }

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_model)
        .to_string();
    let stream = obj
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(fallback_stream);

    let mut system = Vec::new();
    match obj.get("system") {
        Some(Value::String(s)) if !s.is_empty() => system.push(s.clone()),
        Some(Value::Array(blocks)) => {
            for b in blocks {
                if b.get("cache_control").is_some() {
                    warnings.warn_or_reject(
                        "dropped:cache_control",
                        "anthropic system block cache_control cannot be mapped losslessly",
                    )?;
                }
                if let Some(t) = b.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    system.push(t.to_string());
                }
            }
        }
        _ => {}
    }

    let mut messages = Vec::new();
    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for msg in arr {
            let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            let role = if role_str == "assistant" {
                Role::Assistant
            } else {
                Role::User
            };
            let mut parts = Vec::new();
            match msg.get("content") {
                Some(Value::String(s)) if !s.is_empty() => {
                    parts.push(CanonicalPart::Text(s.clone()));
                }
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        if b.get("cache_control").is_some() {
                            warnings.warn_or_reject(
                                "dropped:cache_control",
                                "anthropic message block cache_control cannot be mapped losslessly",
                            )?;
                        }
                        let ty = b.get("type").and_then(Value::as_str).unwrap_or("text");
                        match ty {
                            "text" => {
                                if let Some(t) = b.get("text").and_then(Value::as_str) {
                                    parts.push(CanonicalPart::Text(t.to_string()));
                                }
                            }
                            "image" => {
                                if let Some(src) = b.get("source") {
                                    let sty = src.get("type").and_then(Value::as_str).unwrap_or("");
                                    if sty == "base64" {
                                        let media_type = src
                                            .get("media_type")
                                            .and_then(Value::as_str)
                                            .unwrap_or("image/png")
                                            .to_string();
                                        let data = src
                                            .get("data")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default()
                                            .to_string();
                                        parts.push(CanonicalPart::Image(ImageSource::Base64 {
                                            media_type,
                                            data,
                                        }));
                                    } else if sty == "url"
                                        && let Some(u) = src.get("url").and_then(Value::as_str)
                                    {
                                        parts.push(CanonicalPart::Image(ImageSource::Url(
                                            u.to_string(),
                                        )));
                                    }
                                }
                            }
                            "thinking" => {
                                let text = b
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let signature = b
                                    .get("signature")
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                parts.push(CanonicalPart::Thinking {
                                    text,
                                    signature,
                                    sealed: None,
                                });
                            }
                            "redacted_thinking" => {
                                warnings.warn_or_reject(
                                    "dropped:redacted_thinking",
                                    "anthropic redacted_thinking cannot be decoded across vendors",
                                )?;
                            }
                            "tool_use" => {
                                let id = b
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("toolu_0")
                                    .to_string();
                                let name = b
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let arguments =
                                    parse_arguments_object(b.get("input").unwrap_or(&Value::Null));
                                parts.push(CanonicalPart::ToolCall {
                                    id,
                                    name,
                                    arguments,
                                    thought_signature: None,
                                });
                            }
                            "tool_result" => {
                                let call_id = b
                                    .get("tool_use_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("toolu_0")
                                    .to_string();
                                let content = extract_tool_result_content(b.get("content"));
                                let is_error =
                                    b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                                parts.push(CanonicalPart::ToolResult {
                                    call_id,
                                    name: None,
                                    content,
                                    images: Vec::new(),
                                    is_error,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            if !parts.is_empty() {
                messages.push(CanonicalMessage { role, parts });
            }
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            if t.get("cache_control").is_some() {
                warnings.warn_or_reject(
                    "dropped:cache_control",
                    "anthropic tool cache_control cannot be mapped losslessly",
                )?;
            }
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let parameters = t
                .get("input_schema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            tools.push(CanonicalTool {
                name: name.to_string(),
                description,
                parameters,
                strict: None,
            });
        }
    }

    let tool_choice = obj.get("tool_choice").and_then(|tc| {
        let ty = tc.get("type").and_then(Value::as_str)?;
        match ty {
            "auto" => Some(CanonicalToolChoice::Auto),
            "none" => Some(CanonicalToolChoice::None),
            "any" => Some(CanonicalToolChoice::Required),
            "tool" => tc
                .get("name")
                .and_then(Value::as_str)
                .map(|n| CanonicalToolChoice::Named(n.to_string())),
            _ => None,
        }
    });

    let max_tokens = obj.get("max_tokens").and_then(Value::as_u64);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);
    let top_k = obj.get("top_k").and_then(Value::as_u64);
    let stop = obj
        .get("stop_sequences")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let thinking = obj.get("thinking").map(|t| {
        let ty = t.get("type").and_then(Value::as_str).unwrap_or("disabled");
        CanonicalThinking {
            enabled: ty == "enabled",
            budget_tokens: t.get("budget_tokens").and_then(Value::as_u64),
            effort: None,
        }
    });

    Ok(CanonicalRequest {
        model,
        system,
        messages,
        tools,
        tool_choice,
        parallel_tool_calls: None,
        stream,
        max_tokens,
        temperature,
        top_p,
        top_k,
        stop,
        thinking,
        response_format: None,
    })
}

fn extract_tool_result_content(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let mut out_msgs: Vec<Value> = Vec::new();
    for msg in &req.messages {
        let role_str = match msg.role {
            Role::Assistant => "assistant",
            Role::User | Role::Tool => "user",
        };
        let mut blocks = Vec::new();
        for p in &msg.parts {
            match p {
                CanonicalPart::Text(t) => {
                    blocks.push(json!({"type": "text", "text": t}));
                }
                CanonicalPart::Image(src) => match src {
                    ImageSource::Base64 { media_type, data } => {
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": media_type,
                                "data": data,
                            }
                        }));
                    }
                    ImageSource::Url(u) => {
                        blocks.push(json!({
                            "type": "image",
                            "source": {"type": "url", "url": u},
                        }));
                    }
                },
                CanonicalPart::File(src) => {
                    blocks.push(json!({"type": "text", "text": src.attachment_text()}));
                }
                CanonicalPart::Thinking {
                    text, signature, ..
                } => {
                    if let Some(sig) = signature {
                        blocks.push(json!({
                            "type": "thinking",
                            "thinking": text,
                            "signature": sig,
                        }));
                    } else {
                        warnings.warn_or_reject(
                            "dropped:thinking.unsigned_block",
                            "anthropic requires cryptographic signature on historical thinking blocks",
                        )?;
                    }
                }
                CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } => {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": arguments,
                    }));
                }
                CanonicalPart::ToolResult {
                    call_id,
                    content,
                    is_error,
                    ..
                } => {
                    let mut b = json!({
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": content,
                    });
                    if *is_error {
                        b["is_error"] = json!(true);
                    }
                    blocks.push(b);
                }
            }
        }
        if blocks.is_empty() {
            continue;
        }
        // Anthropic 要求同角色连续消息合并（尤其是多条 tool_result）
        if let Some(last) = out_msgs.last_mut()
            && last.get("role").and_then(Value::as_str) == Some(role_str)
            && let Some(prev_blocks) = last.get_mut("content").and_then(Value::as_array_mut)
        {
            prev_blocks.extend(blocks);
            continue;
        }
        out_msgs.push(json!({"role": role_str, "content": blocks}));
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert(
        "max_tokens".into(),
        json!(req.max_tokens.unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS)),
    );
    body.insert("messages".into(), Value::Array(out_msgs));
    body.insert("stream".into(), json!(req.stream));
    if let Some(sys) = req.merged_system(warnings) {
        body.insert("system".into(), json!(sys));
    }
    if let Some(t) = req.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if let Some(p) = req.top_p {
        body.insert("top_p".into(), json!(p));
    }
    if let Some(k) = req.top_k {
        body.insert("top_k".into(), json!(k));
    }
    if !req.stop.is_empty() {
        body.insert("stop_sequences".into(), json!(req.stop));
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut o = json!({
                    "name": t.name,
                    "input_schema": t.parameters,
                });
                if let Some(d) = &t.description {
                    o["description"] = json!(d);
                }
                o
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(tc) = &req.tool_choice {
        body.insert(
            "tool_choice".into(),
            match tc {
                CanonicalToolChoice::Auto => json!({"type": "auto"}),
                CanonicalToolChoice::None => json!({"type": "none"}),
                CanonicalToolChoice::Required => json!({"type": "any"}),
                CanonicalToolChoice::Named(n) => json!({"type": "tool", "name": n}),
            },
        );
    }
    if let Some(th) = &req.thinking
        && th.enabled
    {
        let budget = th.budget_tokens.unwrap_or(match th.effort.as_deref() {
            Some("low") => 1024,
            Some("high") => 8192,
            _ => 2048,
        });
        body.insert(
            "thinking".into(),
            json!({"type": "enabled", "budget_tokens": budget}),
        );
    }
    if let Some(rf) = &req.response_format
        && !matches!(rf, CanonicalResponseFormat::Text)
    {
        warnings.warn_or_reject(
            "dropped:response_format",
            "anthropic messages API does not natively support response_format JSON schema",
        )?;
    }

    Ok(Value::Object(body))
}

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(&meta.response_id)
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let mut parts = Vec::new();
    if let Some(blocks) = body.get("content").and_then(Value::as_array) {
        for b in blocks {
            let ty = b.get("type").and_then(Value::as_str).unwrap_or("text");
            match ty {
                "text" => {
                    if let Some(t) = b.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        parts.push(CanonicalPart::Text(t.to_string()));
                    }
                }
                "thinking" => {
                    let text = b
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let signature = b
                        .get("signature")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if !text.is_empty() {
                        parts.push(CanonicalPart::Thinking {
                            text,
                            signature,
                            sealed: None,
                        });
                    }
                }
                "tool_use" => {
                    let call_id = b
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("toolu_0")
                        .to_string();
                    let name = b
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let arguments = parse_arguments_object(b.get("input").unwrap_or(&Value::Null));
                    parts.push(CanonicalPart::ToolCall {
                        id: call_id,
                        name,
                        arguments,
                        thought_signature: None,
                    });
                }
                _ => {}
            }
        }
    }
    let finish_reason = parse_stop_reason(body.get("stop_reason").and_then(Value::as_str));
    let usage = parse_usage(body.get("usage"));

    Ok(CanonicalResponse {
        id,
        model,
        parts,
        finish_reason,
        usage,
    })
}

pub fn encode_response(
    resp: &CanonicalResponse,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Value {
    let mut content = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking {
                text, signature, ..
            } => {
                let mut b = json!({"type": "thinking", "thinking": text});
                if let Some(sig) = signature {
                    b["signature"] = json!(sig);
                }
                content.push(b);
            }
            CanonicalPart::Text(t) => {
                content.push(json!({"type": "text", "text": t}));
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                content.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": arguments,
                }));
            }
            _ => {}
        }
    }
    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    json!({
        "id": if resp.id.is_empty() { meta.response_id.as_str() } else { resp.id.as_str() },
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": encode_stop_reason(resp.finish_reason),
        "stop_sequence": Value::Null,
        "usage": {
            "input_tokens": resp.usage.input_tokens,
            "output_tokens": resp.usage.output_tokens,
        }
    })
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    if let Some(v) = parsed
        && let Some(err) = v.get("error")
    {
        let code = err
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("api_error")
            .to_string();
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("upstream error")
            .to_string();
        return CanonicalError {
            status,
            code,
            message,
        };
    }
    CanonicalError {
        status,
        code: default_error_type(status).into(),
        message: String::from_utf8_lossy(raw).trim().to_string(),
    }
}

pub fn encode_error(err: &CanonicalError) -> Value {
    json!({
        "type": "error",
        "error": {
            "type": default_error_type(err.status),
            "message": err.message,
        }
    })
}

fn default_error_type(status: u16) -> &'static str {
    match status {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        _ => "api_error",
    }
}

fn parse_stop_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("max_tokens") => FinishReason::Length,
        Some("tool_use") => FinishReason::ToolCalls,
        Some("refusal") => FinishReason::ContentFilter,
        Some("end_turn") | Some("stop_sequence") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

fn encode_stop_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop | FinishReason::Other => "end_turn",
        FinishReason::Length => "max_tokens",
        FinishReason::ToolCalls => "tool_use",
        FinishReason::ContentFilter => "refusal",
    }
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cached_tokens = u.get("cache_read_input_tokens").and_then(Value::as_u64);
    let cache_write_tokens = u.get("cache_creation_input_tokens").and_then(Value::as_u64);
    CanonicalUsage {
        input_tokens,
        output_tokens,
        total_tokens: None,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens: None,
    }
}

/// Anthropic Messages 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    finished: bool,
    usage: CanonicalUsage,
    block_to_tool_index: BTreeMap<usize, usize>,
    next_tool_index: usize,
    stop_reason: FinishReason,
}

impl StreamDecoder {
    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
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
            .or_else(|| v.get("type").and_then(Value::as_str))
            .unwrap_or("");
        let mut events = Vec::new();
        match ev_type {
            "message_start" => {
                let m = v.get("message").unwrap_or(&Value::Null);
                let u = parse_usage(m.get("usage"));
                self.usage.merge_from(u);
                events.push(CanonicalStreamEvent::Start {
                    id: m.get("id").and_then(Value::as_str).map(str::to_string),
                    model: m.get("model").and_then(Value::as_str).map(str::to_string),
                });
                if !u.is_empty() {
                    events.push(CanonicalStreamEvent::Usage(u));
                }
            }
            "content_block_start" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let block = v.get("content_block").unwrap_or(&Value::Null);
                let bty = block.get("type").and_then(Value::as_str).unwrap_or("");
                if bty == "tool_use" {
                    let tool_idx = self.next_tool_index;
                    self.next_tool_index += 1;
                    self.block_to_tool_index.insert(block_idx, tool_idx);
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("toolu_0")
                        .to_string();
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
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: tool_idx,
                            arguments_delta: arguments_to_string(&Value::Object(inp.clone())),
                        });
                    }
                }
            }
            "content_block_delta" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let delta = v.get("delta").unwrap_or(&Value::Null);
                let dty = delta.get("type").and_then(Value::as_str).unwrap_or("");
                match dty {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                        }
                    }
                    "input_json_delta" => {
                        if let Some(pj) = delta.get("partial_json").and_then(Value::as_str)
                            && !pj.is_empty()
                        {
                            let tool_idx = self
                                .block_to_tool_index
                                .get(&block_idx)
                                .copied()
                                .unwrap_or(0);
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
                if let Some(tool_idx) = self.block_to_tool_index.remove(&block_idx) {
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
                events.push(CanonicalStreamEvent::Finish {
                    reason: self.stop_reason,
                    usage: (!self.usage.is_empty()).then_some(self.usage),
                });
            }
            "error" => {
                let err = v.get("error").unwrap_or(&Value::Null);
                self.finished = true;
                events.push(CanonicalStreamEvent::Error {
                    error_type: err
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("api_error")
                        .to_string(),
                    message: err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("upstream error")
                        .to_string(),
                });
            }
            _ => {}
        }
        events
    }

    pub fn finish(&mut self) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        vec![CanonicalStreamEvent::Finish {
            reason: self.stop_reason,
            usage: (!self.usage.is_empty()).then_some(self.usage),
        }]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveBlock {
    Text(usize),
    Thinking(usize),
    Tool { block_idx: usize, tool_idx: usize },
}

/// Anthropic Messages 增量 SSE 编码器。
pub struct StreamEncoder {
    id: String,
    model: String,
    started: bool,
    finished: bool,
    next_block_idx: usize,
    active_block: Option<ActiveBlock>,
    tool_to_block: BTreeMap<usize, usize>,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: if meta.response_id.is_empty() {
                "msg_zenpie".into()
            } else {
                meta.response_id
            },
            model: meta.inbound_model,
            started: false,
            finished: false,
            next_block_idx: 0,
            active_block: None,
            tool_to_block: BTreeMap::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn ensure_started(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.started {
            self.started = true;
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
                    "usage": {
                        "input_tokens": self.usage.input_tokens,
                        "output_tokens": 0,
                    }
                }
            });
            out.push(format_sse(Some("message_start"), &payload.to_string()));
        }
    }

    fn close_active_block(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some(active) = self.active_block.take() {
            let idx = match active {
                ActiveBlock::Text(i) | ActiveBlock::Thinking(i) => i,
                ActiveBlock::Tool { block_idx, .. } => block_idx,
            };
            let payload = json!({"type": "content_block_stop", "index": idx});
            out.push(format_sse(Some("content_block_stop"), &payload.to_string()));
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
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
                self.ensure_started(&mut out);
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                self.ensure_started(&mut out);
                let idx = match self.active_block {
                    Some(ActiveBlock::Thinking(i)) => i,
                    _ => {
                        self.close_active_block(&mut out);
                        let i = self.next_block_idx;
                        self.next_block_idx += 1;
                        self.active_block = Some(ActiveBlock::Thinking(i));
                        let start = json!({
                            "type": "content_block_start",
                            "index": i,
                            "content_block": {"type": "thinking", "thinking": ""},
                        });
                        out.push(format_sse(Some("content_block_start"), &start.to_string()));
                        i
                    }
                };
                let delta = json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {"type": "thinking_delta", "thinking": t},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
            }
            CanonicalStreamEvent::TextDelta(t) => {
                self.ensure_started(&mut out);
                let idx = match self.active_block {
                    Some(ActiveBlock::Text(i)) => i,
                    _ => {
                        self.close_active_block(&mut out);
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
                    "delta": {"type": "text_delta", "text": t},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
            }
            CanonicalStreamEvent::ThinkingSignatureDelta(_) => {}
            CanonicalStreamEvent::ToolCallStart {
                index, id, name, ..
            } => {
                self.ensure_started(&mut out);
                self.close_active_block(&mut out);
                let b_idx = self.next_block_idx;
                self.next_block_idx += 1;
                self.tool_to_block.insert(index, b_idx);
                self.active_block = Some(ActiveBlock::Tool {
                    block_idx: b_idx,
                    tool_idx: index,
                });
                let start = json!({
                    "type": "content_block_start",
                    "index": b_idx,
                    "content_block": {
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": {},
                    },
                });
                out.push(format_sse(Some("content_block_start"), &start.to_string()));
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                self.ensure_started(&mut out);
                if let Some(&b_idx) = self.tool_to_block.get(&index) {
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": b_idx,
                        "delta": {"type": "input_json_delta", "partial_json": arguments_delta},
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                if let Some(ActiveBlock::Tool { tool_idx, .. }) = self.active_block
                    && tool_idx == index
                {
                    self.close_active_block(&mut out);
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
                    self.finished = true;
                    self.ensure_started(&mut out);
                    self.close_active_block(&mut out);
                    let md = json!({
                        "type": "message_delta",
                        "delta": {
                            "stop_reason": encode_stop_reason(reason),
                            "stop_sequence": Value::Null,
                        },
                        "usage": {
                            "input_tokens": self.usage.input_tokens,
                            "output_tokens": self.usage.output_tokens,
                        },
                    });
                    out.push(format_sse(Some("message_delta"), &md.to_string()));
                    let ms = json!({"type": "message_stop"});
                    out.push(format_sse(Some("message_stop"), &ms.to_string()));
                }
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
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
            reason: FinishReason::Stop,
            usage: None,
        })
    }
}
