use super::{decode_gemini_func_name, gemini_func_name, synth_gemini_call_id};
use crate::ir::{
    CanonicalError, CanonicalPart, CanonicalResponse, CanonicalSearchHit, CanonicalUsage,
    FileSource, FinishReason, ImageSource, ProtocolKind, RequestMeta, WarningSink,
    get_non_empty_str_val, get_u64_any, is_foreign_signature_envelope, parse_arguments_object,
    wrap_foreign_signature,
};
use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    let unwrapped = match body {
        Value::Array(arr) if !arr.is_empty() => &arr[0],
        other => other,
    };
    let root = unwrapped
        .get("response")
        .filter(|v| v.is_object())
        .unwrap_or(unwrapped);
    if let Some(err) = root.get("error").filter(|e| !e.is_null()) {
        let msg = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
            .unwrap_or("gemini returned error payload");
        return Err(PluginError::internal(format!("upstream error: {msg}")));
    }
    let model = get_non_empty_str_val(root, &["modelVersion", "model_version"])
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let id = get_non_empty_str_val(root, &["responseId", "response_id"])
        .unwrap_or(&meta.response_id)
        .to_string();
    let cand = root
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
            let part_sig = get_non_empty_str_val(p, &["thoughtSignature", "thought_signature"])
                .map(str::to_string);
            if let Some(t) = p.get("text").and_then(Value::as_str) {
                if is_thought {
                    if !t.is_empty() || part_sig.is_some() {
                        parts.push(CanonicalPart::Thinking {
                            text: t.to_string(),
                            signature_protocol: part_sig.as_ref().map(|_| ProtocolKind::Gemini),
                            signature: part_sig,
                            sealed: None,
                        });
                    }
                } else {
                    if !t.is_empty() {
                        parts.push(CanonicalPart::Text(t.to_string()));
                    }
                    if let Some(sig) = part_sig {
                        parts.push(CanonicalPart::Thinking {
                            text: String::new(),
                            signature: Some(sig),
                            signature_protocol: Some(ProtocolKind::Gemini),
                            sealed: None,
                        });
                    }
                }
            } else if is_thought && part_sig.is_some() {
                parts.push(CanonicalPart::Thinking {
                    text: String::new(),
                    signature: part_sig,
                    signature_protocol: Some(ProtocolKind::Gemini),
                    sealed: None,
                });
            } else if let Some(inline) = p.get("inlineData").or_else(|| p.get("inline_data")) {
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
                if !data.is_empty() {
                    if media_type.to_ascii_lowercase().starts_with("image/") {
                        parts.push(CanonicalPart::Image(ImageSource::Base64 {
                            media_type,
                            data,
                        }));
                    } else {
                        parts.push(CanonicalPart::File(FileSource::Base64 {
                            media_type,
                            data,
                            filename: None,
                        }));
                    }
                }
            } else if let Some(fc) = p.get("functionCall").or_else(|| p.get("function_call")) {
                has_tool = true;
                let call_id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| synth_gemini_call_id(&id, idx));
                let name = decode_gemini_func_name(
                    fc.get("name").and_then(Value::as_str).unwrap_or_default(),
                );
                let arguments = parse_arguments_object(fc.get("args").unwrap_or(&Value::Null));
                parts.push(CanonicalPart::ToolCall {
                    id: call_id,
                    name,
                    arguments,
                    thought_signature: part_sig,
                });
            }
        }
    }
    let mut search_count = 0u64;
    if let Some(gm) = cand
        .get("groundingMetadata")
        .or_else(|| cand.get("grounding_metadata"))
        && let Some((queries, hits)) = parse_gemini_grounding(gm)
    {
        search_count = queries.len().max(usize::from(!hits.is_empty())) as u64;
        let query = queries.first().cloned().unwrap_or_default();
        parts.insert(
            0,
            CanonicalPart::WebSearch {
                id: format!("srvtoolu_gm_{id}"),
                query,
                hits,
                error_code: None,
            },
        );
    }
    let prompt_blocked = root
        .get("promptFeedback")
        .or_else(|| root.get("prompt_feedback"))
        .and_then(|pf| get_non_empty_str_val(pf, &["blockReason", "block_reason"]))
        .is_some_and(|r| r != "BLOCK_REASON_UNSPECIFIED");
    let raw_fr = get_non_empty_str_val(&cand, &["finishReason", "finish_reason"]);
    let mut finish_reason = if prompt_blocked && raw_fr.is_none() {
        FinishReason::ContentFilter
    } else {
        parse_finish_reason(raw_fr)
    };
    if has_tool && finish_reason == FinishReason::Stop {
        finish_reason = FinishReason::ToolCalls;
    }
    let mut usage = parse_usage(
        root.get("usageMetadata")
            .or_else(|| root.get("usage_metadata")),
    );
    if search_count > 0 {
        usage.web_search_requests = Some(
            usage
                .web_search_requests
                .map_or(search_count, |prev| prev.max(search_count)),
        );
    }

    Ok(CanonicalResponse {
        id,
        model,
        parts,
        finish_reason,
        usage,
    })
}

