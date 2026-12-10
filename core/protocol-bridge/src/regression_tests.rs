use serde_json::{Value, json};

use crate::codecs::{self, SseParser, StreamDecoder, StreamEncoder};
use crate::ir::{
    self, CanonicalPart, CanonicalStreamEvent, CanonicalUsage, FinishReason, LossyMode,
    ProtocolKind, RequestMeta, WarningSink,
};
use crate::{
    translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
};

fn collect_sse_json_events(bytes: &[u8]) -> Vec<(Option<String>, Value)> {
    let mut parser = SseParser::default();
    let mut frames = parser.push(bytes);
    frames.extend(parser.finish());
    frames
        .into_iter()
        .filter(|f| f.data != "[DONE]" && !f.data.trim().is_empty())
        .map(|f| {
            let v: Value = serde_json::from_str(&f.data)
                .unwrap_or_else(|e| panic!("invalid SSE json {}: {e}", f.data));
            (f.event, v)
        })
        .collect()
}

fn decode_stream_events(proto: ProtocolKind, bytes: &[u8]) -> Vec<CanonicalStreamEvent> {
    let mut parser = SseParser::default();
    let mut dec = StreamDecoder::new(proto);
    let mut out = Vec::new();
    for f in parser.push(bytes) {
        out.extend(dec.decode_frame(&f));
    }
    for f in parser.finish() {
        out.extend(dec.decode_frame(&f));
    }
    out.extend(dec.finish());
    out
}

#[test]
fn usage_normalization_across_all_four_protocols() {
    // 1. Anthropic -> Chat / Responses / Gemini
    // Anthropic: input_tokens=100 (net uncached), cache_read=50000, cache_write=10000 => total prompt=60100
    let anthropic_resp = serde_json::to_vec(&json!({
        "id": "msg_u1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-5",
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": 100,
            "cache_read_input_tokens": 50000,
            "cache_creation_input_tokens": 10000,
            "output_tokens": 120
        }
    }))
    .unwrap();

    let (chat_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-4o",
            "request_meta": {"inbound_model": "gpt-4o"}
        }),
        200,
        &anthropic_resp,
    )
    .unwrap();
    let chat: Value = serde_json::from_slice(&chat_bytes).unwrap();
    assert_eq!(chat["usage"]["prompt_tokens"], 60100);
    assert_eq!(
        chat["usage"]["prompt_tokens_details"]["cached_tokens"],
        50000
    );
    assert_eq!(
        chat["usage"]["prompt_tokens_details"]["cache_write_tokens"],
        10000
    );
    assert_eq!(chat["usage"]["completion_tokens"], 120);
    assert_eq!(chat["usage"]["total_tokens"], 60220);

    let (resp_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-4o",
            "request_meta": {"inbound_model": "gpt-4o"}
        }),
        200,
        &anthropic_resp,
    )
    .unwrap();
    let resp: Value = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(resp["usage"]["input_tokens"], 60100);
    assert_eq!(
        resp["usage"]["input_tokens_details"]["cached_tokens"],
        50000
    );
    assert_eq!(resp["usage"]["output_tokens"], 120);

    let (gem_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "gemini",
            "inbound_model": "gemini-2.5-pro",
            "request_meta": {"inbound_model": "gemini-2.5-pro"}
        }),
        200,
        &anthropic_resp,
    )
    .unwrap();
    let gem: Value = serde_json::from_slice(&gem_bytes).unwrap();
    assert_eq!(gem["usageMetadata"]["promptTokenCount"], 60100);
    assert_eq!(gem["usageMetadata"]["cachedContentTokenCount"], 50000);
    assert_eq!(gem["usageMetadata"]["candidatesTokenCount"], 120);

    // 2. Gemini with thoughtsTokenCount -> Anthropic & OpenAI Chat & Gemini roundtrip
    let gemini_resp = serde_json::to_vec(&json!({
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": [
                    {"text": "thinking...", "thought": true},
                    {"text": "answer"}
                ]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {
            "promptTokenCount": 60100,
            "cachedContentTokenCount": 50000,
            "candidatesTokenCount": 30,
            "thoughtsTokenCount": 70,
            "totalTokenCount": 60200
        },
        "modelVersion": "gemini-2.5-pro"
    }))
    .unwrap();

    let (anth_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "anthropic",
            "inbound_model": "claude-sonnet-4-5",
            "request_meta": {"inbound_model": "claude-sonnet-4-5"}
        }),
        200,
        &gemini_resp,
    )
    .unwrap();
    let anth: Value = serde_json::from_slice(&anth_bytes).unwrap();
    assert_eq!(anth["usage"]["input_tokens"], 10100);
    assert_eq!(anth["usage"]["cache_read_input_tokens"], 50000);
    assert_eq!(anth["usage"]["output_tokens"], 100);
    assert_eq!(
        anth["usage"]["output_tokens_details"]["thinking_tokens"],
        70
    );

    let (chat2_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-4o",
            "request_meta": {"inbound_model": "gpt-4o"}
        }),
        200,
        &gemini_resp,
    )
    .unwrap();
    let chat2: Value = serde_json::from_slice(&chat2_bytes).unwrap();
    assert_eq!(chat2["usage"]["prompt_tokens"], 60100);
    assert_eq!(
        chat2["usage"]["prompt_tokens_details"]["cached_tokens"],
        50000
    );
    assert_eq!(chat2["usage"]["completion_tokens"], 100);
    assert_eq!(
        chat2["usage"]["completion_tokens_details"]["reasoning_tokens"],
        70
    );

    // 3. Streaming multi-chunk Gemini usage must not double-count cached tokens
    let gem_sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hi \"}]}}],\"usageMetadata\":{\"promptTokenCount\":1000,\"cachedContentTokenCount\":800,\"candidatesTokenCount\":5}}\n\n",
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"there\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1000,\"cachedContentTokenCount\":800,\"candidatesTokenCount\":10,\"thoughtsTokenCount\":20}}\n\n"
    );
    let events = decode_stream_events(ProtocolKind::Gemini, gem_sse.as_bytes());
    let mut agg = CanonicalUsage::default();
    for ev in events {
        match ev {
            CanonicalStreamEvent::Usage(u) => agg.merge_from(u),
            CanonicalStreamEvent::Finish { usage: Some(u), .. } => agg.merge_from(u),
            _ => {}
        }
    }
    assert_eq!(agg.input_tokens, 200);
    assert_eq!(agg.cached_tokens, Some(800));
    assert_eq!(agg.output_tokens, 30);
    assert_eq!(agg.reasoning_tokens, Some(20));
}

