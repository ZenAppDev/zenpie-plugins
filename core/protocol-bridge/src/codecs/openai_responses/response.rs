use super::qualify_tool_name;
use super::request_decode::{extract_custom_tool_input_from_value, extract_reasoning_text};
use crate::ir::{
    CanonicalCitation, CanonicalPart, CanonicalResponse, CanonicalSearchHit, CanonicalUsage,
    FinishReason, ImageSource, ProtocolKind, RequestMeta, SealedThinking, WarningSink,
    arguments_to_string, bound_call_id, ensure_id_prefix, get_non_empty_str_val,
    parse_arguments_object,
};
use crate::web_search::match_text_citations;
use serde_json::{Value, json};
use zenpie_plugin::PluginError;

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    if body.get("status").and_then(Value::as_str) == Some("failed")
        || body.get("error").is_some_and(|e| !e.is_null())
    {
        let err = body.get("error").unwrap_or(&Value::Null);
        let msg = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
            .unwrap_or("openai_responses returned failed status");
        return Err(PluginError::internal(format!("upstream failed: {msg}")));
    }
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&meta.response_id)
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let mut parts = Vec::new();
    let mut has_tool_call = false;
    let mut search_count = 0u64;

    if let Some(items) = body.get("output").and_then(Value::as_array) {
        for item in items {
            let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
            match ty {
                "message" => {
                    if let Some(content) = item.get("content").and_then(Value::as_array) {
                        for c in content {
                            let cty = c.get("type").and_then(Value::as_str).unwrap_or("");
                            if cty == "refusal" {
                                if let Some(t) = get_non_empty_str_val(c, &["refusal", "text"]) {
                                    parts.push(CanonicalPart::Text(t.to_string()));
                                }
                            } else if let Some(t) = c.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                parts.push(CanonicalPart::Text(t.to_string()));
                            }
                            if let Some(anns) = c.get("annotations").and_then(Value::as_array) {
                                for ann in anns {
                                    if let Some(cit) = parse_responses_annotation(ann) {
                                        parts.push(CanonicalPart::Citation(cit));
                                    }
                                }
                            }
                        }
                    }
                }
                "web_search_call" => {
                    search_count += 1;
                    let (id, query, hits, error_code) = parse_responses_web_search_item(item);
                    parts.push(CanonicalPart::WebSearch {
                        id,
                        query,
                        hits,
                        error_code,
                    });
                }
                "reasoning" => {
                    let text = extract_reasoning_text(item);
                    let sealed = item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|_| SealedThinking {
                            protocol: ProtocolKind::OpenAiResponses,
                            raw: item.clone(),
                        });
                    if !text.is_empty() || sealed.is_some() {
                        parts.push(CanonicalPart::Thinking {
                            text,
                            signature: None,
                            signature_protocol: None,
                            sealed,
                        });
                    }
                }
                "function_call" => {
                    has_tool_call = true;
                    let call_id = get_non_empty_str_val(item, &["call_id", "id"])
                        .unwrap_or("call_0")
                        .to_string();
                    let name = qualify_tool_name(item);
                    let arguments =
                        parse_arguments_object(item.get("arguments").unwrap_or(&Value::Null));
                    parts.push(CanonicalPart::ToolCall {
                        id: call_id,
                        name,
                        arguments,
                        thought_signature: None,
                    });
                }
                "custom_tool_call" => {
                    has_tool_call = true;
                    let call_id = get_non_empty_str_val(item, &["call_id", "id"])
                        .unwrap_or("call_0")
                        .to_string();
                    let name = qualify_tool_name(item);
                    let arguments = match item.get("input") {
                        Some(Value::String(s)) => json!({"input": s}),
                        Some(v) => parse_arguments_object(v),
                        None => json!({}),
                    };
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
    let finish_reason = if status == "incomplete" {
        let reason = body
            .get("incomplete_details")
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);
        match reason {
            Some("content_filter") => FinishReason::ContentFilter,
            _ => FinishReason::Length,
        }
    } else if has_tool_call {
        FinishReason::ToolCalls
    } else {
        FinishReason::Stop
    };
    let mut usage = parse_usage(body.get("usage"));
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

pub(super) fn parse_responses_web_search_item(
    item: &Value,
) -> (String, String, Vec<CanonicalSearchHit>, Option<String>) {
    let id = get_non_empty_str_val(item, &["id"])
        .unwrap_or("ws_0")
        .to_string();
    let action = item.get("action").unwrap_or(&Value::Null);
    let query = action
        .get("query")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            action
                .get("queries")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_string();
    let mut hits = Vec::new();
    if let Some(sources) = action.get("sources").and_then(Value::as_array) {
        for src in sources {
            if let Some(url) = src
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let title = src
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                hits.push(CanonicalSearchHit {
                    title,
                    url: url.to_string(),
                    snippet: String::new(),
                    page_age: None,
                });
            }
        }
    }
    let error_code = (item.get("status").and_then(Value::as_str) == Some("failed"))
        .then(|| "unavailable".to_string());
    (id, query, hits, error_code)
}

