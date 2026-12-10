use super::{collect_sse_json_events, decode_stream_events};
use crate::codecs::{self, SseParser, StreamEncoder};
use crate::ir::{
    self, CanonicalPart, CanonicalStreamEvent, FinishReason, LossyMode, ProtocolKind, RequestMeta,
    WarningSink,
};
use crate::{
    translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
};
use serde_json::{Value, json};

#[test]
fn anthropic_hard_constraints_adaptive_thinking_and_safe_ids() {
    // 1. Claude 4.6 adaptive thinking + xhigh->high + temp/top_p omitted + json_schema -> output_config.format
    let req_46 = serde_json::to_vec(&json!({
        "model": "gpt-5",
        "temperature": 0.7,
        "top_p": 0.9,
        "max_tokens": 2048,
        "reasoning_effort": "xhigh",
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "summary",
                "schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}
            }
        },
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out_46 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5",
            "target_model": "claude-sonnet-4-6",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &req_46,
    )
    .unwrap();
    let v46: Value = serde_json::from_slice(&out_46.body).unwrap();
    assert!(v46.get("temperature").is_none());
    assert!(v46.get("top_p").is_none());
    assert_eq!(v46["thinking"]["type"], "adaptive");
    assert_eq!(v46["thinking"]["display"], "summarized");
    assert_eq!(v46["output_config"]["effort"], "high");
    assert_eq!(v46["output_config"]["format"]["type"], "json_schema");
    assert!(
        !out_46
            .warnings
            .iter()
            .any(|w| w == "dropped:response_format"),
        "json_schema should map natively without warning: {:?}",
        out_46.warnings
    );

    // 2. Claude 4.7 supports xhigh directly
    let out_47 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5",
            "target_model": "claude-opus-4-7",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &req_46,
    )
    .unwrap();
    let v47: Value = serde_json::from_slice(&out_47.body).unwrap();
    assert_eq!(v47["output_config"]["effort"], "xhigh");

    // 3. Claude 4.5 budget thinking enforces max_tokens > budget_tokens
    let out_45 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &req_46,
    )
    .unwrap();
    let v45: Value = serde_json::from_slice(&out_45.body).unwrap();
    assert_eq!(v45["thinking"]["type"], "enabled");
    let budget = v45["thinking"]["budget_tokens"].as_u64().unwrap();
    let max_tokens = v45["max_tokens"].as_u64().unwrap();
    assert!(
        max_tokens > budget,
        "max_tokens ({max_tokens}) must be > budget_tokens ({budget})"
    );

    // 4. Safe reversible tool_use.id + auto-stubbed tools when history has calls but tools=[]
    let special_id = "Bash:0#abc/1";
    let stub_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "user", "content": "Run"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [{"id": special_id, "type": "function", "function": {"name": "run_sh", "arguments": "{\"cmd\":\"ls\"}"}}]
            },
            {"role": "tool", "tool_call_id": special_id, "content": "a.txt"}
        ]
    }))
    .unwrap();
    let stub_out = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &stub_req,
    )
    .unwrap();
    let stub_val: Value = serde_json::from_slice(&stub_out.body).unwrap();
    let encoded_id = stub_val["messages"][1]["content"][0]["id"]
        .as_str()
        .unwrap();
    assert!(
        encoded_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        "unsafe id: {encoded_id}"
    );
    assert_eq!(
        stub_val["messages"][2]["content"][0]["tool_use_id"],
        encoded_id
    );
    assert_eq!(stub_val["tools"][0]["name"], "run_sh");
    assert_eq!(stub_val["tool_choice"]["type"], "none");
    // Decode back via Anthropic codec -> original ID restored!
    let mut w = WarningSink::new(LossyMode::BestEffort);
    let rt = codecs::decode_request(
        ProtocolKind::Anthropic,
        &stub_val,
        "claude-sonnet-4-5",
        false,
        &mut w,
    )
    .unwrap();
    let restored_id = rt
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .find_map(|p| match p {
            CanonicalPart::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .unwrap();
    assert_eq!(restored_id, special_id);

    // 5. Anthropic web_search_20250305 decodes into first-class CanonicalWebSearch (NOT a fake
    //    function tool), while non-search server tools (computer_20250124) still drop cleanly.
    let srv_tool_req = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 100,
        "messages": [{"role": "user", "content": "search news"}],
        "tools": [
            {"type": "web_search_20250305", "name": "web_search", "max_uses": 3},
            {"type": "computer_20250124", "name": "computer"},
            {"name": "calc", "input_schema": {"type": "object", "properties": {}}}
        ]
    });
    let mut ws = WarningSink::new(LossyMode::BestEffort);
    let decoded_srv = codecs::decode_request(
        ProtocolKind::Anthropic,
        &srv_tool_req,
        "claude-sonnet-4-5",
        false,
        &mut ws,
    )
    .unwrap();
    assert_eq!(decoded_srv.tools.len(), 1);
    assert_eq!(decoded_srv.tools[0].name, "calc");
    assert_eq!(
        decoded_srv.web_search.as_ref().and_then(|w| w.max_uses),
        Some(3)
    );
    assert!(
        ws.into_vec()
            .iter()
            .any(|w| w == "dropped:hosted_tool:computer_20250124")
    );

    // 6. Anthropic non-stream thinking block always emits "signature": "" even if None
    let chat_resp = serde_json::to_vec(&json!({
        "id": "chatcmpl_th",
        "object": "chat.completion",
        "model": "deepseek-r1",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "reasoning_content": "step 1", "content": "done"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 5}
    }))
    .unwrap();
    let (anth_resp_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "claude-sonnet-4-5",
            "request_meta": {"inbound_model": "claude-sonnet-4-5"}
        }),
        200,
        &chat_resp,
    )
    .unwrap();
    let anth_resp: Value = serde_json::from_slice(&anth_resp_bytes).unwrap();
    assert_eq!(anth_resp["content"][0]["type"], "thinking");
    assert_eq!(anth_resp["content"][0]["signature"], "");
}