#[test]
fn responses_stream_encoder_full_lifecycle_and_sequence_numbers() {
    // Authentic Anthropic SSE with thinking + text + 2 parallel tool_use blocks
    let anthropic_sse = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_real_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"content\":[],\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":5,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Let me check.\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_abc\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Calling tools.\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"weather\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"city\\\":\\\"Tokyo\\\"}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_2\",\"name\":\"time\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"tz\\\":\\\"JST\\\"}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":25}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );

    let emitted = translate_response_stream_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-5",
            "stream": true,
            "request_meta": {"inbound_model": "gpt-5", "response_id": "resp_test_1"}
        }),
        &[anthropic_sse.as_bytes()],
    )
    .unwrap();
    let raw: Vec<u8> = emitted.into_iter().flatten().collect();
    let frames = collect_sse_json_events(&raw);

    assert!(
        frames.len() >= 15,
        "expected full lifecycle events, got {}",
        frames.len()
    );
    // Monotonic sequence_number starting from 0
    for (idx, (_, ev)) in frames.iter().enumerate() {
        assert_eq!(
            ev["sequence_number"].as_u64(),
            Some(idx as u64),
            "bad sequence_number at frame {idx}: {ev}"
        );
    }

    let types: Vec<&str> = frames
        .iter()
        .map(|(_, v)| v["type"].as_str().unwrap())
        .collect();
    assert_eq!(types[0], "response.created");
    assert_eq!(types[1], "response.in_progress");
    assert!(types.contains(&"response.reasoning_summary_part.added"));
    assert!(types.contains(&"response.reasoning_summary_text.delta"));
    assert!(types.contains(&"response.reasoning_summary_text.done"));
    assert!(types.contains(&"response.reasoning_summary_part.done"));
    assert!(types.contains(&"response.content_part.added"));
    assert!(types.contains(&"response.output_text.delta"));
    assert!(types.contains(&"response.output_text.done"));
    assert!(types.contains(&"response.content_part.done"));
    assert!(types.contains(&"response.function_call_arguments.delta"));
    assert!(types.contains(&"response.function_call_arguments.done"));
    assert_eq!(*types.last().unwrap(), "response.completed");

    // Verify all output_item.added have distinct, ascending output_index 0, 1, 2, 3
    let added_indices: Vec<(u64, &str)> = frames
        .iter()
        .filter(|(_, v)| v["type"] == "response.output_item.added")
        .map(|(_, v)| {
            (
                v["output_index"].as_u64().unwrap(),
                v["item"]["type"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        added_indices,
        vec![
            (0, "reasoning"),
            (1, "message"),
            (2, "function_call"),
            (3, "function_call"),
        ]
    );

    let completed = &frames.last().unwrap().1;
    assert_eq!(completed["response"]["output"].as_array().unwrap().len(), 4);
    assert_eq!(completed["response"]["usage"]["input_tokens"], 15);
    assert_eq!(completed["response"]["usage"]["output_tokens"], 25);

    // Incomplete and Error lifecycle
    let mut enc_inc = StreamEncoder::new(
        ProtocolKind::OpenAiResponses,
        RequestMeta {
            inbound_model: "gpt-5".into(),
            response_id: "resp_inc".into(),
            ..Default::default()
        },
    );
    let mut inc_bytes = Vec::new();
    for f in enc_inc.encode_event(CanonicalStreamEvent::TextDelta("cut".into())) {
        inc_bytes.extend_from_slice(&f);
    }
    for f in enc_inc.encode_event(CanonicalStreamEvent::Finish {
        reason: FinishReason::Length,
        usage: None,
    }) {
        inc_bytes.extend_from_slice(&f);
    }
    let inc_frames = collect_sse_json_events(&inc_bytes);
    let last_inc = &inc_frames.last().unwrap().1;
    assert_eq!(last_inc["type"], "response.incomplete");
    assert_eq!(
        last_inc["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );

    let mut enc_err = StreamEncoder::new(
        ProtocolKind::OpenAiResponses,
        RequestMeta {
            inbound_model: "gpt-5".into(),
            response_id: "resp_err".into(),
            ..Default::default()
        },
    );
    let err_bytes: Vec<u8> = enc_err
        .encode_event(CanonicalStreamEvent::Error {
            error_type: "server_error".into(),
            message: "upstream died".into(),
        })
        .into_iter()
        .flatten()
        .collect();
    let err_frames = collect_sse_json_events(&err_bytes);
    let last_err = &err_frames.last().unwrap().1;
    assert_eq!(last_err["type"], "response.failed");
    assert_eq!(last_err["response"]["error"]["message"], "upstream died");
}

#[test]
fn responses_stream_decoder_authentic_wire_payloads() {
    // 1. Multi-summary reasoning + function_call args only on output_item.done + incomplete content_filter
    let sse = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"sequence_number\":0,\"response\":{\"id\":\"resp_real\",\"model\":\"o3\",\"status\":\"in_progress\"}}\n\n",
        "event: response.reasoning_summary_part.added\ndata: {\"type\":\"response.reasoning_summary_part.added\",\"sequence_number\":1,\"summary_index\":0}\n\n",
        "event: response.reasoning_summary_text.delta\ndata: {\"type\":\"response.reasoning_summary_text.delta\",\"sequence_number\":2,\"delta\":\"Part one.\"}\n\n",
        "event: response.reasoning_summary_part.added\ndata: {\"type\":\"response.reasoning_summary_part.added\",\"sequence_number\":3,\"summary_index\":1}\n\n",
        "event: response.reasoning_summary_text.delta\ndata: {\"type\":\"response.reasoning_summary_text.delta\",\"sequence_number\":4,\"delta\":\"Part two.\"}\n\n",
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"sequence_number\":5,\"output_index\":1,\"item\":{\"type\":\"function_call\",\"call_id\":\"fc_9\",\"name\":\"lookup\",\"arguments\":\"\"}}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"sequence_number\":6,\"output_index\":1,\"item\":{\"type\":\"function_call\",\"call_id\":\"fc_9\",\"name\":\"lookup\",\"arguments\":\"{\\\"k\\\":1}\"}}\n\n",
        "event: response.incomplete\ndata: {\"type\":\"response.incomplete\",\"sequence_number\":7,\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"content_filter\"}}}\n\n"
    );
    let events = decode_stream_events(ProtocolKind::OpenAiResponses, sse.as_bytes());
    let mut thinking = String::new();
    let mut args = String::new();
    let mut finish = None;
    for ev in events {
        match ev {
            CanonicalStreamEvent::ThinkingDelta(t) => thinking.push_str(&t),
            CanonicalStreamEvent::ToolCallArgsDelta {
                arguments_delta, ..
            } => args.push_str(&arguments_delta),
            CanonicalStreamEvent::Finish { reason, .. } => finish = Some(reason),
            _ => {}
        }
    }
    assert_eq!(thinking, "Part one.\n\nPart two.");
    assert_eq!(args, "{\"k\":1}");
    assert_eq!(finish, Some(FinishReason::ContentFilter));

    // 2. response.failed carrying nested response.error
    let failed_sse = "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"too many requests\"}}}\n\n";
    let failed_events = decode_stream_events(ProtocolKind::OpenAiResponses, failed_sse.as_bytes());
    assert!(failed_events.iter().any(|e| matches!(
        e,
        CanonicalStreamEvent::Error { error_type, message }
            if error_type == "rate_limit_exceeded" && message == "too many requests"
    )));
}

#[test]
fn turn_merging_and_tool_pairing_cross_protocol() {
    // 1. Responses (reasoning + text + 2 parallel function_calls + 2 outputs) -> OpenAI Chat
    let responses_req = serde_json::to_vec(&json!({
        "model": "gpt-5",
        "instructions": "You are helpful.",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Check Tokyo and Osaka"}]},
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": "Need two calls"}]},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Checking both."}]},
            {"type": "function_call", "call_id": "call_a", "name": "weather", "arguments": "{\"city\":\"Tokyo\"}"},
            {"type": "function_call", "call_id": "call_b", "name": "weather", "arguments": "{\"city\":\"Osaka\"}"},
            {"type": "function_call_output", "call_id": "call_a", "output": "22C"},
            {"type": "function_call_output", "call_id": "call_b", "output": "24C"}
        ],
        "tools": [{
            "type": "function",
            "name": "weather",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
        }]
    }))
    .unwrap();

    let to_chat = translate_request_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-5",
            "target_model": "deepseek-chat",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &responses_req,
    )
    .unwrap();
    let chat: Value = serde_json::from_slice(&to_chat.body).unwrap();
    let msgs = chat["messages"].as_array().unwrap();
    // system, user, ONE merged assistant (text + 2 tool_calls), tool a, tool b
    assert_eq!(msgs.len(), 5, "msgs: {msgs:#?}");
    assert_eq!(msgs[0]["role"], "system");
    assert_eq!(msgs[1]["role"], "user");
    assert_eq!(msgs[2]["role"], "assistant");
    assert_eq!(msgs[2]["content"], "Checking both.");
    assert_eq!(msgs[2]["tool_calls"].as_array().unwrap().len(), 2);
    assert_eq!(msgs[3]["role"], "tool");
    assert_eq!(msgs[3]["tool_call_id"], "call_a");
    assert_eq!(msgs[4]["role"], "tool");
    assert_eq!(msgs[4]["tool_call_id"], "call_b");

    // 2. OpenAI Chat (2 parallel tool_calls + 2 tool msgs + trailing user msg) -> Gemini
    let chat_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "user", "content": "Check both"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "weather", "arguments": "{\"city\":\"Tokyo\"}"}},
                    {"id": "c2", "type": "function", "function": {"name": "weather", "arguments": "{\"city\":\"Osaka\"}"}}
                ]
            },
            {"role": "tool", "tool_call_id": "c1", "content": "22C"},
            {"role": "tool", "tool_call_id": "c2", "content": "24C"},
            {"role": "user", "content": "Summarize please"}
        ],
        "tools": [{
            "type": "function",
            "function": {"name": "weather", "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}}
        }]
    }))
    .unwrap();

    let to_gem = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-3-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &chat_req,
    )
    .unwrap();
    let gem: Value = serde_json::from_slice(&to_gem.body).unwrap();
    let contents = gem["contents"].as_array().unwrap();
    // user("Check both"), model(2 functionCalls), user(2 functionResponses), user("Summarize please")
    assert_eq!(contents.len(), 4, "contents: {contents:#?}");
    let model_parts = contents[1]["parts"].as_array().unwrap();
    assert_eq!(model_parts.len(), 2);
    // Unsigned first functionCall gets skip_thought_signature_validator; second does not
    assert_eq!(
        model_parts[0]["thoughtSignature"],
        ir::GEMINI_SKIP_THOUGHT_SIGNATURE
    );
    assert!(model_parts[1].get("thoughtSignature").is_none());
    // Both functionResponses merged into ONE user turn
    let fr_parts = contents[2]["parts"].as_array().unwrap();
    assert_eq!(fr_parts.len(), 2);
    assert!(fr_parts[0].get("functionResponse").is_some());
    assert!(fr_parts[1].get("functionResponse").is_some());
    // Trailing user text kept in separate user turn
    assert_eq!(contents[3]["parts"][0]["text"], "Summarize please");

    // 3. Unanswered call + orphan result + duplicate result repaired for Anthropic
    let broken_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "user", "content": "Go"},
            {"role": "tool", "tool_call_id": "orphan_id", "content": "stray output"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    {"id": "c_ok", "type": "function", "function": {"name": "f", "arguments": "{}"}},
                    {"id": "c_missing", "type": "function", "function": {"name": "g", "arguments": "{}"}}
                ]
            },
            {"role": "tool", "tool_call_id": "c_ok", "content": "first"},
            {"role": "tool", "tool_call_id": "c_ok", "content": "duplicate"},
            {"role": "user", "content": "Continue"}
        ],
        "tools": [
            {"type": "function", "function": {"name": "f", "parameters": {"type": "object"}}},
            {"type": "function", "function": {"name": "g", "parameters": {"type": "object"}}}
        ]
    }))
    .unwrap();
    let to_anth = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &broken_req,
    )
    .unwrap();
    let anth: Value = serde_json::from_slice(&to_anth.body).unwrap();
    let amsgs = anth["messages"].as_array().unwrap();
    // Orphan tool result degraded to text in first user message; assistant has 2 tool_use;
    // next user message has exactly 2 tool_result (c_ok once + synthetic c_missing) before text "Continue"
    assert_eq!(amsgs.len(), 3, "anth messages: {amsgs:#?}");
    let user2_blocks = amsgs[2]["content"].as_array().unwrap();
    let tool_results: Vec<&Value> = user2_blocks
        .iter()
        .filter(|b| b["type"] == "tool_result")
        .collect();
    assert_eq!(tool_results.len(), 2);
    assert_eq!(tool_results[0]["tool_use_id"], "c_ok");
    assert_eq!(tool_results[1]["tool_use_id"], "c_missing");
    assert_eq!(tool_results[1]["is_error"], true);
    assert_eq!(user2_blocks.last().unwrap()["type"], "text");
    assert_eq!(user2_blocks.last().unwrap()["text"], "Continue");
}

#[test]
fn mid_conversation_system_preserves_prefix_cache() {
    let chat_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "system", "content": "Stable root prompt."},
            {"role": "user", "content": "Hi"},
            {"role": "assistant", "content": "Hello"},
            {"role": "developer", "content": "Dynamic tool hint."},
            {"role": "user", "content": "Next step"}
        ]
    }))
    .unwrap();

    let to_anth = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &chat_req,
    )
    .unwrap();
    let anth: Value = serde_json::from_slice(&to_anth.body).unwrap();
    assert_eq!(anth["system"], "Stable root prompt.");
    let has_reminder = anth["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .any(|b| {
            b["text"].as_str().is_some_and(|t| {
                t.contains("<system-reminder>\nDynamic tool hint.\n</system-reminder>")
            })
        });
    assert!(
        has_reminder,
        "missing system-reminder in {:?}",
        anth["messages"]
    );
}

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

#[test]
fn round2_usage_100pct_cache_hit_and_zero_clobber_and_gemini_split_output() {
    // 1. OpenAI Chat 100% cache hit across 2 chunks must NOT double-count prompt_tokens
    let chat_sse = concat!(
        "data: {\"id\":\"chatcmpl_c1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":0}}\n\n",
        "data: {\"id\":\"chatcmpl_c1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":20,\"total_tokens\":1020,\"prompt_tokens_details\":{\"cached_tokens\":1000}}}\n\n",
        "data: [DONE]\n\n"
    );
    let out = translate_response_stream_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-5",
            "stream": true,
            "request_meta": {"inbound_model": "gpt-5", "response_id": "resp_c1"}
        }),
        &[chat_sse.as_bytes()],
    )
    .unwrap();
    let combined: Vec<u8> = out.into_iter().flatten().collect();
    let frames = collect_sse_json_events(&combined);
    let completed = &frames.last().unwrap().1;
    assert_eq!(completed["response"]["usage"]["input_tokens"], 1000);
    assert_eq!(
        completed["response"]["usage"]["input_tokens_details"]["cached_tokens"],
        1000
    );
    assert_eq!(completed["response"]["usage"]["output_tokens"], 20);
    assert_eq!(completed["response"]["usage"]["total_tokens"], 1020);

    // 2. Anthropic message_delta with cache=0 must NOT clobber message_start cache counts
    let anth_sse = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_z\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"content\":[],\"usage\":{\"input_tokens\":50,\"cache_read_input_tokens\":2000,\"cache_creation_input_tokens\":500,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"done\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":42,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let events = decode_stream_events(ProtocolKind::Anthropic, anth_sse.as_bytes());
    let final_usage = events
        .iter()
        .find_map(|e| match e {
            CanonicalStreamEvent::Finish { usage, .. } => *usage,
            _ => None,
        })
        .unwrap();
    assert_eq!(final_usage.input_tokens, 50);
    assert_eq!(final_usage.cached_tokens, Some(2000));
    assert_eq!(final_usage.cache_write_tokens, Some(500));
    assert_eq!(final_usage.output_tokens, 42);

    // 3. Gemini split output chunks (thoughtsTokenCount then candidatesTokenCount) must sum cleanly
    let gem_split = concat!(
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"plan\",\"thought\":true}]}}],\"usageMetadata\":{\"promptTokenCount\":300,\"thoughtsTokenCount\":500}}\n\n",
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"answer\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":300,\"candidatesTokenCount\":200}}\n\n"
    );
    let gem_events = decode_stream_events(ProtocolKind::Gemini, gem_split.as_bytes());
    let gem_usage = gem_events
        .iter()
        .find_map(|e| match e {
            CanonicalStreamEvent::Finish { usage, .. } => *usage,
            _ => None,
        })
        .unwrap();
    assert_eq!(gem_usage.output_tokens, 700);
    assert_eq!(gem_usage.reasoning_tokens, Some(500));
}

