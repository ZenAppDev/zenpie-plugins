use super::{collect_sse_json_events, decode_stream_events};
use crate::codecs::StreamEncoder;
use crate::ir::{self, CanonicalStreamEvent, FinishReason, ProtocolKind, RequestMeta};
use crate::translate_request_pure;
use serde_json::{Value, json};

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
