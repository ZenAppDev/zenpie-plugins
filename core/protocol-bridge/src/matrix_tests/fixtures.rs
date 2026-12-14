//! 四协议多轮请求与流式/非流式响应测试样本构造。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::format_sse;
use crate::ir::ProtocolKind;
use crate::{
    translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
};

pub(super) fn xlat_req(
    from: ProtocolKind,
    to: ProtocolKind,
    body: &Value,
    target_model: &str,
    strict: bool,
) -> Result<(Value, Value, Vec<String>), PluginError> {
    let raw = serde_json::to_vec(body).unwrap();
    let ctx = json!({
        "from_protocol": from.as_str(),
        "to_protocol": to.as_str(),
        "inbound_model": target_model,
        "target_model": target_model,
        "stream": false,
        "lossy_mode": if strict { "strict" } else { "best_effort" },
        "request_id": "req_matrix_1",
    });
    let out = translate_request_pure(&ctx, &json!([]), &raw)?;
    let parsed: Value = serde_json::from_slice(&out.body).unwrap();
    Ok((parsed, out.meta, out.warnings))
}

pub(super) fn xlat_resp_json(
    from: ProtocolKind,
    to: ProtocolKind,
    body: &Value,
    request_meta: &Value,
) -> Result<Value, PluginError> {
    let raw = serde_json::to_vec(body).unwrap();
    let ctx = json!({
        "from_protocol": from.as_str(),
        "to_protocol": to.as_str(),
        "inbound_model": request_meta["inbound_model"].as_str().unwrap_or("gpt-5.4"),
        "stream": false,
        "lossy_mode": "best_effort",
        "request_meta": request_meta,
    });
    let (bytes, _) = translate_response_non_stream_pure(&ctx, 200, &raw)?;
    Ok(serde_json::from_slice(&bytes).unwrap())
}

pub(super) fn xlat_resp_sse(
    from: ProtocolKind,
    to: ProtocolKind,
    sse_bytes: &[u8],
    model: &str,
) -> Vec<u8> {
    let ctx = json!({
        "from_protocol": from.as_str(),
        "to_protocol": to.as_str(),
        "inbound_model": model,
        "stream": true,
        "lossy_mode": "best_effort",
        "request_meta": {
            "inbound_model": model,
            "target_model": model,
            "stream": true,
            "response_id": "resp_matrix_1",
        },
    });
    let chunks: Vec<&[u8]> = sse_bytes.chunks(29).collect();
    let out_chunks =
        translate_response_stream_pure(&ctx, &chunks).expect("translate_response_stream_pure");
    out_chunks.concat()
}

pub(super) fn parse_sse_json_events(bytes: &[u8]) -> Vec<(Option<String>, Value)> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let mut ev = None;
        let mut data_lines = Vec::new();
        for line in block.lines() {
            if let Some(e) = line.strip_prefix("event:") {
                ev = Some(e.trim().to_string());
            } else if let Some(d) = line.strip_prefix("data:") {
                data_lines.push(d.trim());
            }
        }
        if data_lines.is_empty() {
            continue;
        }
        let data = data_lines.join("\n");
        if data == "[DONE]" {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(&data) {
            out.push((ev, v));
        }
    }
    out
}

pub(super) fn sample_meta_json(model: &str, stream: bool) -> Value {
    json!({
        "inbound_model": model,
        "target_model": model,
        "stream": stream,
        "response_id": "resp_matrix_1",
    })
}