#[test]
fn round2_cross_vendor_thinking_signature_isolation() {
    // 1. Gemini thoughtSignature in request -> Anthropic must NOT forward Gemini sig as Anthropic sig
    let gem_req = serde_json::to_vec(&json!({
        "contents": [
            {"role": "user", "parts": [{"text": "Hi"}]},
            {"role": "model", "parts": [
                {"text": "thinking", "thought": true, "thoughtSignature": "gemini_opaque_sig"},
                {"text": "Hello"}
            ]},
            {"role": "user", "parts": [{"text": "Follow up"}]}
        ]
    }))
    .unwrap();
    let to_anth = translate_request_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "anthropic",
            "inbound_model": "gemini-2.5-pro",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &gem_req,
    )
    .unwrap();
    let anth: Value = serde_json::from_slice(&to_anth.body).unwrap();
    assert!(
        !serde_json::to_string(&anth)
            .unwrap()
            .contains("gemini_opaque_sig")
    );

    // 2. Gemini response with thoughtSignature -> Anthropic response emits signature: "" (not Gemini sig)
    let gem_resp = serde_json::to_vec(&json!({
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": [
                    {"text": "plan", "thought": true, "thoughtSignature": "gemini_resp_sig"},
                    {"text": "ok"}
                ]
            },
            "finishReason": "STOP"
        }]
    }))
    .unwrap();
    let (anth_resp_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "anthropic",
            "inbound_model": "claude-sonnet-4-5",
            "request_meta": {"inbound_model": "claude-sonnet-4-5"}
        }),
        200,
        &gem_resp,
    )
    .unwrap();
    let anth_resp: Value = serde_json::from_slice(&anth_resp_bytes).unwrap();
    assert_eq!(anth_resp["content"][0]["type"], "thinking");
    assert_eq!(anth_resp["content"][0]["signature"], "");

    // 3. Anthropic thinking -> OpenAI Responses must NOT forge invalid reasoning item without id/encrypted_content
    let anth_req = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 512,
        "messages": [
            {"role": "user", "content": "Hi"},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "internal", "signature": "anth_sig"},
                {"type": "text", "text": "Hello"}
            ]},
            {"role": "user", "content": "Next"}
        ]
    }))
    .unwrap();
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
    let resp_val: Value = serde_json::from_slice(&to_resp.body).unwrap();
    assert!(
        !resp_val["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "reasoning")
    );
}

#[test]
fn round2_responses_required_fields_effort_custom_tool_and_event_message() {
    // 1. Codex custom_tool_call + include: ["reasoning.encrypted_content"] succeeds in strict mode
    let codex_req = serde_json::to_vec(&json!({
        "model": "gpt-5.2",
        "include": ["reasoning.encrypted_content"],
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "patch file"}]},
            {"type": "custom_tool_call", "call_id": "ct_1", "name": "apply_patch", "input": "*** Begin Patch"},
            {"type": "custom_tool_call_output", "call_id": "ct_1", "output": "patched"}
        ],
        "tools": [{"type": "function", "name": "apply_patch", "parameters": {"type": "object", "properties": {"input": {"type": "string"}}}}]
    }))
    .unwrap();
    let to_chat = translate_request_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-5.2",
            "target_model": "gpt-4o",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &codex_req,
    )
    .expect("strict mode should allow Codex encrypted_content include and custom_tool_call");
    let chat: Value = serde_json::from_slice(&to_chat.body).unwrap();
    assert_eq!(chat["messages"][1]["tool_calls"][0]["id"], "ct_1");
    assert_eq!(chat["messages"][2]["role"], "tool");
    assert_eq!(chat["messages"][2]["tool_call_id"], "ct_1");

    // 2. Anthropic effort: "max" -> OpenAI Responses clamps to "high" on o3 and "xhigh" on gpt-5.2
    let anth_max = serde_json::to_vec(&json!({
        "model": "claude-opus-4-6",
        "max_tokens": 1024,
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": "max"},
        "messages": [{"role": "user", "content": "think hard"}]
    }))
    .unwrap();
    let to_o3 = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-opus-4-6",
            "target_model": "o3",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_max,
    )
    .unwrap();
    let o3_val: Value = serde_json::from_slice(&to_o3.body).unwrap();
    assert_eq!(o3_val["reasoning"]["effort"], "high");

    let to_52 = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-opus-4-6",
            "target_model": "gpt-5.2",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_max,
    )
    .unwrap();
    let v52: Value = serde_json::from_slice(&to_52.body).unwrap();
    assert_eq!(v52["reasoning"]["effort"], "xhigh");

    // 3. Responses encode_response includes created_at and required usage detail fields
    let chat_resp = serde_json::to_vec(&json!({
        "id": "chatcmpl_r1",
        "model": "gpt-4o",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5}
    }))
    .unwrap();
    let (resp_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-5",
            "request_meta": {"inbound_model": "gpt-5"}
        }),
        200,
        &chat_resp,
    )
    .unwrap();
    let resp_obj: Value = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(resp_obj["created_at"], 0);
    assert_eq!(
        resp_obj["usage"]["input_tokens_details"]["cached_tokens"],
        0
    );
    assert_eq!(
        resp_obj["usage"]["output_tokens_details"]["reasoning_tokens"],
        0
    );

    // 4. `event: message` proxy header falls back to JSON `v["type"]`
    let proxy_sse = concat!(
        "event: message\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_p1\",\"model\":\"gpt-5\"}}\n\n",
        "event: message\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"proxied\"}\n\n",
        "event: message\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
    );
    let evs = decode_stream_events(ProtocolKind::OpenAiResponses, proxy_sse.as_bytes());
    assert!(
        evs.iter()
            .any(|e| matches!(e, CanonicalStreamEvent::TextDelta(t) if t == "proxied"))
    );
}

#[test]
fn round2_anthropic_constraints_mcp_tool_and_argless_to_chat() {
    // 1. Thinking + forced tool_choice disables thinking; minimal -> low on 4.6; temp+top_p deduped & clamped
    let req = serde_json::to_vec(&json!({
        "model": "gpt-5",
        "temperature": 1.6,
        "top_p": 0.9,
        "reasoning_effort": "minimal",
        "messages": [{"role": "user", "content": "call weather"}],
        "tools": [{"type": "function", "function": {"name": "weather", "parameters": {"type": "object"}}}],
        "tool_choice": "required"
    }))
    .unwrap();
    let out = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5",
            "target_model": "claude-sonnet-4-6",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &req,
    )
    .unwrap();
    let anth: Value = serde_json::from_slice(&out.body).unwrap();
    assert!(anth.get("thinking").is_none());
    assert_eq!(anth["temperature"], 1.0);
    assert!(anth.get("top_p").is_none());
    assert_eq!(anth["tool_choice"]["type"], "any");

    // 2. minimal effort (with auto tool_choice) clamps to "low" on Claude 4.6
    let req_min = serde_json::to_vec(&json!({
        "model": "gpt-5",
        "reasoning_effort": "minimal",
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out_min = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5",
            "target_model": "claude-sonnet-4-6",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &req_min,
    )
    .unwrap();
    let anth_min: Value = serde_json::from_slice(&out_min.body).unwrap();
    assert_eq!(anth_min["output_config"]["effort"], "low");

    // 3. Anthropic SSE with mcp_tool_use does NOT corrupt tool_use 0; argless tool_use -> OpenAI Chat gets "{}"
    let anth_sse = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_m1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-4-5\",\"content\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_ping\",\"name\":\"ping\",\"input\":{}}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"mcp_tool_use\",\"id\":\"mcpt_1\",\"name\":\"mcp_search\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"poison\\\":true}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let chat_chunks = translate_response_stream_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-4o",
            "stream": true,
            "request_meta": {"inbound_model": "gpt-4o", "response_id": "chatcmpl_p1"}
        }),
        &[anth_sse.as_bytes()],
    )
    .unwrap();
    let combined: Vec<u8> = chat_chunks.into_iter().flatten().collect();
    let frames = collect_sse_json_events(&combined);
    let mut args = String::new();
    for (_, v) in &frames {
        if let Some(tcs) = v["choices"][0]["delta"]["tool_calls"].as_array() {
            for tc in tcs {
                if let Some(a) = tc["function"]["arguments"].as_str() {
                    args.push_str(a);
                }
            }
        }
    }
    assert_eq!(args, "{}");
}

#[test]
fn round2_openai_chat_empty_finish_reason_null_fallbacks_and_40char_id() {
    // 1. Intermediate `"finish_reason": ""` and `"reasoning_content": null, "reasoning": "..."`
    let chat_sse = concat!(
        "data: {\"id\":\"chatcmpl_vllm\",\"model\":\"qwen\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":null,\"reasoning\":\"step 1\"},\"finish_reason\":\"\"}]}\n\n",
        "data: {\"id\":\"chatcmpl_vllm\",\"model\":\"qwen\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"calc\",\"arguments\":\"{\\\"x\\\":\"}}]},\"finish_reason\":\"\"}]}\n\n",
        "data: {\"id\":\"chatcmpl_vllm\",\"model\":\"qwen\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"42}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let evs = decode_stream_events(ProtocolKind::OpenAiChat, chat_sse.as_bytes());
    let tool_starts = evs
        .iter()
        .filter(|e| matches!(e, CanonicalStreamEvent::ToolCallStart { .. }))
        .count();
    assert_eq!(
        tool_starts, 1,
        "empty finish_reason must not split tool call: {evs:?}"
    );
    let thinking: String = evs
        .iter()
        .filter_map(|e| match e {
            CanonicalStreamEvent::ThinkingDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thinking, "step 1");
    let args: String = evs
        .iter()
        .filter_map(|e| match e {
            CanonicalStreamEvent::ToolCallArgsDelta {
                arguments_delta, ..
            } => Some(arguments_delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(args, "{\"x\":42}");

    // 2. OpenAI error with `"code": null, "type": "invalid_request_error"` preserves error type
    let err = codecs::decode_error(
        ProtocolKind::OpenAiChat,
        400,
        br#"{"error":{"code":null,"type":"invalid_request_error","message":"bad"}}"#,
    );
    assert_eq!(err.code, "invalid_request_error");

    // 3. >40-char tool_call_id bounded to <= 40 chars consistently in OpenAI Chat + empty tools omits tool_choice
    let long_id = "toolu_0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMN";
    let anth_req = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 256,
        "tool_choice": {"type": "none"},
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": long_id, "name": "f", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": long_id, "content": "ok"}]}
        ]
    }))
    .unwrap();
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
    let cid = chat["messages"][1]["tool_calls"][0]["id"].as_str().unwrap();
    let rid = chat["messages"][2]["tool_call_id"].as_str().unwrap();
    assert!(
        cid.len() <= 40,
        "expected <= 40 chars, got {} ({cid})",
        cid.len()
    );
    assert_eq!(cid, rid);
    assert!(chat.get("tool_choice").is_none());
}

