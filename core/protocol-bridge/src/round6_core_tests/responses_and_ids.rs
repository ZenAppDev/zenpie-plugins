use serde_json::{Value, json};

use super::{is_valid_anthropic_tool_id, parse_sse_json_events};
use crate::codecs::{self, SseParser, StreamDecoder, StreamEncoder};
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse, CanonicalStreamEvent,
    CanonicalThinking, FinishReason, LossyMode, ProtocolKind, RequestMeta, ResponsesToolShape,
    Role, SealedThinking, WarningSink, bound_call_id, decode_safe_anthropic_id,
    encode_safe_anthropic_id,
};
use crate::{
    gather_sse_to_canonical_response, translate_non_stream_to_sse_pure, translate_request_pure,
};

#[test]
fn d1_responses_stream_encoder_queued_custom_tool_never_emits_function_args_delta() {
    let mut responses_tools = std::collections::BTreeMap::new();
    responses_tools.insert(
        "apply_patch".to_string(),
        ResponsesToolShape {
            is_custom: true,
            namespace: None,
            raw_name: "apply_patch".to_string(),
        },
    );
    let meta = RequestMeta {
        inbound_model: "gpt-5.2-codex".into(),
        target_model: "claude-sonnet-4-6".into(),
        stream: true,
        response_id: "resp_d1".into(),
        responses_tools,
        ..RequestMeta::default()
    };

    // 场景 A：并行工具 0 活跃时，custom 工具 1 与 custom 工具 2 入队（工具 1 已结束、工具 2 仍在增量流式中）
    let mut enc = StreamEncoder::new(ProtocolKind::OpenAiResponses, meta);
    let stream_events = vec![
        CanonicalStreamEvent::Start {
            id: Some("resp_d1".into()),
            model: Some("gpt-5.2-codex".into()),
        },
        CanonicalStreamEvent::ToolCallStart {
            index: 0,
            id: "call_fn0".into(),
            name: "read_file".into(),
            thought_signature: None,
        },
        CanonicalStreamEvent::ToolCallArgsDelta {
            index: 0,
            arguments_delta: "{\"path\":\"src/lib.rs\"}".into(),
        },
        // 工具 1（custom，在队列中提前收到参数与 ToolCallEnd）
        CanonicalStreamEvent::ToolCallStart {
            index: 1,
            id: "call_ct1".into(),
            name: "apply_patch".into(),
            thought_signature: None,
        },
        CanonicalStreamEvent::ToolCallArgsDelta {
            index: 1,
            arguments_delta: "{\"input\":\"*** Begin Patch\\n*** End Patch\"}".into(),
        },
        CanonicalStreamEvent::ToolCallEnd { index: 1 },
        // 工具 2（custom，在队列中收到首片参数，出队后再收到尾片参数与 ToolCallEnd）
        CanonicalStreamEvent::ToolCallStart {
            index: 2,
            id: "call_ct2".into(),
            name: "apply_patch".into(),
            thought_signature: None,
        },
        CanonicalStreamEvent::ToolCallArgsDelta {
            index: 2,
            arguments_delta: "{\"input\":\"*** Begin ".into(),
        },
        // 工具 0 结束 -> 依次出队工具 1（立即关闭）并激活工具 2
        CanonicalStreamEvent::ToolCallEnd { index: 0 },
        CanonicalStreamEvent::ToolCallArgsDelta {
            index: 2,
            arguments_delta: "Patch 2\"}".into(),
        },
        CanonicalStreamEvent::ToolCallEnd { index: 2 },
        CanonicalStreamEvent::Finish {
            reason: FinishReason::ToolCalls,
            usage: None,
        },
    ];

    let mut raw = Vec::new();
    for ev in stream_events {
        for chunk in enc.encode_event(ev) {
            raw.extend_from_slice(&chunk);
        }
    }
    for chunk in enc.finish() {
        raw.extend_from_slice(&chunk);
    }

    let events = parse_sse_json_events(&raw);
    // 任何 custom_tool_call (ct_*) 严禁出现 function_call_arguments.delta / .done
    for (_, ev) in &events {
        if ev["type"] == "response.function_call_arguments.delta"
            || ev["type"] == "response.function_call_arguments.done"
        {
            let iid = ev["item_id"].as_str().unwrap_or_default();
            assert!(
                !iid.starts_with("ct_"),
                "custom tool `{iid}` must never emit function_call_arguments event: {ev}"
            );
        }
    }
    // 两个 custom_tool_call 均仅发射解包后的原始补丁文本一次
    let ct_deltas: Vec<&str> = events
        .iter()
        .filter(|(_, v)| v["type"] == "response.custom_tool_call_input.delta")
        .filter_map(|(_, v)| v["delta"].as_str())
        .collect();
    assert_eq!(
        ct_deltas,
        vec!["*** Begin Patch\n*** End Patch", "*** Begin Patch 2"]
    );
    let ct_dones: Vec<&str> = events
        .iter()
        .filter(|(_, v)| v["type"] == "response.custom_tool_call_input.done")
        .filter_map(|(_, v)| v["input"].as_str())
        .collect();
    assert_eq!(
        ct_dones,
        vec!["*** Begin Patch\n*** End Patch", "*** Begin Patch 2"]
    );
}

