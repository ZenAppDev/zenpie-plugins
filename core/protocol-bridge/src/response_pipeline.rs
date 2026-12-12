use serde_json::Value;
use zenpie_plugin::PluginError;

use crate::codecs::{self, SseParser, StreamDecoder, StreamEncoder};
use crate::ir::{self, LossyMode, ProtocolKind, RequestMeta, WarningSink};

/// 将上游 SSE 流聚合并转换为单个非流式目标协议 JSON 响应（用于客户端 `stream=false` 但上游返回 `text/event-stream` 的场景）。
pub fn gather_sse_to_canonical_response(
    from: ProtocolKind,
    meta: &RequestMeta,
    raw_sse: &[u8],
) -> Result<ir::CanonicalResponse, PluginError> {
    struct GatherTool {
        id: String,
        name: String,
        args: String,
        thought_signature: Option<String>,
    }

    let mut parser = SseParser::default();
    let mut decoder = StreamDecoder::new(from);
    let mut events = Vec::new();
    for frame in parser.push(raw_sse) {
        events.extend(decoder.decode_frame(&frame));
    }
    for frame in parser.finish() {
        events.extend(decoder.decode_frame(&frame));
    }
    events.extend(decoder.finish());

    let mut resp_id = meta.response_id.clone();
    let mut model = meta.inbound_model.clone();
    let mut thinking_text = String::new();
    let mut thinking_sig: Option<(ProtocolKind, String)> = None;
    let mut responses_sealed: Vec<Value> = Vec::new();
    let mut text_buf = String::new();
    let mut searches: Vec<ir::CanonicalPart> = Vec::new();
    let mut citations: Vec<ir::CanonicalPart> = Vec::new();
    let mut tools: std::collections::BTreeMap<usize, GatherTool> =
        std::collections::BTreeMap::new();
    let mut usage = ir::CanonicalUsage::default();
    let mut finish_reason = ir::FinishReason::Stop;

    for ev in events {
        match ev {
            ir::CanonicalStreamEvent::Start { id, model: m } => {
                if let Some(id) = id.filter(|s| !s.is_empty()) {
                    resp_id = id;
                }
                if let Some(m) = m.filter(|s| !s.is_empty()) {
                    model = m;
                }
            }
            ir::CanonicalStreamEvent::ThinkingDelta(d) => thinking_text.push_str(&d),
            ir::CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if !signature.is_empty() {
                    if protocol == ProtocolKind::OpenAiResponses {
                        if let Ok(mut clean) = serde_json::from_str::<Value>(&signature) {
                            if let Some(m) = clean.as_object_mut() {
                                m.remove("content");
                                m.remove("status");
                            }
                            if clean
                                .get("encrypted_content")
                                .and_then(Value::as_str)
                                .is_some_and(|s| !s.is_empty())
                            {
                                responses_sealed.push(clean);
                            }
                        }
                    } else {
                        match &mut thinking_sig {
                            Some((p, existing)) if *p == protocol => existing.push_str(&signature),
                            _ => thinking_sig = Some((protocol, signature)),
                        }
                    }
                }
            }
            ir::CanonicalStreamEvent::TextDelta(t) => text_buf.push_str(&t),
            ir::CanonicalStreamEvent::ToolCallStart {
                index,
                id,
                name,
                thought_signature,
            } => {
                tools.insert(
                    index,
                    GatherTool {
                        id,
                        name,
                        args: String::new(),
                        thought_signature,
                    },
                );
            }
            ir::CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if let Some(t) = tools.get_mut(&index) {
                    t.args.push_str(&arguments_delta);
                }
            }
            ir::CanonicalStreamEvent::ToolCallEnd { .. } => {}
            ir::CanonicalStreamEvent::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                searches.push(ir::CanonicalPart::WebSearch {
                    id,
                    query,
                    hits,
                    error_code,
                });
            }
            ir::CanonicalStreamEvent::Citation(cit) => {
                citations.push(ir::CanonicalPart::Citation(cit));
            }
            ir::CanonicalStreamEvent::Usage(u) => usage.merge_from(u),
            ir::CanonicalStreamEvent::Finish { reason, usage: u } => {
                finish_reason = reason;
                if let Some(u) = u {
                    usage.merge_from(u);
                }
            }
            ir::CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                return Err(PluginError::internal(format!(
                    "upstream stream failed ({error_type}): {message}"
                )));
            }
        }
    }

    let mut parts = Vec::new();
    if !responses_sealed.is_empty() {
        let mut iter = responses_sealed.into_iter();
        if let Some(first_raw) = iter.next() {
            parts.push(ir::CanonicalPart::Thinking {
                text: thinking_text,
                signature: None,
                signature_protocol: None,
                sealed: Some(ir::SealedThinking {
                    protocol: ProtocolKind::OpenAiResponses,
                    raw: first_raw,
                }),
            });
        }
        for extra_raw in iter {
            parts.push(ir::CanonicalPart::Thinking {
                text: String::new(),
                signature: None,
                signature_protocol: None,
                sealed: Some(ir::SealedThinking {
                    protocol: ProtocolKind::OpenAiResponses,
                    raw: extra_raw,
                }),
            });
        }
    } else if !thinking_text.is_empty() || thinking_sig.is_some() {
        let (sig_proto, sig) = match thinking_sig {
            Some((p, s)) => (Some(p), Some(s)),
            None => (None, None),
        };
        parts.push(ir::CanonicalPart::Thinking {
            text: thinking_text,
            signature: sig,
            signature_protocol: sig_proto,
            sealed: None,
        });
    }
    parts.extend(searches);
    if !text_buf.is_empty() {
        parts.push(ir::CanonicalPart::Text(text_buf));
    }
    parts.extend(citations);
    let has_tools = !tools.is_empty();
    for (_, t) in tools {
        parts.push(ir::CanonicalPart::ToolCall {
            id: t.id,
            name: t.name,
            arguments: ir::parse_arguments_object(&Value::String(t.args)),
            thought_signature: t.thought_signature,
        });
    }
    if has_tools && finish_reason == ir::FinishReason::Stop {
        finish_reason = ir::FinishReason::ToolCalls;
    }

    Ok(ir::CanonicalResponse {
        id: resp_id,
        model,
        parts,
        finish_reason,
        usage,
    })
}