#[test]
fn round2_gemini_injective_name_schema_2_5_pro_and_array_error() {
    // 1. Injective `_x_search` name + root array responseSchema + const union + nullable enum + allOf $ref required
    let chat_req = serde_json::to_vec(&json!({
        "model": "gpt-5",
        "thinking": {"type": "disabled"},
        "reasoning_effort": "none",
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "list",
                "schema": {"type": "array", "items": {"type": "string"}}
            }
        },
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{
            "type": "function",
            "function": {
                "name": "_x_search",
                "parameters": {
                    "$defs": {
                        "Base": {"type": "object", "properties": {"x": {"type": "string"}}}
                    },
                    "allOf": [
                        {"$ref": "#/$defs/Base"},
                        {"required": ["x"]}
                    ],
                    "properties": {
                        "color": {"anyOf": [{"const": "red"}, {"const": "green"}, {"const": "blue"}]},
                        "tag": {"type": ["string", "null"], "enum": ["a", "b", null]}
                    }
                }
            }
        }]
    }))
    .unwrap();
    let to_g25 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-5",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &chat_req,
    )
    .unwrap();
    let g25: Value = serde_json::from_slice(&to_g25.body).unwrap();
    // gemini-2.5-pro disabled thinking -> 128 (never 0)
    assert_eq!(
        g25["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        128
    );
    // responseSchema keeps root array type!
    assert_eq!(g25["generationConfig"]["responseSchema"]["type"], "array");
    assert_eq!(
        g25["generationConfig"]["responseSchema"]["items"]["type"],
        "string"
    );
    // Tool name `_x_search` encoded as `_x__x_search` so decode_gemini_func_name restores `_x_search`!
    let decl = &g25["tools"][0]["functionDeclarations"][0];
    assert_eq!(decl["name"], "_x__x_search");
    let params = &decl["parameters"];
    assert_eq!(params["required"], json!(["x"]));
    assert_eq!(
        params["properties"]["color"]["enum"],
        json!(["red", "green", "blue"])
    );
    assert_eq!(params["properties"]["tag"]["enum"], json!(["a", "b"]));
    assert_eq!(params["properties"]["tag"]["nullable"], true);

    // Verify decode_request restores original `_x_search`
    let mut w = WarningSink::new(LossyMode::BestEffort);
    let rt = codecs::decode_request(ProtocolKind::Gemini, &g25, "gemini-2.5-pro", false, &mut w)
        .unwrap();
    assert_eq!(rt.tools[0].name, "_x_search");

    // 2. Array-wrapped Gemini stream error + trailing FINISH_REASON_UNSPECIFIED does not clobber MAX_TOKENS
    let arr_err = codecs::decode_error(
        ProtocolKind::Gemini,
        429,
        br#"[{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"quota exceeded"}}]"#,
    );
    assert_eq!(arr_err.code, "RESOURCE_EXHAUSTED");
    assert_eq!(arr_err.message, "quota exceeded");

    let sse_unspec = concat!(
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"cut\"}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n",
        "data: {\"candidates\":[{\"finishReason\":\"FINISH_REASON_UNSPECIFIED\"}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":5}}\n\n"
    );
    let evs = decode_stream_events(ProtocolKind::Gemini, sse_unspec.as_bytes());
    assert!(evs.iter().any(|e| matches!(
        e,
        CanonicalStreamEvent::Finish {
            reason: FinishReason::Length,
            ..
        }
    )));
}

#[test]
fn round3_ir_schema_ref_null_props_and_lib_upstream_model_null() {
    // 1. ensure_object_root_schema resolves $ref inside root anyOf/allOf and normalizes properties:null
    let union_schema = json!({
        "$defs": {
            "ById": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]},
            "ByName": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}
        },
        "anyOf": [{"$ref": "#/$defs/ById"}, {"$ref": "#/$defs/ByName"}]
    });
    let folded = ir::ensure_object_root_schema(&union_schema);
    assert_eq!(folded["type"], "object");
    assert_eq!(folded["properties"]["id"]["type"], "string");
    assert_eq!(folded["properties"]["name"]["type"], "string");

    let null_props = json!({"type": "object", "properties": null, "required": null});
    let fixed = ir::ensure_object_root_schema(&null_props);
    assert_eq!(fixed["properties"], json!({}));
    assert!(fixed.get("required").is_none());

    // 2. lib.rs ctx.upstream_model = null falls back to ctx.target_model (not inbound_model)
    let req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "upstream_model": null,
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &req,
    )
    .unwrap();
    let anth: Value = serde_json::from_slice(&out.body).unwrap();
    assert_eq!(anth["model"], "claude-sonnet-4-5");
}

#[test]
fn round3_responses_model_gating_max16_logprobs_and_done_dedup() {
    // 1. gpt-4o (non-reasoning) omits `reasoning` even when thinking.enabled=false; max_tokens=1 -> 16
    let anth_probe = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 1,
        "temperature": 0.4,
        "thinking": {"type": "disabled"},
        "messages": [{"role": "user", "content": "ping"}]
    }))
    .unwrap();
    let to_4o = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "gpt-4o",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_probe,
    )
    .unwrap();
    let v4o: Value = serde_json::from_slice(&to_4o.body).unwrap();
    assert_eq!(v4o["max_output_tokens"], 16);
    assert!(v4o.get("reasoning").is_none());
    assert_eq!(v4o["temperature"], 0.4);

    // 2. gpt-5.2 with active reasoning omits temperature/top_p and clamps minimal -> low;
    //    gpt-5.1 clamps xhigh -> high
    let chat_min = serde_json::to_vec(&json!({
        "model": "gpt-5.2",
        "temperature": 0.7,
        "reasoning_effort": "minimal",
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let to_52 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-5.2",
            "target_model": "gpt-5.2",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &chat_min,
    )
    .unwrap();
    let v52: Value = serde_json::from_slice(&to_52.body).unwrap();
    assert!(v52.get("temperature").is_none());
    assert_eq!(v52["reasoning"]["effort"], "low");

    let chat_xhigh = serde_json::to_vec(&json!({
        "model": "gpt-5.1",
        "reasoning_effort": "xhigh",
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let to_51 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-5.1",
            "target_model": "gpt-5.1",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &chat_xhigh,
    )
    .unwrap();
    let v51: Value = serde_json::from_slice(&to_51.body).unwrap();
    assert_eq!(v51["reasoning"]["effort"], "high");

    // 3. Responses StreamEncoder emits required "logprobs": [] on text delta & done
    let mut enc = StreamEncoder::new(
        ProtocolKind::OpenAiResponses,
        RequestMeta {
            inbound_model: "gpt-5".into(),
            response_id: "resp_lp".into(),
            ..Default::default()
        },
    );
    let mut raw = Vec::new();
    for ev in [
        CanonicalStreamEvent::TextDelta("hello".into()),
        CanonicalStreamEvent::Finish {
            reason: FinishReason::Stop,
            usage: None,
        },
    ] {
        for f in enc.encode_event(ev) {
            raw.extend_from_slice(&f);
        }
    }
    let frames = collect_sse_json_events(&raw);
    let delta_ev = frames
        .iter()
        .find(|(_, v)| v["type"] == "response.output_text.delta")
        .unwrap();
    let done_ev = frames
        .iter()
        .find(|(_, v)| v["type"] == "response.output_text.done")
        .unwrap();
    assert_eq!(delta_ev.1["logprobs"], json!([]));
    assert_eq!(done_ev.1["logprobs"], json!([]));

    // 4. Responses StreamDecoder without item_id must NOT duplicate text on output_text.done
    let no_id_sse = concat!(
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"hello \"}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"world\"}\n\n",
        "event: response.output_text.done\ndata: {\"type\":\"response.output_text.done\",\"output_index\":0,\"content_index\":0,\"text\":\"hello world\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
    );
    let evs = decode_stream_events(ProtocolKind::OpenAiResponses, no_id_sse.as_bytes());
    let text: String = evs
        .iter()
        .filter_map(|e| match e {
            CanonicalStreamEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "hello world");

    // 5. Anthropic trailing assistant prefill with thinking enabled safely disables thinking
    let prefill_req = serde_json::to_vec(&json!({
        "model": "gpt-5",
        "reasoning_effort": "medium",
        "messages": [
            {"role": "user", "content": "Return JSON"},
            {"role": "assistant", "content": "{"}
        ]
    }))
    .unwrap();
    let to_anth = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &prefill_req,
    )
    .unwrap();
    let anth: Value = serde_json::from_slice(&to_anth.body).unwrap();
    assert!(anth.get("thinking").is_none());
}

#[test]
fn round3_chat_google_extra_gate_think_flush_and_gemini_unions_pairing() {
    // 1. Gemini thoughtSignature -> official OpenAI gpt-4o omits extra_content; non-OpenAI keeps it
    let gem_req = serde_json::to_vec(&json!({
        "contents": [
            {"role": "user", "parts": [{"text": "check"}]},
            {"role": "model", "parts": [{
                "functionCall": {"id": "c1", "name": "lookup", "args": {}},
                "thoughtSignature": "gem_sig_123"
            }]},
            {"role": "user", "parts": [{"functionResponse": {"id": "c1", "name": "lookup", "response": {"output": "ok"}}}]}
        ],
        "tools": [{"functionDeclarations": [{"name": "lookup", "parameters": {"type": "object", "properties": {}}}]}]
    }))
    .unwrap();
    let to_gpt4o = translate_request_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_chat",
            "inbound_model": "gemini-3-pro",
            "target_model": "gpt-4o",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &gem_req,
    )
    .unwrap();
    let v_4o: Value = serde_json::from_slice(&to_gpt4o.body).unwrap();
    assert!(
        v_4o["messages"][1]["tool_calls"][0]
            .get("extra_content")
            .is_none()
    );

    let to_gem_compat = translate_request_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_chat",
            "inbound_model": "gemini-3-pro",
            "target_model": "gemini-3-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &gem_req,
    )
    .unwrap();
    let v_gc: Value = serde_json::from_slice(&to_gem_compat.body).unwrap();
    assert_eq!(
        v_gc["messages"][1]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
        "gem_sig_123"
    );

    // 2. OpenAI Chat `<` buffered in lead_buf followed by reasoning_content flushes `<` BEFORE later text
    let lead_sse = concat!(
        "data: {\"id\":\"chatcmpl_l1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl_l1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"plan\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl_l1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"div>ok</div>\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl_l1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let evs = decode_stream_events(ProtocolKind::OpenAiChat, lead_sse.as_bytes());
    let text: String = evs
        .iter()
        .filter_map(|e| match e {
            CanonicalStreamEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "<div>ok</div>");

    // 3. Gemini schema cleaning preserves parent properties on anyOf required constraints AND merges discriminated oneOf
    let union_tools_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": "fetch",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "file_path": {"type": "string"},
                            "url": {"type": "string"}
                        },
                        "anyOf": [{"required": ["file_path"]}, {"required": ["url"]}]
                    }
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "fs_op",
                    "parameters": {
                        "oneOf": [
                            {
                                "type": "object",
                                "properties": {
                                    "op": {"const": "read"},
                                    "path": {"type": "string"}
                                },
                                "required": ["op", "path"]
                            },
                            {
                                "type": "object",
                                "properties": {
                                    "op": {"const": "write"},
                                    "path": {"type": "string"},
                                    "body": {"type": "string"}
                                },
                                "required": ["op", "path", "body"]
                            }
                        ]
                    }
                }
            }
        ]
    }))
    .unwrap();
    let to_gem = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &union_tools_req,
    )
    .unwrap();
    let gem: Value = serde_json::from_slice(&to_gem.body).unwrap();
    let decls = gem["tools"][0]["functionDeclarations"].as_array().unwrap();
    // fetch preserved both file_path and url
    assert_eq!(
        decls[0]["parameters"]["properties"]["file_path"]["type"],
        "string"
    );
    assert_eq!(
        decls[0]["parameters"]["properties"]["url"]["type"],
        "string"
    );
    // fs_op merged both read & write variants, unioned op enum, intersected required
    assert_eq!(
        decls[1]["parameters"]["properties"]["op"]["enum"],
        json!(["read", "write"])
    );
    assert_eq!(
        decls[1]["parameters"]["properties"]["body"]["type"],
        "string"
    );
    assert_eq!(decls[1]["parameters"]["required"], json!(["op", "path"]));

    // 4. Gemini pair_function_turns reorders mid-exchange system-reminder and degrades extra/stale functionResponse
    let mid_sys_chat = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "user", "content": "start"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "ping", "arguments": "{}"}}]
            },
            {"role": "system", "content": "be quick"},
            {"role": "tool", "tool_call_id": "c1", "content": "pong"},
            {"role": "tool", "tool_call_id": "c_stale", "content": "stray"}
        ],
        "tools": [{"type": "function", "function": {"name": "ping", "parameters": {"type": "object"}}}]
    }))
    .unwrap();
    let to_gem2 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &mid_sys_chat,
    )
    .unwrap();
    let gem2: Value = serde_json::from_slice(&to_gem2.body).unwrap();
    let contents = gem2["contents"].as_array().unwrap();
    // Turn 1 is model(fc c1), Turn 2 MUST be user with exactly ONE functionResponse (c1),
    // followed by deferred <system-reminder> and degraded c_stale text (no dangling functionResponse!)
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(contents[2]["role"], "user");
    let fr_parts = contents[2]["parts"].as_array().unwrap();
    assert_eq!(fr_parts.len(), 1);
    assert_eq!(fr_parts[0]["functionResponse"]["id"], "c1");
    for later in &contents[3..] {
        let has_fr = later["parts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.get("functionResponse").is_some());
        assert!(
            !has_fr,
            "no dangling functionResponse allowed: {contents:#?}"
        );
    }
}

