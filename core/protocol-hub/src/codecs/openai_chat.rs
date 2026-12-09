//! OpenAI Chat Completions (`POST /v1/chat/completions`) 编解码器与增量 SSE 状态机。

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalError, CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse,
    CanonicalResponseFormat, CanonicalStreamEvent, CanonicalThinking, CanonicalTool,
    CanonicalToolChoice, CanonicalUsage, FinishReason, ImageSource, RequestMeta, Role, WarningSink,
    arguments_to_string, parse_arguments_object, parse_data_url,
};

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body
        .as_object()
        .ok_or_else(|| PluginError::invalid_input("openai_chat request must be a JSON object"))?;

    // 检查跨协议专属高级参数
    if obj.get("n").and_then(Value::as_u64).is_some_and(|n| n > 1) {
        warnings.warn_or_reject("dropped:n", "openai_chat n > 1 is not portable")?;
    }
    for key in [
        "logprobs",
        "top_logprobs",
        "seed",
        "prediction",
        "logit_bias",
    ] {
        if obj
            .get(key)
            .is_some_and(|v| !v.is_null() && v != &json!(false))
        {
            warnings.warn_or_reject(
                &format!("dropped:{key}"),
                &format!("openai_chat `{key}` cannot be mapped losslessly"),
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
    let mut messages = Vec::new();
    let mut synth_call_seq = 0usize;

    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for msg in arr {
            let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            match role_str {
                "system" | "developer" => {
                    let text = extract_text_content(msg.get("content"));
                    if !text.is_empty() {
                        system.push(text);
                    }
                }
                "tool" => {
                    let call_id = msg
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            synth_call_seq += 1;
                            format!("call_synth_{synth_call_seq}")
                        });
                    let name = msg.get("name").and_then(Value::as_str).map(str::to_string);
                    let content = extract_text_content(msg.get("content"));
                    messages.push(CanonicalMessage {
                        role: Role::Tool,
                        parts: vec![CanonicalPart::ToolResult {
                            call_id,
                            name,
                            content,
                            images: Vec::new(),
                            is_error: false,
                        }],
                    });
                }
                "assistant" => {
                    let mut parts = Vec::new();
                    if let Some(r) = msg
                        .get("reasoning_content")
                        .or_else(|| msg.get("reasoning"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        parts.push(CanonicalPart::Thinking {
                            text: r.to_string(),
                            signature: None,
                            sealed: None,
                        });
                    }
                    decode_content_parts(msg.get("content"), &mut parts);
                    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
                        for tc in tcs {
                            let id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| {
                                    synth_call_seq += 1;
                                    format!("call_synth_{synth_call_seq}")
                                });
                            let func = tc.get("function").unwrap_or(&Value::Null);
                            let name = func
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            let arguments = parse_arguments_object(
                                func.get("arguments").unwrap_or(&Value::Null),
                            );
                            parts.push(CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature: None,
                            });
                        }
                    }
                    if !parts.is_empty() {
                        messages.push(CanonicalMessage {
                            role: Role::Assistant,
                            parts,
                        });
                    }
                }
                _ => {
                    let mut parts = Vec::new();
                    decode_content_parts(msg.get("content"), &mut parts);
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

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            let func = t.get("function").unwrap_or(t);
            let Some(name) = func.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = func
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let parameters = func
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
            .get("function")
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str)
            .map(|n| CanonicalToolChoice::Named(n.to_string())),
        _ => None,
    });

    let max_tokens = obj
        .get("max_completion_tokens")
        .or_else(|| obj.get("max_tokens"))
        .and_then(Value::as_u64);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);
    let stop = match obj.get("stop") {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };

    let thinking = obj
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(|effort| CanonicalThinking {
            enabled: effort != "none",
            budget_tokens: None,
            effort: Some(effort.to_string()),
        });

    let response_format = obj.get("response_format").and_then(|rf| {
        let ty = rf.get("type").and_then(Value::as_str)?;
        match ty {
            "text" => Some(CanonicalResponseFormat::Text),
            "json_object" => Some(CanonicalResponseFormat::JsonObject),
            "json_schema" => {
                let js = rf.get("json_schema")?;
                let name = js
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_string();
                let schema = js.get("schema").cloned().unwrap_or_else(|| json!({}));
                let strict = js.get("strict").and_then(Value::as_bool);
                Some(CanonicalResponseFormat::JsonSchema {
                    name,
                    schema,
                    strict,
                })
            }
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
        stop,
        thinking,
        response_format,
    })
}

