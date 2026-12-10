use super::decode_stream_events;
use crate::codecs;
use crate::ir::{self, CanonicalStreamEvent, LossyMode, ProtocolKind, WarningSink};
use crate::{translate_request_pure, translate_response_non_stream_pure};
use serde_json::{Value, json};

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