#[test]
fn round4_ir_strict_required_and_discriminated_union_merge() {
    // 1. OpenAI strict: true zero-arg tool preserves explicit `required: []`
    let strict_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "ping"}],
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": "ping",
                    "strict": true,
                    "parameters": {
                        "type": "object",
                        "properties": {},
                        "required": [],
                        "additionalProperties": false
                    }
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "fs_op",
                    "parameters": {
                        "oneOf": [
                            {
                                "type": "object",
                                "properties": {
                                    "op": {"const": "read"},
                                    "tag": {"type": "string", "enum": ["a"]},
                                    "path": {"type": "string"}
                                },
                                "required": ["op", "path"]
                            },
                            {
                                "type": "object",
                                "properties": {
                                    "op": {"const": "write"},
                                    "tag": {"type": "string"},
                                    "path": {"type": "string"},
                                    "body": {"type": "string"}
                                },
                                "required": ["op", "path", "body"]
                            }
                        ]
                    }
                }
            }
        ]
    }))
    .unwrap();

    for target in ["openai_responses", "anthropic", "openai_chat"] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": target,
                "inbound_model": "gpt-4o",
                "target_model": if target == "anthropic" { "claude-sonnet-4-5" } else { "gpt-5.2" },
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &strict_req,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        let (ping_params, fs_params) = match target {
            "openai_responses" => (&v["tools"][0]["parameters"], &v["tools"][1]["parameters"]),
            "anthropic" => (
                &v["tools"][0]["input_schema"],
                &v["tools"][1]["input_schema"],
            ),
            _ => (
                &v["tools"][0]["function"]["parameters"],
                &v["tools"][1]["function"]["parameters"],
            ),
        };
        assert_eq!(
            ping_params["required"],
            json!([]),
            "target={target} must preserve strict zero-arg required: []"
        );
        assert_eq!(
            fs_params["properties"]["op"]["enum"],
            json!(["read", "write"]),
            "target={target} must merge discriminated union const into enum"
        );
        assert!(
            fs_params["properties"]["op"].get("const").is_none(),
            "target={target} should drop const after merging into enum"
        );
        assert!(
            fs_params["properties"]["tag"].get("enum").is_none(),
            "target={target} should widen enum+string to unrestricted string"
        );
        assert_eq!(fs_params["properties"]["tag"]["type"], "string");
    }
}

#[test]
fn round4_model_tiers_chat_responses_and_anthropic_json_schema() {
    // 1. OpenAI Chat non-reasoning models (gpt-4o / gpt-4.1 / gpt-5-chat-latest) never emit reasoning_effort
    let anth_disabled = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 256,
        "temperature": 0.4,
        "thinking": {"type": "disabled"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    for model in ["gpt-4o", "gpt-4.1", "gpt-5-chat-latest"] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "openai_chat",
                "inbound_model": "claude-sonnet-4-5",
                "target_model": model,
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &anth_disabled,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert!(
            v.get("reasoning_effort").is_none(),
            "chat {model} must not emit reasoning_effort"
        );
        assert_eq!(v["temperature"], json!(0.4));
    }

    // 2. OpenAI Responses tier & effort matrix (gpt-5-chat-latest, codex, pro)
    let anth_max = serde_json::to_vec(&json!({
        "model": "claude-opus-4-6",
        "max_tokens": 512,
        "temperature": 0.5,
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": "max"},
        "messages": [{"role": "user", "content": "solve"}]
    }))
    .unwrap();
    let anth_low = serde_json::to_vec(&json!({
        "model": "claude-opus-4-6",
        "max_tokens": 512,
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": "low"},
        "messages": [{"role": "user", "content": "solve"}]
    }))
    .unwrap();

    // gpt-5-chat-latest -> None tier (no reasoning, keeps temperature)
    let to_chat_latest = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-opus-4-6",
            "target_model": "gpt-5-chat-latest",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_max,
    )
    .unwrap();
    let v_chat_latest: Value = serde_json::from_slice(&to_chat_latest.body).unwrap();
    assert!(v_chat_latest.get("reasoning").is_none());
    assert_eq!(v_chat_latest["temperature"], json!(0.5));

    // gpt-5.2-codex -> Fixed (disabled omits reasoning, enabled allows xhigh)
    let to_52_codex_dis = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "gpt-5.2-codex",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_disabled,
    )
    .unwrap();
    let v_52_codex_dis: Value = serde_json::from_slice(&to_52_codex_dis.body).unwrap();
    assert!(v_52_codex_dis.get("reasoning").is_none());

    let to_52_codex_max = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-opus-4-6",
            "target_model": "gpt-5.2-codex",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &anth_max,
    )
    .unwrap();
    let v_52_codex_max: Value = serde_json::from_slice(&to_52_codex_max.body).unwrap();
    assert_eq!(v_52_codex_max["reasoning"]["effort"], "xhigh");
    assert!(v_52_codex_max.get("temperature").is_none());

    // gpt-5.1-codex clamps xhigh -> high; gpt-5.1-codex-max allows xhigh
    for (m, expected) in [
        ("gpt-5.1-codex", "high"),
        ("gpt-5.1-codex-max", "xhigh"),
        ("gpt-5.2-pro", "xhigh"),
    ] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "openai_responses",
                "inbound_model": "claude-opus-4-6",
                "target_model": m,
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &anth_max,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(v["reasoning"]["effort"], expected, "model={m}");
    }

    // gpt-5-pro clamps low -> high; gpt-5.2-pro clamps low -> medium
    for (m, expected) in [("gpt-5-pro", "high"), ("gpt-5.2-pro", "medium")] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "openai_responses",
                "inbound_model": "claude-opus-4-6",
                "target_model": m,
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &anth_low,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(v["reasoning"]["effort"], expected, "model={m}");
    }

    // 3. Anthropic output_config.format json_schema recursively enforces additionalProperties: false
    let openai_structured = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "extract"}],
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "person",
                "schema": {
                    "type": "object",
                    "$defs": {
                        "Address": {
                            "type": "object",
                            "properties": {"city": {"type": "string"}}
                        }
                    },
                    "properties": {
                        "name": {"type": "string"},
                        "meta": {
                            "type": "object",
                            "additionalProperties": true,
                            "properties": {"age": {"type": "integer"}}
                        },
                        "items": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {"id": {"type": "string"}}
                            }
                        }
                    },
                    "required": ["name"]
                }
            }
        }
    }))
    .unwrap();
    let to_anth = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &openai_structured,
    )
    .unwrap();
    let anth: Value = serde_json::from_slice(&to_anth.body).unwrap();
    let schema = &anth["output_config"]["format"]["schema"];
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(
        schema["properties"]["meta"]["additionalProperties"],
        json!(false)
    );
    assert_eq!(
        schema["properties"]["items"]["items"]["additionalProperties"],
        json!(false)
    );
    assert_eq!(
        schema["$defs"]["Address"]["additionalProperties"],
        json!(false)
    );
}

#[test]
fn round4_gemini_ref_enum_union_zero_arg_3_pro_and_split_fr_pairing() {
    // 1. $ref-backed string enum anyOf + parent_has_props oneOf enum merge + zero-arg tool omitting parameters
    let req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "reasoning_effort": "medium",
        "messages": [{"role": "user", "content": "run"}],
        "tools": [
            {
                "type": "function",
                "function": {
                    "name": "noop",
                    "parameters": {"type": "object", "properties": {}}
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "query",
                    "parameters": {
                        "type": "object",
                        "$defs": {
                            "StatusEnum": {"type": "string", "enum": ["open", "closed"]}
                        },
                        "properties": {
                            "status": {
                                "anyOf": [
                                    {"$ref": "#/$defs/StatusEnum"},
                                    {"const": "custom"}
                                ]
                            },
                            "op": {"type": "string", "enum": ["list"]}
                        },
                        "oneOf": [
                            {"type": "object", "properties": {"op": {"const": "get"}, "id": {"type": "string"}}},
                            {"type": "object", "properties": {"op": {"const": "delete"}, "id": {"type": "string"}}}
                        ]
                    }
                }
            }
        ]
    }))
    .unwrap();

    // gemini-3-pro-preview maps medium -> high
    let to_g3 = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-3-pro-preview",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &req,
    )
    .unwrap();
    let g3: Value = serde_json::from_slice(&to_g3.body).unwrap();
    assert_eq!(
        g3["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );
    let decls = g3["tools"][0]["functionDeclarations"].as_array().unwrap();
    // Zero-arg tool omits `parameters` completely
    assert_eq!(decls[0]["name"], "noop");
    assert!(
        decls[0].get("parameters").is_none(),
        "zero-arg Gemini functionDeclaration must omit parameters: {decls:#?}"
    );
    // $ref-backed string enum union merges StatusEnum + "custom"
    assert_eq!(
        decls[1]["parameters"]["properties"]["status"]["enum"],
        json!(["open", "closed", "custom"])
    );
    // parent_has_props oneOf merges op enum across parent and branches
    assert_eq!(
        decls[1]["parameters"]["properties"]["op"]["enum"],
        json!(["list", "get", "delete"])
    );

    // gemini-3.1-pro-preview and gemini-3-flash-preview preserve medium
    for m in ["gemini-3.1-pro-preview", "gemini-3-flash-preview"] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "gemini",
                "inbound_model": "gpt-4o",
                "target_model": m,
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &req,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(
            v["generationConfig"]["thinkingConfig"]["thinkingLevel"], "medium",
            "model={m}"
        );
    }

    // 2. pair_function_turns: split tool responses across mid-turn system reminder + merge consecutive plain user turns
    let split_fr_chat = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "user", "content": "do two things"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "a", "arguments": "{}"}},
                    {"id": "c2", "type": "function", "function": {"name": "b", "arguments": "{}"}}
                ]
            },
            {"role": "tool", "tool_call_id": "c1", "content": "res1"},
            {"role": "system", "content": "mid reminder"},
            {"role": "tool", "tool_call_id": "c2", "content": "res2"},
            {"role": "user", "content": "now summarize"}
        ],
        "tools": [
            {"type": "function", "function": {"name": "a", "parameters": {"type": "object"}}},
            {"type": "function", "function": {"name": "b", "parameters": {"type": "object"}}}
        ]
    }))
    .unwrap();
    let to_gem = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &split_fr_chat,
    )
    .unwrap();
    let gem: Value = serde_json::from_slice(&to_gem.body).unwrap();
    let contents = gem["contents"].as_array().unwrap();
    // [0]=user("do two things"), [1]=model(a,b), [2]=user(fr c1, fr c2), [3]=user(merged mid reminder + now summarize)
    assert_eq!(contents.len(), 4, "contents: {contents:#?}");
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(contents[2]["role"], "user");
    let frs = contents[2]["parts"].as_array().unwrap();
    assert_eq!(frs.len(), 2);
    assert_eq!(frs[0]["functionResponse"]["id"], "c1");
    assert_eq!(frs[0]["functionResponse"]["response"]["output"], "res1");
    assert_eq!(frs[1]["functionResponse"]["id"], "c2");
    assert_eq!(frs[1]["functionResponse"]["response"]["output"], "res2");
    assert_eq!(contents[3]["role"], "user");
    let merged_text = serde_json::to_string(&contents[3]["parts"]).unwrap();
    assert!(merged_text.contains("mid reminder"));
    assert!(merged_text.contains("now summarize"));
}

