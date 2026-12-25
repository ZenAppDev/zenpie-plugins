//! 全 4×4（12 对异构组合）协议转换、跨协议 `zp_sig` 思维签名往返、
//! Claude Code 严格模式 `cache_control` 兼容与 30 工具复杂 Schema 回归测试套件。

mod fixtures;
mod thinking_roundtrip;

use serde_json::json;

use crate::codecs::format_sse;
use crate::ir::{
    GEMINI_SKIP_THOUGHT_SIGNATURE, ProtocolKind, is_foreign_signature_envelope,
    unwrap_foreign_signature, wrap_foreign_signature,
};
use crate::ws_emulate::same_proto::prepare_same_protocol_pure_with_url;
use fixtures::{
    parse_sse_json_events, sample_meta_json, sample_multi_turn_request, sample_non_stream_response,
    sample_stream_response, xlat_req, xlat_resp_json, xlat_resp_sse,
};

#[test]
fn all_12_off_diagonal_protocol_pairs_translate_requests_and_stream_and_json_responses() {
    let mut pair_count = 0usize;
    for from in ProtocolKind::ALL {
        for to in ProtocolKind::ALL {
            if from == to {
                continue;
            }
            pair_count += 1;

            // 1. Multi-turn request translation (with tool call + tool result + thinking)
            let req = sample_multi_turn_request(from, false);
            let (out_req, meta, _warnings) = xlat_req(from, to, &req, "gpt-5.4", false)
                .unwrap_or_else(|e| panic!("request {from:?} -> {to:?} failed: {e}"));
            assert!(
                out_req.is_object(),
                "request {from:?} -> {to:?} must be object"
            );

            // 2. Non-streaming tool-call response translation (`to` upstream -> `from` client)
            let tool_resp_in = sample_non_stream_response(to, true);
            let tool_resp_out = xlat_resp_json(to, from, &tool_resp_in, &meta)
                .unwrap_or_else(|e| panic!("tool json response {to:?} -> {from:?} failed: {e}"));
            match from {
                ProtocolKind::Anthropic => {
                    assert_eq!(tool_resp_out["stop_reason"], "tool_use", "{to:?}->{from:?}");
                    assert!(
                        tool_resp_out["content"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|b| b["type"] == "tool_use" && b["name"] == "read_file"),
                        "{to:?}->{from:?}"
                    );
                    assert_eq!(tool_resp_out["usage"]["cache_read_input_tokens"], 500);
                }
                ProtocolKind::OpenAiResponses => {
                    assert_eq!(tool_resp_out["status"], "completed", "{to:?}->{from:?}");
                    assert!(
                        tool_resp_out["output"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|i| i["type"] == "function_call" && i["name"] == "read_file"),
                        "{to:?}->{from:?}"
                    );
                    assert_eq!(
                        tool_resp_out["usage"]["input_tokens_details"]["cached_tokens"],
                        500
                    );
                }
                ProtocolKind::OpenAiChat => {
                    assert_eq!(
                        tool_resp_out["choices"][0]["finish_reason"], "tool_calls",
                        "{to:?}->{from:?}"
                    );
                    assert_eq!(
                        tool_resp_out["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
                        "read_file"
                    );
                    assert_eq!(
                        tool_resp_out["usage"]["prompt_tokens_details"]["cached_tokens"],
                        500
                    );
                }
                ProtocolKind::Gemini => {
                    let parts = tool_resp_out["candidates"][0]["content"]["parts"]
                        .as_array()
                        .unwrap();
                    assert!(
                        parts
                            .iter()
                            .any(|p| p["functionCall"]["name"] == "read_file"),
                        "{to:?}->{from:?}"
                    );
                    assert_eq!(
                        tool_resp_out["usageMetadata"]["cachedContentTokenCount"],
                        500
                    );
                }
            }

            // 3. Non-streaming final text response translation (`to` -> `from`)
            let text_resp_in = sample_non_stream_response(to, false);
            let text_resp_out = xlat_resp_json(to, from, &text_resp_in, &meta)
                .unwrap_or_else(|e| panic!("text json response {to:?} -> {from:?} failed: {e}"));
            let text_dump = text_resp_out.to_string();
            assert!(
                text_dump.contains("permission denied"),
                "final text missing for {to:?} -> {from:?}: {text_dump}"
            );

            // 4. Streaming SSE response translation (`to` -> `from`)
            let stream_in = sample_stream_response(to);
            let stream_out = xlat_resp_sse(to, from, &stream_in, "gpt-5.4");
            let stream_text = String::from_utf8_lossy(&stream_out);
            assert!(
                stream_text.contains("Done streaming."),
                "stream text missing for {to:?} -> {from:?}: {stream_text}"
            );
        }
    }
    assert_eq!(pair_count, 12);
}

#[test]
fn cross_protocol_zp_sig_roundtrips_claude_code_codex_and_gemini_and_isolates_native_upstreams() {
    // 1. Anthropic client <-> OpenAI Responses (Codex store:false), streaming WITHOUT thinking text!
    let mut codex_sse = Vec::new();
    codex_sse.extend_from_slice(&format_sse(
        Some("response.created"),
        &json!({"type":"response.created","response":{"id":"resp_c1","model":"gpt-5.4","status":"in_progress"}}).to_string(),
    ));
    codex_sse.extend_from_slice(&format_sse(
        Some("response.output_item.done"),
        &json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "id": "rs_codex_silent",
                "type": "reasoning",
                "status": "completed",
                "summary": [],
                "encrypted_content": "enc_silent_codex_blob"
            }
        })
        .to_string(),
    ));
    codex_sse.extend_from_slice(&format_sse(
        Some("response.output_item.done"),
        &json!({
            "type": "response.output_item.done",
            "output_index": 1,
            "item": {
                "id": "fc_1",
                "type": "function_call",
                "call_id": "call_1",
                "name": "Read",
                "arguments": "{\"file_path\":\"Cargo.toml\"}"
            }
        })
        .to_string(),
    ));
    codex_sse.extend_from_slice(&format_sse(
        Some("response.completed"),
        &json!({"type":"response.completed","response":{"id":"resp_c1","model":"gpt-5.4","status":"completed"}}).to_string(),
    ));

    let anth_sse = xlat_resp_sse(
        ProtocolKind::OpenAiResponses,
        ProtocolKind::Anthropic,
        &codex_sse,
        "gpt-5.4",
    );
    let events = parse_sse_json_events(&anth_sse);
    let wrapped_codex_sig = events
        .iter()
        .find_map(|(_, v)| {
            (v["delta"]["type"] == "signature_delta")
                .then(|| v["delta"]["signature"].as_str().map(str::to_string))
                .flatten()
        })
        .expect("Anthropic SSE must open a thinking block and emit wrapped zp_sig for silent Codex reasoning");
    assert!(wrapped_codex_sig.starts_with("zp_sig:openai_responses:"));

    // Turn 2: Claude Code echoes wrapped_codex_sig back -> Responses encoder restores original encrypted_content!
    let turn2_anth = json!({
        "model": "gpt-5.4",
        "max_tokens": 2048,
        "messages": [
            { "role": "user", "content": "Read Cargo.toml" },
            {
                "role": "assistant",
                "content": [
                    { "type": "thinking", "thinking": "", "signature": wrapped_codex_sig },
                    { "type": "tool_use", "id": "call_1", "name": "Read", "input": { "file_path": "Cargo.toml" } }
                ]
            },
            {
                "role": "user",
                "content": [{ "type": "tool_result", "tool_use_id": "call_1", "content": "[package]" }]
            }
        ]
    });
    let (codex_req2, _, _) = xlat_req(
        ProtocolKind::Anthropic,
        ProtocolKind::OpenAiResponses,
        &turn2_anth,
        "gpt-5.4",
        true,
    )
    .expect("turn 2 Anthropic -> Responses");
    let reasoning_item = codex_req2["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "reasoning")
        .expect("restored reasoning item");
    assert_eq!(reasoning_item["encrypted_content"], "enc_silent_codex_blob");

    // Mid-conversation switch: same Turn 2 echoed to REAL Anthropic MUST NOT forward zp_sig:*!
    let (real_anth_req, _, warnings_anth) = xlat_req(
        ProtocolKind::Anthropic,
        ProtocolKind::Anthropic,
        &turn2_anth,
        "claude-sonnet-4-6",
        false,
    )
    .expect("mid-conversation switch to Anthropic");
    let serialized_anth = real_anth_req.to_string();
    assert!(
        !serialized_anth.contains("zp_sig:"),
        "real Anthropic must never receive zp_sig envelope"
    );
    assert!(
        !serialized_anth.contains("\"type\":\"thinking\""),
        "foreign unsigned thinking block must be dropped before Anthropic"
    );
    assert!(
        warnings_anth
            .iter()
            .any(|w| w == "dropped:thinking.unsigned_block")
    );

    // 2. Codex CLI (OpenAI Responses) <-> Claude / Kiro (Anthropic) streaming + non-streaming round-trip!
    let anth_stream = sample_stream_response(ProtocolKind::Anthropic);
    let resp_sse = xlat_resp_sse(
        ProtocolKind::Anthropic,
        ProtocolKind::OpenAiResponses,
        &anth_stream,
        "claude-sonnet-4-6",
    );
    let resp_events = parse_sse_json_events(&resp_sse);
    let wrapped_anth_sig = resp_events
        .iter()
        .find_map(|(_, v)| {
            (v["type"] == "response.output_item.done" && v["item"]["type"] == "reasoning")
                .then(|| v["item"]["encrypted_content"].as_str().map(str::to_string))
                .flatten()
        })
        .expect("Responses SSE must wrap Anthropic signature inside reasoning.encrypted_content");
    assert!(wrapped_anth_sig.starts_with("zp_sig:anthropic:"));

    let turn2_resp = json!({
        "model": "claude-sonnet-4-6",
        "input": [
            { "role": "user", "content": [{ "type": "input_text", "text": "Hi" }] },
            {
                "id": "rs_0",
                "type": "reasoning",
                "summary": [{ "type": "summary_text", "text": "Checking error." }],
                "encrypted_content": wrapped_anth_sig
            },
            { "type": "function_call", "call_id": "call_2", "name": "Read", "arguments": "{}" },
            { "type": "function_call_output", "call_id": "call_2", "output": "ok" }
        ]
    });
    let (anth_req2, _, _) = xlat_req(
        ProtocolKind::OpenAiResponses,
        ProtocolKind::Anthropic,
        &turn2_resp,
        "claude-sonnet-4-6",
        false,
    )
    .expect("turn 2 Responses -> Anthropic");
    let restored_thinking = anth_req2["messages"][1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "thinking")
        .expect("restored Anthropic thinking block");
    assert_eq!(restored_thinking["signature"], "anth_stream_sig");

    // Mid-conversation switch: same Turn 2 echoed to REAL OpenAI Responses MUST NOT forward zp_sig:*!
    let (real_resp_req, _, warnings_resp) = xlat_req(
        ProtocolKind::OpenAiResponses,
        ProtocolKind::OpenAiResponses,
        &turn2_resp,
        "gpt-5.4",
        false,
    )
    .expect("mid-conversation switch to Responses");
    assert!(
        !real_resp_req.to_string().contains("zp_sig:"),
        "real Responses must never receive zp_sig envelope"
    );
    assert!(
        warnings_resp
            .iter()
            .any(|w| w == "dropped:thinking.signature")
    );

    // 3. Claude Code (Anthropic) <-> Gemini 2.5/3 tool-call thoughtSignature round-trip!
    let gem_tool_resp = json!({
        "responseId": "gem_t1",
        "modelVersion": "gemini-2.5-pro",
        "candidates": [{
            "finishReason": "STOP",
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": { "id": "call_g1", "name": "Read", "args": { "path": "lib.rs" } },
                    "thoughtSignature": "gem_real_fc_sig_xyz"
                }]
            }
        }]
    });
    let anth_from_gem = xlat_resp_json(
        ProtocolKind::Gemini,
        ProtocolKind::Anthropic,
        &gem_tool_resp,
        &sample_meta_json("gemini-2.5-pro", false),
    )
    .expect("Gemini tool response -> Anthropic");
    let gem_sig_in_anth = anth_from_gem["content"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|b| {
            (b["type"] == "thinking")
                .then(|| b["signature"].as_str().map(str::to_string))
                .flatten()
        })
        .expect(
            "Gemini functionCall thoughtSignature must be wrapped into Anthropic thinking block",
        );
    assert!(gem_sig_in_anth.starts_with("zp_sig:gemini:"));

    let turn2_anth_to_gem = json!({
        "model": "gemini-2.5-pro",
        "max_tokens": 1024,
        "messages": [
            { "role": "user", "content": "Read lib.rs" },
            { "role": "assistant", "content": anth_from_gem["content"] },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "call_g1", "content": "fn main(){}" }] }
        ]
    });
    let (gem_req2, _, _) = xlat_req(
        ProtocolKind::Anthropic,
        ProtocolKind::Gemini,
        &turn2_anth_to_gem,
        "gemini-2.5-pro",
        false,
    )
    .expect("turn 2 Anthropic -> Gemini");
    let fc_part = gem_req2["contents"][1]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p.get("functionCall").is_some())
        .expect("Gemini functionCall part");
    assert_eq!(fc_part["thoughtSignature"], "gem_real_fc_sig_xyz");

    // Helper sanity check
    let wrapped = wrap_foreign_signature(ProtocolKind::Gemini, "abc");
    assert!(is_foreign_signature_envelope(&wrapped));
    assert_eq!(
        unwrap_foreign_signature(&wrapped),
        Some((ProtocolKind::Gemini, "abc".into()))
    );
    assert_eq!(unwrap_foreign_signature("zp_sig:invalid:!!!"), None);
}

