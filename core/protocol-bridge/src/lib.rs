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
mod response_pipeline;
#[cfg(test)]
mod round6_core_tests;
pub mod web_search;

pub use response_pipeline::{
    gather_sse_to_canonical_response, translate_non_stream_to_sse_pure,
    translate_response_non_stream_pure, translate_response_stream_pure,
};

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, without_headers};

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

    use crate::codecs::{SseParser, StreamDecoder, StreamEncoder};
    use crate::response_pipeline::raw_looks_like_sse;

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
mod tests;