pub(super) fn sample_multi_turn_request(proto: ProtocolKind, stream: bool) -> Value {
    match proto {
        ProtocolKind::Anthropic => json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 4096,
            "stream": stream,
            "system": [{ "type": "text", "text": "You are a helpful engineer.", "cache_control": { "type": "ephemeral" } }],
            "tools": [{
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                },
                "cache_control": { "type": "ephemeral" }
            }],
            "messages": [
                { "role": "user", "content": "Inspect Cargo.toml" },
                {
                    "role": "assistant",
                    "content": [
                        { "type": "thinking", "thinking": "I should read Cargo.toml.", "signature": "anth_sig_turn1" },
                        { "type": "tool_use", "id": "call_read_1", "name": "read_file", "input": { "path": "Cargo.toml" } }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_read_1",
                            "is_error": true,
                            "content": [{ "type": "text", "text": "Permission denied" }]
                        },
                        { "type": "text", "text": "Summarize what happened." }
                    ]
                }
            ]
        }),
        ProtocolKind::OpenAiResponses => json!({
            "model": "gpt-5.4",
            "stream": stream,
            "instructions": "You are a helpful engineer.",
            "tools": [{
                "type": "function",
                "name": "read_file",
                "description": "Read a file",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }],
            "input": [
                { "role": "user", "content": [{ "type": "input_text", "text": "Inspect Cargo.toml" }] },
                {
                    "id": "rs_turn1",
                    "type": "reasoning",
                    "summary": [{ "type": "summary_text", "text": "I should read Cargo.toml." }],
                    "encrypted_content": "enc_resp_turn1"
                },
                { "type": "function_call", "call_id": "call_read_1", "name": "read_file", "arguments": "{\"path\":\"Cargo.toml\"}" },
                { "type": "function_call_output", "call_id": "call_read_1", "output": "Permission denied" },
                { "role": "user", "content": [{ "type": "input_text", "text": "Summarize what happened." }] }
            ]
        }),
        ProtocolKind::OpenAiChat => json!({
            "model": "gpt-5.4",
            "stream": stream,
            "tools": [{
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": {
                        "type": "object",
                        "properties": { "path": { "type": "string" } },
                        "required": ["path"]
                    }
                }
            }],
            "messages": [
                { "role": "system", "content": "You are a helpful engineer." },
                { "role": "user", "content": "Inspect Cargo.toml" },
                {
                    "role": "assistant",
                    "reasoning_content": "I should read Cargo.toml.",
                    "tool_calls": [{
                        "id": "call_read_1",
                        "type": "function",
                        "function": { "name": "read_file", "arguments": "{\"path\":\"Cargo.toml\"}" }
                    }]
                },
                { "role": "tool", "tool_call_id": "call_read_1", "content": "Permission denied" },
                { "role": "user", "content": "Summarize what happened." }
            ]
        }),
        ProtocolKind::Gemini => json!({
            "systemInstruction": { "parts": [{ "text": "You are a helpful engineer." }] },
            "tools": [{
                "functionDeclarations": [{
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": {
                        "type": "object",
                        "properties": { "path": { "type": "string" } },
                        "required": ["path"]
                    }
                }]
            }],
            "contents": [
                { "role": "user", "parts": [{ "text": "Inspect Cargo.toml" }] },
                {
                    "role": "model",
                    "parts": [
                        { "thought": true, "text": "I should read Cargo.toml.", "thoughtSignature": "gem_sig_turn1" },
                        { "functionCall": { "id": "call_read_1", "name": "read_file", "args": { "path": "Cargo.toml" } }, "thoughtSignature": "gem_fc_sig_1" }
                    ]
                },
                {
                    "role": "user",
                    "parts": [
                        { "functionResponse": { "id": "call_read_1", "name": "read_file", "response": { "error": "Permission denied" } } },
                        { "text": "Summarize what happened." }
                    ]
                }
            ]
        }),
    }
}