#[test]
fn round5_defect1_mid_exchange_reminders_in_chat_and_responses_pairing() {
    // Parallel tool calls interrupted mid-batch by a developer reminder (and standalone user notice)
    let chat_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "user", "content": "run both"},
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "a", "arguments": "{}"}},
                    {"id": "c2", "type": "function", "function": {"name": "b", "arguments": "{}"}}
                ]
            },
            {"role": "tool", "tool_call_id": "c1", "content": "out1"},
            {"role": "developer", "content": "watch memory usage"},
            {"role": "tool", "tool_call_id": "c2", "content": "out2"},
            {"role": "user", "content": "done?"}
        ]
    }))
    .unwrap();

    // 1. -> OpenAI Responses: both c1 & c2 remain function_call_output, zero INTERRUPTED_TOOL_NOTE
    let to_resp = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-4o",
            "target_model": "gpt-5.2",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &chat_req,
    )
    .unwrap();
    let resp_v: Value = serde_json::from_slice(&to_resp.body).unwrap();
    let resp_str = resp_v.to_string();
    assert!(
        !resp_str.contains(ir::INTERRUPTED_TOOL_NOTE),
        "must not fabricate interrupted note: {resp_v:#?}"
    );
    let outputs: Vec<&str> = resp_v["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["type"] == "function_call_output")
        .map(|i| i["call_id"].as_str().unwrap())
        .collect();
    assert_eq!(outputs, vec!["c1", "c2"]);

    // 2. Responses with Codex-style standalone user notice between parallel function_call_outputs -> OpenAI Chat
    let resp_req = serde_json::to_vec(&json!({
        "model": "gpt-5.2",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go"}]},
            {"type": "function_call", "call_id": "c1", "name": "a", "arguments": "{}"},
            {"type": "function_call", "call_id": "c2", "name": "b", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c1", "output": "out1"},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<image_resize_notice/>"}]},
            {"type": "function_call_output", "call_id": "c2", "output": "out2"}
        ]
    }))
    .unwrap();
    let to_chat = translate_request_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-5.2",
            "target_model": "gpt-4o",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &resp_req,
    )
    .unwrap();
    let chat_v: Value = serde_json::from_slice(&to_chat.body).unwrap();
    assert!(
        !chat_v.to_string().contains(ir::INTERRUPTED_TOOL_NOTE),
        "chat pairing must not fabricate interrupted note: {chat_v:#?}"
    );
    let tool_ids: Vec<&str> = chat_v["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["tool_call_id"].as_str().unwrap())
        .collect();
    assert_eq!(tool_ids, vec!["c1", "c2"]);
}

#[test]
fn round5_defect2_responses_custom_and_namespaced_tools_roundtrip_strict_and_sse() {
    let codex_req = serde_json::to_vec(&json!({
        "model": "gpt-5.2-codex",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "edit foo.rs"}]}
        ],
        "tools": [
            {
                "type": "custom",
                "name": "apply_patch",
                "description": "Patch files",
                "format": {"type": "grammar", "syntax": "lark", "definition": "start: PATCH"}
            },
            {
                "type": "namespace",
                "name": "fs",
                "tools": [
                    {
                        "type": "function",
                        "name": "read_file",
                        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
                    }
                ]
            }
        ]
    }))
    .unwrap();

    // Request translation in strict mode must preserve custom tool & namespaced tool
    let req_out = translate_request_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5.2-codex",
            "target_model": "claude-sonnet-4-6",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &codex_req,
    )
    .expect("strict mode must accept Responses custom and namespace tools");
    let anth_req: Value = serde_json::from_slice(&req_out.body).unwrap();
    assert_eq!(anth_req["tools"][0]["name"], "apply_patch");
    assert_eq!(
        anth_req["tools"][0]["input_schema"]["properties"]["input"]["type"],
        "string"
    );
    assert!(
        anth_req["tools"][0]["description"]
            .as_str()
            .unwrap()
            .contains("start: PATCH")
    );
    assert_eq!(anth_req["tools"][1]["name"], "fs__read_file");

    // Non-stream response from Anthropic calling both `apply_patch` and `fs__read_file` -> restores Responses shapes
    let anth_resp = serde_json::to_vec(&json!({
        "id": "msg_ct1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-6",
        "content": [
            {
                "type": "tool_use",
                "id": "call_patch",
                "name": "apply_patch",
                "input": {"input": "*** Begin Patch\n*** End Patch"}
            },
            {
                "type": "tool_use",
                "id": "call_read",
                "name": "fs__read_file",
                "input": {"path": "foo.rs"}
            }
        ],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 10, "output_tokens": 20}
    }))
    .unwrap();
    let resp_ctx = json!({
        "from_protocol": "anthropic",
        "to_protocol": "openai_responses",
        "inbound_model": "gpt-5.2-codex",
        "request_meta": req_out.meta,
    });
    let (non_stream_bytes, _) =
        translate_response_non_stream_pure(&resp_ctx, 200, &anth_resp).unwrap();
    let non_stream_v: Value = serde_json::from_slice(&non_stream_bytes).unwrap();
    assert_eq!(non_stream_v["output"][0]["type"], "custom_tool_call");
    assert_eq!(non_stream_v["output"][0]["name"], "apply_patch");
    assert_eq!(
        non_stream_v["output"][0]["input"],
        "*** Begin Patch\n*** End Patch"
    );
    assert_eq!(non_stream_v["output"][1]["type"], "function_call");
    assert_eq!(non_stream_v["output"][1]["namespace"], "fs");
    assert_eq!(non_stream_v["output"][1]["name"], "read_file");

    // Streaming SSE response from Anthropic -> emits custom_tool_call_input.delta/.done and namespaced function_call
    let anth_sse = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_s1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call_p1\",\"name\":\"apply_patch\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"input\\\":\\\"*** Begin\\\"} \"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call_r1\",\"name\":\"fs__read_file\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":12}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
    );
    let sse_chunks = translate_response_stream_pure(&resp_ctx, &[anth_sse.as_bytes()]).unwrap();
    let sse_raw: Vec<u8> = sse_chunks.into_iter().flatten().collect();
    let events = collect_sse_json_events(&sse_raw);
    assert!(events.iter().any(|(_, v)| {
        v["type"] == "response.custom_tool_call_input.done" && v["input"] == "*** Begin"
    }));
    assert!(events.iter().any(|(_, v)| {
        v["type"] == "response.output_item.done"
            && v["item"]["type"] == "function_call"
            && v["item"]["namespace"] == "fs"
            && v["item"]["name"] == "read_file"
    }));
}

#[test]
fn round5_defect3_4_5_10_anthropic_effort_map_schema_max_tokens_and_responses_formats() {
    // Defect #3: Anthropic output_config.effort WITHOUT thinking must NOT enable reasoning
    let anth_no_think = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 128,
        "temperature": 0.0,
        "output_config": {"effort": "high"},
        "messages": [{"role": "user", "content": "classify title"}]
    }))
    .unwrap();
    let to_52 = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-6",
            "target_model": "gpt-5.2",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &anth_no_think,
    )
    .unwrap();
    let v52: Value = serde_json::from_slice(&to_52.body).unwrap();
    assert!(
        v52.get("reasoning_effort").is_none(),
        "must not turn on reasoning when thinking field was omitted: {v52}"
    );
    assert_eq!(v52["temperature"], json!(0.0));

    // Defect #4: Gemini responseMimeType json_object + responseSchema optional props -> OpenAI Responses
    let gem_json_obj = serde_json::to_vec(&json!({
        "systemInstruction": {"parts": [{"text": "Be concise."}]},
        "contents": [{"role": "user", "parts": [{"text": "List three primary colors."}]}],
        "generationConfig": {"responseMimeType": "application/json"}
    }))
    .unwrap();
    let to_resp_obj = translate_request_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_responses",
            "inbound_model": "gemini-2.5-pro",
            "target_model": "gpt-5.2",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &gem_json_obj,
    )
    .unwrap();
    let ro: Value = serde_json::from_slice(&to_resp_obj.body).unwrap();
    assert_eq!(ro["store"], json!(false));
    assert_eq!(ro["instructions"], "Be concise.");
    assert!(
        ro["input"]
            .to_string()
            .to_ascii_lowercase()
            .contains("json"),
        "Responses input must contain 'json' for json_object format: {ro:#?}"
    );

    let gem_json_schema = serde_json::to_vec(&json!({
        "contents": [{"role": "user", "parts": [{"text": "Extract"}]}],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseSchema": {
                "type": "OBJECT",
                "properties": {
                    "required_field": {"type": "STRING"},
                    "optional_field": {"type": "INTEGER"}
                },
                "required": ["required_field"]
            }
        }
    }))
    .unwrap();
    let to_resp_schema = translate_request_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_responses",
            "inbound_model": "gemini-2.5-pro",
            "target_model": "gpt-5.2",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &gem_json_schema,
    )
    .unwrap();
    let rs: Value = serde_json::from_slice(&to_resp_schema.body).unwrap();
    assert_eq!(rs["text"]["format"]["strict"], json!(false));

    // Defect #5: Map/dictionary schema (additionalProperties: {type: string}) to Anthropic
    let map_schema_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "translate labels"}],
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "translations",
                "schema": {
                    "type": "object",
                    "additionalProperties": {"type": "string"}
                }
            }
        }
    }))
    .unwrap();
    let strict_map = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-6",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &map_schema_req,
    );
    assert!(
        strict_map.is_err(),
        "strict mode must reject non-native map schema"
    );
    let best_map = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-6",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &map_schema_req,
    )
    .unwrap();
    let best_map_v: Value = serde_json::from_slice(&best_map.body).unwrap();
    assert!(best_map_v.get("output_config").is_none());
    assert!(
        best_map_v["system"]
            .as_str()
            .unwrap()
            .contains("\"additionalProperties\":{\"type\":\"string\"}")
    );

    // Defect #10: Explicit small max_tokens preserved on budget-thinking Claude + Opus 4.7 / Sonnet 5 omit sampling + {ver}-{family} naming
    let small_cap_req = serde_json::to_vec(&json!({
        "model": "gpt-5",
        "max_tokens": 16,
        "temperature": 0.2,
        "reasoning_effort": "high",
        "messages": [{"role": "user", "content": "probe"}]
    }))
    .unwrap();
    let to_45_small = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &small_cap_req,
    )
    .unwrap();
    let v45_small: Value = serde_json::from_slice(&to_45_small.body).unwrap();
    assert_eq!(v45_small["max_tokens"], json!(16));
    assert!(v45_small.get("thinking").is_none());

    let to_ver_first = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5",
            "target_model": "anthropic/claude-4.6-sonnet",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &small_cap_req,
    )
    .unwrap();
    let v_ver_first: Value = serde_json::from_slice(&to_ver_first.body).unwrap();
    assert_eq!(v_ver_first["thinking"]["type"], "adaptive");

    let no_think_temp = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "temperature": 0.0,
        "messages": [{"role": "user", "content": "classify"}]
    }))
    .unwrap();
    for m in ["claude-opus-4-7", "claude-4.7-opus", "claude-sonnet-5"] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "anthropic",
                "inbound_model": "gpt-4o",
                "target_model": m,
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &no_think_temp,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert!(
            v.get("temperature").is_none(),
            "model {m} refuses deprecated sampling params: {v}"
        );
    }
}

