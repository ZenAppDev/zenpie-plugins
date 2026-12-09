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
    // 1. Claude 4.6 adaptive thinking + xhigh->max + temp/top_p omitted + json_schema -> output_config.format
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
    assert_eq!(v46["output_config"]["effort"], "max");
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

    // 5. Anthropic server tool (web_search_20250305) is NOT turned into an empty function tool
    let srv_tool_req = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 100,
        "messages": [{"role": "user", "content": "search news"}],
        "tools": [
            {"type": "web_search_20250305", "name": "web_search"},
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
    assert!(
        ws.into_vec()
            .iter()
            .any(|w| w == "dropped:hosted_tool:web_search_20250305")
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
