//! `protocol-bridge`：ZenPie 官方 M×N 模型协议转换独占插件（`protocol` 槽位，`ABI 1.1`）。
//!
//! 内部采用星型架构 `M → Canonical IR → N`，完整支持：
//! - `openai_chat`（`POST /v1/chat/completions`）
//! - `openai_responses`（`POST /v1/responses`）
//! - `anthropic`（`POST /v1/messages`）
//! - `gemini`（`POST /v1beta/models/{model}:generateContent` / `:streamGenerateContent?alt=sse`）
//!
//! 零网络权限（`http_allow_hosts = []`），流式 SSE 经宿主 `early-return` + `BodyHandle` 管道逐事件实时改写。

pub mod codecs;
pub mod ir;
#[cfg(test)]
mod regression_tests;
#[cfg(test)]
mod round6_core_tests;
pub mod web_search;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, without_headers};

use crate::codecs::{SseParser, StreamDecoder, StreamEncoder};
use crate::ir::{
    LossyMode, ProtocolKind, RequestMeta, WarningSink, WebSearchMode, WebSearchQuirks,
};

/// 声明本插件支持的全部 4×4 跨协议转换对（12 条跨协议路径）。
pub fn capabilities_json() -> Value {
    let mut pairs = Vec::with_capacity(12);
    for &from in &ProtocolKind::ALL {
        for &to in &ProtocolKind::ALL {
            if from == to {
                continue;
            }
            pairs.push(json!({
                "from": from.as_str(),
                "to": to.as_str(),
                "streaming": true,
            }));
        }
    }
    json!({
        "schema_version": 1,
        "protocols": ProtocolKind::ALL.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "pairs": pairs,
        "supports_strict": true,
    })
}

/// 纯函数请求转换输出。
#[derive(Debug, Clone)]
pub struct PureRequestOut {
    pub url: String,
    pub headers: Vec<Value>,
    pub body: Vec<u8>,
    pub meta: Value,
    pub warnings: Vec<String>,
}

/// 请求转换纯函数：`from -> Canonical IR -> to`。
pub fn translate_request_pure(
    ctx: &Value,
    req_headers: &Value,
    raw_body: &[u8],
) -> Result<PureRequestOut, PluginError> {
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
    let web_search_mode = WebSearchMode::parse(ctx.get("web_search_mode").and_then(Value::as_str));
    let web_search_quirks = WebSearchQuirks::from_ctx(ctx);

    let inbound_model = ctx
        .get("inbound_model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let target_model = ir::get_non_empty_str_val(ctx, &["upstream_model", "target_model"])
        .unwrap_or(inbound_model);
    let ctx_stream = ctx.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let mut body_json: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::invalid_input(format!("invalid JSON request body: {e}")))?;
    web_search::sanitize_synthetic_search_history(from, &mut body_json);
    let mut canonical =
        codecs::decode_request(from, &body_json, inbound_model, ctx_stream, &mut warnings)?;
    canonical.web_search_quirks = web_search_quirks;

    let mut emulated_search_tool = None;
    let mut emulated_search_config = None;
    match web_search_mode {
        WebSearchMode::Native => {}
        WebSearchMode::Drop => {
            if let Some(ws) = canonical.web_search.take() {
                warnings.warn_or_reject(
                    &format!("dropped:hosted_tool:{}", ws.warning_name()),
                    "web_search is disabled or unsupported by upstream",
                )?;
            }
        }
        WebSearchMode::Emulate => {
            if let Some(ws) = canonical.web_search.take() {
                let standin_name = web_search::pick_standin_search_tool_name(&canonical.tools);
                let standin_tool = web_search::build_standin_search_tool(standin_name.clone(), &ws);
                canonical.tools.push(standin_tool);
                emulated_search_tool = Some(standin_name);
                emulated_search_config = Some(ws);
            }
        }
    }

    let effective_inbound_model = if !inbound_model.is_empty() {
        inbound_model.to_string()
    } else {
        canonical.model.clone()
    };
    let effective_target_model = if !target_model.is_empty() {
        target_model.to_string()
    } else {
        effective_inbound_model.clone()
    };
    canonical.model = effective_target_model.clone();

    let encoded = codecs::encode_request(to, &canonical, &mut warnings)?;
    let out_bytes = serde_json::to_vec(&encoded)
        .map_err(|e| PluginError::internal(format!("serialize target request: {e}")))?;
    let out_url = to.endpoint_path(&effective_target_model, canonical.stream);

    // 清理源协议专属头与协商/长度头，避免跨协议泄露给异构上游，并补齐目标协议必备内容类型
    let mut strip_names = vec![
        "content-type",
        "content-length",
        "accept",
        "anthropic-version",
        "anthropic-beta",
    ];
    if !matches!(to, ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses) {
        strip_names.extend_from_slice(&["openai-beta", "openai-organization", "openai-project"]);
    }
    if to != ProtocolKind::Gemini {
        strip_names.extend_from_slice(&["x-goog-api-client", "x-goog-request-params"]);
    }
    let mut out_headers = without_headers(req_headers, &strip_names);
    out_headers.push(header("content-type", "application/json"));
    if to == ProtocolKind::Anthropic {
        out_headers.push(header("anthropic-version", "2023-06-01"));
    }

    let mut responses_tools = std::collections::BTreeMap::new();
    for t in &canonical.tools {
        if let Some(shape) = &t.responses_shape {
            responses_tools.insert(t.name.clone(), shape.clone());
        }
    }

    let meta = RequestMeta {
        inbound_model: effective_inbound_model,
        target_model: effective_target_model,
        stream: canonical.stream,
        response_id: format!(
            "zp_{}",
            ctx.get("request_id")
                .and_then(Value::as_str)
                .unwrap_or("resp")
        ),
        responses_tools,
        emulated_search_tool,
        emulated_search_config,
    };

    Ok(PureRequestOut {
        url: out_url,
        headers: out_headers,
        body: out_bytes,
        meta: meta.to_json(),
        warnings: warnings.into_vec(),
    })
}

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