pub(super) fn parse_responses_annotation(ann: &Value) -> Option<CanonicalCitation> {
    if ann.get("type").and_then(Value::as_str) != Some("url_citation") {
        return None;
    }
    let url = ann
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let title = ann
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let start_index = ann
        .get("start_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let end_index = ann
        .get("end_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    Some(CanonicalCitation {
        url,
        title,
        cited_text: String::new(),
        start_index,
        end_index,
    })
}

pub(super) fn encode_responses_annotation(c: &CanonicalCitation) -> Value {
    json!({
        "type": "url_citation",
        "url": c.url,
        "title": c.title.as_deref().unwrap_or(""),
        "start_index": c.start_index.unwrap_or(0),
        "end_index": c.end_index.unwrap_or(0),
    })
}

pub(super) fn encode_responses_web_search_item(
    id: &str,
    query: &str,
    hits: &[CanonicalSearchHit],
    error_code: Option<&str>,
) -> Value {
    let ws_id = ensure_id_prefix(id, "ws_", "ws_zp_0");
    let status = if error_code.is_some() {
        "failed"
    } else {
        "completed"
    };
    let sources: Vec<Value> = hits
        .iter()
        .filter(|h| !h.url.is_empty())
        .map(|h| json!({"type": "url", "url": h.url}))
        .collect();
    let mut action = json!({
        "type": "search",
        "query": query,
        "queries": if query.is_empty() { json!([]) } else { json!([query]) },
    });
    if !sources.is_empty() {
        action["sources"] = Value::Array(sources);
    }
    json!({
        "id": ws_id,
        "type": "web_search_call",
        "status": status,
        "action": action,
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
    let mut msg_seq = 0usize;
    let mut all_hits: Vec<CanonicalSearchHit> = Vec::new();
    let mut explicit_citations: Vec<CanonicalCitation> = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::WebSearch { hits, .. } => all_hits.extend(hits.iter().cloned()),
            CanonicalPart::Citation(c) => explicit_citations.push(c.clone()),
            _ => {}
        }
    }
    let mut citations_attached = false;

    let flush_text = |output: &mut Vec<Value>, text_parts: &mut Vec<Value>, msg_seq: &mut usize| {
        if !text_parts.is_empty() {
            let id = format!("msg_{}", *msg_seq);
            *msg_seq += 1;
            output.push(json!({
                "id": id,
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": std::mem::take(text_parts),
            }));
        }
    };

    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                sealed,
            } => {
                flush_text(&mut output, &mut text_parts, &mut msg_seq);
                let sealed_val = sealed
                    .as_ref()
                    .filter(|s| s.protocol == ProtocolKind::OpenAiResponses)
                    .map(|s| s.raw.clone())
                    .or_else(|| {
                        (*signature_protocol == Some(ProtocolKind::OpenAiResponses))
                            .then(|| {
                                signature
                                    .as_deref()
                                    .and_then(|sig| serde_json::from_str::<Value>(sig).ok())
                            })
                            .flatten()
                            .filter(|v| {
                                v.get("encrypted_content")
                                    .and_then(Value::as_str)
                                    .is_some_and(|e| !e.is_empty())
                            })
                    });
                if let Some(mut raw_out) = sealed_val {
                    if let Some(m) = raw_out.as_object_mut() {
                        m.remove("content");
                        let default_id = format!("rs_{}", output.len());
                        if !m
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                        {
                            m.insert("id".into(), json!(default_id));
                        }
                        m.insert("type".into(), json!("reasoning"));
                        m.insert("status".into(), json!("completed"));
                        let has_summary = m
                            .get("summary")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty());
                        if !has_summary {
                            if text.is_empty() {
                                m.insert("summary".into(), json!([]));
                            } else {
                                m.insert(
                                    "summary".into(),
                                    json!([{"type": "summary_text", "text": text}]),
                                );
                            }
                        }
                    }
                    output.push(raw_out);
                    continue;
                }
                if signature.is_some() {
                    warnings.note("dropped:thinking.signature");
                }
                if text.is_empty() {
                    continue;
                }
                output.push(json!({
                    "id": format!("rs_{}", output.len()),
                    "type": "reasoning",
                    "status": "completed",
                    "summary": [{"type": "summary_text", "text": text}],
                }));
            }
            CanonicalPart::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                flush_text(&mut output, &mut text_parts, &mut msg_seq);
                output.push(encode_responses_web_search_item(
                    id,
                    query,
                    hits,
                    error_code.as_deref(),
                ));
            }
            CanonicalPart::Text(t) => {
                full_text.push_str(t);
                let cits = if !explicit_citations.is_empty() && !citations_attached {
                    citations_attached = true;
                    explicit_citations.clone()
                } else if explicit_citations.is_empty() && !all_hits.is_empty() {
                    match_text_citations(t, &all_hits)
                } else {
                    Vec::new()
                };
                let annotations: Vec<Value> =
                    cits.iter().map(encode_responses_annotation).collect();
                text_parts
                    .push(json!({"type": "output_text", "text": t, "annotations": annotations}));
            }
            CanonicalPart::Image(src) => {
                let md = match src {
                    ImageSource::Base64 { media_type, data } => {
                        format!("![image](data:{media_type};base64,{data})")
                    }
                    ImageSource::Url(u) => format!("![image]({u})"),
                };
                full_text.push_str(&md);
                text_parts.push(json!({"type": "output_text", "text": md, "annotations": []}));
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                flush_text(&mut output, &mut text_parts, &mut msg_seq);
                let bounded_id = bound_call_id(id);
                if let Some(shape) = meta.responses_tools.get(name) {
                    if shape.is_custom {
                        let mut item = json!({
                            "id": format!("ct_{}", output.len()),
                            "type": "custom_tool_call",
                            "status": "completed",
                            "call_id": bounded_id,
                            "name": shape.raw_name,
                            "input": extract_custom_tool_input_from_value(arguments),
                        });
                        if let Some(ns) = &shape.namespace {
                            item["namespace"] = json!(ns);
                        }
                        output.push(item);
                    } else {
                        let mut item = json!({
                            "id": format!("fc_{}", output.len()),
                            "type": "function_call",
                            "status": "completed",
                            "call_id": bounded_id,
                            "name": shape.raw_name,
                            "arguments": arguments_to_string(arguments),
                        });
                        if let Some(ns) = &shape.namespace {
                            item["namespace"] = json!(ns);
                            item["encrypted_function_args"] = json!([]);
                        }
                        output.push(item);
                    }
                } else {
                    output.push(json!({
                        "id": format!("fc_{}", output.len()),
                        "type": "function_call",
                        "status": "completed",
                        "call_id": bounded_id,
                        "name": name,
                        "arguments": arguments_to_string(arguments),
                    }));
                }
            }
            _ => {}
        }
    }
    flush_text(&mut output, &mut text_parts, &mut msg_seq);

    let status = match resp.finish_reason {
        FinishReason::Length | FinishReason::ContentFilter => "incomplete",
        _ => "completed",
    };
    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    let resp_id = ensure_id_prefix(&resp.id, "resp_", &meta.response_id);
    let incomplete_details = if status == "incomplete" {
        json!({
            "reason": if resp.finish_reason == FinishReason::ContentFilter {
                "content_filter"
            } else {
                "max_output_tokens"
            }
        })
    } else {
        Value::Null
    };
    let mut obj = json!({
        "id": resp_id,
        "object": "response",
        "created_at": 0,
        "status": status,
        "model": model,
        "output": output,
        "output_text": full_text,
        "incomplete_details": incomplete_details,
        "parallel_tool_calls": true,
        "tool_choice": "auto",
        "tools": [],
        "error": Value::Null,
    });
    if !resp.usage.is_empty() {
        obj["usage"] = encode_usage(resp.usage);
    }
    obj
}

