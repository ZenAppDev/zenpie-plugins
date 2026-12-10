use serde_json::{Value, json};
use zenpie_plugins_kit::{header, header_value};

use super::parse_sse_json_events;
use crate::codecs;
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalThinking, ImageSource, LossyMode,
    ProtocolKind, Role, WarningSink,
};
use crate::{
    translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
};

#[test]
fn d6_cross_protocol_request_header_sanitization() {
    let incoming_headers = json!([
        header("Content-Type", "text/plain"),
        header("Content-Length", "999"),
        header("Accept", "application/vnd.custom+json"),
        header("Anthropic-Version", "2023-01-01"),
        header("Anthropic-Beta", "interleaved-thinking-2025-05-14"),
        header("OpenAI-Beta", "assistants=v2"),
        header("OpenAI-Organization", "org-123"),
        header("OpenAI-Project", "proj-456"),
        header("X-Goog-Api-Client", "gl-python/3.12"),
        header("X-Goog-Request-Params", "model=models/gemini-3-pro"),
        header("X-Custom-Trace", "keep-me"),
    ]);
    let body = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "ping"}]
    }))
    .unwrap();

    // 1. -> Anthropic: 剥离 OpenAI / Google 专有头与 Accept / Anthropic-Beta，重设 Anthropic-Version
    let to_anth = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "anthropic",
            "inbound_model": "gpt-4o",
            "target_model": "claude-sonnet-4-6",
        }),
        &incoming_headers,
        &body,
    )
    .unwrap();
    let ah = Value::Array(to_anth.headers);
    assert_eq!(
        header_value(&ah, "content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(
        header_value(&ah, "anthropic-version").as_deref(),
        Some("2023-06-01")
    );
    assert_eq!(
        header_value(&ah, "x-custom-trace").as_deref(),
        Some("keep-me")
    );
    for stripped in [
        "content-length",
        "accept",
        "anthropic-beta",
        "openai-beta",
        "openai-organization",
        "openai-project",
        "x-goog-api-client",
        "x-goog-request-params",
    ] {
        assert!(
            header_value(&ah, stripped).is_none(),
            "Anthropic target leaked `{stripped}`"
        );
    }

    // 2. -> Gemini: 保留 x-goog-*，剥离 openai-* / anthropic-* / accept
    let to_gem = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "gemini",
            "inbound_model": "gpt-4o",
            "target_model": "gemini-3-pro",
        }),
        &incoming_headers,
        &body,
    )
    .unwrap();
    let gh = Value::Array(to_gem.headers);
    assert_eq!(
        header_value(&gh, "x-goog-api-client").as_deref(),
        Some("gl-python/3.12")
    );
    assert_eq!(
        header_value(&gh, "x-goog-request-params").as_deref(),
        Some("model=models/gemini-3-pro")
    );
    for stripped in [
        "accept",
        "anthropic-version",
        "anthropic-beta",
        "openai-beta",
        "openai-organization",
        "openai-project",
    ] {
        assert!(
            header_value(&gh, stripped).is_none(),
            "Gemini target leaked `{stripped}`"
        );
    }

    // 3. -> OpenAiResponses: 保留 openai-*，剥离 x-goog-* / anthropic-* / accept
    let to_resp = translate_request_pure(
        &json!({
            "from_protocol": "openai_chat",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-4o",
            "target_model": "gpt-5.2",
        }),
        &incoming_headers,
        &body,
    )
    .unwrap();
    let rh = Value::Array(to_resp.headers);
    assert_eq!(
        header_value(&rh, "openai-organization").as_deref(),
        Some("org-123")
    );
    assert_eq!(
        header_value(&rh, "openai-project").as_deref(),
        Some("proj-456")
    );
    for stripped in [
        "accept",
        "anthropic-version",
        "anthropic-beta",
        "x-goog-api-client",
        "x-goog-request-params",
    ] {
        assert!(
            header_value(&rh, stripped).is_none(),
            "OpenAI Responses target leaked `{stripped}`"
        );
    }
}

