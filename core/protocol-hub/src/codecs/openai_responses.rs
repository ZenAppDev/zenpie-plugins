//! OpenAI Responses API (`POST /v1/responses`) 编解码器与增量 SSE 状态机。

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse, CanonicalResponseFormat,
    CanonicalStreamEvent, CanonicalThinking, CanonicalTool, CanonicalToolChoice, CanonicalUsage,
    FinishReason, ImageSource, RequestMeta, Role, WarningSink, arguments_to_string,
    parse_arguments_object, parse_data_url,
};

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body.as_object().ok_or_else(|| {
        PluginError::invalid_input("openai_responses request must be a JSON object")
    })?;

    for key in ["previous_response_id", "store", "background", "include"] {
        if obj
            .get(key)
            .is_some_and(|v| !v.is_null() && v != &json!(false))
        {
            warnings.warn_or_reject(
                &format!("dropped:{key}"),
                &format!("openai_responses `{key}` cannot be mapped losslessly"),
            )?;
        }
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
    if let Some(instr) = obj
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        system.push(instr.to_string());
    }

    let mut messages = Vec::new();
    match obj.get("input") {
        Some(Value::String(s)) => {
            messages.push(CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text(s.clone())],
            });
        }
        Some(Value::Array(items)) => {
            for item in items {
                let ty = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("message");
                match ty {
                    "function_call" => {
                        let id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let arguments =
                            parse_arguments_object(item.get("arguments").unwrap_or(&Value::Null));
                        messages.push(CanonicalMessage {
                            role: Role::Assistant,
                            parts: vec![CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature: None,
                            }],
                        });
                    }
                    "function_call_output" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("call_0")
                            .to_string();
                        let content = match item.get("output") {
                            Some(Value::String(s)) => s.clone(),
                            Some(other) => other.to_string(),
                            None => String::new(),
                        };
                        messages.push(CanonicalMessage {
                            role: Role::Tool,
                            parts: vec![CanonicalPart::ToolResult {
                                call_id,
                                name: None,
                                content,
                                images: Vec::new(),
                                is_error: false,
                            }],
                        });
                    }
                    "reasoning" => {
                        let text = extract_reasoning_summary(item);
                        if !text.is_empty() {
                            messages.push(CanonicalMessage {
                                role: Role::Assistant,
                                parts: vec![CanonicalPart::Thinking {
                                    text,
                                    signature: None,
                                    sealed: None,
                                }],
                            });
                        }
                    }
                    _ => {
                        let role_str = item.get("role").and_then(Value::as_str).unwrap_or("user");
                        match role_str {
                            "system" | "developer" => {
                                let t = extract_item_text(item.get("content"));
                                if !t.is_empty() {
                                    system.push(t);
                                }
                            }
                            "assistant" => {
                                let mut parts = Vec::new();
                                decode_item_content(item.get("content"), &mut parts);
                                if !parts.is_empty() {
                                    messages.push(CanonicalMessage {
                                        role: Role::Assistant,
                                        parts,
                                    });
                                }
                            }
                            _ => {
                                let mut parts = Vec::new();
                                decode_item_content(item.get("content"), &mut parts);
                                if !parts.is_empty() {
                                    messages.push(CanonicalMessage {
                                        role: Role::User,
                                        parts,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
            if ty != "function" {
                warnings.warn_or_reject(
                    &format!("dropped:hosted_tool:{ty}"),
                    &format!("openai_responses built-in tool `{ty}` is not portable"),
                )?;
                continue;
            }
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let parameters = t
                .get("parameters")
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

    let tool_choice = obj.get("tool_choice").and_then(|tc| match tc {
        Value::String(s) => match s.as_str() {
            "auto" => Some(CanonicalToolChoice::Auto),
            "none" => Some(CanonicalToolChoice::None),
            "required" => Some(CanonicalToolChoice::Required),
            _ => None,
        },
        Value::Object(m) => m
            .get("name")
            .and_then(Value::as_str)
            .map(|n| CanonicalToolChoice::Named(n.to_string())),
        _ => None,
    });

    let max_tokens = obj.get("max_output_tokens").and_then(Value::as_u64);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);

    let thinking = obj.get("reasoning").map(|r| {
        let effort = r.get("effort").and_then(Value::as_str).map(str::to_string);
        CanonicalThinking {
            enabled: effort.as_deref() != Some("none"),
            budget_tokens: None,
            effort,
        }
    });

    let response_format = obj.get("text").and_then(|t| t.get("format")).and_then(|f| {
        let ty = f.get("type").and_then(Value::as_str)?;
        match ty {
            "text" => Some(CanonicalResponseFormat::Text),
            "json_object" => Some(CanonicalResponseFormat::JsonObject),
            "json_schema" => Some(CanonicalResponseFormat::JsonSchema {
                name: f
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_string(),
                schema: f.get("schema").cloned().unwrap_or_else(|| json!({})),
                strict: f.get("strict").and_then(Value::as_bool),
            }),
            _ => None,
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
        top_k: None,
        stop: Vec::new(),
        thinking,
        response_format,
    })
}

fn extract_item_text(val: Option<&Value>) -> String {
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

fn extract_reasoning_summary(item: &Value) -> String {
    if let Some(arr) = item.get("summary").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(|s| s.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
    }
    item.get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn decode_item_content(val: Option<&Value>, out: &mut Vec<CanonicalPart>) {
    match val {
        Some(Value::String(s)) if !s.is_empty() => out.push(CanonicalPart::Text(s.clone())),
        Some(Value::Array(arr)) => {
            for item in arr {
                let ty = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("input_text");
                match ty {
                    "input_text" | "output_text" | "text" => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            out.push(CanonicalPart::Text(t.to_string()));
                        }
                    }
                    "input_image" | "image_url" => {
                        let url = item.get("image_url").and_then(|u| {
                            u.as_str().or_else(|| u.get("url").and_then(Value::as_str))
                        });
                        if let Some(u) = url {
                            if let Some((media_type, data)) = parse_data_url(u) {
                                out.push(CanonicalPart::Image(ImageSource::Base64 {
                                    media_type,
                                    data,
                                }));
                            } else {
                                out.push(CanonicalPart::Image(ImageSource::Url(u.to_string())));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let mut input_items = Vec::new();
    for msg in &req.messages {
        match msg.role {
            Role::Tool => {
                for p in &msg.parts {
                    if let CanonicalPart::ToolResult {
                        call_id, content, ..
                    } = p
                    {
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": call_id,
                            "output": content,
                        }));
                    }
                }
            }
            Role::Assistant => {
                let mut content_parts = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            content_parts.push(json!({"type": "output_text", "text": t}));
                        }
                        CanonicalPart::Thinking {
                            text, signature, ..
                        } => {
                            if signature.is_some() {
                                warnings.warn_or_reject(
                                    "dropped:thinking.signature",
                                    "openai_responses cannot verify cross-vendor thinking signatures",
                                )?;
                            }
                            input_items.push(json!({
                                "type": "reasoning",
                                "summary": [{"type": "summary_text", "text": text}],
                            }));
                        }
                        CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            input_items.push(json!({
                                "type": "function_call",
                                "call_id": id,
                                "name": name,
                                "arguments": arguments_to_string(arguments),
                            }));
                        }
                        _ => {}
                    }
                }
                if !content_parts.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": content_parts,
                    }));
                }
            }
            Role::User => {
                let mut content_parts = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            content_parts.push(json!({"type": "input_text", "text": t}));
                        }
                        CanonicalPart::Image(src) => {
                            let url = match src {
                                ImageSource::Url(u) => u.clone(),
                                ImageSource::Base64 { media_type, data } => {
                                    format!("data:{media_type};base64,{data}")
                                }
                            };
                            content_parts.push(json!({"type": "input_image", "image_url": url}));
                        }
                        CanonicalPart::ToolResult {
                            call_id, content, ..
                        } => {
                            input_items.push(json!({
                                "type": "function_call_output",
                                "call_id": call_id,
                                "output": content,
                            }));
                        }
                        _ => {}
                    }
                }
                if !content_parts.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content_parts,
                    }));
                }
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("input".into(), Value::Array(input_items));
    body.insert("stream".into(), json!(req.stream));
    if let Some(sys) = req.merged_system(warnings) {
        body.insert("instructions".into(), json!(sys));
    }
    if let Some(m) = req.max_tokens {
        body.insert("max_output_tokens".into(), json!(m));
    }
    if let Some(t) = req.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if let Some(p) = req.top_p {
        body.insert("top_p".into(), json!(p));
    }
    if req.top_k.is_some() {
        warnings.warn_or_reject("dropped:top_k", "openai_responses does not support top_k")?;
    }
    if !req.stop.is_empty() {
        warnings.warn_or_reject(
            "dropped:stop",
            "openai_responses does not support custom stop sequences",
        )?;
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut o = json!({
                    "type": "function",
                    "name": t.name,
                    "parameters": t.parameters,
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
                CanonicalToolChoice::Auto => json!("auto"),
                CanonicalToolChoice::None => json!("none"),
                CanonicalToolChoice::Required => json!("required"),
                CanonicalToolChoice::Named(n) => json!({"type": "function", "name": n}),
            },
        );
    }
    if let Some(th) = &req.thinking
        && th.enabled
    {
        body.insert(
            "reasoning".into(),
            json!({"effort": th.effort.as_deref().unwrap_or("medium")}),
        );
    }
    if let Some(rf) = &req.response_format {
        let format = match rf {
            CanonicalResponseFormat::Text => json!({"type": "text"}),
            CanonicalResponseFormat::JsonObject => json!({"type": "json_object"}),
            CanonicalResponseFormat::JsonSchema {
                name,
                schema,
                strict,
            } => {
                let mut o = json!({"type": "json_schema", "name": name, "schema": schema});
                if let Some(s) = strict {
                    o["strict"] = json!(s);
                }
                o
            }
        };
        body.insert("text".into(), json!({"format": format}));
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
    let mut has_tool_call = false;

    if let Some(items) = body.get("output").and_then(Value::as_array) {
        for item in items {
            let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
            match ty {
                "message" => {
                    if let Some(content) = item.get("content").and_then(Value::as_array) {
                        for c in content {
                            if let Some(t) = c.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                parts.push(CanonicalPart::Text(t.to_string()));
                            }
                        }
                    }
                }
                "reasoning" => {
                    let text = extract_reasoning_summary(item);
                    if !text.is_empty() {
                        parts.push(CanonicalPart::Thinking {
                            text,
                            signature: None,
                            sealed: None,
                        });
                    }
                }
                "function_call" => {
                    has_tool_call = true;
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("call_0")
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let arguments =
                        parse_arguments_object(item.get("arguments").unwrap_or(&Value::Null));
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
    if parts.is_empty()
        && let Some(t) = body.get("output_text").and_then(Value::as_str)
        && !t.is_empty()
    {
        parts.push(CanonicalPart::Text(t.to_string()));
    }

    let status = body
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let finish_reason = if has_tool_call {
        FinishReason::ToolCalls
    } else if status == "incomplete" {
        let reason = body
            .get("incomplete_details")
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);
        match reason {
            Some("content_filter") => FinishReason::ContentFilter,
            _ => FinishReason::Length,
        }
    } else {
        FinishReason::Stop
    };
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
    warnings: &mut WarningSink,
) -> Value {
    let mut output = Vec::new();
    let mut text_parts = Vec::new();
    let mut full_text = String::new();

    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking {
                text, signature, ..
            } => {
                if signature.is_some() {
                    warnings.note("dropped:thinking.signature");
                }
                output.push(json!({
                    "id": format!("rs_{}", output.len()),
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": text}],
                }));
            }
            CanonicalPart::Text(t) => {
                full_text.push_str(t);
                text_parts.push(json!({"type": "output_text", "text": t, "annotations": []}));
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                output.push(json!({
                    "id": format!("fc_{}", output.len()),
                    "type": "function_call",
                    "status": "completed",
                    "call_id": id,
                    "name": name,
                    "arguments": arguments_to_string(arguments),
                }));
            }
            _ => {}
        }
    }
    if !text_parts.is_empty() {
        output.push(json!({
            "id": "msg_0",
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": text_parts,
        }));
    }

    let status = match resp.finish_reason {
        FinishReason::Length | FinishReason::ContentFilter => "incomplete",
        _ => "completed",
    };
    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    let mut obj = json!({
        "id": if resp.id.is_empty() { meta.response_id.as_str() } else { resp.id.as_str() },
        "object": "response",
        "status": status,
        "model": model,
        "output": output,
        "output_text": full_text,
    });
    if status == "incomplete" {
        obj["incomplete_details"] = json!({
            "reason": if resp.finish_reason == FinishReason::ContentFilter {
                "content_filter"
            } else {
                "max_output_tokens"
            }
        });
    }
    if !resp.usage.is_empty() {
        obj["usage"] = encode_usage(resp.usage);
    }
    obj
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let total_tokens = u.get("total_tokens").and_then(Value::as_u64);
    let cached_tokens = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64);
    let cache_write_tokens = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64);
    let reasoning_tokens = u
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64);
    CanonicalUsage::from_total_prompt(
        input_tokens,
        output_tokens,
        total_tokens,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
    )
}