pub(super) fn parse_gemini_grounding(gm: &Value) -> Option<(Vec<String>, Vec<CanonicalSearchHit>)> {
    let queries: Vec<String> = gm
        .get("webSearchQueries")
        .or_else(|| gm.get("web_search_queries"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut hits = Vec::new();
    if let Some(chunks) = gm
        .get("groundingChunks")
        .or_else(|| gm.get("grounding_chunks"))
        .and_then(Value::as_array)
    {
        for ch in chunks {
            if let Some(web) = ch.get("web")
                && let Some(uri) = web
                    .get("uri")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                let title = web
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                hits.push(CanonicalSearchHit {
                    title,
                    url: uri.to_string(),
                    snippet: String::new(),
                    page_age: None,
                });
            }
        }
    }
    if queries.is_empty() && hits.is_empty() {
        None
    } else {
        Some((queries, hits))
    }
}

pub(super) fn encode_gemini_grounding(
    queries: &[String],
    hits: &[CanonicalSearchHit],
) -> Option<Value> {
    if queries.is_empty() && hits.is_empty() {
        return None;
    }
    let mut gm = Map::new();
    if !queries.is_empty() {
        gm.insert("webSearchQueries".into(), json!(queries));
    }
    if !hits.is_empty() {
        let chunks: Vec<Value> = hits
            .iter()
            .filter(|h| !h.url.is_empty())
            .map(|h| json!({"web": {"uri": h.url, "title": h.title}}))
            .collect();
        if !chunks.is_empty() {
            gm.insert("groundingChunks".into(), Value::Array(chunks));
        }
    }
    (!gm.is_empty()).then_some(Value::Object(gm))
}

pub fn encode_response(
    resp: &CanonicalResponse,
    meta: &RequestMeta,
    warnings: &mut WarningSink,
) -> Value {
    let mut parts: Vec<Value> = Vec::new();
    let mut grounding_queries: Vec<String> = Vec::new();
    let mut grounding_hits: Vec<CanonicalSearchHit> = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::WebSearch { query, hits, .. } => {
                if !query.is_empty() && !grounding_queries.contains(query) {
                    grounding_queries.push(query.clone());
                }
                grounding_hits.extend(hits.iter().cloned());
            }
            CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                sealed,
            } => {
                if let Some(s) = sealed
                    && s.protocol == ProtocolKind::OpenAiResponses
                {
                    let mut clean = s.raw.clone();
                    if let Some(m) = clean.as_object_mut() {
                        m.remove("content");
                        m.remove("status");
                    }
                    let wrapped =
                        wrap_foreign_signature(ProtocolKind::OpenAiResponses, &clean.to_string());
                    parts.push(json!({
                        "text": text,
                        "thought": true,
                        "thoughtSignature": wrapped,
                    }));
                } else if *signature_protocol == Some(ProtocolKind::Gemini)
                    && let Some(sig) = signature
                        .as_deref()
                        .filter(|s| !s.is_empty() && !is_foreign_signature_envelope(s))
                {
                    if text.is_empty()
                        && let Some(prev) = parts.last_mut()
                        && prev.get("text").is_some()
                        && prev.get("thought").is_none()
                        && prev.get("thoughtSignature").is_none()
                    {
                        prev["thoughtSignature"] = json!(sig);
                    } else {
                        parts.push(json!({
                            "text": text,
                            "thought": true,
                            "thoughtSignature": sig,
                        }));
                    }
                } else if let (Some(proto), Some(raw_sig)) = (
                    *signature_protocol,
                    signature.as_deref().filter(|s| !s.is_empty()),
                ) && proto != ProtocolKind::Gemini
                {
                    let wrapped = wrap_foreign_signature(proto, raw_sig);
                    parts.push(json!({
                        "text": text,
                        "thought": true,
                        "thoughtSignature": wrapped,
                    }));
                } else {
                    if signature.is_some() {
                        warnings.note("dropped:thinking.signature");
                    }
                    if !text.is_empty() {
                        parts.push(json!({"text": text, "thought": true}));
                    }
                }
            }
            CanonicalPart::Text(t) => {
                if !t.is_empty() {
                    parts.push(json!({"text": t}));
                }
            }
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
                    parts.push(json!({"text": format!("![image]({u})")}));
                }
            },
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                thought_signature,
            } => {
                let mut fc = json!({
                    "name": gemini_func_name(name),
                    "args": arguments,
                });
                if !id.is_empty() {
                    fc["id"] = json!(id);
                }
                let mut part = json!({ "functionCall": fc });
                if let Some(sig) = thought_signature.as_deref().filter(|s| !s.is_empty()) {
                    part["thoughtSignature"] = json!(sig);
                }
                parts.push(part);
            }
            _ => {}
        }
    }
    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    let response_id = if resp.id.is_empty() {
        meta.response_id.as_str()
    } else {
        resp.id.as_str()
    };
    let mut cand_obj = json!({
        "index": 0,
        "content": {
            "role": "model",
            "parts": parts,
        },
        "finishReason": encode_finish_reason(resp.finish_reason),
    });
    if let Some(gm) = encode_gemini_grounding(&grounding_queries, &grounding_hits) {
        cand_obj["groundingMetadata"] = gm;
    }
    let mut out = json!({
        "candidates": [cand_obj],
        "modelVersion": model,
        "responseId": response_id,
    });
    if !resp.usage.is_empty() {
        out["usageMetadata"] = encode_usage(resp.usage);
    }
    out
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    let candidate = parsed.and_then(|v| match v {
        Value::Array(arr) => arr.first(),
        other => Some(other),
    });
    if let Some(v) = candidate
        && let Some(err) = v.get("error").filter(|e| !e.is_null())
    {
        let code = get_non_empty_str_val(err, &["status", "type"])
            .unwrap_or("INTERNAL")
            .to_string();
        let message = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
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

pub(super) fn parse_finish_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("MAX_TOKENS") => FinishReason::Length,
        Some("SAFETY")
        | Some("RECITATION")
        | Some("BLOCKLIST")
        | Some("PROHIBITED_CONTENT")
        | Some("SPII")
        | Some("IMAGE_SAFETY") => FinishReason::ContentFilter,
        Some("STOP") | Some("FINISH_REASON_UNSPECIFIED") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

pub(super) fn encode_finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Length => "MAX_TOKENS",
        FinishReason::ContentFilter => "SAFETY",
        FinishReason::Stop | FinishReason::ToolCalls | FinishReason::Other => "STOP",
    }
}