#[test]
fn round5_defect6_stream_wire_plan_sse_gather_whole_to_sse_and_sse_errors() {
    use zenpie_plugins_kit::header;

    // 1. plan_response_wire strictly honors ctx.stream for client output shape
    assert_eq!(
        crate::plan_response_wire(
            &json!({"stream": false}),
            &json!([header("content-type", "text/event-stream")]),
            200
        ),
        crate::ResponseWirePlan::ClientJson
    );
    assert_eq!(
        crate::plan_response_wire(
            &json!({"stream": true}),
            &json!([header("content-type", "application/json")]),
            200
        ),
        crate::ResponseWirePlan::WholeJsonToClientSse
    );
    assert_eq!(
        crate::plan_response_wire(
            &json!({"stream": true}),
            &json!([header("content-type", "text/event-stream")]),
            200
        ),
        crate::ResponseWirePlan::StreamPipeSse
    );

    // 2. Client stream=false + upstream SSE -> gathered cleanly into single Anthropic JSON object
    let upstream_sse = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_g1\",\"model\":\"gpt-5.2\"}}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"Gathered \"}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"JSON!\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":8,\"output_tokens\":3}}}\n\n"
    );
    let (gathered_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "anthropic",
            "inbound_model": "claude-sonnet-4-6",
            "stream": false
        }),
        200,
        upstream_sse.as_bytes(),
    )
    .unwrap();
    let gathered_v: Value = serde_json::from_slice(&gathered_bytes).unwrap();
    assert_eq!(gathered_v["type"], "message");
    assert_eq!(gathered_v["content"][0]["text"], "Gathered JSON!");
    assert_eq!(gathered_v["usage"]["output_tokens"], 3);

    // 3. Client stream=true + upstream whole JSON -> expanded cleanly into valid SSE stream
    let whole_json = serde_json::to_vec(&json!({
        "id": "msg_w1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-6",
        "content": [
            {"type": "thinking", "thinking": "brief plan", "signature": "sig_1"},
            {"type": "text", "text": "Streamed whole!"}
        ],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 6, "output_tokens": 4}
    }))
    .unwrap();
    let (sse_bytes, _) = crate::translate_non_stream_to_sse_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-4o",
            "stream": true
        }),
        &whole_json,
    )
    .unwrap();
    let sse_str = String::from_utf8(sse_bytes).unwrap();
    assert!(sse_str.contains("Streamed whole!"));
    assert!(sse_str.contains("data: [DONE]"));

    // 4. Non-2xx SSE-framed error payload unwraps SSE `data:` instead of leaking raw framing
    let sse_err_body = b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"rate limit reached\"}}\n\n";
    let (err_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat"
        }),
        429,
        sse_err_body,
    )
    .unwrap();
    let err_v: Value = serde_json::from_slice(&err_bytes).unwrap();
    assert_eq!(err_v["error"]["code"], "rate_limit_error");
    assert_eq!(err_v["error"]["message"], "rate limit reached");
}

#[test]
fn round5_defect7_8_non_openai_tiers_gemini_text_sig_and_strict_multiturn() {
    // Defect #7: Non-OpenAI compatible models omit disabled reasoning ("none") and clamp xhigh -> high
    let disabled_req = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 256,
        "thinking": {"type": "disabled"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let max_req = serde_json::to_vec(&json!({
        "model": "claude-opus-4-6",
        "max_tokens": 1024,
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": "max"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    for proto in ["openai_chat", "openai_responses"] {
        for model in ["deepseek-chat", "mistral-large-latest", "grok-3"] {
            let dis_out = translate_request_pure(
                &json!({
                    "from_protocol": "anthropic",
                    "to_protocol": proto,
                    "inbound_model": "claude-sonnet-4-5",
                    "target_model": model,
                    "lossy_mode": "strict"
                }),
                &json!([]),
                &disabled_req,
            )
            .unwrap();
            let dv: Value = serde_json::from_slice(&dis_out.body).unwrap();
            assert!(
                dv.get("reasoning_effort").is_none() && dv.get("reasoning").is_none(),
                "{proto} {model} must not receive effort='none': {dv}"
            );

            let max_out = translate_request_pure(
                &json!({
                    "from_protocol": "anthropic",
                    "to_protocol": proto,
                    "inbound_model": "claude-opus-4-6",
                    "target_model": model,
                    "lossy_mode": "strict"
                }),
                &json!([]),
                &max_req,
            )
            .unwrap();
            let mv: Value = serde_json::from_slice(&max_out.body).unwrap();
            let eff = mv
                .get("reasoning_effort")
                .or_else(|| mv.pointer("/reasoning/effort"))
                .and_then(Value::as_str);
            assert_eq!(eff, Some("high"), "{proto} {model} must clamp max -> high");
        }
    }

    // Unsigned tool history to gemini-3-pro on openai_chat injects skip_thought_signature_validator on first call,
    // while mistral-large-latest never receives extra_content.google
    let unsigned_tool_req = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 256,
        "messages": [
            {"role": "user", "content": "check"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "a", "input": {}},
                {"type": "tool_use", "id": "t2", "name": "b", "input": {}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "1"},
                {"type": "tool_result", "tool_use_id": "t2", "content": "2"}
            ]}
        ]
    }))
    .unwrap();
    let to_gem_chat = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "gemini-3-pro",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &unsigned_tool_req,
    )
    .unwrap();
    let gchat: Value = serde_json::from_slice(&to_gem_chat.body).unwrap();
    assert_eq!(
        gchat["messages"][1]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
        ir::GEMINI_SKIP_THOUGHT_SIGNATURE
    );
    assert!(
        gchat["messages"][1]["tool_calls"][1]
            .get("extra_content")
            .is_none()
    );

    // Defect #8: Gemini 3 plain text with thoughtSignature works in strict multi-turn AND round-trips signature on Gemini
    let gem3_turn2 = serde_json::to_vec(&json!({
        "contents": [
            {"role": "user", "parts": [{"text": "Hello"}]},
            {"role": "model", "parts": [{"text": "Hi there!", "thoughtSignature": "gem3_plain_sig"}]},
            {"role": "user", "parts": [{"text": "How are you?"}]}
        ]
    }))
    .unwrap();
    for target in ["openai_chat", "openai_responses", "anthropic"] {
        translate_request_pure(
            &json!({
                "from_protocol": "gemini",
                "to_protocol": target,
                "inbound_model": "gemini-3-pro",
                "target_model": if target == "anthropic" { "claude-sonnet-4-6" } else { "gpt-5.2" },
                "lossy_mode": "strict"
            }),
            &json!([]),
            &gem3_turn2,
        )
        .unwrap_or_else(|e| panic!("strict multi-turn gemini-> {target} failed: {e:?}"));
    }
    let mut w = WarningSink::new(LossyMode::Strict);
    let gem_val: Value = serde_json::from_slice(&gem3_turn2).unwrap();
    let ir_gem = codecs::decode_request(
        ProtocolKind::Gemini,
        &gem_val,
        "gemini-3-pro",
        false,
        &mut w,
    )
    .unwrap();
    let reencoded_gem = codecs::encode_request(ProtocolKind::Gemini, &ir_gem, &mut w).unwrap();
    assert_eq!(
        reencoded_gem["contents"][1]["parts"][0]["text"],
        "Hi there!"
    );
    assert_eq!(
        reencoded_gem["contents"][1]["parts"][0]["thoughtSignature"],
        "gem3_plain_sig"
    );

    // Foreign Responses reasoning item carrying non-empty `content` (`reasoning_text`) + `encrypted_content`
    // must NOT be replayed raw to OpenAI `/v1/responses`
    let relay_reasoning_req = json!({
        "model": "gpt-5.2",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
            {
                "id": "rs_relay",
                "type": "reasoning",
                "summary": [],
                "content": [{"type": "reasoning_text", "text": "raw foreign thought"}],
                "encrypted_content": "foreign_seal"
            },
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hello"}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "next"}]}
        ]
    });
    let mut rw = WarningSink::new(LossyMode::Strict);
    let ir_rr = codecs::decode_request(
        ProtocolKind::OpenAiResponses,
        &relay_reasoning_req,
        "gpt-5.2",
        false,
        &mut rw,
    )
    .unwrap();
    let out_rr = codecs::encode_request(ProtocolKind::OpenAiResponses, &ir_rr, &mut rw).unwrap();
    assert!(
        !out_rr["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it["type"] == "reasoning"),
        "foreign reasoning with non-empty content must not be replayed to OpenAI Responses: {out_rr:#?}"
    );
}

