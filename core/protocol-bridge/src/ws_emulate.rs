//! 同协议预处理、入站元信息探测与多轮仿真搜索控制操作分发层。

pub mod emitter;
pub mod round;
pub mod same_proto;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::ir::ProtocolKind;
use crate::reasoning::extract_inbound_reasoning_effort;
use crate::web_search::{CanonicalSearchHit, parse_raw_search_tool_result};
use emitter::{EmulatedClientEmitter, RoundParsed, RoundToolCall, RoundUsage};
use round::{append_target_round_exchange, format_hits_for_model, parse_round_payload};
use same_proto::{extract_inbound_web_search, remove_standin_tool_from_target};

/// `ctx.op == "inspect-inbound"`：提取入站推理强度、原生 `web_search` 声明与路由特征。
#[inline(never)]
pub fn handle_inspect_inbound(ctx: &Value, raw_body: &[u8]) -> Result<Value, PluginError> {
    handle_inspect_inbound_with_headers(ctx, &Value::Null, raw_body)
}

/// `ctx.op == "inspect-inbound"`（含入站请求头）：提取推理强度、`web_search` 与结构化路由特征。
#[inline(never)]
pub fn handle_inspect_inbound_with_headers(
    ctx: &Value,
    req_headers: &Value,
    raw_body: &[u8],
) -> Result<Value, PluginError> {
    let proto_raw = ctx
        .get("protocol")
        .or_else(|| ctx.get("from_protocol"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let proto = ProtocolKind::parse(proto_raw)?;
    let body: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::invalid_input(format!("invalid JSON request body: {e}")))?;
    let effort = extract_inbound_reasoning_effort(proto, &body);
    let ws = extract_inbound_web_search(proto, &body).map(|i| i.to_json());
    let routing_features =
        crate::routing_inspect::extract_routing_features(proto, req_headers, &body);
    let include_context = ctx
        .get("include_context")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_preview = ctx
        .get("include_preview")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut out = json!({
        "reasoning_effort": effort,
        "web_search": ws,
        "routing_features": routing_features,
    });
    if include_context {
        let mut extracted =
            crate::context_breakdown::extract_context_breakdown(proto, &body, include_preview);
        if let (Value::Object(m), Value::Object(src)) = (&mut out, &mut extracted) {
            if let Some(bd) = src.remove("context_breakdown") {
                m.insert("context_breakdown".into(), bd);
            }
            if include_preview && let Some(previews) = src.remove("preview_sections") {
                m.insert("preview_sections".into(), previews);
            }
        }
    }
    Ok(out)
}

/// `ctx.op == "ws-append-round"`：在目标协议请求体中追加一轮替身调用及搜索结果（必要时移除替身声明）。
#[inline(never)]
pub fn handle_ws_append_round(ctx: &Value, raw_body: &[u8]) -> Result<Vec<u8>, PluginError> {
    let payload: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::invalid_input(format!("invalid ws-append-round JSON: {e}")))?;
    let proto_raw = ctx
        .get("target_protocol")
        .or_else(|| ctx.get("to_protocol"))
        .or_else(|| payload.get("target_protocol"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let proto = ProtocolKind::parse(proto_raw)?;
    let standin = ctx
        .get("standin_tool_name")
        .or_else(|| payload.get("standin_tool_name"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let remove_standin = ctx
        .get("remove_standin")
        .or_else(|| payload.get("remove_standin"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut req = payload
        .get("req")
        .cloned()
        .ok_or_else(|| PluginError::invalid_input("ws-append-round missing `req`"))?;
    if remove_standin && !standin.is_empty() {
        remove_standin_tool_from_target(proto, &mut req, standin);
    }
    let parsed = payload
        .get("parsed")
        .map(RoundParsed::from_json)
        .unwrap_or_default();
    let results: Vec<(String, String, bool)> = payload
        .get("results")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|item| {
                    if let Some(a) = item.as_array() {
                        (
                            a.first()
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            a.get(1)
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            a.get(2).and_then(Value::as_bool).unwrap_or(false),
                        )
                    } else {
                        (
                            item.get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            item.get("content")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            item.get("is_error")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        )
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    append_target_round_exchange(proto, &mut req, &parsed, &results);
    serde_json::to_vec(&req)
        .map_err(|e| PluginError::internal(format!("serialize ws-append-round request: {e}")))
}

/// 构造二进制帧 `[4B LE header_len][header_json][raw_upstream_bytes]`。
pub fn pack_round_step_input(header_json: &Value, raw_upstream: &[u8]) -> Vec<u8> {
    let header_bytes = serde_json::to_vec(header_json).unwrap_or_default();
    let len = header_bytes.len() as u32;
    let mut out = Vec::with_capacity(4 + header_bytes.len() + raw_upstream.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&header_bytes);
    out.extend_from_slice(raw_upstream);
    out
}

/// `ctx.op == "ws-parse-emit-round"`：解析一轮原始上游响应并增量吐出客户端 SSE 帧。
#[inline(never)]
pub fn handle_ws_parse_emit_round(raw_body: &[u8]) -> Result<Vec<u8>, PluginError> {
    if raw_body.len() < 4 {
        return Err(PluginError::invalid_input(
            "ws-parse-emit-round payload truncated",
        ));
    }
    let header_len =
        u32::from_le_bytes([raw_body[0], raw_body[1], raw_body[2], raw_body[3]]) as usize;
    if raw_body.len() < 4 + header_len {
        return Err(PluginError::invalid_input(
            "ws-parse-emit-round header truncated",
        ));
    }
    let meta: Value = serde_json::from_slice(&raw_body[4..4 + header_len])
        .map_err(|e| PluginError::invalid_input(format!("invalid round-step header: {e}")))?;
    let raw_upstream = &raw_body[4 + header_len..];

    let target_proto = ProtocolKind::parse(
        meta.get("target_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let standin = meta
        .get("standin_tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let mut emitter = if let Some(state_val) = meta.get("state").filter(|v| !v.is_null()) {
        EmulatedClientEmitter::from_json(state_val).ok_or_else(|| {
            PluginError::invalid_input("invalid EmulatedClientEmitter state in ws-parse-emit-round")
        })?
    } else {
        let inbound_proto = ProtocolKind::parse(
            meta.get("inbound_protocol")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )?;
        let model = meta
            .get("inbound_model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let req_id = meta
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let responses_tools = crate::ir::decode_responses_tools_map(
            meta.get("responses_tools")
                .or_else(|| meta.pointer("/request_meta/responses_tools")),
        );
        EmulatedClientEmitter::new_with_tools(inbound_proto, model, req_id, responses_tools)
    };

    let mut frames = Vec::new();
    let parsed = parse_round_payload(
        target_proto,
        raw_upstream,
        standin,
        &mut emitter,
        &mut frames,
    );
    let out = json!({
        "parsed": parsed.to_json(),
        "frames": frames,
        "state": emitter.to_json(),
    });
    serde_json::to_vec(&out)
        .map_err(|e| PluginError::internal(format!("serialize ws-parse-emit-round: {e}")))
}

/// `ctx.op == "ws-emit-searches"`：将搜索结果或客户端工具调用编码为客户端协议帧并更新状态机。
#[inline(never)]
pub fn handle_ws_emit_searches(raw_body: &[u8]) -> Result<Vec<u8>, PluginError> {
    let req: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::invalid_input(format!("invalid ws-emit-searches JSON: {e}")))?;
    let mut emitter = req
        .get("state")
        .and_then(EmulatedClientEmitter::from_json)
        .ok_or_else(|| PluginError::invalid_input("ws-emit-searches missing valid `state`"))?;

    let mut frames = Vec::new();
    if let Some(calls) = req.get("client_calls").and_then(Value::as_array) {
        let parsed_calls: Vec<RoundToolCall> = calls.iter().map(RoundToolCall::from_json).collect();
        emitter.push_client_tool_calls(&parsed_calls, &mut frames);
    }

    let mut formatted_results = Vec::new();
    if let Some(searches) = req.get("searches").and_then(Value::as_array) {
        for s in searches {
            let id = s
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let query = s
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let mut hits: Vec<CanonicalSearchHit> = s
                .get("hits")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().map(CanonicalSearchHit::from_json).collect())
                .unwrap_or_default();
            if hits.is_empty()
                && let Some(raw_res) = s.get("raw_tool_result")
            {
                hits = parse_raw_search_tool_result(raw_res);
            }
            let error_code = s
                .get("error_code")
                .and_then(Value::as_str)
                .map(str::to_string);
            let error_text = s.get("error").and_then(Value::as_str);
            formatted_results.push(format_hits_for_model(&hits, error_text));
            emitter.push_web_search(id, query, hits, error_code, &mut frames);
        }
    }

    let out = json!({
        "frames": frames,
        "formatted_results": formatted_results,
        "state": emitter.to_json(),
    });
    serde_json::to_vec(&out)
        .map_err(|e| PluginError::internal(format!("serialize ws-emit-searches: {e}")))
}

/// `ctx.op == "ws-finish"`：生成仿真搜索的终态 SSE 尾帧或完整非流式 JSON 响应。
#[inline(never)]
pub fn handle_ws_finish(raw_body: &[u8]) -> Result<Vec<u8>, PluginError> {
    let req: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::invalid_input(format!("invalid ws-finish JSON: {e}")))?;
    let mut emitter = req
        .get("state")
        .and_then(EmulatedClientEmitter::from_json)
        .ok_or_else(|| PluginError::invalid_input("ws-finish missing valid `state`"))?;
    let stream = req.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let has_client_tools = req
        .get("has_client_tools")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let finish_reason = req
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop");
    let usage = req
        .get("usage")
        .map(RoundUsage::from_json)
        .unwrap_or_default();

    let out = if stream {
        let mut frames = Vec::new();
        emitter.finish_sse(has_client_tools, finish_reason, &usage, &mut frames);
        json!({ "frames": frames })
    } else {
        let body = emitter.build_json_response(has_client_tools, finish_reason, &usage);
        json!({ "body": body })
    };
    serde_json::to_vec(&out).map_err(|e| PluginError::internal(format!("serialize ws-finish: {e}")))
}

#[cfg(test)]
mod tests;