/// 将单个非流式上游 JSON 响应转换为目标协议的标准 SSE 事件字节流（用于客户端 `stream=true` 但上游回传整包 `application/json` 的场景）。
pub fn translate_non_stream_to_sse_pure(
    ctx: &Value,
    raw_body: &[u8],
) -> Result<(Vec<u8>, Vec<String>), PluginError> {
    let from = ProtocolKind::parse(
        ctx.get("from_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let to = ProtocolKind::parse(
        ctx.get("to_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let lossy = LossyMode::parse(ctx.get("lossy_mode").and_then(Value::as_str));
    let mut warnings = WarningSink::new(lossy);
    let fallback_model = ctx
        .get("inbound_model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let meta = RequestMeta::from_json(
        ctx.get("request_meta").unwrap_or(&Value::Null),
        fallback_model,
        true,
    );
    let body_json: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::internal(format!("invalid upstream JSON response: {e}")))?;
    let canonical = codecs::decode_response(from, &body_json, &meta, &mut warnings)?;

    let mut encoder = StreamEncoder::new(to, meta.clone());
    let mut out = Vec::new();
    let mut push_ev = |ev: ir::CanonicalStreamEvent| {
        for frame in encoder.encode_event(ev) {
            out.extend_from_slice(&frame);
        }
    };

    push_ev(ir::CanonicalStreamEvent::Start {
        id: (!canonical.id.is_empty()).then(|| canonical.id.clone()),
        model: (!canonical.model.is_empty()).then(|| canonical.model.clone()),
    });
    let mut tool_idx = 0usize;
    for part in canonical.parts {
        match part {
            ir::CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                sealed,
            } => {
                if !text.is_empty() {
                    push_ev(ir::CanonicalStreamEvent::ThinkingDelta(text));
                }
                if let Some(s) = sealed
                    && s.protocol == ProtocolKind::OpenAiResponses
                {
                    let mut clean = s.raw;
                    if let Some(m) = clean.as_object_mut() {
                        m.remove("content");
                        m.remove("status");
                    }
                    if clean
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .is_some_and(|e| !e.is_empty())
                    {
                        push_ev(ir::CanonicalStreamEvent::ThinkingSignatureDelta {
                            protocol: ProtocolKind::OpenAiResponses,
                            signature: clean.to_string(),
                        });
                    }
                } else if let (Some(proto), Some(sig)) =
                    (signature_protocol, signature.filter(|s| !s.is_empty()))
                {
                    push_ev(ir::CanonicalStreamEvent::ThinkingSignatureDelta {
                        protocol: proto,
                        signature: sig,
                    });
                }
            }
            ir::CanonicalPart::Text(t) => {
                if !t.is_empty() {
                    push_ev(ir::CanonicalStreamEvent::TextDelta(t));
                }
            }
            ir::CanonicalPart::Image(src) => match src {
                ir::ImageSource::Base64 { media_type, data } => {
                    push_ev(ir::CanonicalStreamEvent::TextDelta(format!(
                        "![image](data:{media_type};base64,{data})"
                    )));
                }
                ir::ImageSource::Url(u) => {
                    push_ev(ir::CanonicalStreamEvent::TextDelta(format!(
                        "![image]({u})"
                    )));
                }
            },
            ir::CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                thought_signature,
            } => {
                let idx = tool_idx;
                tool_idx += 1;
                push_ev(ir::CanonicalStreamEvent::ToolCallStart {
                    index: idx,
                    id,
                    name,
                    thought_signature,
                });
                let args_str = ir::arguments_to_string(&arguments);
                if !args_str.is_empty() {
                    push_ev(ir::CanonicalStreamEvent::ToolCallArgsDelta {
                        index: idx,
                        arguments_delta: args_str,
                    });
                }
                push_ev(ir::CanonicalStreamEvent::ToolCallEnd { index: idx });
            }
            ir::CanonicalPart::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                push_ev(ir::CanonicalStreamEvent::WebSearch {
                    id,
                    query,
                    hits,
                    error_code,
                });
            }
            ir::CanonicalPart::Citation(cit) => {
                push_ev(ir::CanonicalStreamEvent::Citation(cit));
            }
            _ => {}
        }
    }
    push_ev(ir::CanonicalStreamEvent::Finish {
        reason: canonical.finish_reason,
        usage: (!canonical.usage.is_empty()).then_some(canonical.usage),
    });
    for frame in encoder.finish() {
        out.extend_from_slice(&frame);
    }
    Ok((out, warnings.into_vec()))
}

