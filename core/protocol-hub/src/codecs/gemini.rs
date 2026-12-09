//! Google Gemini (`POST /v1beta/models/{model}:generateContent` / `:streamGenerateContent`) 编解码器与增量 SSE 状态机。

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

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body
        .as_object()
        .ok_or_else(|| PluginError::invalid_input("gemini request must be a JSON object"))?;

    for key in ["safetySettings", "cachedContent"] {
        if obj.get(key).is_some() {
            warnings.warn_or_reject(
                &format!("dropped:{key}"),
                &format!("gemini `{key}` cannot be mapped losslessly"),
            )?;
        }
    }

    let mut system = Vec::new();
    if let Some(si) = obj
        .get("systemInstruction")
        .or_else(|| obj.get("system_instruction"))
        && let Some(parts) = si.get("parts").and_then(Value::as_array)
    {
        let joined: Vec<&str> = parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect();
        if !joined.is_empty() {
            system.push(joined.join("\n"));
        }
    }

    let mut messages = Vec::new();
    let mut call_seq = 0usize;
    let mut name_to_last_id: BTreeMap<String, String> = BTreeMap::new();

    if let Some(contents) = obj.get("contents").and_then(Value::as_array) {
        for c in contents {
            let role_str = c.get("role").and_then(Value::as_str).unwrap_or("user");
            let role = if role_str == "model" || role_str == "assistant" {
                Role::Assistant
            } else {
                Role::User
            };
            let mut parts = Vec::new();
            if let Some(arr) = c.get("parts").and_then(Value::as_array) {
                for p in arr {
                    let is_thought = p.get("thought").and_then(Value::as_bool).unwrap_or(false);
                    if let Some(text) = p.get("text").and_then(Value::as_str) {
                        if is_thought {
                            let signature = p
                                .get("thoughtSignature")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            parts.push(CanonicalPart::Thinking {
                                text: text.to_string(),
                                signature,
                                sealed: None,
                            });
                        } else if !text.is_empty() {
                            parts.push(CanonicalPart::Text(text.to_string()));
                        }
                    } else if let Some(inline) =
                        p.get("inlineData").or_else(|| p.get("inline_data"))
                    {
                        let media_type = inline
                            .get("mimeType")
                            .or_else(|| inline.get("mime_type"))
                            .and_then(Value::as_str)
                            .unwrap_or("image/png")
                            .to_string();
                        let data = inline
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        parts.push(CanonicalPart::Image(ImageSource::Base64 {
                            media_type,
                            data,
                        }));
                    } else if let Some(fd) = p.get("fileData").or_else(|| p.get("file_data")) {
                        if let Some(uri) = fd
                            .get("fileUri")
                            .or_else(|| fd.get("file_uri"))
                            .and_then(Value::as_str)
                        {
                            parts.push(CanonicalPart::Image(ImageSource::Url(uri.to_string())));
                        }
                    } else if let Some(fc) =
                        p.get("functionCall").or_else(|| p.get("function_call"))
                    {
                        let name = fc
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                call_seq += 1;
                                format!("call_gemini_{call_seq}")
                            });
                        name_to_last_id.insert(name.clone(), id.clone());
                        let arguments =
                            parse_arguments_object(fc.get("args").unwrap_or(&Value::Null));
                        parts.push(CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            thought_signature: None,
                        });
                    } else if let Some(fr) = p
                        .get("functionResponse")
                        .or_else(|| p.get("function_response"))
                    {
                        let name = fr
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let call_id = fr
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .or_else(|| name_to_last_id.get(&name).cloned())
                            .unwrap_or_else(|| {
                                call_seq += 1;
                                format!("call_gemini_{call_seq}")
                            });
                        let resp_val = fr.get("response").unwrap_or(&Value::Null);
                        let content = match resp_val {
                            Value::String(s) => s.clone(),
                            Value::Object(m) if m.len() == 1 && m.get("result").is_some() => m
                                .get("result")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| resp_val.to_string()),
                            other => other.to_string(),
                        };
                        parts.push(CanonicalPart::ToolResult {
                            call_id,
                            name: (!name.is_empty()).then_some(name),
                            content,
                            images: Vec::new(),
                            is_error: false,
                        });
                    }
                }
            }
            if !parts.is_empty() {
                messages.push(CanonicalMessage { role, parts });
            }
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for group in arr {
            if let Some(decls) = group
                .get("functionDeclarations")
                .or_else(|| group.get("function_declarations"))
                .and_then(Value::as_array)
            {
                for d in decls {
                    let Some(name) = d.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let description = d
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let parameters = d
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
        }
    }

    let tool_choice = obj
        .get("toolConfig")
        .or_else(|| obj.get("tool_config"))
        .and_then(|tc| {
            tc.get("functionCallingConfig")
                .or_else(|| tc.get("function_calling_config"))
        })
        .map(|fc| {
            let mode = fc.get("mode").and_then(Value::as_str).unwrap_or("AUTO");
            match mode {
                "NONE" => CanonicalToolChoice::None,
                "ANY" => {
                    if let Some(name) = fc
                        .get("allowedFunctionNames")
                        .or_else(|| fc.get("allowed_function_names"))
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(Value::as_str)
                    {
                        CanonicalToolChoice::Named(name.to_string())
                    } else {
                        CanonicalToolChoice::Required
                    }
                }
                _ => CanonicalToolChoice::Auto,
            }
        });

    let gen_cfg = obj
        .get("generationConfig")
        .or_else(|| obj.get("generation_config"));
    let max_tokens = gen_cfg
        .and_then(|g| {
            g.get("maxOutputTokens")
                .or_else(|| g.get("max_output_tokens"))
        })
        .and_then(Value::as_u64);
    let temperature = gen_cfg
        .and_then(|g| g.get("temperature"))
        .and_then(Value::as_f64);
    let top_p = gen_cfg
        .and_then(|g| g.get("topP").or_else(|| g.get("top_p")))
        .and_then(Value::as_f64);
    let top_k = gen_cfg
        .and_then(|g| g.get("topK").or_else(|| g.get("top_k")))
        .and_then(Value::as_u64);
    let stop = gen_cfg
        .and_then(|g| g.get("stopSequences").or_else(|| g.get("stop_sequences")))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let thinking = gen_cfg
        .and_then(|g| g.get("thinkingConfig").or_else(|| g.get("thinking_config")))
        .map(|tc| {
            let budget = tc
                .get("thinkingBudget")
                .or_else(|| tc.get("thinking_budget"))
                .and_then(Value::as_u64);
            let include = tc
                .get("includeThoughts")
                .or_else(|| tc.get("include_thoughts"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            CanonicalThinking {
                enabled: include && budget != Some(0),
                budget_tokens: budget,
                effort: None,
            }
        });

    let response_format = gen_cfg.and_then(|g| {
        let mime = g
            .get("responseMimeType")
            .or_else(|| g.get("response_mime_type"))
            .and_then(Value::as_str);
        let schema = g
            .get("responseSchema")
            .or_else(|| g.get("response_schema"))
            .cloned();
        match (mime, schema) {
            (_, Some(s)) => Some(CanonicalResponseFormat::JsonSchema {
                name: "output".into(),
                schema: s,
                strict: None,
            }),
            (Some("application/json"), None) => Some(CanonicalResponseFormat::JsonObject),
            _ => None,
        }
    });

    Ok(CanonicalRequest {
        model: fallback_model.to_string(),
        system,
        messages,
        tools,
        tool_choice,
        parallel_tool_calls: None,
        stream: fallback_stream,
        max_tokens,
        temperature,
        top_p,
        top_k,
        stop,
        thinking,
        response_format,
    })
}

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    // 收集 call_id -> tool_name，便于 Gemini functionResponse 回填函数名
    let mut id_to_name: BTreeMap<String, String> = BTreeMap::new();
    for msg in &req.messages {
        for p in &msg.parts {
            if let CanonicalPart::ToolCall { id, name, .. } = p {
                id_to_name.insert(id.clone(), name.clone());
            }
        }
    }

    let mut contents: Vec<Value> = Vec::new();
    for msg in &req.messages {
        let role_str = match msg.role {
            Role::Assistant => "model",
            Role::User | Role::Tool => "user",
        };
        let mut parts = Vec::new();
        for p in &msg.parts {
            match p {
                CanonicalPart::Text(t) => parts.push(json!({"text": t})),
                CanonicalPart::Image(src) => match src {
                    ImageSource::Base64 { media_type, data } => {
                        parts.push(json!({
                            "inlineData": {
                                "mimeType": media_type,
                                "data": data,
                            }
                        }));
                    }
                    ImageSource::Url(u) => {
                        warnings.warn_or_reject(
                            "dropped:image_url",
                            "gemini inlineData cannot fetch arbitrary external HTTP image URLs",
                        )?;
                        parts.push(json!({"text": format!("[image: {u}]")}));
                    }
                },
                CanonicalPart::File(src) => match src {
                    crate::ir::FileSource::Base64 {
                        media_type, data, ..
                    } => {
                        parts.push(json!({
                            "inlineData": {
                                "mimeType": media_type,
                                "data": data,
                            }
                        }));
                    }
                    crate::ir::FileSource::Url {
                        media_type, url, ..
                    } => {
                        let mut fd = json!({"fileUri": url});
                        if let Some(mt) = media_type {
                            fd["mimeType"] = json!(mt);
                        }
                        parts.push(json!({"fileData": fd}));
                    }
                },
                CanonicalPart::Thinking {
                    text, signature, ..
                } => {
                    if signature.is_some() {
                        warnings.warn_or_reject(
                            "dropped:thinking.signature",
                            "gemini cannot verify cross-vendor thinking signatures",
                        )?;
                    }
                    parts.push(json!({"text": text, "thought": true}));
                }
                CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } => {
                    parts.push(json!({
                        "functionCall": {
                            "id": id,
                            "name": name,
                            "args": arguments,
                        }
                    }));
                }
                CanonicalPart::ToolResult {
                    call_id,
                    name,
                    content,
                    ..
                } => {
                    let fn_name = name
                        .clone()
                        .or_else(|| id_to_name.get(call_id).cloned())
                        .unwrap_or_else(|| "tool".into());
                    let resp_obj = serde_json::from_str::<Value>(content)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({"result": content}));
                    parts.push(json!({
                        "functionResponse": {
                            "id": call_id,
                            "name": fn_name,
                            "response": resp_obj,
                        }
                    }));
                }
            }
        }
        if !parts.is_empty() {
            contents.push(json!({"role": role_str, "parts": parts}));
        }
    }

    let mut body = Map::new();
    body.insert("contents".into(), Value::Array(contents));
    if let Some(sys) = req.merged_system(warnings) {
        body.insert(
            "systemInstruction".into(),
            json!({"parts": [{"text": sys}]}),
        );
    }

    let mut gen_cfg = Map::new();
    if let Some(m) = req.max_tokens {
        gen_cfg.insert("maxOutputTokens".into(), json!(m));
    }
    if let Some(t) = req.temperature {
        gen_cfg.insert("temperature".into(), json!(t));
    }
    if let Some(p) = req.top_p {
        gen_cfg.insert("topP".into(), json!(p));
    }
    if let Some(k) = req.top_k {
        gen_cfg.insert("topK".into(), json!(k));
    }
    if !req.stop.is_empty() {
        gen_cfg.insert("stopSequences".into(), json!(req.stop));
    }
    if let Some(th) = &req.thinking
        && th.enabled
    {
        let mut tc = json!({"includeThoughts": true});
        if let Some(b) = th.budget_tokens {
            tc["thinkingBudget"] = json!(b);
        }
        gen_cfg.insert("thinkingConfig".into(), tc);
    }
    if let Some(rf) = &req.response_format {
        match rf {
            CanonicalResponseFormat::Text => {}
            CanonicalResponseFormat::JsonObject => {
                gen_cfg.insert("responseMimeType".into(), json!("application/json"));
            }
            CanonicalResponseFormat::JsonSchema { schema, .. } => {
                gen_cfg.insert("responseMimeType".into(), json!("application/json"));
                gen_cfg.insert("responseSchema".into(), schema.clone());
            }
        }
    }
    if !gen_cfg.is_empty() {
        body.insert("generationConfig".into(), Value::Object(gen_cfg));
    }

    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut o = json!({
                    "name": t.name,
                    "parameters": t.parameters,
                });
                if let Some(d) = &t.description {
                    o["description"] = json!(d);
                }
                o
            })
            .collect();
        body.insert("tools".into(), json!([{"functionDeclarations": decls}]));
    }
    if let Some(tc) = &req.tool_choice {
        let fcc = match tc {
            CanonicalToolChoice::Auto => json!({"mode": "AUTO"}),
            CanonicalToolChoice::None => json!({"mode": "NONE"}),
            CanonicalToolChoice::Required => json!({"mode": "ANY"}),
            CanonicalToolChoice::Named(n) => {
                json!({"mode": "ANY", "allowedFunctionNames": [n]})
            }
        };
        body.insert("toolConfig".into(), json!({"functionCallingConfig": fcc}));
    }

    Ok(Value::Object(body))
}

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    let model = body
        .get("modelVersion")
        .and_then(Value::as_str)
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let cand = body
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or(Value::Null);
    let mut parts = Vec::new();
    let mut has_tool = false;
    if let Some(arr) = cand
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for (idx, p) in arr.iter().enumerate() {
            let is_thought = p.get("thought").and_then(Value::as_bool).unwrap_or(false);
            if let Some(t) = p.get("text").and_then(Value::as_str) {
                if is_thought {
                    if !t.is_empty() {
                        parts.push(CanonicalPart::Thinking {
                            text: t.to_string(),
                            signature: p
                                .get("thoughtSignature")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            sealed: None,
                        });
                    }
                } else if !t.is_empty() {
                    parts.push(CanonicalPart::Text(t.to_string()));
                }
            } else if let Some(fc) = p.get("functionCall").or_else(|| p.get("function_call")) {
                has_tool = true;
                let id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("call_gemini_{idx}"));
                let name = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let arguments = parse_arguments_object(fc.get("args").unwrap_or(&Value::Null));
                parts.push(CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments,
                    thought_signature: None,
                });
            }
        }
    }
    let finish_reason = if has_tool {
        FinishReason::ToolCalls
    } else {
        parse_finish_reason(cand.get("finishReason").and_then(Value::as_str))
    };
    let usage = parse_usage(
        body.get("usageMetadata")
            .or_else(|| body.get("usage_metadata")),
    );

    Ok(CanonicalResponse {
        id: meta.response_id.clone(),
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
    let mut parts = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking {
                text, signature, ..
            } => {
                if signature.is_some() {
                    warnings.note("dropped:thinking.signature");
                }
                parts.push(json!({"text": text, "thought": true}));
            }
            CanonicalPart::Text(t) => parts.push(json!({"text": t})),
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                parts.push(json!({
                    "functionCall": {
                        "id": id,
                        "name": name,
                        "args": arguments,
                    }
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
    let mut out = json!({
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": parts,
            },
            "finishReason": encode_finish_reason(resp.finish_reason),
        }],
        "modelVersion": model,
    });
    if !resp.usage.is_empty() {
        out["usageMetadata"] = encode_usage(resp.usage);
    }
    out
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    if let Some(v) = parsed
        && let Some(err) = v.get("error")
    {
        let code = err
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("INTERNAL")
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
        code: default_google_status(status).into(),
        message: String::from_utf8_lossy(raw).trim().to_string(),
    }
}

pub fn encode_error(err: &CanonicalError) -> Value {
    json!({
        "error": {
            "code": err.status,
            "message": err.message,
            "status": default_google_status(err.status),
        }
    })
}

fn default_google_status(status: u16) -> &'static str {
    match status {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        429 => "RESOURCE_EXHAUSTED",
        503 => "UNAVAILABLE",
        _ => "INTERNAL",
    }
}