#[test]
fn strict_mode_allows_claude_code_cache_control_and_service_tier_across_targets() {
    let claude_code_req = json!({
        "model": "gpt-5.4",
        "max_tokens": 4096,
        "service_tier": "auto",
        "cache_control": { "type": "ephemeral" },
        "system": [{ "type": "text", "text": "You are Claude Code.", "cache_control": { "type": "ephemeral" } }],
        "tools": [{
            "name": "Bash",
            "description": "Execute bash command",
            "input_schema": {
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"]
            },
            "cache_control": { "type": "ephemeral" }
        }],
        "messages": [{
            "role": "user",
            "content": [{ "type": "text", "text": "Run cargo test", "cache_control": { "type": "ephemeral" } }]
        }]
    });

    for target in [
        ProtocolKind::OpenAiResponses,
        ProtocolKind::OpenAiChat,
        ProtocolKind::Gemini,
    ] {
        let (_out, _meta, warnings) = xlat_req(
            ProtocolKind::Anthropic,
            target,
            &claude_code_req,
            "gpt-5.4",
            true,
        )
        .unwrap_or_else(|e| {
            panic!("strict mode must NOT reject cache_control/service_tier for {target:?}: {e}")
        });
        assert!(warnings.iter().any(|w| w == "dropped:cache_control"));
        assert!(warnings.iter().any(|w| w == "dropped:service_tier"));
    }
}

