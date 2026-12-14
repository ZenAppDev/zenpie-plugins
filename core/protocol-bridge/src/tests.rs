use super::*;
use crate::codecs::{SseParser, StreamDecoder, StreamEncoder};

fn sample_request(proto: ProtocolKind, stream: bool) -> Value {
    match proto {
        ProtocolKind::OpenAiChat => json!({
            "model": "alias-model",
            "stream": stream,
            "max_tokens": 512,
            "temperature": 0.3,
            "messages": [
                {"role": "system", "content": "Be concise."},
                {"role": "user", "content": "Weather in Tokyo?"},
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "get_weather", "arguments": "{\"city\":\"Tokyo\"}"}
                    }]
                },
                {"role": "tool", "tool_call_id": "call_1", "name": "get_weather", "content": "22C sunny"}
            ],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Get city weather",
                    "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
                }
            }]
        }),
        ProtocolKind::OpenAiResponses => json!({
            "model": "alias-model",
            "stream": stream,
            "max_output_tokens": 512,
            "temperature": 0.3,
            "instructions": "Be concise.",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Weather in Tokyo?"}]},
                {"type": "function_call", "call_id": "call_1", "name": "get_weather", "arguments": "{\"city\":\"Tokyo\"}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "22C sunny"}
            ],
            "tools": [{
                "type": "function",
                "name": "get_weather",
                "description": "Get city weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }]
        }),
        ProtocolKind::Anthropic => json!({
            "model": "alias-model",
            "stream": stream,
            "max_tokens": 512,
            "temperature": 0.3,
            "system": "Be concise.",
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "Weather in Tokyo?"}]},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "call_1", "name": "get_weather", "input": {"city": "Tokyo"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "22C sunny"}]}
            ],
            "tools": [{
                "name": "get_weather",
                "description": "Get city weather",
                "input_schema": {"type": "object", "properties": {"city": {"type": "string"}}}
            }]
        }),
        ProtocolKind::Gemini => json!({
            "systemInstruction": {"parts": [{"text": "Be concise."}]},
            "generationConfig": {"maxOutputTokens": 512, "temperature": 0.3},
            "contents": [
                {"role": "user", "parts": [{"text": "Weather in Tokyo?"}]},
                {"role": "model", "parts": [{"functionCall": {"id": "call_1", "name": "get_weather", "args": {"city": "Tokyo"}}}]},
                {"role": "user", "parts": [{"functionResponse": {"id": "call_1", "name": "get_weather", "response": {"result": "22C sunny"}}}]}
            ],
            "tools": [{"functionDeclarations": [{
                "name": "get_weather",
                "description": "Get city weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }]}]
        }),
    }
}

fn sample_non_stream_response(proto: ProtocolKind) -> Value {
    match proto {
        ProtocolKind::OpenAiChat => json!({
            "id": "chatcmpl_1",
            "object": "chat.completion",
            "model": "upstream-m",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "reasoning_content": "checking weather",
                    "content": "It is 22C and sunny in Tokyo.",
                    "tool_calls": [{
                        "id": "call_2",
                        "type": "function",
                        "function": {"name": "get_weather", "arguments": "{\"city\":\"Osaka\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20}
        }),
        ProtocolKind::OpenAiResponses => json!({
            "id": "resp_1",
            "object": "response",
            "status": "completed",
            "model": "upstream-m",
            "output": [
                {"id": "rs_0", "type": "reasoning", "summary": [{"type": "summary_text", "text": "checking weather"}]},
                {"id": "msg_0", "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "It is 22C and sunny in Tokyo."}]},
                {"id": "fc_0", "type": "function_call", "call_id": "call_2", "name": "get_weather", "arguments": "{\"city\":\"Osaka\"}"}
            ],
            "usage": {"input_tokens": 12, "output_tokens": 8, "total_tokens": 20}
        }),
        ProtocolKind::Anthropic => json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "upstream-m",
            "content": [
                {"type": "thinking", "thinking": "checking weather", "signature": "sig_xyz"},
                {"type": "text", "text": "It is 22C and sunny in Tokyo."},
                {"type": "tool_use", "id": "call_2", "name": "get_weather", "input": {"city": "Osaka"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 12, "output_tokens": 8}
        }),
        ProtocolKind::Gemini => json!({
            "candidates": [{
                "index": 0,
                "content": {
                    "role": "model",
                    "parts": [
                        {"text": "checking weather", "thought": true},
                        {"text": "It is 22C and sunny in Tokyo."},
                        {"functionCall": {"id": "call_2", "name": "get_weather", "args": {"city": "Osaka"}}}
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 12, "candidatesTokenCount": 8, "totalTokenCount": 20},
            "modelVersion": "upstream-m"
        }),
    }
}

fn sample_stream_bytes(proto: ProtocolKind) -> Vec<u8> {
    let mut buf = Vec::new();
    let meta = RequestMeta {
        inbound_model: "upstream-m".into(),
        target_model: "upstream-m".into(),
        stream: true,
        response_id: "id_stream".into(),
        ..Default::default()
    };
    let mut enc = StreamEncoder::new(proto, meta);
    let events = vec![
        ir::CanonicalStreamEvent::Start {
            id: Some("id_stream".into()),
            model: Some("upstream-m".into()),
        },
        ir::CanonicalStreamEvent::ThinkingDelta("plan ".into()),
        ir::CanonicalStreamEvent::TextDelta("Hello ".into()),
        ir::CanonicalStreamEvent::TextDelta("world!".into()),
        ir::CanonicalStreamEvent::ToolCallStart {
            index: 0,
            id: "call_s1".into(),
            name: "lookup".into(),
            thought_signature: None,
        },
        ir::CanonicalStreamEvent::ToolCallArgsDelta {
            index: 0,
            arguments_delta: "{\"q\":\"zenpie\"}".into(),
        },
        ir::CanonicalStreamEvent::ToolCallEnd { index: 0 },
        ir::CanonicalStreamEvent::Finish {
            reason: ir::FinishReason::ToolCalls,
            usage: Some(ir::CanonicalUsage {
                input_tokens: 15,
                output_tokens: 9,
                total_tokens: Some(24),
                cached_tokens: None,
                cache_write_tokens: None,
                reasoning_tokens: None,
                web_search_requests: None,
            }),
        },
    ];
    for ev in events {
        for f in enc.encode_event(ev) {
            buf.extend_from_slice(&f);
        }
    }
    for f in enc.finish() {
        buf.extend_from_slice(&f);
    }
    buf
}

#[test]
fn capabilities_declares_all_12_cross_protocol_pairs() {
    let caps = capabilities_json();
    assert_eq!(caps["schema_version"], 1);
    assert_eq!(caps["supports_strict"], true);
    let pairs = caps["pairs"].as_array().expect("pairs");
    assert_eq!(pairs.len(), 12);
    for p in pairs {
        assert_ne!(p["from"], p["to"]);
        assert_eq!(p["streaming"], true);
    }
}

#[test]
fn golden_matrix_all_12_pairs_non_streaming_request_and_response() {
    for &from in &ProtocolKind::ALL {
        for &to in &ProtocolKind::ALL {
            if from == to {
                continue;
            }
            let req_body = serde_json::to_vec(&sample_request(from, false)).unwrap();
            let req_ctx = json!({
                "from_protocol": from.as_str(),
                "to_protocol": to.as_str(),
                "inbound_model": "alias-model",
                "target_model": "upstream-m",
                "stream": false,
                "lossy_mode": "best_effort",
                "request_id": "req_1",
            });
            let req_out = translate_request_pure(&req_ctx, &json!([]), &req_body)
                .unwrap_or_else(|e| panic!("req {from:?}->{to:?} failed: {e:?}"));
            let target_req: Value = serde_json::from_slice(&req_out.body).unwrap();
            let mut w = WarningSink::new(LossyMode::BestEffort);
            let roundtrip_req =
                codecs::decode_request(to, &target_req, "upstream-m", false, &mut w).unwrap();
            assert_eq!(
                roundtrip_req.system,
                vec!["Be concise."],
                "{from:?}->{to:?}"
            );
            assert_eq!(roundtrip_req.tools.len(), 1, "{from:?}->{to:?}");
            assert_eq!(
                roundtrip_req.tools[0].name, "get_weather",
                "{from:?}->{to:?}"
            );
            assert!(
                roundtrip_req.messages.iter().any(|m| m
                    .parts
                    .iter()
                    .any(|p| matches!(p, ir::CanonicalPart::ToolCall { name, .. } if name == "get_weather"))),
                "{from:?}->{to:?} lost tool_call"
            );
            assert!(
                roundtrip_req.messages.iter().any(|m| m
                    .parts
                    .iter()
                    .any(|p| matches!(p, ir::CanonicalPart::ToolResult { content, .. } if content.contains("22C")))),
                "{from:?}->{to:?} lost tool_result"
            );

            // 反向响应转换：上游协议 to -> 客户端入站协议 from
            let up_resp = serde_json::to_vec(&sample_non_stream_response(to)).unwrap();
            let resp_ctx = json!({
                "from_protocol": to.as_str(),
                "to_protocol": from.as_str(),
                "inbound_model": "alias-model",
                "stream": false,
                "lossy_mode": "best_effort",
                "request_meta": req_out.meta,
            });
            let (client_bytes, _) = translate_response_non_stream_pure(&resp_ctx, 200, &up_resp)
                .unwrap_or_else(|e| panic!("resp {to:?}->{from:?} failed: {e:?}"));
            let client_json: Value = serde_json::from_slice(&client_bytes).unwrap();
            let mut rw = WarningSink::new(LossyMode::BestEffort);
            let decoded_resp =
                codecs::decode_response(from, &client_json, &RequestMeta::default(), &mut rw)
                    .unwrap();
            assert!(
                decoded_resp.parts.iter().any(|p| matches!(
                    p,
                    ir::CanonicalPart::Text(t) if t.contains("22C and sunny")
                )),
                "resp {to:?}->{from:?} lost text: {client_json}"
            );
            assert!(
                decoded_resp.parts.iter().any(|p| matches!(
                    p,
                    ir::CanonicalPart::Thinking { text, .. } if text.contains("checking weather")
                )),
                "resp {to:?}->{from:?} lost thinking: {client_json}"
            );
            assert!(
                decoded_resp.parts.iter().any(|p| matches!(
                    p,
                    ir::CanonicalPart::ToolCall { name, .. } if name == "get_weather"
                )),
                "resp {to:?}->{from:?} lost tool_call: {client_json}"
            );
            assert_eq!(decoded_resp.usage.input_tokens, 12, "resp {to:?}->{from:?}");
            assert_eq!(decoded_resp.usage.output_tokens, 8, "resp {to:?}->{from:?}");
        }
    }
}

#[test]
fn golden_matrix_all_12_pairs_streaming_sse_with_fragmented_chunks() {
    for &from in &ProtocolKind::ALL {
        for &to in &ProtocolKind::ALL {
            if from == to {
                continue;
            }
            let raw = sample_stream_bytes(from);
            // 刻意切成 17 字节小片，验证跨块 SSE 帧边界处理
            let chunks: Vec<&[u8]> = raw.chunks(17).collect();
            let ctx = json!({
                "from_protocol": from.as_str(),
                "to_protocol": to.as_str(),
                "inbound_model": "alias-model",
                "stream": true,
                "request_meta": {"inbound_model": "alias-model", "response_id": "s_1"},
            });
            let emitted = translate_response_stream_pure(&ctx, &chunks)
                .unwrap_or_else(|e| panic!("stream {from:?}->{to:?} failed: {e:?}"));
            let combined: Vec<u8> = emitted.into_iter().flatten().collect();

            // 用目标协议解码器读回，校验核心流式语义无损
            let mut parser = SseParser::default();
            let mut dec = StreamDecoder::new(to);
            let mut all_ev = Vec::new();
            for f in parser.push(&combined) {
                all_ev.extend(dec.decode_frame(&f));
            }
            for f in parser.finish() {
                all_ev.extend(dec.decode_frame(&f));
            }
            all_ev.extend(dec.finish());

            let mut text = String::new();
            let mut thinking = String::new();
            let mut tool_name = String::new();
            let mut tool_args = String::new();
            let mut saw_finish = false;
            let mut usage = ir::CanonicalUsage::default();
            for ev in all_ev {
                match ev {
                    ir::CanonicalStreamEvent::TextDelta(t) => text.push_str(&t),
                    ir::CanonicalStreamEvent::ThinkingDelta(t) => thinking.push_str(&t),
                    ir::CanonicalStreamEvent::ToolCallStart { name, .. } => {
                        tool_name = name;
                    }
                    ir::CanonicalStreamEvent::ToolCallArgsDelta {
                        arguments_delta, ..
                    } => tool_args.push_str(&arguments_delta),
                    ir::CanonicalStreamEvent::Usage(u) => usage.merge_from(u),
                    ir::CanonicalStreamEvent::Finish { usage: u, .. } => {
                        saw_finish = true;
                        if let Some(u) = u {
                            usage.merge_from(u);
                        }
                    }
                    _ => {}
                }
            }
            assert_eq!(text, "Hello world!", "stream {from:?}->{to:?}");
            assert_eq!(thinking, "plan ", "stream {from:?}->{to:?}");
            assert_eq!(tool_name, "lookup", "stream {from:?}->{to:?}");
            assert!(
                tool_args.contains("zenpie"),
                "stream {from:?}->{to:?} args={tool_args}"
            );
            assert!(saw_finish, "stream {from:?}->{to:?}");
            assert_eq!(usage.input_tokens, 15, "stream {from:?}->{to:?}");
            assert_eq!(usage.output_tokens, 9, "stream {from:?}->{to:?}");
        }
    }
}

#[test]
fn best_effort_records_warnings_while_strict_rejects_with_invalid_input() {
    let req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "logprobs": true,
        "response_format": {"type": "json_object"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();

    let best = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "best_effort",
        }),
        &json!([]),
        &req,
    )
    .expect("best_effort should succeed");
    assert!(best.warnings.iter().any(|w| w == "dropped:logprobs"));
    assert!(best.warnings.iter().any(|w| w == "dropped:response_format"));

    let strict_err = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-5",
            "lossy_mode": "strict",
        }),
        &json!([]),
        &req,
    )
    .expect_err("strict should reject");
    assert_eq!(strict_err.code, "invalid-input");
    assert!(strict_err.message.contains("unsupported_feature"));
}

#[test]
fn upstream_non_2xx_error_maps_to_inbound_protocol_envelope() {
    let anthropic_err = serde_json::to_vec(&json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "message": "bad prompt"}
    }))
    .unwrap();

    // Anthropic -> OpenAI Chat
    let (oa_bytes, _) = translate_response_non_stream_pure(
        &json!({"from_protocol": "anthropic", "to_protocol": "openai_chat"}),
        400,
        &anthropic_err,
    )
    .unwrap();
    let oa: Value = serde_json::from_slice(&oa_bytes).unwrap();
    assert_eq!(oa["error"]["type"], "invalid_request_error");
    assert_eq!(oa["error"]["message"], "bad prompt");

    // Anthropic -> Gemini
    let (gem_bytes, _) = translate_response_non_stream_pure(
        &json!({"from_protocol": "anthropic", "to_protocol": "gemini"}),
        400,
        &anthropic_err,
    )
    .unwrap();
    let gem: Value = serde_json::from_slice(&gem_bytes).unwrap();
    assert_eq!(gem["error"]["code"], 400);
    assert_eq!(gem["error"]["status"], "INVALID_ARGUMENT");
    assert_eq!(gem["error"]["message"], "bad prompt");
}

#[test]
fn multimodal_base64_and_url_image_handling() {
    let b64_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "describe"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}
            ]
        }]
    }))
    .unwrap();
    let to_gem = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "strict",
        }),
        &json!([]),
        &b64_req,
    )
    .expect("base64 image maps losslessly to gemini");
    let gem_val: Value = serde_json::from_slice(&to_gem.body).unwrap();
    assert_eq!(
        gem_val["contents"][0]["parts"][1]["inlineData"]["mimeType"],
        "image/png"
    );
    assert_eq!(
        gem_val["contents"][0]["parts"][1]["inlineData"]["data"],
        "iVBORw0KGgo="
    );

    let url_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
            ]
        }]
    }))
    .unwrap();
    let best = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "best_effort",
        }),
        &json!([]),
        &url_req,
    )
    .expect("best_effort degrades external URL");
    assert!(best.warnings.iter().any(|w| w == "dropped:image_url"));

    let strict_err = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-2.5-pro",
            "lossy_mode": "strict",
        }),
        &json!([]),
        &url_req,
    )
    .expect_err("strict rejects external image URL for gemini");
    assert_eq!(strict_err.code, "invalid-input");
}