#[test]
fn d2_anthropic_and_responses_call_id_64_char_bounds_and_roundtrip() {
    // 1. 短非法 ID（<= 45 字节）保持 zp_ Base64 无损可逆
    for short_unsafe in ["call:1", "functions.get_weather:42", "zp_native_short"] {
        let enc = encode_safe_anthropic_id(short_unsafe);
        assert!(is_valid_anthropic_tool_id(&enc), "invalid enc={enc}");
        assert_eq!(decode_safe_anthropic_id(&enc), short_unsafe);
    }

    // 2. 46..=64 字符且带特殊字符（或 zp: / zp_ 前缀）的膨胀陷阱 ID：永不超过 64 字符且区分尾部差异
    let mid_unsafe_a = "functions.namespace.very_long_tool_identifier_012345:1"; // 54 chars
    let mid_unsafe_b = "functions.namespace.very_long_tool_identifier_012345:2"; // 54 chars
    let mid_zp_colon = "zp:0123456789012345678901234567890123456789012345678"; // 52 chars
    for raw_id in [mid_unsafe_a, mid_unsafe_b, mid_zp_colon] {
        let enc = encode_safe_anthropic_id(raw_id);
        assert!(
            is_valid_anthropic_tool_id(&enc),
            "mid unsafe ID overflowed or had illegal chars: len={}, enc={enc}",
            enc.len()
        );
        assert!(
            !enc.starts_with("zp_"),
            "bounded fallback must not start with zp_: {enc}"
        );
        // 多轮回传幂等：decode -> encode 保持完全一致
        let dec = decode_safe_anthropic_id(&enc);
        assert_eq!(dec, enc);
        assert_eq!(encode_safe_anthropic_id(&dec), enc);
    }
    assert_ne!(
        encode_safe_anthropic_id(mid_unsafe_a),
        encode_safe_anthropic_id(mid_unsafe_b)
    );

    // 3. > 64 字符的纯安全字符 ID 同样截断至 64 字符
    let overlong_safe = format!("toolu_{}", "a".repeat(80));
    let bounded_safe = encode_safe_anthropic_id(&overlong_safe);
    assert_eq!(bounded_safe.len(), 64);
    assert!(is_valid_anthropic_tool_id(&bounded_safe));
    assert_eq!(bounded_safe, bound_call_id(&overlong_safe));

    // 4. OpenAI Responses encode_response 与 StreamEncoder 对 > 64 字符 call_id 统一截断
    let long_id = format!("call_foreign_joined_{}", "x".repeat(65));
    let expected_bounded = bound_call_id(&long_id);
    assert_eq!(expected_bounded.len(), 64);

    let mut responses_tools = std::collections::BTreeMap::new();
    responses_tools.insert(
        "apply_patch".into(),
        ResponsesToolShape {
            is_custom: true,
            namespace: None,
            raw_name: "apply_patch".into(),
        },
    );
    responses_tools.insert(
        "fs__read".into(),
        ResponsesToolShape {
            is_custom: false,
            namespace: Some("fs".into()),
            raw_name: "read".into(),
        },
    );
    let meta = RequestMeta {
        inbound_model: "gpt-5.2".into(),
        target_model: "gpt-5.2".into(),
        stream: false,
        response_id: "resp_d2".into(),
        responses_tools: responses_tools.clone(),
        ..RequestMeta::default()
    };
    let resp = CanonicalResponse {
        id: "resp_d2".into(),
        model: "gpt-5.2".into(),
        parts: vec![
            CanonicalPart::ToolCall {
                id: format!("{long_id}_a"),
                name: "apply_patch".into(),
                arguments: json!({"input": "patch"}),
                thought_signature: None,
            },
            CanonicalPart::ToolCall {
                id: format!("{long_id}_b"),
                name: "fs__read".into(),
                arguments: json!({"p": "a"}),
                thought_signature: None,
            },
            CanonicalPart::ToolCall {
                id: format!("{long_id}_c"),
                name: "plain_fn".into(),
                arguments: json!({}),
                thought_signature: None,
            },
        ],
        finish_reason: FinishReason::ToolCalls,
        usage: Default::default(),
    };
    let mut w = WarningSink::new(LossyMode::Strict);
    let encoded_resp = codecs::encode_response(ProtocolKind::OpenAiResponses, &resp, &meta, &mut w);
    for item in encoded_resp["output"].as_array().unwrap() {
        let cid = item["call_id"].as_str().unwrap();
        assert!(
            cid.len() <= 64,
            "encode_response call_id exceeded 64: {cid}"
        );
    }

    // StreamEncoder 校验 output_item.added / *.done / output_item.done 的 call_id 一致且 <= 64
    let mut s_enc = StreamEncoder::new(
        ProtocolKind::OpenAiResponses,
        RequestMeta {
            stream: true,
            ..meta
        },
    );
    let mut sse_raw = Vec::new();
    for ev in [
        CanonicalStreamEvent::ToolCallStart {
            index: 0,
            id: long_id.clone(),
            name: "fs__read".into(),
            thought_signature: None,
        },
        CanonicalStreamEvent::ToolCallArgsDelta {
            index: 0,
            arguments_delta: "{\"p\":\"x\"}".into(),
        },
        CanonicalStreamEvent::ToolCallEnd { index: 0 },
    ] {
        for chunk in s_enc.encode_event(ev) {
            sse_raw.extend_from_slice(&chunk);
        }
    }
    for chunk in s_enc.finish() {
        sse_raw.extend_from_slice(&chunk);
    }
    let sse_events = parse_sse_json_events(&sse_raw);
    for (_, ev) in &sse_events {
        if let Some(cid) = ev.get("call_id").and_then(Value::as_str) {
            assert_eq!(cid, expected_bounded);
        }
        if let Some(cid) = ev
            .get("item")
            .and_then(|it| it.get("call_id"))
            .and_then(Value::as_str)
        {
            assert_eq!(cid, expected_bounded);
        }
    }
}

