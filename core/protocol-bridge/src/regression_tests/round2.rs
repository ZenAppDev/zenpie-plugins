use super::{collect_sse_json_events, decode_stream_events};
use crate::codecs;
use crate::ir::{CanonicalStreamEvent, FinishReason, LossyMode, ProtocolKind, WarningSink};
use crate::{
    translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
};
use serde_json::{Value, json};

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

    // 2. Gemini response with thoughtSignature -> Anthropic response wraps it in zp_sig:gemini:<b64>
    // (never exposing raw Gemini sig as native Anthropic sig, and stripped before any real Anthropic upstream)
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
    let wrapped_sig = anth_resp["content"][0]["signature"].as_str().unwrap();
    assert!(wrapped_sig.starts_with("zp_sig:gemini:"));
    assert_eq!(
        crate::ir::unwrap_foreign_signature(wrapped_sig),
        Some((ProtocolKind::Gemini, "gemini_resp_sig".into()))
    );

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