fn encode_usage(u: CanonicalUsage) -> Value {
    let mut obj = json!({
        "input_tokens": u.prompt_tokens(),
        "output_tokens": u.output_tokens,
        "total_tokens": u.total(),
    });
    if u.cached_tokens.is_some() || u.cache_write_tokens.is_some() {
        let mut details = Map::new();
        if let Some(c) = u.cached_tokens {
            details.insert("cached_tokens".into(), json!(c));
        }
        if let Some(w) = u.cache_write_tokens {
            details.insert("cache_write_tokens".into(), json!(w));
        }
        obj["input_tokens_details"] = Value::Object(details);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["output_tokens_details"] = json!({"reasoning_tokens": r});
    }
    obj
}

/// OpenAI Responses API 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    finished: bool,
    had_tool: bool,
    item_to_tool_index: BTreeMap<String, usize>,
    next_tool_index: usize,
}

impl StreamDecoder {
    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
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
            .or_else(|| v.get("type").and_then(Value::as_str))
            .unwrap_or("");
        let mut events = Vec::new();
        match ev_type {
            "response.created" => {
                let r = v.get("response").unwrap_or(&Value::Null);
                events.push(CanonicalStreamEvent::Start {
                    id: r.get("id").and_then(Value::as_str).map(str::to_string),
                    model: r.get("model").and_then(Value::as_str).map(str::to_string),
                });
            }
            "response.output_text.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    events.push(CanonicalStreamEvent::TextDelta(d.to_string()));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    events.push(CanonicalStreamEvent::ThinkingDelta(d.to_string()));
                }
            }
            "response.output_item.added" => {
                let item = v.get("item").unwrap_or(&Value::Null);
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    self.had_tool = true;
                    let item_id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let call_id = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&item_id)
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let idx = self.next_tool_index;
                    self.next_tool_index += 1;
                    if !item_id.is_empty() {
                        self.item_to_tool_index.insert(item_id, idx);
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
            "response.function_call_arguments.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    let idx = v
                        .get("item_id")
                        .and_then(Value::as_str)
                        .and_then(|id| self.item_to_tool_index.get(id).copied())
                        .unwrap_or_else(|| self.next_tool_index.saturating_sub(1));
                    events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                        index: idx,
                        arguments_delta: d.to_string(),
                    });
                }
            }
            "response.function_call_arguments.done" => {
                let idx = v
                    .get("item_id")
                    .and_then(Value::as_str)
                    .and_then(|id| self.item_to_tool_index.get(id).copied())
                    .unwrap_or_else(|| self.next_tool_index.saturating_sub(1));
                events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
            }
            "response.completed" | "response.incomplete" => {
                let r = v.get("response").unwrap_or(&Value::Null);
                let usage = parse_usage(r.get("usage"));
                let reason = if self.had_tool {
                    FinishReason::ToolCalls
                } else if ev_type == "response.incomplete" {
                    FinishReason::Length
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
                let msg = v
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .or_else(|| v.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("upstream error")
                    .to_string();
                self.finished = true;
                events.push(CanonicalStreamEvent::Error {
                    error_type: "api_error".into(),
                    message: msg,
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
            reason: if self.had_tool {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            },
            usage: None,
        }]
    }
}

/// OpenAI Responses API 增量 SSE 编码器。
pub struct StreamEncoder {
    id: String,
    model: String,
    created: bool,
    finished: bool,
    text_buf: String,
    thinking_buf: String,
    msg_item_started: bool,
    tools: BTreeMap<usize, (String, String, String)>, // index -> (call_id, name, args_buf)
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
            created: false,
            finished: false,
            text_buf: String::new(),
            thinking_buf: String::new(),
            msg_item_started: false,
            tools: BTreeMap::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn ensure_created(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.created {
            self.created = true;
            let payload = json!({
                "type": "response.created",
                "response": {
                    "id": self.id,
                    "object": "response",
                    "status": "in_progress",
                    "model": self.model,
                    "output": [],
                }
            });
            out.push(format_sse(Some("response.created"), &payload.to_string()));
        }
    }

    fn ensure_msg_item(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.msg_item_started {
            self.msg_item_started = true;
            let payload = json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {
                    "id": "msg_0",
                    "type": "message",
                    "status": "in_progress",
                    "role": "assistant",
                    "content": [],
                }
            });
            out.push(format_sse(
                Some("response.output_item.added"),
                &payload.to_string(),
            ));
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
                self.ensure_created(&mut out);
            }
            CanonicalStreamEvent::TextDelta(t) => {
                self.ensure_created(&mut out);
                self.ensure_msg_item(&mut out);
                self.text_buf.push_str(&t);
                let payload = json!({
                    "type": "response.output_text.delta",
                    "item_id": "msg_0",
                    "output_index": 0,
                    "content_index": 0,
                    "delta": t,
                });
                out.push(format_sse(
                    Some("response.output_text.delta"),
                    &payload.to_string(),
                ));
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                self.ensure_created(&mut out);
                self.thinking_buf.push_str(&t);
                let payload = json!({
                    "type": "response.reasoning_summary_text.delta",
                    "item_id": "rs_0",
                    "output_index": 0,
                    "summary_index": 0,
                    "delta": t,
                });
                out.push(format_sse(
                    Some("response.reasoning_summary_text.delta"),
                    &payload.to_string(),
                ));
            }
            CanonicalStreamEvent::ThinkingSignatureDelta(_) => {}
            CanonicalStreamEvent::ToolCallStart {
                index, id, name, ..
            } => {
                self.ensure_created(&mut out);
                let item_id = format!("fc_{index}");
                self.tools
                    .insert(index, (id.clone(), name.clone(), String::new()));
                let payload = json!({
                    "type": "response.output_item.added",
                    "output_index": index + 1,
                    "item": {
                        "id": item_id,
                        "type": "function_call",
                        "status": "in_progress",
                        "call_id": id,
                        "name": name,
                        "arguments": "",
                    }
                });
                out.push(format_sse(
                    Some("response.output_item.added"),
                    &payload.to_string(),
                ));
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                self.ensure_created(&mut out);
                if let Some(entry) = self.tools.get_mut(&index) {
                    entry.2.push_str(&arguments_delta);
                }
                let payload = json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": format!("fc_{index}"),
                    "output_index": index + 1,
                    "delta": arguments_delta,
                });
                out.push(format_sse(
                    Some("response.function_call_arguments.delta"),
                    &payload.to_string(),
                ));
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                if let Some((call_id, name, args)) = self.tools.get(&index) {
                    let payload = json!({
                        "type": "response.function_call_arguments.done",
                        "item_id": format!("fc_{index}"),
                        "output_index": index + 1,
                        "call_id": call_id,
                        "name": name,
                        "arguments": args,
                    });
                    out.push(format_sse(
                        Some("response.function_call_arguments.done"),
                        &payload.to_string(),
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
                if !self.finished {
                    self.finished = true;
                    self.ensure_created(&mut out);
                    let mut output = Vec::new();
                    if !self.thinking_buf.is_empty() {
                        output.push(json!({
                            "id": "rs_0",
                            "type": "reasoning",
                            "summary": [{"type": "summary_text", "text": self.thinking_buf}],
                        }));
                    }
                    if self.msg_item_started {
                        let done_text = json!({
                            "type": "response.output_text.done",
                            "item_id": "msg_0",
                            "output_index": 0,
                            "content_index": 0,
                            "text": self.text_buf,
                        });
                        out.push(format_sse(
                            Some("response.output_text.done"),
                            &done_text.to_string(),
                        ));
                        output.push(json!({
                            "id": "msg_0",
                            "type": "message",
                            "status": "completed",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": self.text_buf, "annotations": []}],
                        }));
                    }
                    for (idx, (call_id, name, args)) in &self.tools {
                        output.push(json!({
                            "id": format!("fc_{idx}"),
                            "type": "function_call",
                            "status": "completed",
                            "call_id": call_id,
                            "name": name,
                            "arguments": args,
                        }));
                    }
                    let status = match reason {
                        FinishReason::Length | FinishReason::ContentFilter => "incomplete",
                        _ => "completed",
                    };
                    let mut resp_obj = json!({
                        "id": self.id,
                        "object": "response",
                        "status": status,
                        "model": self.model,
                        "output": output,
                        "output_text": self.text_buf,
                    });
                    if !self.usage.is_empty() {
                        resp_obj["usage"] = encode_usage(self.usage);
                    }
                    let ev_name = if status == "incomplete" {
                        "response.incomplete"
                    } else {
                        "response.completed"
                    };
                    let completed = json!({
                        "type": ev_name,
                        "response": resp_obj,
                    });
                    out.push(format_sse(Some(ev_name), &completed.to_string()));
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
            reason: if self.tools.is_empty() {
                FinishReason::Stop
            } else {
                FinishReason::ToolCalls
            },
            usage: None,
        })
    }
}