fn raw_looks_like_sse(raw: &[u8]) -> bool {
    let trimmed_start = match raw.iter().position(|b| !b.is_ascii_whitespace()) {
        Some(i) => &raw[i..],
        None => return false,
    };
    trimmed_start.starts_with(b"data:")
        || trimmed_start.starts_with(b"event:")
        || trimmed_start.starts_with(b":")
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

/// 声明式设置页（兼容 1.0 `layout`/`nodes` + `zenpie-decl 1.1` `status`）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "协议转换矩阵", "children": [
                {"type": "key_value", "label": "支持协议", "value": "OpenAI Chat · OpenAI Responses · Anthropic · Gemini"},
                {"type": "key_value", "label": "双向路径数", "value": "12（4 × 4 全量互转，含流式 SSE）"},
                {"type": "key_value", "label": "网络权限", "value": "无（纯本地内存转换）"}
            ]}
        ],
        "status": {
            "summary": "4x4 protocol matrix active · 12 streaming translation paths",
            "tone": "ok",
            "items": [
                {
                    "label": "Protocols",
                    "value": "openai_chat · openai_responses · anthropic · gemini",
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "Translation Matrix",
                    "value": "12 bidirectional paths (SSE + JSON)",
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "ABI / Strict Mode",
                    "value": "ABI 1.1 · supports_strict = true",
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Network Sandbox",
                    "value": "Zero outbound access (pure in-memory)",
                    "tone": "ok",
                    "mono": false
                }
            ],
            "notices": []
        }
    })
}

/// 判定响应管道的传输模式（严格以 `ctx.stream` 决定返回给客户端的形态，同时探测上游真实负载形态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseWirePlan {
    /// 非流式返回 `application/json`（含错误状态码，或上游虽为 SSE 但客户端请求 `stream=false` 需聚合为 JSON）。
    ClientJson,
    /// 客户端请求 `stream=true`，但上游返回整包 `application/json`，需展开为目标协议标准 SSE 流。
    WholeJsonToClientSse,
    /// 客户端请求 `stream=true` 且上游为 SSE 流，经 `early_return` 增量流式管道转发。
    StreamPipeSse,
}

pub fn plan_response_wire(ctx: &Value, resp_headers: &Value, status: u16) -> ResponseWirePlan {
    if status >= 400 {
        return ResponseWirePlan::ClientJson;
    }
    let want_stream = ctx.get("stream").and_then(Value::as_bool).unwrap_or(false);
    if !want_stream {
        return ResponseWirePlan::ClientJson;
    }
    if let Some(ct) = zenpie_plugins_kit::header_value(resp_headers, "content-type") {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("application/json") && !lower.contains("text/event-stream") {
            return ResponseWirePlan::WholeJsonToClientSse;
        }
    }
    ResponseWirePlan::StreamPipeSse
}