#[test]
fn openai_chat_interleaved_tools_think_tags_and_reasoning_models() {
    // 1. Interleaved OpenAI Chat parallel tool_calls SSE -> Anthropic SSE
    let interleaved_sse = concat!(
        "data: {\"id\":\"chatcmpl_par\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_0\",\"type\":\"function\",\"function\":{\"name\":\"get_a\",\"arguments\":\"{\\\"x\\\":\"}}]}}]}\n\n",
        "data: {\"id\":\"chatcmpl_par\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"get_b\",\"arguments\":\"{\\\"y\\\":\"}}]}}]}\n\n",
        "data: {\"id\":\"chatcmpl_par\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]}}]}\n\n",
        "data: {\"id\":\"chatcmpl_par\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,\"function\":{\"arguments\":\"2}\"}}]}}]}\n\n",
        "data: {\"id\":\"chatcmpl_par\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    let out = translate_response_stream_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "claude-sonnet-4-5",
            "stream": true,
            "request_meta": {"inbound_model": "claude-sonnet-4-5", "response_id": "msg_par"}
        }),
        &[interleaved_sse.as_bytes()],
    )
    .unwrap();
    let combined: Vec<u8> = out.into_iter().flatten().collect();
    let frames = collect_sse_json_events(&combined);

    // Ensure strict non-overlapping block open -> delta* -> stop ordering in Anthropic SSE
    let mut active_block: Option<u64> = None;
    let mut completed_tools: Vec<(String, String)> = Vec::new();
    let mut current_name = String::new();
    let mut current_json = String::new();
    for (_, ev) in &frames {
        match ev["type"].as_str().unwrap() {
            "content_block_start" => {
                assert!(
                    active_block.is_none(),
                    "opened block while another open: {ev}"
                );
                active_block = ev["index"].as_u64();
                current_name = ev["content_block"]["name"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                current_json.clear();
            }
            "content_block_delta" => {
                assert_eq!(
                    ev["index"].as_u64(),
                    active_block,
                    "delta emitted to non-active block: {ev}"
                );
                if let Some(pj) = ev["delta"]["partial_json"].as_str() {
                    current_json.push_str(pj);
                }
            }
            "content_block_stop" => {
                assert_eq!(ev["index"].as_u64(), active_block);
                completed_tools.push((current_name.clone(), current_json.clone()));
                active_block = None;
            }
            _ => {}
        }
    }
    assert_eq!(
        completed_tools,
        vec![
            ("get_a".to_string(), "{\"x\":1}".to_string()),
            ("get_b".to_string(), "{\"y\":2}".to_string()),
        ]
    );

    // 2. Argless tool call in Anthropic StreamEncoder still emits "{}"
    let mut anth_enc = StreamEncoder::new(
        ProtocolKind::Anthropic,
        RequestMeta {
            inbound_model: "claude-sonnet-4-5".into(),
            response_id: "msg_argless".into(),
            ..Default::default()
        },
    );
    let mut argless_bytes = Vec::new();
    for ev in [
        CanonicalStreamEvent::ToolCallStart {
            index: 0,
            id: "c0".into(),
            name: "ping".into(),
            thought_signature: None,
        },
        CanonicalStreamEvent::ToolCallEnd { index: 0 },
        CanonicalStreamEvent::Finish {
            reason: FinishReason::ToolCalls,
            usage: None,
        },
    ] {
        for f in anth_enc.encode_event(ev) {
            argless_bytes.extend_from_slice(&f);
        }
    }
    let argless_frames = collect_sse_json_events(&argless_bytes);
    assert!(argless_frames.iter().any(|(_, v)| {
        v["type"] == "content_block_delta" && v["delta"]["partial_json"] == "{}"
    }));

    // 3. Leading <think>...</think> tag splitting in streaming OpenAI Chat (split across chunks)
    let think_sse = concat!(
        "data: {\"id\":\"chatcmpl_t\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<thi\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl_t\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"nk>plan A</thi\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl_t\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"nk>Final answer\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl_t\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let th_events = decode_stream_events(ProtocolKind::OpenAiChat, think_sse.as_bytes());
    let mut th_text = String::new();
    let mut body_text = String::new();
    for ev in th_events {
        match ev {
            CanonicalStreamEvent::ThinkingDelta(t) => th_text.push_str(&t),
            CanonicalStreamEvent::TextDelta(t) => body_text.push_str(&t),
            _ => {}
        }
    }
    assert_eq!(th_text, "plan A");
    assert_eq!(body_text, "Final answer");

    // 4. o3-mini uses max_completion_tokens, omits reasoning_content & unsupported reasoning_effort="none";
    //    gpt-5.2 encodes disabled reasoning as "none"
    let anth_hist = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 512,
        "temperature": 0.5,
        "thinking": {"type": "disabled"},
        "messages": [
            {"role": "user", "content": "Hi"},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "secret", "signature": "sig"},
                {"type": "text", "text": "Hello"}
            ]},
            {"role": "user", "content": "Again"}
        ]
    }))
    .unwrap();
    let to_o3 = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "o3-mini",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_hist,
    )
    .unwrap();
    let o3: Value = serde_json::from_slice(&to_o3.body).unwrap();
    assert_eq!(o3["max_completion_tokens"], 512);
    assert!(o3.get("max_tokens").is_none());
    assert!(o3.get("temperature").is_none());
    assert!(o3.get("reasoning_effort").is_none());
    assert!(o3["messages"][1].get("reasoning_content").is_none());

    let to_gpt52 = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "gpt-5.2",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_hist,
    )
    .unwrap();
    let gpt52: Value = serde_json::from_slice(&to_gpt52.body).unwrap();
    assert_eq!(gpt52["reasoning_effort"], "none");
}

