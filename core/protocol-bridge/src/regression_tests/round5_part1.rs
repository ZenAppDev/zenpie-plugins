use super::collect_sse_json_events;
use crate::ir;
use crate::{
    translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
};
use serde_json::{Value, json};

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