fn parse_finish_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("MAX_TOKENS") => FinishReason::Length,
        Some("SAFETY") | Some("RECITATION") | Some("BLOCKLIST") => FinishReason::ContentFilter,
        Some("STOP") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

fn encode_finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Length => "MAX_TOKENS",
        FinishReason::ContentFilter => "SAFETY",
        FinishReason::Stop | FinishReason::ToolCalls | FinishReason::Other => "STOP",
    }
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = u
        .get("promptTokenCount")
        .or_else(|| u.get("prompt_token_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = u
        .get("candidatesTokenCount")
        .or_else(|| u.get("candidates_token_count"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = u
        .get("totalTokenCount")
        .or_else(|| u.get("total_token_count"))
        .and_then(Value::as_u64);
    let cached_tokens = u.get("cachedContentTokenCount").and_then(Value::as_u64);
    let reasoning_tokens = u.get("thoughtsTokenCount").and_then(Value::as_u64);
    let total_output = output_tokens.saturating_add(reasoning_tokens.unwrap_or(0));
    CanonicalUsage::from_total_prompt(
        input_tokens,
        total_output,
        total_tokens,
        cached_tokens,
        None,
        reasoning_tokens,
    )
}

fn encode_usage(u: CanonicalUsage) -> Value {
    let candidates = u
        .output_tokens
        .saturating_sub(u.reasoning_tokens.unwrap_or(0));
    let mut obj = json!({
        "promptTokenCount": u.prompt_tokens(),
        "candidatesTokenCount": candidates,
        "totalTokenCount": u.total(),
    });
    if let Some(c) = u.cached_tokens {
        obj["cachedContentTokenCount"] = json!(c);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["thoughtsTokenCount"] = json!(r);
    }
    obj
}

/// Google Gemini 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    started: bool,
    finished: bool,
    had_tool: bool,
    next_tool_index: usize,
    last_usage: Option<CanonicalUsage>,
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
        let mut events = Vec::new();
        if !self.started {
            self.started = true;
            events.push(CanonicalStreamEvent::Start {
                id: None,
                model: v
                    .get("modelVersion")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
        if let Some(um) = v.get("usageMetadata").or_else(|| v.get("usage_metadata")) {
            let u = parse_usage(Some(um));
            if !u.is_empty() {
                self.last_usage = Some(u);
                events.push(CanonicalStreamEvent::Usage(u));
            }
        }
        if let Some(cand) = v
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
                    if let Some(t) = p.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        if is_thought {
                            events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                        } else {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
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
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_gemini_{idx}"));
                        let name = fc
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let args = arguments_to_string(fc.get("args").unwrap_or(&json!({})));
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: idx,
                            id,
                            name,
                            thought_signature: None,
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
            if let Some(fr) = cand.get("finishReason").and_then(Value::as_str) {
                self.finished = true;
                events.push(CanonicalStreamEvent::Finish {
                    reason: if self.had_tool {
                        FinishReason::ToolCalls
                    } else {
                        parse_finish_reason(Some(fr))
                    },
                    usage: self.last_usage,
                });
            }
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
            usage: self.last_usage,
        }]
    }
}

/// Google Gemini 增量 SSE 编码器。
pub struct StreamEncoder {
    model: String,
    finished: bool,
    pending_tools: BTreeMap<usize, (String, String, String)>, // index -> (id, name, args_buf)
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            model: meta.inbound_model,
            finished: false,
            pending_tools: BTreeMap::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn flush_tool(&mut self, index: usize, out: &mut Vec<Vec<u8>>) {
        if let Some((id, name, args_str)) = self.pending_tools.remove(&index) {
            let args = parse_arguments_object(&Value::String(args_str));
            let chunk = json!({
                "candidates": [{
                    "index": 0,
                    "content": {
                        "role": "model",
                        "parts": [{"functionCall": {"id": id, "name": name, "args": args}}],
                    }
                }],
                "modelVersion": self.model,
            });
            out.push(format_sse(None, &chunk.to_string()));
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        match ev {
            CanonicalStreamEvent::Start { model, .. } => {
                if self.model.is_empty()
                    && let Some(m) = model
                {
                    self.model = m;
                }
            }
            CanonicalStreamEvent::TextDelta(t) => {
                let chunk = json!({
                    "candidates": [{
                        "index": 0,
                        "content": {"role": "model", "parts": [{"text": t}]},
                    }],
                    "modelVersion": self.model,
                });
                out.push(format_sse(None, &chunk.to_string()));
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                let chunk = json!({
                    "candidates": [{
                        "index": 0,
                        "content": {"role": "model", "parts": [{"text": t, "thought": true}]},
                    }],
                    "modelVersion": self.model,
                });
                out.push(format_sse(None, &chunk.to_string()));
            }
            CanonicalStreamEvent::ThinkingSignatureDelta(_) => {}
            CanonicalStreamEvent::ToolCallStart {
                index, id, name, ..
            } => {
                self.pending_tools.insert(index, (id, name, String::new()));
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if let Some(entry) = self.pending_tools.get_mut(&index) {
                    entry.2.push_str(&arguments_delta);
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                self.flush_tool(index, &mut out);
            }
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                let remaining: Vec<usize> = self.pending_tools.keys().copied().collect();
                for idx in remaining {
                    self.flush_tool(idx, &mut out);
                }
                if !self.finished {
                    self.finished = true;
                    let mut chunk = json!({
                        "candidates": [{
                            "index": 0,
                            "content": {"role": "model", "parts": []},
                            "finishReason": encode_finish_reason(reason),
                        }],
                        "modelVersion": self.model,
                    });
                    if !self.usage.is_empty() {
                        chunk["usageMetadata"] = encode_usage(self.usage);
                    }
                    out.push(format_sse(None, &chunk.to_string()));
                }
            }
            CanonicalStreamEvent::Error { message, .. } => {
                self.finished = true;
                let chunk = json!({
                    "error": {"code": 500, "message": message, "status": "INTERNAL"}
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
}