#[test]
fn claude_code_30_complex_tools_translate_cleanly_to_responses_chat_and_gemini() {
    let mut tools = Vec::with_capacity(30);
    // 1. Complex $ref + $defs + anyOf + additionalProperties tool
    tools.push(json!({
        "name": "Edit",
        "description": "Edit file with structured patch",
        "cache_control": { "type": "ephemeral" },
        "input_schema": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "Range": {
                    "type": "object",
                    "properties": {
                        "start": { "type": "integer" },
                        "end": { "type": "integer" }
                    },
                    "required": ["start", "end"],
                    "additionalProperties": false
                }
            },
            "type": "object",
            "properties": {
                "file_path": { "type": "string" },
                "range": { "$ref": "#/$defs/Range" },
                "mode": {
                    "anyOf": [
                        { "type": "string", "enum": ["replace", "insert"] },
                        { "type": "null" }
                    ]
                }
            },
            "required": ["file_path"],
            "additionalProperties": false
        }
    }));
    // 2. Zero-arg tool missing `properties`
    tools.push(json!({
        "name": "ListWorkspaces",
        "description": "List open workspaces",
        "input_schema": { "type": "object" }
    }));
    // 3..=30. Realistic mix of nested unions, arrays, and MCP-prefixed tools
    for i in 2..30 {
        let schema = if i % 3 == 0 {
            json!({
                "$defs": { "Tag": { "type": "string" } },
                "anyOf": [
                    { "type": "object", "properties": { "action": { "const": "get" }, "tag": { "$ref": "#/$defs/Tag" } }, "required": ["action"] },
                    { "type": "object", "properties": { "action": { "const": "list" }, "limit": { "type": "integer" } }, "required": ["action"] }
                ]
            })
        } else if i % 3 == 1 {
            json!({ "type": "object", "properties": {} })
        } else {
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "filters": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["query"]
            })
        };
        tools.push(json!({
            "name": format!("mcp__srv{}__tool_{i}", i % 5),
            "description": format!("Claude Code tool #{i}"),
            "input_schema": schema
        }));
    }
    assert_eq!(tools.len(), 30);

    let req = json!({
        "model": "gpt-5.4",
        "max_tokens": 4096,
        "system": "You are Claude Code.",
        "tools": tools,
        "messages": [{ "role": "user", "content": "Inspect workspace" }]
    });

    // OpenAI Responses
    let (resp_out, _, _) = xlat_req(
        ProtocolKind::Anthropic,
        ProtocolKind::OpenAiResponses,
        &req,
        "gpt-5.4",
        true,
    )
    .expect("30 tools -> OpenAiResponses");
    let resp_tools = resp_out["tools"].as_array().unwrap();
    assert_eq!(resp_tools.len(), 30);
    for t in resp_tools {
        assert_eq!(t["type"], "function");
        assert_eq!(t["strict"], false);
        assert_eq!(t["parameters"]["type"], "object");
        assert!(t["parameters"]["properties"].is_object());
    }

    // OpenAI Chat
    let (chat_out, _, _) = xlat_req(
        ProtocolKind::Anthropic,
        ProtocolKind::OpenAiChat,
        &req,
        "gpt-5.4",
        true,
    )
    .expect("30 tools -> OpenAiChat");
    let chat_tools = chat_out["tools"].as_array().unwrap();
    assert_eq!(chat_tools.len(), 30);
    for t in chat_tools {
        assert_eq!(t["function"]["parameters"]["type"], "object");
        assert!(t["function"]["parameters"]["properties"].is_object());
    }

    // Gemini
    let (gem_out, _, _) = xlat_req(
        ProtocolKind::Anthropic,
        ProtocolKind::Gemini,
        &req,
        "gemini-2.5-pro",
        true,
    )
    .expect("30 tools -> Gemini");
    let gem_decls = gem_out["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap();
    assert_eq!(gem_decls.len(), 30);
    let gem_tools_dump = gem_out["tools"].to_string();
    assert!(!gem_tools_dump.contains("\"$schema\""));
    assert!(!gem_tools_dump.contains("\"$defs\""));
    assert!(!gem_tools_dump.contains("\"$ref\""));
    assert!(!gem_tools_dump.contains("\"additionalProperties\""));
}