pub(super) fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = crate::ir::get_u64_any(u, &["input_tokens", "prompt_tokens"]).unwrap_or(0);
    let output_tokens =
        crate::ir::get_u64_any(u, &["output_tokens", "completion_tokens"]).unwrap_or(0);
    let total_tokens = u.get("total_tokens").and_then(Value::as_u64);
    let cached_tokens = crate::ir::pick_u64_prefer_nonzero([
        u.get("input_tokens_details").and_then(|d| {
            crate::ir::get_u64_any_prefer_nonzero(
                d,
                &[
                    "cached_tokens",
                    "cache_read_tokens",
                    "cache_read_input_tokens",
                ],
            )
        }),
        u.get("prompt_tokens_details").and_then(|d| {
            crate::ir::get_u64_any_prefer_nonzero(
                d,
                &[
                    "cached_tokens",
                    "cache_read_tokens",
                    "cache_read_input_tokens",
                ],
            )
        }),
        crate::ir::get_u64_any_prefer_nonzero(
            u,
            &[
                "cache_read_input_tokens",
                "cache_read_tokens",
                "cached_tokens",
                "prompt_cache_hit_tokens",
                "num_cached_tokens",
            ],
        ),
    ]);
    let cache_write_tokens = crate::ir::pick_u64_prefer_nonzero([
        u.get("input_tokens_details").and_then(|d| {
            crate::ir::get_u64_any_prefer_nonzero(
                d,
                &[
                    "cache_write_tokens",
                    "cache_creation_tokens",
                    "cache_creation_input_tokens",
                ],
            )
        }),
        u.get("prompt_tokens_details").and_then(|d| {
            crate::ir::get_u64_any_prefer_nonzero(
                d,
                &[
                    "cache_write_tokens",
                    "cache_creation_tokens",
                    "cache_creation_input_tokens",
                ],
            )
        }),
        crate::ir::get_u64_any_prefer_nonzero(
            u,
            &[
                "cache_creation_input_tokens",
                "cache_write_input_tokens",
                "cache_write_tokens",
                "cache_creation_tokens",
            ],
        ),
        crate::ir::sum_cache_creation_object(u),
    ]);
    let reasoning_tokens = crate::ir::pick_u64_prefer_nonzero([
        u.get("output_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64),
        u.get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64),
        u.get("reasoning_tokens").and_then(Value::as_u64),
    ]);
    let cache_sum = cached_tokens
        .unwrap_or(0)
        .saturating_add(cache_write_tokens.unwrap_or(0));
    if input_tokens >= cache_sum {
        CanonicalUsage::from_total_prompt(
            input_tokens,
            output_tokens,
            total_tokens,
            cached_tokens,
            cache_write_tokens,
            reasoning_tokens,
        )
    } else {
        CanonicalUsage {
            input_tokens,
            output_tokens,
            total_tokens,
            cached_tokens,
            cache_write_tokens,
            reasoning_tokens,
            web_search_requests: None,
        }
    }
}

pub(super) fn encode_usage(u: CanonicalUsage) -> Value {
    let mut input_details = json!({
        "cached_tokens": u.cached_tokens.unwrap_or(0),
    });
    if let Some(w) = u.cache_write_tokens {
        input_details["cache_write_tokens"] = json!(w);
    }
    json!({
        "input_tokens": u.prompt_tokens(),
        "input_tokens_details": input_details,
        "output_tokens": u.output_tokens,
        "output_tokens_details": {
            "reasoning_tokens": u.reasoning_tokens.unwrap_or(0),
        },
        "total_tokens": u.total(),
    })
}