#[test]
fn sse_parser_mixed_crlf_and_bare_json_errors() {
    // 1. Mixed \r\n\n and \n\r\n frame boundaries
    let mixed = b"event: message\r\ndata: {\"a\":1}\r\n\ndata: {\"b\":2}\n\r\n";
    let mut parser = SseParser::default();
    let frames = parser.push(mixed);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].event.as_deref(), Some("message"));
    assert_eq!(frames[0].data, "{\"a\":1}");
    assert_eq!(frames[1].data, "{\"b\":2}");

    // 2. Bare JSON error mid-stream (no `data:` prefix) across all 4 decoders
    let bare_err =
        b"{\"error\":{\"type\":\"overloaded_error\",\"message\":\"upstream overloaded\"}}\n";
    for proto in ProtocolKind::ALL {
        let events = decode_stream_events(proto, bare_err);
        assert!(
            events.iter().any(|e| matches!(
                e,
                CanonicalStreamEvent::Error { message, .. } if message.contains("overloaded")
            )),
            "proto {proto:?} failed to emit Error on bare JSON error: {events:?}"
        );
    }

    // 3. In-stream `data: {"error":...}` in OpenAI Chat & Gemini
    let sse_err = b"data: {\"error\":{\"code\":\"rate_limit\",\"message\":\"slow down\"}}\n\n";
    for proto in [ProtocolKind::OpenAiChat, ProtocolKind::Gemini] {
        let events = decode_stream_events(proto, sse_err);
        assert!(
            events.iter().any(|e| matches!(
                e,
                CanonicalStreamEvent::Error { message, .. } if message == "slow down"
            )),
            "proto {proto:?} failed on in-stream JSON error: {events:?}"
        );
    }
}