pub(super) fn sample_non_stream_response(proto: ProtocolKind, with_tool: bool) -> Value {
    match proto {
        ProtocolKind::Anthropic => {
            if with_tool {
                json!({
                    "id": "msg_up_1",
                    "type": "message",
                    "role": "assistant",
                    "model": "claude-sonnet-4-6",
                    "content": [
                        { "type": "thinking", "thinking": "Need to check Cargo.toml.", "signature": "anth_sig_out" },
                        { "type": "tool_use", "id": "call_out_1", "name": "read_file", "input": { "path": "Cargo.toml" } }
                    ],
                    "stop_reason": "tool_use",
                    "usage": {
                        "input_tokens": 200,
                        "output_tokens": 80,
                        "cache_read_input_tokens": 500
                    }
                })
            } else {
                json!({
                    "id": "msg_up_2",
                    "type": "message",
                    "role": "assistant",
                    "model": "claude-sonnet-4-6",
                    "content": [
                        { "type": "thinking", "thinking": "Explaining permission error.", "signature": "anth_sig_final" },
                        { "type": "text", "text": "Reading Cargo.toml failed with permission denied." }
                    ],
                    "stop_reason": "end_turn",
                    "usage": {
                        "input_tokens": 200,
                        "output_tokens": 80,
                        "cache_read_input_tokens": 500
                    }
                })
            }
        }
        ProtocolKind::OpenAiResponses => {
            if with_tool {
                json!({
                    "id": "resp_up_1",
                    "object": "response",
                    "status": "completed",
                    "model": "gpt-5.4",
                    "output": [
                        {
                            "id": "rs_out_1",
                            "type": "reasoning",
                            "status": "completed",
                            "summary": [{ "type": "summary_text", "text": "Need to check Cargo.toml." }],
                            "encrypted_content": "enc_codex_out"
                        },
                        {
                            "id": "fc_out_1",
                            "type": "function_call",
                            "status": "completed",
                            "call_id": "call_out_1",
                            "name": "read_file",
                            "arguments": "{\"path\":\"Cargo.toml\"}"
                        }
                    ],
                    "usage": {
                        "input_tokens": 700,
                        "output_tokens": 80,
                        "total_tokens": 780,
                        "input_tokens_details": { "cached_tokens": 500 },
                        "output_tokens_details": { "reasoning_tokens": 30 }
                    }
                })
            } else {
                json!({
                    "id": "resp_up_2",
                    "object": "response",
                    "status": "completed",
                    "model": "gpt-5.4",
                    "output": [
                        {
                            "id": "rs_out_2",
                            "type": "reasoning",
                            "status": "completed",
                            "summary": [{ "type": "summary_text", "text": "Explaining permission error." }],
                            "encrypted_content": "enc_codex_final"
                        },
                        {
                            "id": "msg_out_2",
                            "type": "message",
                            "status": "completed",
                            "role": "assistant",
                            "content": [{ "type": "output_text", "text": "Reading Cargo.toml failed with permission denied." }]
                        }
                    ],
                    "usage": {
                        "input_tokens": 700,
                        "output_tokens": 80,
                        "total_tokens": 780,
                        "input_tokens_details": { "cached_tokens": 500 },
                        "output_tokens_details": { "reasoning_tokens": 30 }
                    }
                })
            }
        }
        ProtocolKind::OpenAiChat => {
            if with_tool {
                json!({
                    "id": "chatcmpl-up-1",
                    "object": "chat.completion",
                    "model": "gpt-5.4",
                    "choices": [{
                        "index": 0,
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "reasoning_content": "Need to check Cargo.toml.",
                            "tool_calls": [{
                                "id": "call_out_1",
                                "type": "function",
                                "function": { "name": "read_file", "arguments": "{\"path\":\"Cargo.toml\"}" }
                            }]
                        }
                    }],
                    "usage": {
                        "prompt_tokens": 700,
                        "completion_tokens": 80,
                        "total_tokens": 780,
                        "prompt_tokens_details": { "cached_tokens": 500 },
                        "completion_tokens_details": { "reasoning_tokens": 30 }
                    }
                })
            } else {
                json!({
                    "id": "chatcmpl-up-2",
                    "object": "chat.completion",
                    "model": "gpt-5.4",
                    "choices": [{
                        "index": 0,
                        "finish_reason": "stop",
                        "message": {
                            "role": "assistant",
                            "reasoning_content": "Explaining permission error.",
                            "content": "Reading Cargo.toml failed with permission denied."
                        }
                    }],
                    "usage": {
                        "prompt_tokens": 700,
                        "completion_tokens": 80,
                        "total_tokens": 780,
                        "prompt_tokens_details": { "cached_tokens": 500 },
                        "completion_tokens_details": { "reasoning_tokens": 30 }
                    }
                })
            }
        }
        ProtocolKind::Gemini => {
            if with_tool {
                json!({
                    "responseId": "gem_up_1",
                    "modelVersion": "gemini-2.5-pro",
                    "candidates": [{
                        "finishReason": "STOP",
                        "content": {
                            "role": "model",
                            "parts": [
                                { "thought": true, "text": "Need to check Cargo.toml.", "thoughtSignature": "gem_sig_out" },
                                { "functionCall": { "id": "call_out_1", "name": "read_file", "args": { "path": "Cargo.toml" } }, "thoughtSignature": "gem_fc_sig_out" }
                            ]
                        }
                    }],
                    "usageMetadata": {
                        "promptTokenCount": 700,
                        "candidatesTokenCount": 50,
                        "thoughtsTokenCount": 30,
                        "cachedContentTokenCount": 500,
                        "totalTokenCount": 780
                    }
                })
            } else {
                json!({
                    "responseId": "gem_up_2",
                    "modelVersion": "gemini-2.5-pro",
                    "candidates": [{
                        "finishReason": "STOP",
                        "content": {
                            "role": "model",
                            "parts": [
                                { "thought": true, "text": "Explaining permission error.", "thoughtSignature": "gem_sig_final" },
                                { "text": "Reading Cargo.toml failed with permission denied." }
                            ]
                        }
                    }],
                    "usageMetadata": {
                        "promptTokenCount": 700,
                        "candidatesTokenCount": 50,
                        "thoughtsTokenCount": 30,
                        "cachedContentTokenCount": 500,
                        "totalTokenCount": 780
                    }
                })
            }
        }
    }
}

