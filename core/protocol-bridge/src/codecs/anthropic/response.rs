use super::thinking_cache::record_tool_turn_thinking;
use crate::ir::{
    CanonicalCitation, CanonicalError, CanonicalPart, CanonicalResponse, CanonicalSearchHit,
    CanonicalUsage, FinishReason, ProtocolKind, RequestMeta, SealedThinking, WarningSink,
    decode_safe_anthropic_id, encode_safe_anthropic_id, ensure_id_prefix,
    is_foreign_signature_envelope, parse_arguments_object, wrap_foreign_signature,
};
use crate::web_search::{MAX_CITED_TEXT_CHARS, clip_chars, match_text_citations};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use zenpie_plugin::PluginError;

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    if zenpie_plugins_kit::is_json_error_envelope(body) {
        let err = body.get("error").unwrap_or(body);
        let msg = crate::ir::get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
            .unwrap_or("anthropic returned error payload");
        return Err(PluginError::internal(format!("upstream error: {msg}")));
    }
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
    let mut has_tool_use = false;
    let mut tool_ids_for_cache: Vec<String> = Vec::new();
    let mut search_queries: BTreeMap<String, String> = BTreeMap::new();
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
                    if let Some(cits) = b.get("citations").and_then(Value::as_array) {
                        for c in cits {
                            if let Some(cit) = parse_anthropic_citation(c) {
                                parts.push(CanonicalPart::Citation(cit));
                            }
                        }
                    }
                }
                "server_tool_use" => {
                    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                    if matches!(name, "web_search" | "deepseek_web_search") {
                        let id = b
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("srvtoolu_0")
                            .to_string();
                        let query = b
                            .pointer("/input/query")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        search_queries.insert(id, query);
                    }
                }
                "web_search_tool_result" => {
                    let tid = b
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or("srvtoolu_0")
                        .to_string();
                    let query = search_queries.remove(&tid).unwrap_or_default();
                    let (hits, error_code) = parse_web_search_result_content(b.get("content"));
                    parts.push(CanonicalPart::WebSearch {
                        id: tid,
                        query,
                        hits,
                        error_code,
                    });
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
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if !text.is_empty() || signature.is_some() {
                        parts.push(CanonicalPart::Thinking {
                            text,
                            signature_protocol: signature.as_ref().map(|_| ProtocolKind::Anthropic),
                            signature,
                            sealed: None,
                        });
                    }
                }
                "redacted_thinking" => {
                    parts.push(CanonicalPart::Thinking {
                        text: String::new(),
                        signature: None,
                        signature_protocol: Some(ProtocolKind::Anthropic),
                        sealed: Some(SealedThinking {
                            protocol: ProtocolKind::Anthropic,
                            raw: b.clone(),
                        }),
                    });
                }
                "tool_use" => {
                    has_tool_use = true;
                    let raw_id = b.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
                    let call_id = decode_safe_anthropic_id(raw_id);
                    tool_ids_for_cache.push(raw_id.to_string());
                    if call_id != raw_id {
                        tool_ids_for_cache.push(call_id.clone());
                    }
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
    if has_tool_use {
        record_tool_turn_thinking(&tool_ids_for_cache, &parts);
    }
    let mut finish_reason = parse_stop_reason(body.get("stop_reason").and_then(Value::as_str));
    if has_tool_use && finish_reason == FinishReason::Stop {
        finish_reason = FinishReason::ToolCalls;
    }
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
    let mut all_hits: Vec<CanonicalSearchHit> = Vec::new();
    let mut explicit_citations: Vec<CanonicalCitation> = Vec::new();
    let mut search_count = 0u64;
    for p in &resp.parts {
        match p {
            CanonicalPart::WebSearch { hits, .. } => {
                search_count += 1;
                all_hits.extend(hits.iter().cloned());
            }
            CanonicalPart::Citation(c) => explicit_citations.push(c.clone()),
            _ => {}
        }
    }
    let mut citations_attached = false;
    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                sealed,
            } => {
                if let Some(s) = sealed
                    && s.protocol == ProtocolKind::Anthropic
                {
                    content.push(s.raw.clone());
                    continue;
                }
                let sig = if let Some(s) = sealed
                    && s.protocol == ProtocolKind::OpenAiResponses
                {
                    let mut clean = s.raw.clone();
                    if let Some(m) = clean.as_object_mut() {
                        m.remove("content");
                        m.remove("status");
                    }
                    wrap_foreign_signature(ProtocolKind::OpenAiResponses, &clean.to_string())
                } else if *signature_protocol == Some(ProtocolKind::Anthropic) {
                    signature
                        .as_deref()
                        .filter(|s| !is_foreign_signature_envelope(s))
                        .unwrap_or("")
                        .to_string()
                } else if let (Some(proto), Some(raw_sig)) = (
                    *signature_protocol,
                    signature.as_deref().filter(|s| !s.is_empty()),
                ) {
                    wrap_foreign_signature(proto, raw_sig)
                } else {
                    String::new()
                };
                if text.is_empty() && sig.is_empty() {
                    continue;
                }
                // Anthropic 强类型客户端要求 thinking 块始终带 signature 字段（无签名时写 ""）
                content.push(json!({
                    "type": "thinking",
                    "thinking": text,
                    "signature": sig,
                }));
            }
            CanonicalPart::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                let sid = ensure_id_prefix(id, "srvtoolu_", "srvtoolu_zp_0");
                content.push(json!({
                    "type": "server_tool_use",
                    "id": sid,
                    "name": "web_search",
                    "input": {"query": query},
                }));
                content.push(json!({
                    "type": "web_search_tool_result",
                    "tool_use_id": sid,
                    "content": encode_web_search_result_content(hits, error_code.as_deref()),
                }));
            }
            CanonicalPart::Text(t) => {
                if !t.is_empty() {
                    let mut blk = json!({"type": "text", "text": t});
                    let cits = if !explicit_citations.is_empty() && !citations_attached {
                        citations_attached = true;
                        explicit_citations.clone()
                    } else if explicit_citations.is_empty() && !all_hits.is_empty() {
                        match_text_citations(t, &all_hits)
                    } else {
                        Vec::new()
                    };
                    if !cits.is_empty() {
                        blk["citations"] =
                            Value::Array(cits.iter().map(encode_anthropic_citation).collect());
                    }
                    content.push(blk);
                }
            }
            CanonicalPart::Image(src) => {
                let md = src.to_markdown();
                content.push(json!({"type": "text", "text": md}));
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                thought_signature,
            } => {
                if let Some(gem_sig) = thought_signature.as_deref().filter(|s| !s.is_empty()) {
                    content.push(json!({
                        "type": "thinking",
                        "thinking": "",
                        "signature": wrap_foreign_signature(ProtocolKind::Gemini, gem_sig),
                    }));
                }
                content.push(json!({
                    "type": "tool_use",
                    "id": encode_safe_anthropic_id(id),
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
    let mut final_usage = resp.usage;
    if search_count > 0 {
        final_usage.web_search_requests = Some(
            final_usage
                .web_search_requests
                .map_or(search_count, |prev| prev.max(search_count)),
        );
    }
    json!({
        "id": ensure_id_prefix(&resp.id, "msg_", &meta.response_id),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": encode_stop_reason(resp.finish_reason),
        "stop_sequence": Value::Null,
        "usage": encode_usage(final_usage),
    })
}

pub(super) fn parse_anthropic_citation(c: &Value) -> Option<CanonicalCitation> {
    if c.get("type").and_then(Value::as_str) != Some("web_search_result_location") {
        return None;
    }
    let url = c
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let title = c
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cited_text = c
        .get("cited_text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Some(CanonicalCitation {
        url,
        title,
        cited_text,
        start_index: None,
        end_index: None,
    })
}

pub(super) fn encode_anthropic_citation(c: &CanonicalCitation) -> Value {
    json!({
        "type": "web_search_result_location",
        "url": c.url,
        "title": c.title.as_deref(),
        "encrypted_index": "",
        "cited_text": clip_chars(&c.cited_text, MAX_CITED_TEXT_CHARS),
    })
}

pub(super) fn parse_web_search_result_content(
    val: Option<&Value>,
) -> (Vec<CanonicalSearchHit>, Option<String>) {
    let Some(v) = val else {
        return (Vec::new(), None);
    };
    if let Some(obj) = v.as_object()
        && obj.get("type").and_then(Value::as_str) == Some("web_search_tool_result_error")
    {
        let code = obj
            .get("error_code")
            .and_then(Value::as_str)
            .unwrap_or("unavailable")
            .to_string();
        return (Vec::new(), Some(code));
    }
    let mut hits = Vec::new();
    if let Some(arr) = v.as_array() {
        for item in arr {
            if item.get("type").and_then(Value::as_str) == Some("web_search_tool_result_error") {
                let code = item
                    .get("error_code")
                    .and_then(Value::as_str)
                    .unwrap_or("unavailable")
                    .to_string();
                return (Vec::new(), Some(code));
            }
            let url = item
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if url.is_empty() {
                continue;
            }
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let page_age = item
                .get("page_age")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            hits.push(CanonicalSearchHit {
                title,
                url,
                snippet: String::new(),
                page_age,
            });
        }
    }
    (hits, None)
}

pub(super) fn encode_web_search_result_content(
    hits: &[CanonicalSearchHit],
    error_code: Option<&str>,
) -> Value {
    if let Some(code) = error_code {
        return json!({
            "type": "web_search_tool_result_error",
            "error_code": code,
        });
    }
    Value::Array(
        hits.iter()
            .map(|h| {
                json!({
                    "type": "web_search_result",
                    "url": h.url,
                    "title": h.title,
                    "encrypted_content": "",
                    "page_age": h.page_age.as_deref(),
                })
            })
            .collect(),
    )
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

pub(super) fn parse_stop_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("max_tokens") | Some("model_context_window_exceeded") | Some("length") => {
            FinishReason::Length
        }
        Some("tool_use") | Some("tool_calls") | Some("function_call") => FinishReason::ToolCalls,
        Some("refusal") | Some("content_filter") | Some("content-filter") => {
            FinishReason::ContentFilter
        }
        Some("end_turn") | Some("stop_sequence") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

pub(super) fn encode_stop_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop | FinishReason::Other => "end_turn",
        FinishReason::Length => "max_tokens",
        FinishReason::ToolCalls => "tool_use",
        FinishReason::ContentFilter => "refusal",
    }
}

pub(super) fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cached_tokens = crate::ir::get_u64_any_prefer_nonzero(
        u,
        &[
            "cache_read_input_tokens",
            "cache_read_tokens",
            "cached_tokens",
        ],
    );
    let cache_write_tokens = crate::ir::pick_u64_prefer_nonzero([
        u.get("cache_creation_input_tokens").and_then(Value::as_u64),
        crate::ir::sum_cache_creation_object(u),
    ]);
    let reasoning_tokens = u
        .get("output_tokens_details")
        .and_then(|d| d.get("thinking_tokens"))
        .and_then(Value::as_u64);
    let web_search_requests = u
        .get("server_tool_use")
        .and_then(|s| s.get("web_search_requests"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0);
    CanonicalUsage {
        input_tokens,
        output_tokens,
        total_tokens: None,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
        web_search_requests,
    }
}

pub(super) fn encode_usage(u: CanonicalUsage) -> Value {
    let mut obj = json!({
        "input_tokens": u.input_tokens,
        "output_tokens": u.output_tokens,
    });
    if let Some(c) = u.cached_tokens {
        obj["cache_read_input_tokens"] = json!(c);
    }
    if let Some(w) = u.cache_write_tokens {
        obj["cache_creation_input_tokens"] = json!(w);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["output_tokens_details"] = json!({"thinking_tokens": r});
    }
    if let Some(ws) = u.web_search_requests
        && ws > 0
    {
        obj["server_tool_use"] = json!({"web_search_requests": ws});
    }
    obj
}