// ---------------------------------------------------------------- WIT 1.1 导出

zenpie_plugin::abi_section_1_1!("protocol-plugin");
zenpie_plugin::export_1_1!("protocol", "capabilities", wasm_capabilities);
zenpie_plugin::export_1_1!("protocol", "translate-request", wasm_translate_request);
zenpie_plugin::export_1_1!("protocol", "translate-response", wasm_translate_response);
zenpie_plugin::export_1_1!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export_1_1!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export_1_1!("ui-decl", "invoke-action", wasm_unsupported);

fn wasm_capabilities(_: Value) -> Option<Value> {
    result(Ok(capabilities_json()))
}

fn wasm_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

fn wasm_unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "protocol-bridge 没有独立界面动作；请在「模型与路由」中调整降级模式",
    )))
}

#[cfg(target_arch = "wasm32")]
fn wasm_translate_request(args: Value) -> Option<Value> {
    use zenpie_plugin::guest::v1_1::host;

    let ctx = &args["ctx"];
    let req = &args["req"];
    let body_h = req["body"].as_u64().unwrap_or(0) as u32;
    let raw = match host::body_read_all(body_h) {
        Ok(b) => b,
        Err(e) => return result(Err(e)),
    };
    host::body_drop(body_h);

    let out = match translate_request_pure(ctx, &req["headers"], &raw) {
        Ok(o) => o,
        Err(e) => return result(Err(e)),
    };
    let out_handle = host::body_from_bytes(&out.body);
    let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(600_000);
    result(Ok(json!({
        "req": {
            "method": method,
            "url": out.url,
            "headers": out.headers,
            "body": out_handle,
            "timeout-ms": timeout_ms,
        },
        "meta": out.meta,
        "warnings": out.warnings,
    })))
}