pub(super) fn sample_stream_response(proto: ProtocolKind) -> Vec<u8> {
    let mut bytes = Vec::new();
    match proto {
        ProtocolKind::Anthropic => {
            for (ev, val) in [
                (
                    "message_start",
                    json!({
                        "type": "message_start",
                        "message": {
                            "id": "msg_s_1",
                            "model": "claude-sonnet-4-6",
                            "usage": { "input_tokens": 200, "cache_read_input_tokens": 500, "output_tokens": 1 }
                        }
                    }),
                ),
                (
                    "content_block_start",
                    json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "", "signature": "" } }),
                ),
                (
                    "content_block_delta",
                    json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Checking error." } }),
                ),
                (
                    "content_block_delta",
                    json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "anth_stream_sig" } }),
                ),
                (
                    "content_block_stop",
                    json!({ "type": "content_block_stop", "index": 0 }),
                ),
                (
                    "content_block_start",
                    json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "text", "text": "" } }),
                ),
                (
                    "content_block_delta",
                    json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "text_delta", "text": "Done streaming." } }),
                ),
                (
                    "content_block_stop",
                    json!({ "type": "content_block_stop", "index": 1 }),
                ),
                (
                    "message_delta",
                    json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 42 } }),
                ),
                ("message_stop", json!({ "type": "message_stop" })),
            ] {
                bytes.extend_from_slice(&format_sse(Some(ev), &val.to_string()));
            }
        }
        ProtocolKind::OpenAiResponses => {
            for (ev, val) in [
                (
                    "response.created",
                    json!({ "type": "response.created", "response": { "id": "resp_s_1", "model": "gpt-5.4", "status": "in_progress" } }),
                ),
                (
                    "response.output_item.added",
                    json!({ "type": "response.output_item.added", "output_index": 0, "item": { "id": "rs_s_1", "type": "reasoning", "status": "in_progress", "summary": [] } }),
                ),
                (
                    "response.reasoning_summary_text.delta",
                    json!({ "type": "response.reasoning_summary_text.delta", "item_id": "rs_s_1", "output_index": 0, "delta": "Checking error." }),
                ),
                (
                    "response.output_item.done",
                    json!({
                        "type": "response.output_item.done",
                        "output_index": 0,
                        "item": {
                            "id": "rs_s_1",
                            "type": "reasoning",
                            "status": "completed",
                            "summary": [{ "type": "summary_text", "text": "Checking error." }],
                            "encrypted_content": "enc_stream_codex"
                        }
                    }),
                ),
                (
                    "response.output_text.delta",
                    json!({ "type": "response.output_text.delta", "item_id": "msg_s_1", "output_index": 1, "content_index": 0, "delta": "Done streaming." }),
                ),
                (
                    "response.completed",
                    json!({
                        "type": "response.completed",
                        "response": {
                            "id": "resp_s_1",
                            "model": "gpt-5.4",
                            "status": "completed",
                            "usage": {
                                "input_tokens": 700,
                                "output_tokens": 42,
                                "total_tokens": 742,
                                "input_tokens_details": { "cached_tokens": 500 },
                                "output_tokens_details": { "reasoning_tokens": 12 }
                            }
                        }
                    }),
                ),
            ] {
                bytes.extend_from_slice(&format_sse(Some(ev), &val.to_string()));
            }
        }
        ProtocolKind::OpenAiChat => {
            for val in [
                json!({
                    "id": "chatcmpl-s-1",
                    "model": "gpt-5.4",
                    "choices": [{ "index": 0, "delta": { "role": "assistant", "reasoning_content": "Checking error." }, "finish_reason": null }]
                }),
                json!({
                    "id": "chatcmpl-s-1",
                    "model": "gpt-5.4",
                    "choices": [{ "index": 0, "delta": { "content": "Done streaming." }, "finish_reason": null }]
                }),
                json!({
                    "id": "chatcmpl-s-1",
                    "model": "gpt-5.4",
                    "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }],
                    "usage": {
                        "prompt_tokens": 700,
                        "completion_tokens": 42,
                        "total_tokens": 742,
                        "prompt_tokens_details": { "cached_tokens": 500 },
                        "completion_tokens_details": { "reasoning_tokens": 12 }
                    }
                }),
            ] {
                bytes.extend_from_slice(&format_sse(None, &val.to_string()));
            }
            bytes.extend_from_slice(b"data: [DONE]\n\n");
        }
        ProtocolKind::Gemini => {
            for val in [
                json!({
                    "responseId": "gem_s_1",
                    "modelVersion": "gemini-2.5-pro",
                    "candidates": [{
                        "content": { "role": "model", "parts": [{ "thought": true, "text": "Checking error.", "thoughtSignature": "gem_stream_sig" }] }
                    }]
                }),
                json!({
                    "responseId": "gem_s_1",
                    "modelVersion": "gemini-2.5-pro",
                    "candidates": [{
                        "finishReason": "STOP",
                        "content": { "role": "model", "parts": [{ "text": "Done streaming." }] }
                    }],
                    "usageMetadata": {
                        "promptTokenCount": 700,
                        "candidatesTokenCount": 30,
                        "thoughtsTokenCount": 12,
                        "cachedContentTokenCount": 500,
                        "totalTokenCount": 742
                    }
                }),
            ] {
                bytes.extend_from_slice(&format_sse(None, &val.to_string()));
            }
        }
    }
    bytes
}