fn extract_text_content(val: Option<&Value>) -> String {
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

fn decode_content_parts(val: Option<&Value>, out: &mut Vec<CanonicalPart>) {
    match val {
        Some(Value::String(s)) if !s.is_empty() => out.push(CanonicalPart::Text(s.clone())),
        Some(Value::Array(arr)) => {
            for item in arr {
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("text");
                match ty {
                    "text" => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            out.push(CanonicalPart::Text(t.to_string()));
                        }
                    }
                    "image_url" => {
                        if let Some(url) = item
                            .get("image_url")
                            .and_then(|u| u.get("url"))
                            .and_then(Value::as_str)
                        {
                            if let Some((media_type, data)) = parse_data_url(url) {
                                out.push(CanonicalPart::Image(ImageSource::Base64 {
                                    media_type,
                                    data,
                                }));
                            } else {
                                out.push(CanonicalPart::Image(ImageSource::Url(url.to_string())));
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
    let mut out_msgs = Vec::new();
    if let Some(sys) = req.merged_system(warnings) {
        out_msgs.push(json!({"role": "system", "content": sys}));
    }

    for msg in &req.messages {
        match msg.role {
            Role::Tool => {
                for p in &msg.parts {
                    if let CanonicalPart::ToolResult {
                        call_id,
                        name,
                        content,
                        ..
                    } = p
                    {
                        let mut m = json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": content,
                        });
                        if let Some(n) = name {
                            m["name"] = Value::String(n.clone());
                        }
                        out_msgs.push(m);
                    }
                }
            }
            Role::Assistant => {
                let mut texts = Vec::new();
                let mut thinking = Vec::new();
                let mut tool_calls = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => texts.push(t.clone()),
                        CanonicalPart::Thinking {
                            text, signature, ..
                        } => {
                            if signature.is_some() {
                                warnings.warn_or_reject(
                                    "dropped:thinking.signature",
                                    "openai_chat does not support encrypted thinking signatures",
                                )?;
                            }
                            thinking.push(text.clone());
                        }
                        CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": arguments_to_string(arguments),
                                }
                            }));
                        }
                        _ => {}
                    }
                }
                let mut m = Map::new();
                m.insert("role".into(), json!("assistant"));
                if !texts.is_empty() {
                    m.insert("content".into(), json!(texts.join("")));
                } else if tool_calls.is_empty() {
                    m.insert("content".into(), json!(""));
                } else {
                    m.insert("content".into(), Value::Null);
                }
                if !thinking.is_empty() {
                    m.insert("reasoning_content".into(), json!(thinking.join("")));
                }
                if !tool_calls.is_empty() {
                    m.insert("tool_calls".into(), Value::Array(tool_calls));
                }
                out_msgs.push(Value::Object(m));
            }
            Role::User => {
                // 如果用户消息里混入 ToolResult（如 Anthropic 风格），拆成标准 tool 消息
                let mut content_parts = Vec::new();
                let mut only_text = true;
                let mut tool_results = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            content_parts.push(json!({"type": "text", "text": t}));
                        }
                        CanonicalPart::Image(src) => {
                            only_text = false;
                            let url = match src {
                                ImageSource::Url(u) => u.clone(),
                                ImageSource::Base64 { media_type, data } => {
                                    format!("data:{media_type};base64,{data}")
                                }
                            };
                            content_parts
                                .push(json!({"type": "image_url", "image_url": {"url": url}}));
                        }
                        CanonicalPart::ToolResult {
                            call_id,
                            name,
                            content,
                            ..
                        } => {
                            let mut tm = json!({
                                "role": "tool",
                                "tool_call_id": call_id,
                                "content": content,
                            });
                            if let Some(n) = name {
                                tm["name"] = Value::String(n.clone());
                            }
                            tool_results.push(tm);
                        }
                        _ => {}
                    }
                }
                out_msgs.extend(tool_results);
                if !content_parts.is_empty() {
                    if only_text && content_parts.len() == 1 {
                        out_msgs.push(json!({
                            "role": "user",
                            "content": content_parts[0]["text"],
                        }));
                    } else {
                        out_msgs.push(json!({
                            "role": "user",
                            "content": content_parts,
                        }));
                    }
                }
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("messages".into(), Value::Array(out_msgs));
    body.insert("stream".into(), json!(req.stream));
    if req.stream {
        body.insert("stream_options".into(), json!({"include_usage": true}));
    }
    if let Some(m) = req.max_tokens {
        body.insert("max_tokens".into(), json!(m));
    }
    if let Some(t) = req.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if let Some(p) = req.top_p {
        body.insert("top_p".into(), json!(p));
    }
    if req.top_k.is_some() {
        warnings.warn_or_reject("dropped:top_k", "openai_chat does not support top_k")?;
    }
    if !req.stop.is_empty() {
        body.insert("stop".into(), json!(req.stop));
    }
    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut f = json!({
                    "name": t.name,
                    "parameters": t.parameters,
                });
                if let Some(d) = &t.description {
                    f["description"] = json!(d);
                }
                json!({"type": "function", "function": f})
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
                CanonicalToolChoice::Named(n) => {
                    json!({"type": "function", "function": {"name": n}})
                }
            },
        );
    }
    if let Some(th) = &req.thinking
        && th.enabled
    {
        let effort = th.effort.as_deref().unwrap_or("medium");
        body.insert("reasoning_effort".into(), json!(effort));
    }
    if let Some(rf) = &req.response_format {
        body.insert(
            "response_format".into(),
            match rf {
                CanonicalResponseFormat::Text => json!({"type": "text"}),
                CanonicalResponseFormat::JsonObject => json!({"type": "json_object"}),
                CanonicalResponseFormat::JsonSchema {
                    name,
                    schema,
                    strict,
                } => {
                    let mut js = json!({"name": name, "schema": schema});
                    if let Some(s) = strict {
                        js["strict"] = json!(s);
                    }
                    json!({"type": "json_schema", "json_schema": js})
                }
            },
        );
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
    let choice = body
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or(Value::Null);
    let msg = choice.get("message").unwrap_or(&Value::Null);
    let mut parts = Vec::new();
    if let Some(r) = msg
        .get("reasoning_content")
        .or_else(|| msg.get("reasoning"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(CanonicalPart::Thinking {
            text: r.to_string(),
            signature: None,
            sealed: None,
        });
    }
    if let Some(c) = msg.get("content").and_then(Value::as_str)
        && !c.is_empty()
    {
        parts.push(CanonicalPart::Text(c.to_string()));
    }
    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
        for (idx, tc) in tcs.iter().enumerate() {
            let call_id = tc
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{idx}"));
            let func = tc.get("function").unwrap_or(&Value::Null);
            let name = func
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = parse_arguments_object(func.get("arguments").unwrap_or(&Value::Null));
            parts.push(CanonicalPart::ToolCall {
                id: call_id,
                name,
                arguments,
                thought_signature: None,
            });
        }
    }
    let finish_reason = parse_finish_reason(choice.get("finish_reason").and_then(Value::as_str));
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
    let mut texts = Vec::new();
    let mut thinking = Vec::new();
    let mut tool_calls = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Text(t) => texts.push(t.clone()),
            CanonicalPart::Thinking {
                text, signature, ..
            } => {
                if signature.is_some() {
                    warnings.note("dropped:thinking.signature");
                }
                thinking.push(text.clone());
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": arguments_to_string(arguments),
                    }
                }));
            }
            _ => {}
        }
    }
    let mut msg = Map::new();
    msg.insert("role".into(), json!("assistant"));
    if !texts.is_empty() {
        msg.insert("content".into(), json!(texts.join("")));
    } else if tool_calls.is_empty() {
        msg.insert("content".into(), json!(""));
    } else {
        msg.insert("content".into(), Value::Null);
    }
    if !thinking.is_empty() {
        msg.insert("reasoning_content".into(), json!(thinking.join("")));
    }
    if !tool_calls.is_empty() {
        msg.insert("tool_calls".into(), Value::Array(tool_calls));
    }

    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    let mut out = json!({
        "id": if resp.id.is_empty() { meta.response_id.as_str() } else { resp.id.as_str() },
        "object": "chat.completion",
        "created": 0,
        "model": model,
        "choices": [{
            "index": 0,
            "message": Value::Object(msg),
            "finish_reason": encode_finish_reason(resp.finish_reason),
        }],
    });
    if !resp.usage.is_empty() {
        out["usage"] = encode_usage(resp.usage);
    }
    out
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    if let Some(v) = parsed
        && let Some(err) = v.get("error")
    {
        let code = err
            .get("code")
            .or_else(|| err.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("upstream_error")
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
        "error": {
            "type": default_error_type(err.status),
            "code": err.code,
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
        _ => "api_error",
    }
}

fn parse_finish_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("length") => FinishReason::Length,
        Some("tool_calls") | Some("function_call") => FinishReason::ToolCalls,
        Some("content_filter") => FinishReason::ContentFilter,
        Some("stop") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

fn encode_finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop | FinishReason::Other => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::ContentFilter => "content_filter",
    }
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = u.get("total_tokens").and_then(Value::as_u64);
    let cached_tokens = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64);
    let cache_write_tokens = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64);
    let reasoning_tokens = u
        .get("completion_tokens_details")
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
        "prompt_tokens": u.prompt_tokens(),
        "completion_tokens": u.output_tokens,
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
        obj["prompt_tokens_details"] = Value::Object(details);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["completion_tokens_details"] = json!({"reasoning_tokens": r});
    }
    obj
}