#[test]
fn d3_responses_file_id_roundtrip_and_strict_degradation_rejection() {
    // 1. Responses 顶层与嵌套 file_id -> OpenAI Chat -> OpenAI Responses 无损往返
    let resp_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "input": [
            {"type": "input_file", "file_id": "file-top123", "filename": "spec.pdf"},
            {
                "type": "message",
                "role": "user",
                "content": [
                    {"type": "input_text", "text": "Compare both"},
                    {"type": "input_file", "file": {"file_id": "file-nested456", "filename": "notes.txt"}}
                ]
            }
        ]
    }))
    .unwrap();

    let to_chat = translate_request_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-4o",
            "target_model": "gpt-4o",
            "lossy_mode": "strict",
        }),
        &json!([]),
        &resp_req,
    )
    .expect("Responses file_id -> Chat should succeed in strict mode");

    let chat_json: Value = serde_json::from_slice(&to_chat.body).unwrap();
    assert_eq!(
        chat_json["messages"][0]["content"][0]["file"]["file_id"],
        "file-top123"
    );
    assert_eq!(
        chat_json["messages"][0]["content"][2]["file"]["file_id"],
        "file-nested456"
    );

    let back_to_resp = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-4o",
            "target_model": "gpt-4o",
            "lossy_mode": "strict",
        }),
        &json!([]),
        &to_chat.body,
    )
    .expect("Chat file_id -> Responses should succeed in strict mode");
    let resp_json: Value = serde_json::from_slice(&back_to_resp.body).unwrap();
    let content = resp_json["input"][0]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "input_file");
    assert_eq!(content[0]["file_id"], "file-top123");
    assert_eq!(content[0]["filename"], "spec.pdf");
    assert_eq!(content[2]["type"], "input_file");
    assert_eq!(content[2]["file_id"], "file-nested456");
    assert_eq!(content[2]["filename"], "notes.txt");

    // 2. 不支持的二进制附件（如 audio/wav）转 Responses：strict 拒绝，best_effort 记录 degraded:file_attachment
    let wav_req = serde_json::to_vec(&json!({
        "contents": [{
            "role": "user",
            "parts": [
                {"text": "listen"},
                {"inlineData": {"mimeType": "audio/wav", "data": "UklGRg=="}}
            ]
        }]
    }))
    .unwrap();
    let strict_err = translate_request_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_responses",
            "inbound_model": "gemini-2.5-pro",
            "target_model": "gpt-4o",
            "lossy_mode": "strict",
        }),
        &json!([]),
        &wav_req,
    )
    .expect_err("strict mode must reject lossy WAV degradation on openai_responses");
    assert_eq!(strict_err.code, "invalid-input");
    assert!(strict_err.message.contains("degraded:file_attachment"));

    let best_out = translate_request_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_responses",
            "inbound_model": "gemini-2.5-pro",
            "target_model": "gpt-4o",
            "lossy_mode": "best_effort",
        }),
        &json!([]),
        &wav_req,
    )
    .expect("best_effort degrades WAV to text note");
    assert!(
        best_out
            .warnings
            .iter()
            .any(|w| w == "degraded:file_attachment")
    );
}