pub(super) struct RawGeminiUsage {
    pub(super) prompt: u64,
    pub(super) candidates: u64,
    pub(super) total_tokens: Option<u64>,
    pub(super) cached: Option<u64>,
    pub(super) thoughts: Option<u64>,
}

pub(super) fn parse_usage_raw(v: Option<&Value>) -> Option<RawGeminiUsage> {
    let u = v?;
    let prompt = get_u64_any(u, &["promptTokenCount", "prompt_token_count"]).unwrap_or(0);
    let candidates =
        get_u64_any(u, &["candidatesTokenCount", "candidates_token_count"]).unwrap_or(0);
    let total_tokens = get_u64_any(u, &["totalTokenCount", "total_token_count"]);
    let cached = get_u64_any(
        u,
        &["cachedContentTokenCount", "cached_content_token_count"],
    );
    let thoughts = get_u64_any(u, &["thoughtsTokenCount", "thoughts_token_count"]);
    if prompt == 0
        && candidates == 0
        && total_tokens.is_none()
        && cached.is_none()
        && thoughts.is_none()
    {
        return None;
    }
    Some(RawGeminiUsage {
        prompt,
        candidates,
        total_tokens,
        cached,
        thoughts,
    })
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(raw) = parse_usage_raw(v) else {
        return CanonicalUsage::default();
    };
    let total_output = raw.candidates.saturating_add(raw.thoughts.unwrap_or(0));
    CanonicalUsage::from_total_prompt(
        raw.prompt,
        total_output,
        raw.total_tokens,
        raw.cached,
        None,
        raw.thoughts,
    )
}

pub(super) fn encode_usage(u: CanonicalUsage) -> Value {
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