#[test]
fn describe_includes_valid_status_view() {
    let ui: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(describe()).expect("zenpie-decl 1.1 envelope");
    let status = ui.status.as_ref().expect("status");
    zenpie_decl::validate_status_view(status).expect("valid status");
    assert_eq!(status.tone, zenpie_decl::StatusTone::Ok);
}

#[test]
fn capabilities_endpoints_and_dispatch_ops_cover_reasoning_and_refusal() {
    let caps = capabilities_json();
    let endpoints = caps["endpoints"].as_array().expect("endpoints array");
    assert_eq!(endpoints.len(), 9);
    assert!(
        caps["quota_exhausted_markers"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
    assert!(
        caps["web_search_markers"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
    let reasoning_markers = caps["reasoning_markers"]
        .as_array()
        .expect("reasoning_markers array");
    assert!(reasoning_markers.iter().any(|v| v == "reasoning"));
    assert!(reasoning_markers.iter().any(|v| v == "thinking"));
    assert!(reasoning_markers.iter().any(|v| v == "reasoning_effort"));
    for ep in endpoints {
        let id = ep["id"].as_str().unwrap();
        let expected_style = if id == "gemini" {
            "google_rpc"
        } else {
            "openai"
        };
        assert_eq!(ep["error_style"], expected_style, "endpoint {id}");
        if ep["is_passthrough"] == false {
            for alias in ep["aliases"].as_array().unwrap() {
                assert!(
                    ir::ProtocolKind::parse(alias.as_str().unwrap()).is_ok(),
                    "declared alias must parse: {alias}"
                );
            }
        }
    }
    let gem = endpoints.iter().find(|e| e["id"] == "gemini").unwrap();
    assert_eq!(gem["supports_native_web_search_with_function_tools"], false);
    assert_eq!(gem["allow_query_api_key"], true);
    assert_eq!(gem["stream_action_suffix"], ":streamGenerateContent");
    assert_eq!(
        gem["path_prefixes"],
        json!([
            "/v1beta/models/",
            "/v1/models/",
            "/v1beta/publishers/",
            "/v1/publishers/"
        ])
    );

    let req = serde_json::to_vec(&json!({
        "model": "gpt-5.2",
        "max_tokens": 8192,
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let translated = dispatch_translate_request_pure(
        &json!({
            "from_protocol": "chat",
            "to_protocol": "claude",
            "inbound_model": "gpt-5.2",
            "upstream_model": "claude-sonnet-4-6",
            "reasoning_effort": "xhigh",
            "model_max_output": 4096,
        }),
        &json!([]),
        &req,
        "",
    )
    .unwrap();
    let out_body: Value = serde_json::from_slice(&translated.body).unwrap();
    assert_eq!(out_body["max_tokens"], 4096);
    assert_eq!(out_body["output_config"]["effort"], "high");
    assert_eq!(translated.meta["applied_reasoning_effort"], "xhigh");

    // Legacy Anthropic with effective_context_cap <= 1024 must clamp BEFORE inject so
    // temperature is preserved and applied_reasoning_effort is not falsely marked.
    let legacy_req = serde_json::to_vec(&json!({
        "model": "gpt-5.2",
        "max_tokens": 8192,
        "temperature": 0.6,
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let clamped_legacy = dispatch_translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-5.2",
            "upstream_model": "claude-3-7-sonnet",
            "reasoning_effort": "high",
            "effective_context_cap": 1024,
        }),
        &json!([]),
        &legacy_req,
        "",
    )
    .unwrap();
    let legacy_body: Value = serde_json::from_slice(&clamped_legacy.body).unwrap();
    assert_eq!(legacy_body["max_tokens"], 1024);
    assert!(legacy_body.get("thinking").is_none());
    assert_eq!(legacy_body["temperature"], 0.6);
    assert!(
        clamped_legacy
            .meta
            .get("applied_reasoning_effort")
            .is_none()
    );

    // inspect-inbound defaults empty default_url defensively to "/"
    let insp = dispatch_translate_request_pure(
        &json!({"op": "inspect-inbound", "protocol": "chat"}),
        &json!([]),
        &req,
        "",
    )
    .unwrap();
    assert_eq!(insp.url, "/");

    let refusal_out = dispatch_response_control_op(
        &json!({"op": "parse-effort-refusal", "sent_effort": "xhigh"}),
        br#"{"error":{"message":"Unsupported reasoning effort 'xhigh'. Allowed values: low, medium, high"}}"#,
    )
    .unwrap()
    .unwrap();
    let parsed_refusal: Value = serde_json::from_slice(&refusal_out).unwrap();
    assert_eq!(parsed_refusal["accepted"], json!(["low", "medium", "high"]));
}

#[test]
fn capabilities_exposes_telemetry_specs_catalog_and_ui_actions() {
    let caps = capabilities_json();
    let tspecs = caps["telemetry_specs"]
        .as_object()
        .expect("telemetry_specs");
    for pid in [
        "openai_chat",
        "openai_responses",
        "anthropic",
        "gemini",
        "rerank",
    ] {
        let spec = tspecs
            .get(pid)
            .unwrap_or_else(|| panic!("missing telemetry_specs.{pid}"));
        assert!(spec["usage"]["roots"].is_array(), "{pid} usage.roots");
        assert!(spec["model_paths"].is_array(), "{pid} model_paths");
        assert!(
            spec["error_message_rules"].is_array(),
            "{pid} error_message_rules"
        );
    }
    assert_eq!(
        tspecs["anthropic"]["usage"]["input_normalization"],
        "add_cache"
    );
    assert_eq!(
        tspecs["openai_chat"]["usage"]["input_normalization"],
        "add_cache_if_lt_cache_sum"
    );
    assert_eq!(tspecs["rerank"]["usage"]["total_tokens_fallback"], true);
    assert_eq!(
        tspecs["gemini"]["model_paths"],
        json!([
            "/modelVersion",
            "/model_version",
            "/response/modelVersion",
            "/response/model_version"
        ])
    );

    let catalog = caps["protocol_catalog"]
        .as_array()
        .expect("protocol_catalog");
    assert_eq!(catalog.len(), 9);
    let snippets = caps["snippets"].as_array().expect("snippets");
    assert_eq!(snippets.len(), 4);
    assert!(
        snippets[0]["curl"]
            .as_str()
            .unwrap()
            .contains("{base_url}/v1/chat/completions")
    );

    let cat_act = invoke_action_pure(&json!({
        "call": {
            "action": "protocol-catalog",
            "base_url": "127.0.0.1:4000/"
        }
    }))
    .expect("protocol-catalog action");
    assert_eq!(cat_act["base_url"], "http://127.0.0.1:4000");
    assert_eq!(cat_act["pairs"].as_array().unwrap().len(), 12);
    assert_eq!(
        cat_act["protocols"][0]["full_url"],
        "http://127.0.0.1:4000/v1/chat/completions"
    );

    let snip_act = invoke_action_pure(&json!({
        "call": {
            "action": "protocol-snippets",
            "base_url": "https://api.example.com/"
        }
    }))
    .expect("protocol-snippets action");
    assert_eq!(snip_act["base_url"], "https://api.example.com");
    assert!(
        snip_act["snippets"][2]["curl"]
            .as_str()
            .unwrap()
            .contains("https://api.example.com/v1/messages")
    );
    assert!(
        snip_act["snippets"][3]["python_sdk"]
            .as_str()
            .unwrap()
            .contains("base_url=\"https://api.example.com\"")
    );

    let err = invoke_action_pure(&json!({"call": {"action": "unknown"}}))
        .expect_err("unknown action rejected");
    assert_eq!(err.code, "unsupported");
}