/// OpenAI Chat Completions 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    started: bool,
    finished: bool,
    open_tools: BTreeMap<usize, bool>,
    pending_finish: Option<FinishReason>,
    last_usage: Option<CanonicalUsage>,
}

impl StreamDecoder {
    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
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
        if !self.started {
            self.started = true;
            events.push(CanonicalStreamEvent::Start {
                id: v.get("id").and_then(Value::as_str).map(str::to_string),
                model: v.get("model").and_then(Value::as_str).map(str::to_string),
            });
        }
        if let Some(u_val) = v.get("usage").filter(|u| !u.is_null()) {
            let u = parse_usage(Some(u_val));
            if !u.is_empty() {
                self.last_usage = Some(u);
                events.push(CanonicalStreamEvent::Usage(u));
            }
        }
        if let Some(choice) = v
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            if let Some(delta) = choice.get("delta") {
                if let Some(r) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(CanonicalStreamEvent::ThinkingDelta(r.to_string()));
                }
                if let Some(c) = delta
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(CanonicalStreamEvent::TextDelta(c.to_string()));
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in tcs {
                        let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let func = tc.get("function").unwrap_or(&Value::Null);
                        if let std::collections::btree_map::Entry::Vacant(e) =
                            self.open_tools.entry(idx)
                        {
                            let id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("call_{idx}"));
                            let name = func
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            e.insert(true);
                            events.push(CanonicalStreamEvent::ToolCallStart {
                                index: idx,
                                id,
                                name,
                                thought_signature: None,
                            });
                        }
                        if let Some(args) = func
                            .get("arguments")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: idx,
                                arguments_delta: args.to_string(),
                            });
                        }
                    }
                }
            }
            if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
                let open: Vec<usize> = self.open_tools.keys().copied().collect();
                for idx in open {
                    events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                }
                self.open_tools.clear();
                // 延迟到尾部 usage 块或 [DONE] 再发 Finish，确保 stream_options.include_usage 不丢失
                self.pending_finish = Some(parse_finish_reason(Some(fr)));
            }
        }
        events
    }

    pub fn finish(&mut self) -> Vec<CanonicalStreamEvent> {
        let mut events = Vec::new();
        let open: Vec<usize> = self.open_tools.keys().copied().collect();
        for idx in open {
            events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
        }
        self.open_tools.clear();
        if !self.finished {
            self.finished = true;
            events.push(CanonicalStreamEvent::Finish {
                reason: self.pending_finish.take().unwrap_or(FinishReason::Stop),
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
    finished: bool,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: if meta.response_id.is_empty() {
                "chatcmpl_zenpie".into()
            } else {
                meta.response_id
            },
            model: meta.inbound_model,
            sent_role: false,
            finished: false,
            usage: CanonicalUsage::default(),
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
                self.ensure_role(&mut out);
            }
            CanonicalStreamEvent::TextDelta(t) => {
                self.ensure_role(&mut out);
                out.push(self.chunk_json(json!({"content": t}), None));
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                self.ensure_role(&mut out);
                out.push(self.chunk_json(json!({"reasoning_content": t}), None));
            }
            CanonicalStreamEvent::ThinkingSignatureDelta(_) => {}
            CanonicalStreamEvent::ToolCallStart {
                index, id, name, ..
            } => {
                self.ensure_role(&mut out);
                out.push(self.chunk_json(
                    json!({
                        "tool_calls": [{
                            "index": index,
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": ""},
                        }]
                    }),
                    None,
                ));
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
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
            CanonicalStreamEvent::ToolCallEnd { .. } => {}
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                if !self.finished {
                    self.finished = true;
                    self.ensure_role(&mut out);
                    out.push(self.chunk_json(json!({}), Some(encode_finish_reason(reason))));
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
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                let payload = json!({"error": {"type": error_type, "message": message}});
                out.push(format_sse(None, &payload.to_string()));
                self.finished = true;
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
            reason: FinishReason::Stop,
            usage: None,
        })
    }
}
