use super::{collect_sse_json_events, decode_stream_events};
use crate::codecs::StreamEncoder;
use crate::ir::{
    self, CanonicalStreamEvent, CanonicalUsage, FinishReason, ProtocolKind, RequestMeta,
};
use crate::{
    translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
};
use serde_json::{Value, json};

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