#[test]
fn gemini_endpoint_schema_fifo_idless_and_thinking() {
    // 1. Endpoint path strips leading `models/`
    assert_eq!(
        ProtocolKind::Gemini.endpoint_path("models/gemini-2.5-pro", true),
        "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        ProtocolKind::Gemini.endpoint_path("gemini-2.5-pro", false),
        "/v1beta/models/gemini-2.5-pro:generateContent"
    );

    // 2. Parallel same-name ID-less functionCall + functionResponse matched in FIFO order
    //    + inlineData application/pdf decoded as File (not Image) + error response -> is_error=true
    let gem_req = json!({
        "contents": [
            {"role": "user", "parts": [
                {"text": "Read PDF"},
                {"inlineData": {"mimeType": "application/pdf", "data": "JVBERi0="}}
            ]},
            {"role": "model", "parts": [
                {"functionCall": {"name": "read", "args": {"path": "a.txt"}}},
                {"functionCall": {"name": "read", "args": {"path": "b.txt"}}}
            ]},
            {"role": "user", "parts": [
                {"functionResponse": {"name": "read", "response": {"output": "content A"}}},
                {"functionResponse": {"name": "read", "response": {"error": "not found"}}}
            ]}
        ],
        "tools": [{"functionDeclarations": [{
            "name": "read",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "path": {"type": "STRING", "nullable": true}
                }
            }
        }]}]
    });
    let mut w = WarningSink::new(LossyMode::BestEffort);
    let ir_req = codecs::decode_request(
        ProtocolKind::Gemini,
        &gem_req,
        "gemini-2.5-pro",
        false,
        &mut w,
    )
    .unwrap();
    // PDF decoded as File
    assert!(matches!(
        &ir_req.messages[0].parts[1],
        CanonicalPart::File(ir::FileSource::Base64 { media_type, .. })
            if media_type == "application/pdf"
    ));
    // FIFO call IDs matched
    let call_ids: Vec<&str> = ir_req.messages[1]
        .parts
        .iter()
        .filter_map(|p| match p {
            CanonicalPart::ToolCall { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let res_info: Vec<(&str, bool)> = ir_req.messages[2]
        .parts
        .iter()
        .filter_map(|p| match p {
            CanonicalPart::ToolResult {
                call_id, is_error, ..
            } => Some((call_id.as_str(), *is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(call_ids.len(), 2);
    assert_ne!(call_ids[0], call_ids[1]);
    assert_eq!(res_info, vec![(call_ids[0], false), (call_ids[1], true)]);
    // OpenAPI uppercase types normalized to standard JSON Schema
    assert_eq!(ir_req.tools[0].parameters["type"], "object");
    assert_eq!(
        ir_req.tools[0].parameters["properties"]["path"]["type"],
        json!(["string", "null"])
    );

    // 3. Complex JSON Schema ($defs/$ref with cycle, anyOf, additionalProperties) cleaned for Gemini
    let schema_req = serde_json::to_vec(&json!({
        "model": "gpt-5",
        "reasoning_effort": "high",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{
            "type": "function",
            "function": {
                "name": "tree",
                "parameters": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "additionalProperties": false,
                    "$defs": {
                        "Node": {
                            "type": "object",
                            "properties": {
                                "val": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                                "next": {"$ref": "#/$defs/Node"}
                            }
                        }
                    },
                    "properties": {
                        "root": {"$ref": "#/$defs/Node"}
                    },
                    "required": ["root", "nonexistent_prop"]
                }
            }
        }]
    }))
    .unwrap();

    // Gemini 3 uses thinkingLevel
    let to_g3 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-5",
            "target_model": "gemini-3-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &schema_req,
    )
    .unwrap();
    let g3: Value = serde_json::from_slice(&to_g3.body).unwrap();
    assert_eq!(
        g3["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );
    let params = &g3["tools"][0]["functionDeclarations"][0]["parameters"];
    assert!(params.get("$schema").is_none());
    assert!(params.get("$defs").is_none());
    assert!(params.get("additionalProperties").is_none());
    // Required pruned to existing properties
    assert_eq!(params["required"], json!(["root"]));
    // $ref resolved and nullable anyOf folded
    assert_eq!(params["properties"]["root"]["type"], "object");
    assert_eq!(
        params["properties"]["root"]["properties"]["val"]["type"],
        "string"
    );
    assert_eq!(
        params["properties"]["root"]["properties"]["val"]["nullable"],
        true
    );

    // Gemini 2.5 uses thinkingBudget
    let to_g25 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-5",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &schema_req,
    )
    .unwrap();
    let g25: Value = serde_json::from_slice(&to_g25.body).unwrap();
    assert!(
        g25["generationConfig"]["thinkingConfig"]["thinkingBudget"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );

    // 4. Code Assist wrapped response unwraps transparently
    let ca_resp = serde_json::to_vec(&json!({
        "response": {
            "candidates": [{
                "index": 0,
                "content": {"role": "model", "parts": [{"text": "wrapped ok"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 3}
        }
    }))
    .unwrap();
    let (oa_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-4o",
            "request_meta": {"inbound_model": "gpt-4o"}
        }),
        200,
        &ca_resp,
    )
    .unwrap();
    let oa: Value = serde_json::from_slice(&oa_bytes).unwrap();
    assert_eq!(oa["choices"][0]["message"]["content"], "wrapped ok");
}

#[test]
fn multimodal_tool_result_images_across_protocols() {
    let anth_req = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 256,
        "messages": [
            {"role": "user", "content": "Take screenshot"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "screenshot", "input": {}}
            ]},
            {"role": "user", "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "t1",
                    "content": [
                        {"type": "text", "text": "Captured"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}}
                    ]
                }
            ]}
        ],
        "tools": [{"name": "screenshot", "input_schema": {"type": "object", "properties": {}}}]
    }))
    .unwrap();

    // -> OpenAI Chat: follow-up user message carries the image_url
    let to_chat = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "gpt-4o",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let chat: Value = serde_json::from_slice(&to_chat.body).unwrap();
    let chat_msgs = chat["messages"].as_array().unwrap();
    let last_user = chat_msgs.last().unwrap();
    assert_eq!(last_user["role"], "user");
    assert!(
        last_user["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("screenshot")
    );
    assert_eq!(
        last_user["content"][1]["image_url"]["url"],
        "data:image/png;base64,iVBORw0KGgo="
    );

    // -> OpenAI Responses: function_call_output array contains input_text + input_image
    let to_resp = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "gpt-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let resp: Value = serde_json::from_slice(&to_resp.body).unwrap();
    let fco = resp["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "function_call_output")
        .unwrap();
    let out_parts = fco["output"].as_array().unwrap();
    assert_eq!(out_parts[0]["type"], "input_text");
    assert_eq!(out_parts[1]["type"], "input_image");
    assert_eq!(
        out_parts[1]["image_url"],
        "data:image/png;base64,iVBORw0KGgo="
    );

    // -> Gemini: functionResponse.parts contains inlineData
    let to_gem = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "gemini",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let gem: Value = serde_json::from_slice(&to_gem.body).unwrap();
    let fr = &gem["contents"][2]["parts"][0]["functionResponse"];
    assert_eq!(fr["parts"][0]["inlineData"]["mimeType"], "image/png");
    assert_eq!(fr["parts"][0]["inlineData"]["data"], "iVBORw0KGgo=");
}