#[test]
fn v4_gpt_6_2_plus_developer_instructions_and_codex_namespaced_unsealed_args() {
    let chat_req = serde_json::to_vec(&json!({
        "model": "gpt-4o",
        "messages": [
            {"role": "system", "content": "You are a helpful coding agent."},
            {"role": "user", "content": "Fix bug"}
        ]
    }))
    .unwrap();

    // GPT-6.2+ 与 GPT-7+ 将 system 作为 input[0] developer 消息，省略顶层 instructions
    for model in ["gpt-6.2", "gpt-6.2-codex", "openai/gpt-6.3-pro", "gpt-7"] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "openai_responses",
                "inbound_model": "gpt-4o",
                "target_model": model,
            }),
            &json!([]),
            &chat_req,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert!(
            v.get("instructions").is_none(),
            "model {model} must omit top-level instructions"
        );
        assert_eq!(v["input"][0]["type"], "message");
        assert_eq!(v["input"][0]["role"], "developer");
        assert_eq!(
            v["input"][0]["content"][0]["text"],
            "You are a helpful coding agent."
        );
    }

    // GPT-6.0 / GPT-6.1 / GPT-5.2 仍保持顶层 instructions
    for model in ["gpt-5.2", "gpt-6", "gpt-6.1"] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "openai_responses",
                "inbound_model": "gpt-4o",
                "target_model": model,
            }),
            &json!([]),
            &chat_req,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(v["instructions"], "You are a helpful coding agent.");
        assert_eq!(v["input"][0]["role"], "user");
    }

    // Codex 命名空间工具：剥离参数 Schema 内的 `"encrypted": true` 并在回包附上 `"encrypted_function_args": []`
    let codex_ns_req = serde_json::to_vec(&json!({
        "model": "gpt-5.2-codex",
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "spawn"}]}],
        "tools": [{
            "type": "namespace",
            "name": "collaboration",
            "tools": [{
                "type": "function",
                "name": "spawn_agent",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "message": {"type": "string", "encrypted": true}
                    }
                }
            }]
        }]
    }))
    .unwrap();
    let req_out = translate_request_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-5.2-codex",
            "target_model": "gpt-4o",
            "lossy_mode": "strict",
        }),
        &json!([]),
        &codex_ns_req,
    )
    .unwrap();
    let chat_out: Value = serde_json::from_slice(&req_out.body).unwrap();
    assert!(
        chat_out["tools"][0]["function"]["parameters"]["properties"]["message"]
            .get("encrypted")
            .is_none()
    );

    let chat_resp = serde_json::to_vec(&json!({
        "id": "chatcmpl_ns",
        "model": "gpt-4o",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_ns1",
                    "type": "function",
                    "function": {
                        "name": "collaboration__spawn_agent",
                        "arguments": "{\"message\":\"plain task\"}"
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    }))
    .unwrap();
    let resp_ctx = json!({
        "from_protocol": "openai_chat",
        "to_protocol": "openai_responses",
        "inbound_model": "gpt-5.2-codex",
        "request_meta": req_out.meta,
    });
    let (resp_bytes, _) = translate_response_non_stream_pure(&resp_ctx, 200, &chat_resp).unwrap();
    let resp_v: Value = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(resp_v["output"][0]["namespace"], "collaboration");
    assert_eq!(resp_v["output"][0]["name"], "spawn_agent");
    assert_eq!(resp_v["output"][0]["encrypted_function_args"], json!([]));

    // 流式回包同样携带 encrypted_function_args: []
    let chat_sse = concat!(
        "data: {\"id\":\"c_ns\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_ns1\",\"type\":\"function\",\"function\":{\"name\":\"collaboration__spawn_agent\",\"arguments\":\"{\\\"message\\\":\\\"hi\\\"}\"}}]}}]}\n\n",
        "data: {\"id\":\"c_ns\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let sse_out = translate_response_stream_pure(&resp_ctx, &[chat_sse.as_bytes()]).unwrap();
    let sse_bytes: Vec<u8> = sse_out.into_iter().flatten().collect();
    let sse_evs = parse_sse_json_events(&sse_bytes);
    assert!(sse_evs.iter().any(|(_, v)| {
        v["type"] == "response.output_item.done"
            && v["item"]["namespace"] == "collaboration"
            && v["item"]["encrypted_function_args"] == json!([])
    }));
}

#[test]
fn v5_and_v6_gemini_thinking_bounds_disable_flag_and_image_mime_filtering() {
    // 1. Gemini 4 严禁发送 xhigh（钳制为 high）
    let xhigh_req = serde_json::to_vec(&json!({
        "model": "gpt-5.2",
        "reasoning_effort": "xhigh",
        "messages": [{"role": "user", "content": "think"}]
    }))
    .unwrap();
    for model in ["gemini-3-pro", "gemini-4-pro", "gemini-4-flash"] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "gemini",
                "inbound_model": "gpt-5.2",
                "target_model": model,
            }),
            &json!([]),
            &xhigh_req,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(
            v["generationConfig"]["thinkingConfig"]["thinkingLevel"], "high",
            "model={model}"
        );
    }

    // 2. Gemini 2.5 子模型预算上下限钳制
    let mut w = WarningSink::new(LossyMode::Strict);
    let make_budget_req = |model: &str, budget: u64| CanonicalRequest {
        model: model.into(),
        messages: vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("hi".into())],
        }],
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: Some(budget),
            effort: None,
        }),
        ..Default::default()
    };
    let g_pro_low = codecs::encode_request(
        ProtocolKind::Gemini,
        &make_budget_req("gemini-2.5-pro", 32),
        &mut w,
    )
    .unwrap();
    assert_eq!(
        g_pro_low["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        128
    );
    let g_pro_high = codecs::encode_request(
        ProtocolKind::Gemini,
        &make_budget_req("gemini-2.5-pro", 60_000),
        &mut w,
    )
    .unwrap();
    assert_eq!(
        g_pro_high["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        32_768
    );

    let g_lite_low = codecs::encode_request(
        ProtocolKind::Gemini,
        &make_budget_req("gemini-2.5-flash-lite", 100),
        &mut w,
    )
    .unwrap();
    assert_eq!(
        g_lite_low["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        512
    );
    let g_lite_high = codecs::encode_request(
        ProtocolKind::Gemini,
        &make_budget_req("gemini-2.5-flash-lite", 32_000),
        &mut w,
    )
    .unwrap();
    assert_eq!(
        g_lite_high["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        24_576
    );

    let g_flash_high = codecs::encode_request(
        ProtocolKind::Gemini,
        &make_budget_req("gemini-2.5-flash", 32_000),
        &mut w,
    )
    .unwrap();
    assert_eq!(
        g_flash_high["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        24_576
    );

    // 3. Gemini 3/4 关闭思考时必须携带 includeThoughts: false
    let off_req = serde_json::to_vec(&json!({
        "model": "gpt-5.2",
        "reasoning_effort": "none",
        "messages": [{"role": "user", "content": "quick"}]
    }))
    .unwrap();
    for (model, expected_lv) in [
        ("gemini-3-pro", "low"),
        ("gemini-3-flash", "minimal"),
        ("gemini-4-pro", "low"),
    ] {
        let out = translate_request_pure(
            &json!({
                "from_protocol": "openai_chat",
                "to_protocol": "gemini",
                "inbound_model": "gpt-5.2",
                "target_model": model,
            }),
            &json!([]),
            &off_req,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(
            v["generationConfig"]["thinkingConfig"],
            json!({"includeThoughts": false, "thinkingLevel": expected_lv}),
            "model={model}"
        );
    }

    // 4. Gemini inlineData 图片 MIME 归一化（image/jpg -> image/jpeg）与不支持格式拦截/降级
    let jpg_and_heic = CanonicalRequest {
        model: "gemini-3-pro".into(),
        messages: vec![
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Image(ImageSource::Base64 {
                    media_type: "IMAGE/JPG".into(),
                    data: "YWJj".into(),
                })],
            },
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![CanonicalPart::ToolCall {
                    id: "c1".into(),
                    name: "snap".into(),
                    arguments: json!({}),
                    thought_signature: None,
                }],
            },
            CanonicalMessage {
                role: Role::Tool,
                parts: vec![CanonicalPart::ToolResult {
                    call_id: "c1".into(),
                    name: Some("snap".into()),
                    content: "ok".into(),
                    images: vec![ImageSource::Base64 {
                        media_type: "image/heic".into(),
                        data: "aGVpYw==".into(),
                    }],
                    is_error: false,
                }],
            },
        ],
        ..Default::default()
    };
    let mut strict_w = WarningSink::new(LossyMode::Strict);
    let ok_gem =
        codecs::encode_request(ProtocolKind::Gemini, &jpg_and_heic, &mut strict_w).unwrap();
    assert_eq!(
        ok_gem["contents"][0]["parts"][0]["inlineData"]["mimeType"],
        "image/jpeg"
    );
    assert_eq!(
        ok_gem["contents"][2]["parts"][0]["functionResponse"]["parts"][0]["inlineData"]["mimeType"],
        "image/heic"
    );

    // 不支持的 GIF（用户消息）与 BMP（工具结果）：strict 模式报错，best_effort 降级为文本占位
    let unsupported_imgs = CanonicalRequest {
        model: "gemini-3-pro".into(),
        messages: vec![
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Image(ImageSource::Base64 {
                    media_type: "image/gif".into(),
                    data: "R0lGODlh".into(),
                })],
            },
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![CanonicalPart::ToolCall {
                    id: "c2".into(),
                    name: "snap".into(),
                    arguments: json!({}),
                    thought_signature: None,
                }],
            },
            CanonicalMessage {
                role: Role::Tool,
                parts: vec![CanonicalPart::ToolResult {
                    call_id: "c2".into(),
                    name: Some("snap".into()),
                    content: "done".into(),
                    images: vec![ImageSource::Base64 {
                        media_type: "image/bmp".into(),
                        data: "Qk0=".into(),
                    }],
                    is_error: false,
                }],
            },
        ],
        ..Default::default()
    };
    let mut strict_w2 = WarningSink::new(LossyMode::Strict);
    let err = codecs::encode_request(ProtocolKind::Gemini, &unsupported_imgs, &mut strict_w2)
        .expect_err("strict mode must reject image/gif on Gemini");
    assert!(err.message.contains("dropped:unsupported_image_mime"));

    let mut best_w = WarningSink::new(LossyMode::BestEffort);
    let degraded_gem =
        codecs::encode_request(ProtocolKind::Gemini, &unsupported_imgs, &mut best_w).unwrap();
    assert_eq!(
        degraded_gem["contents"][0]["parts"][0]["text"],
        "[unsupported image: image/gif]"
    );
    // ToolResult 不支持的图片降级在紧随 functionResponse 之后的独立 user 文本回合，不污染 functionResponse.parts
    assert!(
        degraded_gem["contents"][2]["parts"][0]["functionResponse"]
            .get("parts")
            .is_none()
    );
    assert_eq!(
        degraded_gem["contents"][3]["parts"][0]["text"],
        "[unsupported image: image/bmp]"
    );
    let warn_vec = best_w.into_vec();
    assert!(
        warn_vec
            .iter()
            .any(|w| w == "dropped:unsupported_image_mime")
    );
}