/// 纯函数非流式响应转换：`from (upstream) -> Canonical IR -> to (inbound)`（自动兼容上游意外返回 SSE 流的聚合转换）。
pub fn translate_response_non_stream_pure(
    ctx: &Value,
    status: u16,
    raw_body: &[u8],
) -> Result<(Vec<u8>, Vec<String>), PluginError> {
    let from = ProtocolKind::parse(
        ctx.get("from_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let to = ProtocolKind::parse(
        ctx.get("to_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    if status >= 400 {
        let err = codecs::decode_error(from, status, raw_body);
        let encoded = codecs::encode_error(to, &err);
        let bytes = serde_json::to_vec(&encoded)
            .map_err(|e| PluginError::internal(format!("serialize error: {e}")))?;
        return Ok((bytes, Vec::new()));
    }

    let lossy = LossyMode::parse(ctx.get("lossy_mode").and_then(Value::as_str));
    let mut warnings = WarningSink::new(lossy);
    let fallback_model = ctx
        .get("inbound_model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let meta = RequestMeta::from_json(
        ctx.get("request_meta").unwrap_or(&Value::Null),
        fallback_model,
        false,
    );
    let canonical = if let Ok(body_json) = serde_json::from_slice::<Value>(raw_body) {
        codecs::decode_response(from, &body_json, &meta, &mut warnings)?
    } else if raw_looks_like_sse(raw_body) {
        gather_sse_to_canonical_response(from, &meta, raw_body)?
    } else {
        let err = serde_json::from_slice::<Value>(raw_body).unwrap_err();
        return Err(PluginError::internal(format!(
            "invalid upstream JSON response: {err}"
        )));
    };
    let encoded = codecs::encode_response(to, &canonical, &meta, &mut warnings);
    let out_bytes = serde_json::to_vec(&encoded)
        .map_err(|e| PluginError::internal(format!("serialize response: {e}")))?;
    Ok((out_bytes, warnings.into_vec()))
}

pub(crate) fn raw_looks_like_sse(raw: &[u8]) -> bool {
    let trimmed_start = match raw.iter().position(|b| !b.is_ascii_whitespace()) {
        Some(i) => &raw[i..],
        None => return false,
    };
    trimmed_start.starts_with(b"data:")
        || trimmed_start.starts_with(b"event:")
        || trimmed_start.starts_with(b":")
        || trimmed_start.starts_with(b"id:")
        || trimmed_start.starts_with(b"retry:")
}

/// 纯函数流式 SSE 转换（按任意分块序列模拟真实流式增量处理，供单测与 Golden Tests 校验）。
pub fn translate_response_stream_pure(
    ctx: &Value,
    chunks: &[&[u8]],
) -> Result<Vec<Vec<u8>>, PluginError> {
    let from = ProtocolKind::parse(
        ctx.get("from_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let to = ProtocolKind::parse(
        ctx.get("to_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let fallback_model = ctx
        .get("inbound_model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let meta = RequestMeta::from_json(
        ctx.get("request_meta").unwrap_or(&Value::Null),
        fallback_model,
        true,
    );

    let mut parser = SseParser::default();
    let mut decoder = StreamDecoder::new(from);
    let mut encoder = StreamEncoder::new(to, meta);
    let mut emitted = Vec::new();

    for chunk in chunks {
        for frame in parser.push(chunk) {
            for ev in decoder.decode_frame(&frame) {
                emitted.extend(encoder.encode_event(ev));
            }
        }
    }
    for frame in parser.finish() {
        for ev in decoder.decode_frame(&frame) {
            emitted.extend(encoder.encode_event(ev));
        }
    }
    for ev in decoder.finish() {
        emitted.extend(encoder.encode_event(ev));
    }
    emitted.extend(encoder.finish());
    Ok(emitted)
}