#[test]
fn d4_and_v4_responses_encrypted_reasoning_include_stream_and_replay() {
    // 1. store: false + reasoning active（Fixed 或 Adaptive 开启思考，或历史含 SealedThinking）自动注入 include
    let chat_think = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "reasoning_effort": "high",
        "messages": [{"role": "user", "content": "solve"}]
    }))
    .unwrap();
    for target in ["o3", "gpt-5.2-codex", "gpt-5.2"] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "openai_responses",
                "inbound_model": "gpt-4o",
                "target_model": target,
            }),
            &json!([]),
            &chat_think,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(
            v["include"],
            json!(["reasoning.encrypted_content"]),
            "target={target}"
        );
    }

    // 非推理模型无 SealedThinking 时不注入 include
    let plain_4o = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-4o",
            "target_model": "gpt-4o",
        }),
        &json!([]),
        &chat_think,
    )
    .unwrap();
    let v_4o: Value = serde_json::from_slice(&plain_4o.body).unwrap();
    assert!(v_4o.get("include").is_none());

    // 历史含 OpenAiResponses SealedThinking（即使当前 thinking: disabled）也注入 include，且剥离 status 与 content
    let mut w = WarningSink::new(LossyMode::Strict);
    let req_with_sealed = CanonicalRequest {
        model: "gpt-5.2".into(),
        messages: vec![
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("hi".into())],
            },
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![
                    CanonicalPart::Thinking {
                        text: "prior".into(),
                        signature: None,
                        signature_protocol: None,
                        sealed: Some(SealedThinking {
                            protocol: ProtocolKind::OpenAiResponses,
                            raw: json!({
                                "id": "rs_prev",
                                "type": "reasoning",
                                "status": "completed",
                                "content": null,
                                "summary": [{"type": "summary_text", "text": "prior"}],
                                "encrypted_content": "gAAAA_prev_cipher"
                            }),
                        }),
                    },
                    CanonicalPart::Text("answer".into()),
                ],
            },
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("follow up".into())],
            },
        ],
        thinking: Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        }),
        ..Default::default()
    };
    let enc_sealed_req =
        codecs::encode_request(ProtocolKind::OpenAiResponses, &req_with_sealed, &mut w).unwrap();
    assert_eq!(
        enc_sealed_req["include"],
        json!(["reasoning.encrypted_content"])
    );
    let replayed_rs = &enc_sealed_req["input"][1];
    assert_eq!(replayed_rs["type"], "reasoning");
    assert_eq!(replayed_rs["encrypted_content"], "gAAAA_prev_cipher");
    assert!(replayed_rs.get("status").is_none());
    assert!(replayed_rs.get("content").is_none());

    // 2. StreamDecoder: 仅在 output_item.done 给出 summary + encrypted_content（无 delta）时，同时提取文本与加密载荷
    let sse_done_only = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_enc1\",\"model\":\"gpt-5.2\"}}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_done1\",\"type\":\"reasoning\",\"status\":\"completed\",\"content\":null,\"summary\":[{\"type\":\"summary_text\",\"text\":\"summary from done\"}],\"encrypted_content\":\"gAAAA_stream_seal\"}}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"output_index\":1,\"content_index\":0,\"delta\":\"Final answer\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_enc1\",\"status\":\"completed\",\"model\":\"gpt-5.2\",\"output\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":6}}}\n\n"
    );

    let meta = RequestMeta {
        inbound_model: "gpt-5.2".into(),
        target_model: "gpt-5.2".into(),
        stream: false,
        response_id: "resp_enc1".into(),
        ..Default::default()
    };
    let gathered = gather_sse_to_canonical_response(
        ProtocolKind::OpenAiResponses,
        &meta,
        sse_done_only.as_bytes(),
    )
    .unwrap();
    assert!(gathered.parts.iter().any(|p| matches!(
        p,
        CanonicalPart::Thinking {
            text,
            sealed: Some(SealedThinking { protocol: ProtocolKind::OpenAiResponses, raw }),
            ..
        } if text == "summary from done"
            && raw["encrypted_content"] == "gAAAA_stream_seal"
            && raw.get("status").is_none()
            && raw.get("content").is_none()
    )));

    // 聚合后再编码回非流式 OpenAI Responses JSON，保留 encrypted_content 且补齐 status: completed
    let mut rw = WarningSink::new(LossyMode::Strict);
    let non_stream_resp =
        codecs::encode_response(ProtocolKind::OpenAiResponses, &gathered, &meta, &mut rw);
    assert_eq!(non_stream_resp["output"][0]["type"], "reasoning");
    assert_eq!(
        non_stream_resp["output"][0]["encrypted_content"],
        "gAAAA_stream_seal"
    );
    assert_eq!(non_stream_resp["output"][0]["status"], "completed");

    // 2b. StreamDecoder: 已通过 delta 流式输出过摘要文本时，output_item.done 不重复发射文本，仅发射加密载荷并支持 SSE->SSE 无损往返
    let sse_with_delta = concat!(
        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_enc2\",\"model\":\"gpt-5.2\"}}\n\n",
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_d2\",\"type\":\"reasoning\",\"status\":\"in_progress\",\"summary\":[]}}\n\n",
        "event: response.reasoning_summary_text.delta\ndata: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_d2\",\"output_index\":0,\"summary_index\":0,\"delta\":\"delta summary\"}\n\n",
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_d2\",\"type\":\"reasoning\",\"status\":\"completed\",\"content\":null,\"summary\":[{\"type\":\"summary_text\",\"text\":\"delta summary\"}],\"encrypted_content\":\"gAAAA_delta_seal\"}}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_enc2\",\"status\":\"completed\",\"model\":\"gpt-5.2\",\"output\":[]}}\n\n"
    );
    let mut parser = SseParser::default();
    let mut dec = StreamDecoder::new(ProtocolKind::OpenAiResponses);
    let mut dec_events = Vec::new();
    for f in parser.push(sse_with_delta.as_bytes()) {
        dec_events.extend(dec.decode_frame(&f));
    }
    for f in parser.finish() {
        dec_events.extend(dec.decode_frame(&f));
    }
    dec_events.extend(dec.finish());
    let thought_chunks: Vec<&str> = dec_events
        .iter()
        .filter_map(|e| match e {
            CanonicalStreamEvent::ThinkingDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thought_chunks, vec!["delta summary"]);
    assert!(dec_events.iter().any(|e| matches!(
        e,
        CanonicalStreamEvent::ThinkingSignatureDelta {
            protocol: ProtocolKind::OpenAiResponses,
            signature,
        } if signature.contains("gAAAA_delta_seal")
            && !signature.contains("\"status\"")
            && !signature.contains("\"content\"")
    )));

    // SSE -> SSE 往返保留 encrypted_content
    let mut rt_enc = StreamEncoder::new(
        ProtocolKind::OpenAiResponses,
        RequestMeta {
            inbound_model: "gpt-5.2".into(),
            target_model: "gpt-5.2".into(),
            stream: true,
            response_id: "resp_enc2".into(),
            ..Default::default()
        },
    );
    let mut rt_bytes = Vec::new();
    for ev in dec_events {
        for chunk in rt_enc.encode_event(ev) {
            rt_bytes.extend_from_slice(&chunk);
        }
    }
    for chunk in rt_enc.finish() {
        rt_bytes.extend_from_slice(&chunk);
    }
    let rt_events = parse_sse_json_events(&rt_bytes);
    assert!(rt_events.iter().any(|(_, v)| {
        v["type"] == "response.output_item.done"
            && v["item"]["type"] == "reasoning"
            && v["item"]["encrypted_content"] == "gAAAA_delta_seal"
    }));

    // 3. translate_non_stream_to_sse_pure 将含无摘要静默加密推理的非流式响应展开为 SSE，不丢 encrypted_content
    let silent_sealed_json = serde_json::to_vec(&json!({
        "id": "resp_silent",
        "object": "response",
        "status": "completed",
        "model": "gpt-5.2",
        "output": [
            {"id": "rs_hidden", "type": "reasoning", "summary": [], "encrypted_content": "gAAAA_silent"},
            {"id": "msg_0", "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "ok"}]}
        ],
        "usage": {"input_tokens": 5, "output_tokens": 3, "total_tokens": 8}
    }))
    .unwrap();
    let (expanded_sse, _) = translate_non_stream_to_sse_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-5.2",
        }),
        &silent_sealed_json,
    )
    .unwrap();
    let expanded_events = parse_sse_json_events(&expanded_sse);
    assert!(expanded_events.iter().any(|(_, v)| {
        v["type"] == "response.output_item.done"
            && v["item"]["type"] == "reasoning"
            && v["item"]["id"] == "rs_hidden"
            && v["item"]["encrypted_content"] == "gAAAA_silent"
            && v["item"]["summary"] == json!([])
    }));

    // 4. 跨协议签名（如 Anthropic 空文本 signature）在 Responses StreamEncoder 中包装为 zp_sig:anthropic:<b64>
    // 以便 Codex CLI 多轮工具调用回传给 Anthropic，且绝不作为原生 OpenAI encrypted_content 透传给真实 Responses 上游
    let mut foreign_enc = StreamEncoder::new(
        ProtocolKind::OpenAiResponses,
        RequestMeta {
            inbound_model: "gpt-5.2".into(),
            target_model: "claude-sonnet-4-6".into(),
            stream: true,
            response_id: "resp_foreign".into(),
            ..Default::default()
        },
    );
    let mut foreign_raw = Vec::new();
    for ev in [
        CanonicalStreamEvent::ThinkingSignatureDelta {
            protocol: ProtocolKind::Anthropic,
            signature: "anth_sig_only".into(),
        },
        CanonicalStreamEvent::TextDelta("hello".into()),
    ] {
        for chunk in foreign_enc.encode_event(ev) {
            foreign_raw.extend_from_slice(&chunk);
        }
    }
    for chunk in foreign_enc.finish() {
        foreign_raw.extend_from_slice(&chunk);
    }
    let foreign_events = parse_sse_json_events(&foreign_raw);
    let wrapped_enc = foreign_events
        .iter()
        .find_map(|(_, v)| {
            (v["type"] == "response.output_item.done" && v["item"]["type"] == "reasoning")
                .then(|| v["item"]["encrypted_content"].as_str().map(str::to_string))
                .flatten()
        })
        .expect("foreign Anthropic signature must be carried inside zp_sig:anthropic envelope");
    assert!(wrapped_enc.starts_with("zp_sig:anthropic:"));
    assert_eq!(
        crate::ir::unwrap_foreign_signature(&wrapped_enc),
        Some((ProtocolKind::Anthropic, "anth_sig_only".into()))
    );
}