#[test]
fn gemini_client_zp_sig_roundtrip_with_anthropic_and_responses_and_native_guard() {
    // 1. Gemini client <-> Anthropic (non-streaming JSON + streaming SSE)
    let anth_resp = json!({
        "id": "msg_gem_1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-6",
        "content": [
            { "type": "thinking", "thinking": "Inspecting file.", "signature": "anth_sig_for_gem_1" },
            { "type": "tool_use", "id": "toolu_g1", "name": "Read", "input": { "path": "Cargo.toml" } }
        ],
        "stop_reason": "tool_use",
        "usage": { "input_tokens": 10, "output_tokens": 5 }
    });
    let gem_from_anth = xlat_resp_json(
        ProtocolKind::Anthropic,
        ProtocolKind::Gemini,
        &anth_resp,
        &sample_meta_json("claude-sonnet-4-6", false),
    )
    .expect("Anthropic JSON -> Gemini");
    let gem_parts = gem_from_anth["candidates"][0]["content"]["parts"]
        .as_array()
        .unwrap();
    let wrapped_anth = gem_parts
        .iter()
        .find_map(|p| p.get("thoughtSignature").and_then(|v| v.as_str()))
        .expect("Gemini JSON must carry zp_sig:anthropic:* inside thoughtSignature");
    assert!(wrapped_anth.starts_with("zp_sig:anthropic:"));

    // Streaming SSE Anthropic -> Gemini must also wrap signature!
    let anth_sse = [
        format_sse(
            Some("message_start"),
            &json!({"type":"message_start","message":{"id":"msg_gs1","model":"claude-sonnet-4-6","usage":{"input_tokens":8,"output_tokens":0}}}).to_string(),
        ),
        format_sse(
            Some("content_block_start"),
            &json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}).to_string(),
        ),
        format_sse(
            Some("content_block_delta"),
            &json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Step 1"}}).to_string(),
        ),
        format_sse(
            Some("content_block_delta"),
            &json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"anth_sse_sig_99"}}).to_string(),
        ),
        format_sse(
            Some("content_block_stop"),
            &json!({"type":"content_block_stop","index":0}).to_string(),
        ),
        format_sse(
            Some("message_delta"),
            &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}).to_string(),
        ),
        format_sse(Some("message_stop"), &json!({"type":"message_stop"}).to_string()),
    ]
    .concat();
    let gem_sse = xlat_resp_sse(
        ProtocolKind::Anthropic,
        ProtocolKind::Gemini,
        &anth_sse,
        "claude-sonnet-4-6",
    );
    let gem_sse_events = parse_sse_json_events(&gem_sse);
    let wrapped_anth_sse = gem_sse_events
        .iter()
        .find_map(|(_, v)| {
            v.pointer("/candidates/0/content/parts")
                .and_then(|p| p.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .find_map(|part| part.get("thoughtSignature").and_then(|s| s.as_str()))
                })
        })
        .expect("Gemini SSE must wrap Anthropic signature_delta as zp_sig:anthropic:*");
    assert_eq!(
        unwrap_foreign_signature(wrapped_anth_sse),
        Some((ProtocolKind::Anthropic, "anth_sse_sig_99".into()))
    );

    // Turn 2: Gemini client echoes wrapped_anth back -> Anthropic must restore native signature
    let turn2_gem_anth = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "Read Cargo.toml" }] },
            { "role": "model", "parts": gem_parts },
            { "role": "user", "parts": [{ "functionResponse": { "id": "toolu_g1", "name": "Read", "response": { "content": "[package]" } } }] }
        ]
    });
    let (anth_req2, _, _) = xlat_req(
        ProtocolKind::Gemini,
        ProtocolKind::Anthropic,
        &turn2_gem_anth,
        "claude-sonnet-4-6",
        false,
    )
    .expect("turn 2 Gemini -> Anthropic");
    let restored = anth_req2["messages"][1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["type"] == "thinking")
        .expect("restored Anthropic thinking block");
    assert_eq!(restored["signature"], "anth_sig_for_gem_1");

    // Mid-conversation switch: same Turn 2 echoed to native Gemini MUST NOT leak zp_sig:*!
    let (native_gem_req, _, warnings_gem) = xlat_req(
        ProtocolKind::Gemini,
        ProtocolKind::Gemini,
        &turn2_gem_anth,
        "gemini-2.5-pro",
        false,
    )
    .expect("mid-conversation switch to native Gemini");
    assert!(
        !native_gem_req.to_string().contains("zp_sig:"),
        "native Gemini request must never contain zp_sig:*"
    );
    assert!(
        warnings_gem
            .iter()
            .any(|w| w == "dropped:thinking.signature")
    );

    // 2. Gemini client <-> OpenAI Responses sealed encrypted_content round-trip
    let resp_sealed = json!({
        "id": "resp_g2",
        "status": "completed",
        "model": "gpt-5.4",
        "output": [
            {
                "id": "rs_g2",
                "type": "reasoning",
                "summary": [{ "type": "summary_text", "text": "Checking types." }],
                "encrypted_content": "enc_oai_blob_xyz"
            },
            {
                "type": "function_call",
                "call_id": "call_g2",
                "name": "Read",
                "arguments": "{\"path\":\"src/lib.rs\"}"
            }
        ],
        "usage": { "input_tokens": 12, "output_tokens": 6 }
    });
    let gem_from_resp = xlat_resp_json(
        ProtocolKind::OpenAiResponses,
        ProtocolKind::Gemini,
        &resp_sealed,
        &sample_meta_json("gpt-5.4", false),
    )
    .expect("Responses JSON -> Gemini");
    let gem_resp_parts = gem_from_resp["candidates"][0]["content"]["parts"]
        .as_array()
        .unwrap();
    let wrapped_oai = gem_resp_parts
        .iter()
        .find_map(|p| p.get("thoughtSignature").and_then(|v| v.as_str()))
        .expect("Gemini JSON must wrap Responses encrypted_content as zp_sig:openai_responses:*");
    assert!(wrapped_oai.starts_with("zp_sig:openai_responses:"));

    let turn2_gem_resp = json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "Check lib.rs" }] },
            { "role": "model", "parts": gem_resp_parts },
            { "role": "user", "parts": [{ "functionResponse": { "id": "call_g2", "name": "Read", "response": { "content": "ok" } } }] }
        ]
    });
    let (resp_req2, _, _) = xlat_req(
        ProtocolKind::Gemini,
        ProtocolKind::OpenAiResponses,
        &turn2_gem_resp,
        "gpt-5.4",
        false,
    )
    .expect("turn 2 Gemini -> Responses");
    let restored_rs = resp_req2["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "reasoning")
        .expect("restored Responses reasoning item");
    assert_eq!(restored_rs["encrypted_content"], "enc_oai_blob_xyz");
}