#[cfg(target_arch = "wasm32")]
fn wasm_translate_response(args: Value) -> Option<Value> {
    use zenpie_plugin::guest::v1_1::host;

    let ctx = &args["ctx"];
    let resp = &args["resp"];
    let status = resp.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
    let upstream_h = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;

    let from = match ProtocolKind::parse(
        ctx.get("from_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    ) {
        Ok(p) => p,
        Err(e) => {
            host::body_drop(upstream_h);
            return result(Err(e));
        }
    };
    let to = match ProtocolKind::parse(
        ctx.get("to_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    ) {
        Ok(p) => p,
        Err(e) => {
            host::body_drop(upstream_h);
            return result(Err(e));
        }
    };

    match plan_response_wire(ctx, &resp["headers"], status) {
        ResponseWirePlan::ClientJson => {
            let raw = match host::body_read_all(upstream_h) {
                Ok(b) => b,
                Err(e) => {
                    host::body_drop(upstream_h);
                    return result(Err(e));
                }
            };
            host::body_drop(upstream_h);
            let (out_bytes, warnings) = match translate_response_non_stream_pure(ctx, status, &raw)
            {
                Ok(v) => v,
                Err(e) => return result(Err(e)),
            };
            let out_h = host::body_from_bytes(&out_bytes);
            let mut out_headers = without_headers(
                &resp["headers"],
                &["content-type", "content-length", "transfer-encoding"],
            );
            out_headers.push(header("content-type", "application/json"));
            return result(Ok(json!({
                "resp": {
                    "status": status,
                    "headers": out_headers,
                    "body": out_h,
                },
                "warnings": warnings,
            })));
        }
        ResponseWirePlan::WholeJsonToClientSse => {
            let raw = match host::body_read_all(upstream_h) {
                Ok(b) => b,
                Err(e) => {
                    host::body_drop(upstream_h);
                    return result(Err(e));
                }
            };
            host::body_drop(upstream_h);
            let (out_bytes, warnings) = if raw_looks_like_sse(&raw) {
                let chunks = translate_response_stream_pure(ctx, &[&raw]);
                match chunks {
                    Ok(frames) => (frames.into_iter().flatten().collect(), Vec::new()),
                    Err(e) => return result(Err(e)),
                }
            } else {
                match translate_non_stream_to_sse_pure(ctx, &raw) {
                    Ok(v) => v,
                    Err(e) => return result(Err(e)),
                }
            };
            let out_h = host::body_from_bytes(&out_bytes);
            let mut out_headers = without_headers(
                &resp["headers"],
                &[
                    "content-type",
                    "content-length",
                    "transfer-encoding",
                    "cache-control",
                ],
            );
            out_headers.push(header("content-type", "text/event-stream; charset=utf-8"));
            out_headers.push(header("cache-control", "no-cache"));
            return result(Ok(json!({
                "resp": {
                    "status": status,
                    "headers": out_headers,
                    "body": out_h,
                },
                "warnings": warnings,
            })));
        }
        ResponseWirePlan::StreamPipeSse => {}
    }

    // 流式 SSE 路径：先通过 early_return 返回响应头 + 管道读端，再增量转换
    let fallback_model = ctx
        .get("inbound_model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let meta = RequestMeta::from_json(
        ctx.get("request_meta").unwrap_or(&Value::Null),
        fallback_model,
        true,
    );
    let (reader, writer) = host::body_new_pipe();
    let mut out_headers = without_headers(
        &resp["headers"],
        &[
            "content-type",
            "content-length",
            "transfer-encoding",
            "cache-control",
        ],
    );
    out_headers.push(header("content-type", "text/event-stream; charset=utf-8"));
    out_headers.push(header("cache-control", "no-cache"));

    host::early_return(&json!({
        "ok": {
            "resp": {
                "status": status,
                "headers": out_headers,
                "body": reader,
            },
            "warnings": [],
        }
    }));

    let mut parser = SseParser::default();
    let mut decoder = StreamDecoder::new(from);
    let mut encoder = StreamEncoder::new(to, meta);
    let mut buf = vec![0u8; 8192];

    let write_all = |frames: Vec<Vec<u8>>| -> bool {
        for frame in frames {
            if host::body_write_chunk(writer, &frame).is_err() {
                return false;
            }
        }
        true
    };

    loop {
        match host::body_read_chunk(upstream_h, &mut buf) {
            Ok(Some(n)) => {
                for frame in parser.push(&buf[..n]) {
                    for ev in decoder.decode_frame(&frame) {
                        if !write_all(encoder.encode_event(ev)) {
                            host::body_drop(upstream_h);
                            host::body_finish(writer, None);
                            return None;
                        }
                    }
                }
            }
            Ok(None) => break,
            Err(e) => {
                host::body_drop(upstream_h);
                host::body_finish(writer, Some(&e));
                return None;
            }
        }
    }

    for frame in parser.finish() {
        for ev in decoder.decode_frame(&frame) {
            if !write_all(encoder.encode_event(ev)) {
                host::body_drop(upstream_h);
                host::body_finish(writer, None);
                return None;
            }
        }
    }
    for ev in decoder.finish() {
        if !write_all(encoder.encode_event(ev)) {
            host::body_drop(upstream_h);
            host::body_finish(writer, None);
            return None;
        }
    }
    let _ = write_all(encoder.finish());
    host::body_drop(upstream_h);
    host::body_finish(writer, None);
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn wasm_translate_request(_: Value) -> Option<Value> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn wasm_translate_response(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codecs::SseParser;

    fn sample_request(proto: ProtocolKind, stream: bool) -> Value {
        match proto {
            ProtocolKind::OpenAiChat => json!({
                "model": "alias-model",
                "stream": stream,
                "max_tokens": 512,
                "temperature": 0.3,
                "messages": [
                    {"role": "system", "content": "Be concise."},
                    {"role": "user", "content": "Weather in Tokyo?"},
                    {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": {"name": "get_weather", "arguments": "{\"city\":\"Tokyo\"}"}
                        }]
                    },
                    {"role": "tool", "tool_call_id": "call_1", "name": "get_weather", "content": "22C sunny"}
                ],
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "description": "Get city weather",
                        "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
                    }
                }]
            }),
            ProtocolKind::OpenAiResponses => json!({
                "model": "alias-model",
                "stream": stream,
                "max_output_tokens": 512,
                "temperature": 0.3,
                "instructions": "Be concise.",
                "input": [
                    {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Weather in Tokyo?"}]},
                    {"type": "function_call", "call_id": "call_1", "name": "get_weather", "arguments": "{\"city\":\"Tokyo\"}"},
                    {"type": "function_call_output", "call_id": "call_1", "output": "22C sunny"}
                ],
                "tools": [{
                    "type": "function",
                    "name": "get_weather",
                    "description": "Get city weather",
                    "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
                }]
            }),
            ProtocolKind::Anthropic => json!({
                "model": "alias-model",
                "stream": stream,
                "max_tokens": 512,
                "temperature": 0.3,
                "system": "Be concise.",
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": "Weather in Tokyo?"}]},
                    {"role": "assistant", "content": [{"type": "tool_use", "id": "call_1", "name": "get_weather", "input": {"city": "Tokyo"}}]},
                    {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "22C sunny"}]}
                ],
                "tools": [{
                    "name": "get_weather",
                    "description": "Get city weather",
                    "input_schema": {"type": "object", "properties": {"city": {"type": "string"}}}
                }]
            }),
            ProtocolKind::Gemini => json!({
                "systemInstruction": {"parts": [{"text": "Be concise."}]},
                "generationConfig": {"maxOutputTokens": 512, "temperature": 0.3},
                "contents": [
                    {"role": "user", "parts": [{"text": "Weather in Tokyo?"}]},
                    {"role": "model", "parts": [{"functionCall": {"id": "call_1", "name": "get_weather", "args": {"city": "Tokyo"}}}]},
                    {"role": "user", "parts": [{"functionResponse": {"id": "call_1", "name": "get_weather", "response": {"result": "22C sunny"}}}]}
                ],
                "tools": [{"functionDeclarations": [{
                    "name": "get_weather",
                    "description": "Get city weather",
                    "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
                }]}]
            }),
        }
    }

    fn sample_non_stream_response(proto: ProtocolKind) -> Value {
        match proto {
            ProtocolKind::OpenAiChat => json!({
                "id": "chatcmpl_1",
                "object": "chat.completion",
                "model": "upstream-m",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "reasoning_content": "checking weather",
                        "content": "It is 22C and sunny in Tokyo.",
                        "tool_calls": [{
                            "id": "call_2",
                            "type": "function",
                            "function": {"name": "get_weather", "arguments": "{\"city\":\"Osaka\"}"}
                        }]
                    },
                    "finish_reason": "tool_calls"
                }],
                "usage": {"prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20}
            }),
            ProtocolKind::OpenAiResponses => json!({
                "id": "resp_1",
                "object": "response",
                "status": "completed",
                "model": "upstream-m",
                "output": [
                    {"id": "rs_0", "type": "reasoning", "summary": [{"type": "summary_text", "text": "checking weather"}]},
                    {"id": "msg_0", "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "It is 22C and sunny in Tokyo."}]},
                    {"id": "fc_0", "type": "function_call", "call_id": "call_2", "name": "get_weather", "arguments": "{\"city\":\"Osaka\"}"}
                ],
                "usage": {"input_tokens": 12, "output_tokens": 8, "total_tokens": 20}
            }),
            ProtocolKind::Anthropic => json!({
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "model": "upstream-m",
                "content": [
                    {"type": "thinking", "thinking": "checking weather", "signature": "sig_xyz"},
                    {"type": "text", "text": "It is 22C and sunny in Tokyo."},
                    {"type": "tool_use", "id": "call_2", "name": "get_weather", "input": {"city": "Osaka"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 12, "output_tokens": 8}
            }),
            ProtocolKind::Gemini => json!({
                "candidates": [{
                    "index": 0,
                    "content": {
                        "role": "model",
                        "parts": [
                            {"text": "checking weather", "thought": true},
                            {"text": "It is 22C and sunny in Tokyo."},
                            {"functionCall": {"id": "call_2", "name": "get_weather", "args": {"city": "Osaka"}}}
                        ]
                    },
                    "finishReason": "STOP"
                }],
                "usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 8, "totalTokenCount": 20},
                "modelVersion": "upstream-m"
            }),
        }
    }

    fn sample_stream_bytes(proto: ProtocolKind) -> Vec<u8> {
        let mut buf = Vec::new();
        let meta = RequestMeta {
            inbound_model: "upstream-m".into(),
            target_model: "upstream-m".into(),
            stream: true,
            response_id: "id_stream".into(),
            ..Default::default()
        };
        let mut enc = StreamEncoder::new(proto, meta);
        let events = vec![
            ir::CanonicalStreamEvent::Start {
                id: Some("id_stream".into()),
                model: Some("upstream-m".into()),
            },
            ir::CanonicalStreamEvent::ThinkingDelta("plan ".into()),
            ir::CanonicalStreamEvent::TextDelta("Hello ".into()),
            ir::CanonicalStreamEvent::TextDelta("world!".into()),
            ir::CanonicalStreamEvent::ToolCallStart {
                index: 0,
                id: "call_s1".into(),
                name: "lookup".into(),
                thought_signature: None,
            },
            ir::CanonicalStreamEvent::ToolCallArgsDelta {
                index: 0,
                arguments_delta: "{\"q\":\"zenpie\"}".into(),
            },
            ir::CanonicalStreamEvent::ToolCallEnd { index: 0 },
            ir::CanonicalStreamEvent::Finish {
                reason: ir::FinishReason::ToolCalls,
                usage: Some(ir::CanonicalUsage {
                    input_tokens: 15,
                    output_tokens: 9,
                    total_tokens: Some(24),
                    cached_tokens: None,
                    cache_write_tokens: None,
                    reasoning_tokens: None,
                    web_search_requests: None,
                }),
            },
        ];
        for ev in events {
            for f in enc.encode_event(ev) {
                buf.extend_from_slice(&f);
            }
        }
        for f in enc.finish() {
            buf.extend_from_slice(&f);
        }
        buf
    }

    #[test]
    fn capabilities_declares_all_12_cross_protocol_pairs() {
        let caps = capabilities_json();
        assert_eq!(caps["schema_version"], 1);
        assert_eq!(caps["supports_strict"], true);
        let pairs = caps["pairs"].as_array().expect("pairs");
        assert_eq!(pairs.len(), 12);
        for p in pairs {
            assert_ne!(p["from"], p["to"]);
            assert_eq!(p["streaming"], true);
        }
    }

    #[test]
    fn golden_matrix_all_12_pairs_non_streaming_request_and_response() {
        for &from in &ProtocolKind::ALL {
            for &to in &ProtocolKind::ALL {
                if from == to {
                    continue;
                }
                let req_body = serde_json::to_vec(&sample_request(from, false)).unwrap();
                let req_ctx = json!({
                    "from_protocol": from.as_str(),
                    "to_protocol": to.as_str(),
                    "inbound_model": "alias-model",
                    "target_model": "upstream-m",
                    "stream": false,
                    "lossy_mode": "best_effort",
                    "request_id": "req_1",
                });
                let req_out = translate_request_pure(&req_ctx, &json!([]), &req_body)
                    .unwrap_or_else(|e| panic!("req {from:?}->{to:?} failed: {e:?}"));
                let target_req: Value = serde_json::from_slice(&req_out.body).unwrap();
                let mut w = WarningSink::new(LossyMode::BestEffort);
                let roundtrip_req =
                    codecs::decode_request(to, &target_req, "upstream-m", false, &mut w).unwrap();
                assert_eq!(
                    roundtrip_req.system,
                    vec!["Be concise."],
                    "{from:?}->{to:?}"
                );
                assert_eq!(roundtrip_req.tools.len(), 1, "{from:?}->{to:?}");
                assert_eq!(
                    roundtrip_req.tools[0].name, "get_weather",
                    "{from:?}->{to:?}"
                );
                assert!(
                    roundtrip_req.messages.iter().any(|m| m
                        .parts
                        .iter()
                        .any(|p| matches!(p, ir::CanonicalPart::ToolCall { name, .. } if name == "get_weather"))),
                    "{from:?}->{to:?} lost tool_call"
                );
                assert!(
                    roundtrip_req.messages.iter().any(|m| m
                        .parts
                        .iter()
                        .any(|p| matches!(p, ir::CanonicalPart::ToolResult { content, .. } if content.contains("22C")))),
                    "{from:?}->{to:?} lost tool_result"
                );

                // 反向响应转换：上游协议 to -> 客户端入站协议 from
                let up_resp = serde_json::to_vec(&sample_non_stream_response(to)).unwrap();
                let resp_ctx = json!({
                    "from_protocol": to.as_str(),
                    "to_protocol": from.as_str(),
                    "inbound_model": "alias-model",
                    "stream": false,
                    "lossy_mode": "best_effort",
                    "request_meta": req_out.meta,
                });
                let (client_bytes, _) =
                    translate_response_non_stream_pure(&resp_ctx, 200, &up_resp)
                        .unwrap_or_else(|e| panic!("resp {to:?}->{from:?} failed: {e:?}"));
                let client_json: Value = serde_json::from_slice(&client_bytes).unwrap();
                let mut rw = WarningSink::new(LossyMode::BestEffort);
                let decoded_resp =
                    codecs::decode_response(from, &client_json, &RequestMeta::default(), &mut rw)
                        .unwrap();
                assert!(
                    decoded_resp.parts.iter().any(|p| matches!(
                        p,
                        ir::CanonicalPart::Text(t) if t.contains("22C and sunny")
                    )),
                    "resp {to:?}->{from:?} lost text: {client_json}"
                );
                assert!(
                    decoded_resp.parts.iter().any(|p| matches!(
                        p,
                        ir::CanonicalPart::Thinking { text, .. } if text.contains("checking weather")
                    )),
                    "resp {to:?}->{from:?} lost thinking: {client_json}"
                );
                assert!(
                    decoded_resp.parts.iter().any(|p| matches!(
                        p,
                        ir::CanonicalPart::ToolCall { name, .. } if name == "get_weather"
                    )),
                    "resp {to:?}->{from:?} lost tool_call: {client_json}"
                );
                assert_eq!(decoded_resp.usage.input_tokens, 12, "resp {to:?}->{from:?}");
                assert_eq!(decoded_resp.usage.output_tokens, 8, "resp {to:?}->{from:?}");
            }
        }
    }

    #[test]
    fn golden_matrix_all_12_pairs_streaming_sse_with_fragmented_chunks() {
        for &from in &ProtocolKind::ALL {
            for &to in &ProtocolKind::ALL {
                if from == to {
                    continue;
                }
                let raw = sample_stream_bytes(from);
                // 刻意切成 17 字节小片，验证跨块 SSE 帧边界处理
                let chunks: Vec<&[u8]> = raw.chunks(17).collect();
                let ctx = json!({
                    "from_protocol": from.as_str(),
                    "to_protocol": to.as_str(),
                    "inbound_model": "alias-model",
                    "stream": true,
                    "request_meta": {"inbound_model": "alias-model", "response_id": "s_1"},
                });
                let emitted = translate_response_stream_pure(&ctx, &chunks)
                    .unwrap_or_else(|e| panic!("stream {from:?}->{to:?} failed: {e:?}"));
                let combined: Vec<u8> = emitted.into_iter().flatten().collect();

                // 用目标协议解码器读回，校验核心流式语义无损
                let mut parser = SseParser::default();
                let mut dec = StreamDecoder::new(to);
                let mut all_ev = Vec::new();
                for f in parser.push(&combined) {
                    all_ev.extend(dec.decode_frame(&f));
                }
                for f in parser.finish() {
                    all_ev.extend(dec.decode_frame(&f));
                }
                all_ev.extend(dec.finish());

                let mut text = String::new();
                let mut thinking = String::new();
                let mut tool_name = String::new();
                let mut tool_args = String::new();
                let mut saw_finish = false;
                let mut usage = ir::CanonicalUsage::default();
                for ev in all_ev {
                    match ev {
                        ir::CanonicalStreamEvent::TextDelta(t) => text.push_str(&t),
                        ir::CanonicalStreamEvent::ThinkingDelta(t) => thinking.push_str(&t),
                        ir::CanonicalStreamEvent::ToolCallStart { name, .. } => {
                            tool_name = name;
                        }
                        ir::CanonicalStreamEvent::ToolCallArgsDelta {
                            arguments_delta, ..
                        } => tool_args.push_str(&arguments_delta),
                        ir::CanonicalStreamEvent::Usage(u) => usage.merge_from(u),
                        ir::CanonicalStreamEvent::Finish { usage: u, .. } => {
                            saw_finish = true;
                            if let Some(u) = u {
                                usage.merge_from(u);
                            }
                        }
                        _ => {}
                    }
                }
                assert_eq!(text, "Hello world!", "stream {from:?}->{to:?}");
                assert_eq!(thinking, "plan ", "stream {from:?}->{to:?}");
                assert_eq!(tool_name, "lookup", "stream {from:?}->{to:?}");
                assert!(
                    tool_args.contains("zenpie"),
                    "stream {from:?}->{to:?} args={tool_args}"
                );
                assert!(saw_finish, "stream {from:?}->{to:?}");
                assert_eq!(usage.input_tokens, 15, "stream {from:?}->{to:?}");
                assert_eq!(usage.output_tokens, 9, "stream {from:?}->{to:?}");
            }
        }
    }

    #[test]
    fn best_effort_records_warnings_while_strict_rejects_with_invalid_input() {
        let req = serde_json::to_vec(&json!({
            "model": "gpt-4o",
            "logprobs": true,
            "response_format": {"type": "json_object"},
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .unwrap();

        let best = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "anthropic",
                "inbound_model": "gpt-4o",
                "target_model": "claude-sonnet-4-5",
                "lossy_mode": "best_effort",
            }),
            &json!([]),
            &req,
        )
        .expect("best_effort should succeed");
        assert!(best.warnings.iter().any(|w| w == "dropped:logprobs"));
        assert!(best.warnings.iter().any(|w| w == "dropped:response_format"));

        let strict_err = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "anthropic",
                "inbound_model": "gpt-4o",
                "target_model": "claude-sonnet-4-5",
                "lossy_mode": "strict",
            }),
            &json!([]),
            &req,
        )
        .expect_err("strict should reject");
        assert_eq!(strict_err.code, "invalid-input");
        assert!(strict_err.message.contains("unsupported_feature"));
    }

    #[test]
    fn upstream_non_2xx_error_maps_to_inbound_protocol_envelope() {
        let anthropic_err = serde_json::to_vec(&json!({
            "type": "error",
            "error": {"type": "invalid_request_error", "message": "bad prompt"}
        }))
        .unwrap();

        // Anthropic -> OpenAI Chat
        let (oa_bytes, _) = translate_response_non_stream_pure(
            &json!({"from_protocol": "anthropic", "to_protocol": "openai_chat"}),
            400,
            &anthropic_err,
        )
        .unwrap();
        let oa: Value = serde_json::from_slice(&oa_bytes).unwrap();
        assert_eq!(oa["error"]["type"], "invalid_request_error");
        assert_eq!(oa["error"]["message"], "bad prompt");

        // Anthropic -> Gemini
        let (gem_bytes, _) = translate_response_non_stream_pure(
            &json!({"from_protocol": "anthropic", "to_protocol": "gemini"}),
            400,
            &anthropic_err,
        )
        .unwrap();
        let gem: Value = serde_json::from_slice(&gem_bytes).unwrap();
        assert_eq!(gem["error"]["code"], 400);
        assert_eq!(gem["error"]["status"], "INVALID_ARGUMENT");
        assert_eq!(gem["error"]["message"], "bad prompt");
    }

    #[test]
    fn multimodal_base64_and_url_image_handling() {
        let b64_req = serde_json::to_vec(&json!({
            "model": "gpt-4o",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "describe"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}
                ]
            }]
        }))
        .unwrap();
        let to_gem = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "gemini",
                "inbound_model": "gpt-4o",
                "target_model": "gemini-2.5-pro",
                "lossy_mode": "strict",
            }),
            &json!([]),
            &b64_req,
        )
        .expect("base64 image maps losslessly to gemini");
        let gem_val: Value = serde_json::from_slice(&to_gem.body).unwrap();
        assert_eq!(
            gem_val["contents"][0]["parts"][1]["inlineData"]["mimeType"],
            "image/png"
        );
        assert_eq!(
            gem_val["contents"][0]["parts"][1]["inlineData"]["data"],
            "iVBORw0KGgo="
        );

        let url_req = serde_json::to_vec(&json!({
            "model": "gpt-4o",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
                ]
            }]
        }))
        .unwrap();
        let best = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "gemini",
                "inbound_model": "gpt-4o",
                "target_model": "gemini-2.5-pro",
                "lossy_mode": "best_effort",
            }),
            &json!([]),
            &url_req,
        )
        .expect("best_effort degrades external URL");
        assert!(best.warnings.iter().any(|w| w == "dropped:image_url"));

        let strict_err = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "gemini",
                "inbound_model": "gpt-4o",
                "target_model": "gemini-2.5-pro",
                "lossy_mode": "strict",
            }),
            &json!([]),
            &url_req,
        )
        .expect_err("strict rejects external image URL for gemini");
        assert_eq!(strict_err.code, "invalid-input");
    }

    #[test]
    fn describe_includes_valid_status_view() {
        let ui: zenpie_decl::PluginUiDescribe =
            serde_json::from_value(describe()).expect("zenpie-decl 1.1 envelope");
        let status = ui.status.as_ref().expect("status");
        zenpie_decl::validate_status_view(status).expect("valid status");
        assert_eq!(status.tone, zenpie_decl::StatusTone::Ok);
    }
}