#[test]
fn round5_defect9_11_12_files_gemini_images_think_markdown_and_ref_cycles() {
    // Defect #9: PDF & WAV encode natively to OpenAI Chat; foreign file_id rejected on Gemini in strict mode;
    // Gemini generated inlineData image preserved in response
    let anth_pdf = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 256,
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "Summarize PDF"},
                {
                    "type": "document",
                    "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}
                }
            ]
        }]
    }))
    .unwrap();
    let chat_pdf_out = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-5",
            "target_model": "gpt-4o",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &anth_pdf,
    )
    .unwrap();
    let chat_pdf: Value = serde_json::from_slice(&chat_pdf_out.body).unwrap();
    assert_eq!(chat_pdf["messages"][0]["content"][1]["type"], "file");
    assert_eq!(
        chat_pdf["messages"][0]["content"][1]["file"]["file_data"],
        "data:application/pdf;base64,JVBERi0="
    );

    let gem_wav = serde_json::to_vec(&json!({
        "contents": [{
            "role": "user",
            "parts": [
                {"text": "Transcribe"},
                {"inlineData": {"mimeType": "audio/wav", "data": "UklGRg=="}}
            ]
        }]
    }))
    .unwrap();
    let chat_wav_out = translate_request_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_chat",
            "inbound_model": "gemini-2.5-pro",
            "target_model": "gpt-4o-audio-preview",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &gem_wav,
    )
    .unwrap();
    let chat_wav: Value = serde_json::from_slice(&chat_wav_out.body).unwrap();
    assert_eq!(chat_wav["messages"][0]["content"][1]["type"], "input_audio");
    assert_eq!(
        chat_wav["messages"][0]["content"][1]["input_audio"]["format"],
        "wav"
    );

    let chat_file_id = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{
            "role": "user",
            "content": [{"type": "file", "file": {"file_id": "file-openai123"}}]
        }]
    }))
    .unwrap();
    assert!(
        translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "gemini",
                "inbound_model": "gpt-4o",
                "target_model": "gemini-2.5-pro",
                "lossy_mode": "strict"
            }),
            &json!([]),
            &chat_file_id,
        )
        .is_err()
    );

    let gem_img_resp = serde_json::to_vec(&json!({
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": [{"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo="}}]
            },
            "finishReason": "STOP"
        }]
    }))
    .unwrap();
    let (chat_img_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-4o"
        }),
        200,
        &gem_img_resp,
    )
    .unwrap();
    let chat_img: Value = serde_json::from_slice(&chat_img_bytes).unwrap();
    assert!(
        chat_img["choices"][0]["message"]["content"]
            .as_str()
            .unwrap()
            .contains("data:image/png;base64,iVBORw0KGgo=")
    );

    // Defect #11: Out-of-order choices index + Markdown code-span/fenced `</think>` in OpenAI Chat stream
    let tricky_sse = concat!(
        "data: {\"id\":\"c_idx\",\"choices\":[{\"index\":\"1\",\"delta\":{\"content\":\"WRONG\"}}]}\n\n",
        "data: {\"id\":\"c_idx\",\"choices\":[{\"index\":1,\"delta\":{\"content\":\"WRONG2\"}},{\"index\":0,\"delta\":{\"content\":\"<think>Check `</thi\"}}]}\n\n",
        "data: {\"id\":\"c_idx\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"nk>` and\\n```xml\\n</think>\\n```\\nDone</think>Visible answer\"}}]}\n\n",
        "data: {\"id\":\"c_idx\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let evs = decode_stream_events(ProtocolKind::OpenAiChat, tricky_sse.as_bytes());
    let mut thought_out = String::new();
    let mut visible_out = String::new();
    for e in evs {
        match e {
            CanonicalStreamEvent::ThinkingDelta(t) => thought_out.push_str(&t),
            CanonicalStreamEvent::TextDelta(t) => visible_out.push_str(&t),
            _ => {}
        }
    }
    assert!(thought_out.contains("`</think>`"));
    assert!(thought_out.contains("```xml\n</think>\n```"));
    assert_eq!(visible_out, "Visible answer");

    // Defect #12: Uppercase parameterized Data URL + Gemini required recursive $ref loop breaking
    let upper_data_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": "DATA:image/jpeg;charset=utf-8;BASE64,/9j/4AAQ"}}
            ]
        }],
        "tools": [{
            "type": "function",
            "function": {
                "name": "strict_cycle",
                "parameters": {
                    "type": "object",
                    "$defs": {
                        "LoopNode": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string"},
                                "child": {"$ref": "#/$defs/LoopNode"},
                                "list": {"type": "array", "minItems": 1, "items": {"$ref": "#/$defs/LoopArray"}}
                            },
                            "required": ["name", "child"]
                        },
                        "LoopArray": {
                            "type": "array",
                            "minItems": 1,
                            "items": {"$ref": "#/$defs/LoopArray"}
                        }
                    },
                    "properties": {
                        "entry": {"$ref": "#/$defs/LoopNode"}
                    },
                    "required": ["entry"]
                }
            }
        }]
    }))
    .unwrap();
    let gem_cycle_out = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-3-pro",
            "lossy_mode": "strict"
        }),
        &json!([]),
        &upper_data_req,
    )
    .expect("uppercase Data URL must parse losslessly in strict mode");
    let gem_cv: Value = serde_json::from_slice(&gem_cycle_out.body).unwrap();
    assert_eq!(
        gem_cv["contents"][0]["parts"][0]["inlineData"]["data"],
        "/9j/4AAQ"
    );
    let entry_schema =
        &gem_cv["tools"][0]["functionDeclarations"][0]["parameters"]["properties"]["entry"];
    // Required self-loop `child` was removed from LoopNode.required and marked nullable
    assert_eq!(entry_schema["required"], json!(["name"]));
    assert_eq!(entry_schema["properties"]["child"]["nullable"], json!(true));
    // Recursive array items always carry an explicit valid type and drop minItems on broken loop
    let loop_list = &entry_schema["properties"]["list"];
    assert!(loop_list["items"]["items"].get("type").is_some());
    assert!(loop_list["items"].get("minItems").is_none());
}

#[test]
fn effort_levels_preserved_for_xhigh_max_and_off_across_codecs() {
    let xhigh_chat_req = serde_json::to_vec(&json!({
        "model": "claude-opus-4-7",
        "reasoning_effort": "xhigh",
        "messages": [{"role": "user", "content": "reason deeply"}]
    }))
    .unwrap();

    // 1. Gemini 4 Neon/Hydrogen preserve xhigh natively and in OpenAI-compat extra_body; Gemini 4 Argon clamps to high.
    for (target, expected) in [
        ("google/gemini-4-neon", "xhigh"),
        ("google/gemini-4-hydrogen", "xhigh"),
        ("google/gemini-4-argon", "high"),
        ("google/gemini-3-pro", "high"),
    ] {
        let out_gem = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "gemini",
                "inbound_model": "claude-opus-4-7",
                "target_model": target,
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &xhigh_chat_req,
        )
        .unwrap();
        let v_gem: Value = serde_json::from_slice(&out_gem.body).unwrap();
        assert_eq!(
            v_gem["generationConfig"]["thinkingConfig"]["thinkingLevel"], expected,
            "native gemini effort mismatch for {target}"
        );

        let out_chat = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "openai_chat",
                "inbound_model": "claude-opus-4-7",
                "target_model": target,
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &xhigh_chat_req,
        )
        .unwrap();
        let v_chat: Value = serde_json::from_slice(&out_chat.body).unwrap();
        assert_eq!(
            v_chat["extra_body"]["google"]["thinking_config"]["thinking_level"], expected,
            "openai-chat gemini effort mismatch for {target}"
        );
    }

    // 2. Models supporting max/xhigh preserve them instead of collapsing to high on Chat & Responses.
    let max_chat_req = serde_json::to_vec(&json!({
        "model": "claude-opus-4-7",
        "reasoning_effort": "max",
        "messages": [{"role": "user", "content": "max effort"}]
    }))
    .unwrap();
    for target in [
        "openai/gpt-6-sol",
        "openai/gpt-5.6-sol",
        "deepseek/deepseek-v4-pro",
        "z-ai/glm-5.3",
        "moonshotai/kimi-k3",
        "minimax/minimax-m3.1-flash",
    ] {
        let out_chat = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "openai_chat",
                "inbound_model": "claude-opus-4-7",
                "target_model": target,
                "lossy_mode": "best_effort"
            }),
            &json!([]),
            &max_chat_req,
        )
        .unwrap();
        let v_chat: Value = serde_json::from_slice(&out_chat.body).unwrap();
        assert_eq!(
            v_chat["reasoning_effort"], "max",
            "chat max effort should be preserved for {target}"
        );
    }
    let out_resp_max = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-opus-4-7",
            "target_model": "openai/gpt-6-sol",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &max_chat_req,
    )
    .unwrap();
    let v_resp_max: Value = serde_json::from_slice(&out_resp_max.body).unwrap();
    assert_eq!(v_resp_max["reasoning"]["effort"], "max");

    let out_grok = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-opus-4-7",
            "target_model": "x-ai/grok-4.6",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &xhigh_chat_req,
    )
    .unwrap();
    let v_grok: Value = serde_json::from_slice(&out_grok.body).unwrap();
    assert_eq!(v_grok["reasoning_effort"], "xhigh");

    // Qwen 3.8 preserves xhigh on Responses and uses distinct 28_000 thinking_budget on streaming Chat.
    let out_qwen_resp = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-opus-4-7",
            "target_model": "qwen/qwen3.8-max",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &xhigh_chat_req,
    )
    .unwrap();
    let v_qwen_resp: Value = serde_json::from_slice(&out_qwen_resp.body).unwrap();
    assert_eq!(v_qwen_resp["reasoning"]["effort"], "xhigh");

    let xhigh_stream_chat_req = serde_json::to_vec(&json!({
        "model": "claude-opus-4-7",
        "stream": true,
        "reasoning_effort": "xhigh",
        "messages": [{"role": "user", "content": "reason deeply"}]
    }))
    .unwrap();
    let out_qwen_chat = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-opus-4-7",
            "target_model": "qwen/qwen3.8-max",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &xhigh_stream_chat_req,
    )
    .unwrap();
    let v_qwen_chat: Value = serde_json::from_slice(&out_qwen_chat.body).unwrap();
    assert_eq!(v_qwen_chat["enable_thinking"], true);
    assert_eq!(v_qwen_chat["thinking_budget"], 28_000);

    // 3. "off" decodes as thinking disabled in both Chat and Responses.
    let mut w = WarningSink::new(LossyMode::BestEffort);
    let chat_off = codecs::decode_request(
        ProtocolKind::OpenAiChat,
        &json!({
            "model": "gpt-5.4",
            "reasoning_effort": "off",
            "messages": [{"role": "user", "content": "hi"}]
        }),
        "gpt-5.4",
        false,
        &mut w,
    )
    .unwrap();
    assert!(!chat_off.thinking.as_ref().unwrap().enabled);

    let resp_off = codecs::decode_request(
        ProtocolKind::OpenAiResponses,
        &json!({
            "model": "gpt-5.4",
            "reasoning": {"effort": "off"},
            "input": "hi"
        }),
        "gpt-5.4",
        false,
        &mut w,
    )
    .unwrap();
    assert!(!resp_off.thinking.as_ref().unwrap().enabled);

    // 4. Anthropic /v1/messages: GLM 5.3 uses thinking enabled + output_config.effort; MiniMax M3.1 uses adaptive + output_config.effort.
    let out_glm = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "claude-opus-4-7",
            "target_model": "z-ai/glm-5.3",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &max_chat_req,
    )
    .unwrap();
    let v_glm: Value = serde_json::from_slice(&out_glm.body).unwrap();
    assert_eq!(v_glm["thinking"]["type"], "enabled");
    assert_eq!(v_glm["output_config"]["effort"], "max");

    let out_mm = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "claude-opus-4-7",
            "target_model": "minimax/minimax-m3.1-flash",
            "lossy_mode": "best_effort"
        }),
        &json!([]),
        &xhigh_chat_req,
    )
    .unwrap();
    let v_mm: Value = serde_json::from_slice(&out_mm.body).unwrap();
    assert_eq!(v_mm["thinking"]["type"], "adaptive");
    assert_eq!(v_mm["thinking"]["display"], "summarized");
    assert_eq!(v_mm["output_config"]["effort"], "xhigh");
}