#[test]
fn prepare_same_protocol_strips_foreign_zp_sig_across_anthropic_responses_and_gemini() {
    let empty_headers = json!([]);

    // 1. Anthropic: strip zp_sig thinking block + remove thinking config + suppress reasoning_effort re-injection
    let anth_foreign = wrap_foreign_signature(ProtocolKind::OpenAiResponses, "enc_from_oai");
    let anth_raw = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 4096,
        "thinking": { "type": "enabled", "budget_tokens": 2048 },
        "messages": [
            { "role": "user", "content": "Inspect" },
            {
                "role": "assistant",
                "content": [
                    { "type": "thinking", "thinking": "foreign", "signature": anth_foreign },
                    { "type": "tool_use", "id": "toolu_1", "name": "Read", "input": {} }
                ]
            },
            { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok" }] }
        ]
    }))
    .unwrap();
    let anth_out = prepare_same_protocol_pure_with_url(
        &json!({
            "protocol": "anthropic",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "claude-sonnet-4-6",
            "reasoning_effort": "high"
        }),
        &empty_headers,
        &anth_raw,
        "/",
    )
    .expect("prepare_same_protocol anthropic");
    let anth_val: serde_json::Value = serde_json::from_slice(&anth_out.body).unwrap();
    assert!(!anth_val.to_string().contains("zp_sig:"));
    assert!(
        anth_val.get("thinking").is_none(),
        "thinking must be removed and not re-injected when foreign sig stripping leaves unsigned tool_use turn"
    );
    assert_eq!(anth_out.meta["mutated"], true);

    // 2. OpenAI Responses: remove foreign reasoning item while preserving native items
    let resp_foreign = wrap_foreign_signature(ProtocolKind::Anthropic, "anth_sig_123");
    let resp_raw = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "input": [
            { "role": "user", "content": [{ "type": "input_text", "text": "Hi" }] },
            { "id": "rs_f", "type": "reasoning", "summary": [], "encrypted_content": resp_foreign },
            { "id": "rs_n", "type": "reasoning", "summary": [], "encrypted_content": "native_oai_enc" }
        ]
    }))
    .unwrap();
    let resp_out = prepare_same_protocol_pure_with_url(
        &json!({
            "protocol": "openai_responses",
            "inbound_model": "gpt-5.4",
            "upstream_model": "gpt-5.4"
        }),
        &empty_headers,
        &resp_raw,
        "/",
    )
    .expect("prepare_same_protocol responses");
    let resp_val: serde_json::Value = serde_json::from_slice(&resp_out.body).unwrap();
    let items = resp_val["input"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[1]["encrypted_content"], "native_oai_enc");
    assert!(!resp_val.to_string().contains("zp_sig:"));

    // 3. Gemini: replace foreign thoughtSignature on functionCall with skip sentinel, drop thought part, strip on text part
    let gem_foreign = wrap_foreign_signature(ProtocolKind::Anthropic, "anth_sig_456");
    let gem_raw = serde_json::to_vec(&json!({
        "contents": [
            { "role": "user", "parts": [{ "text": "Run" }] },
            {
                "role": "model",
                "parts": [
                    { "thought": true, "text": "foreign thought", "thoughtSignature": gem_foreign },
                    { "functionCall": { "name": "Read", "args": {} }, "thoughtSignature": gem_foreign },
                    { "text": "answer", "thoughtSignature": gem_foreign }
                ]
            }
        ]
    }))
    .unwrap();
    let gem_out = prepare_same_protocol_pure_with_url(
        &json!({
            "protocol": "gemini",
            "inbound_model": "gemini-2.5-pro",
            "upstream_model": "gemini-2.5-pro"
        }),
        &empty_headers,
        &gem_raw,
        "/",
    )
    .expect("prepare_same_protocol gemini");
    let gem_val: serde_json::Value = serde_json::from_slice(&gem_out.body).unwrap();
    assert!(!gem_val.to_string().contains("zp_sig:"));
    let model_parts = gem_val["contents"][1]["parts"].as_array().unwrap();
    assert_eq!(model_parts.len(), 2);
    assert_eq!(
        model_parts[0]["thoughtSignature"],
        GEMINI_SKIP_THOUGHT_SIGNATURE
    );
    assert_eq!(model_parts[1]["text"], "answer");
    assert!(model_parts[1].get("thoughtSignature").is_none());
}
