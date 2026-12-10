mod kimi_qwen_gemini;

use super::{decode_request, encode_request};
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalThinking, CanonicalTool, LossyMode,
    Role, WarningSink,
};
use serde_json::{Value, json};

fn encode_strict(req: &CanonicalRequest) -> Value {
    let mut w = WarningSink::new(LossyMode::Strict);
    encode_request(req, &mut w).expect("encode_request should succeed in strict mode")
}

fn decode_strict(body: &Value, fallback_model: &str, fallback_stream: bool) -> CanonicalRequest {
    let mut w = WarningSink::new(LossyMode::Strict);
    decode_request(body, fallback_model, fallback_stream, &mut w)
        .expect("decode_request should succeed in strict mode")
}

fn sample_tool_loop_messages() -> Vec<CanonicalMessage> {
    vec![
        CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("Read config".into())],
        },
        // Turn 1 assistant: tool_calls without thinking
        CanonicalMessage {
            role: Role::Assistant,
            parts: vec![CanonicalPart::ToolCall {
                id: "call_1".into(),
                name: "read_file".into(),
                arguments: json!({"path": "Cargo.toml"}),
                thought_signature: None,
            }],
        },
        // Turn 2 tool result (no user message after)
        CanonicalMessage {
            role: Role::Tool,
            parts: vec![CanonicalPart::ToolResult {
                call_id: "call_1".into(),
                name: Some("read_file".into()),
                content: "[package]\nname = \"demo\"".into(),
                images: Vec::new(),
                is_error: false,
            }],
        },
        // Turn 3 assistant: reply immediately after tool result, without thinking
        CanonicalMessage {
            role: Role::Assistant,
            parts: vec![CanonicalPart::Text("Package is demo.".into())],
        },
        // Turn 4 plain user question
        CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("What is 2+2?".into())],
        },
        // Turn 5 plain assistant reply (neither tool_calls nor after_tool)
        CanonicalMessage {
            role: Role::Assistant,
            parts: vec![CanonicalPart::Text("4".into())],
        },
        CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("Thanks".into())],
        },
    ]
}

#[test]
fn v7_v11_deepseek_and_kimi_tool_loop_reasoning_content_fallback() {
    // 1. Always-thinking models (deepseek-reasoner, kimi-k2-thinking) and default-thinking Kimi models
    for model in [
        "deepseek-reasoner",
        "deepseek-ai/deepseek-r1",
        "kimi-k2-thinking",
        "kimi-k2.5",
        "kimi-k2.6",
        "kimi-k3",
        "kimi-for-coding",
    ] {
        let req = CanonicalRequest {
            model: model.into(),
            messages: sample_tool_loop_messages(),
            ..Default::default()
        };
        let out = encode_strict(&req);
        let msgs = out["messages"].as_array().unwrap();
        // msgs[1]: assistant with tool_calls -> " "
        assert_eq!(msgs[1]["reasoning_content"], " ", "model={model}");
        // msgs[3]: assistant immediately after tool -> " "
        assert_eq!(msgs[3]["reasoning_content"], " ", "model={model}");
        // msgs[5]: plain assistant reply after user -> no fake reasoning_content
        assert!(
            msgs[5].get("reasoning_content").is_none(),
            "plain non-tool assistant turn must not get fake reasoning_content on {model}: {msgs:#?}"
        );
    }

    // 2. deepseek-chat: injects fallback when thinking is enabled, omits when disabled or unset,
    //    and preserves real non-empty thinking verbatim.
    let mut ds_enabled = CanonicalRequest {
        model: "deepseek-chat".into(),
        messages: sample_tool_loop_messages(),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: None,
            effort: Some("high".into()),
        }),
        ..Default::default()
    };
    // Give the first tool turn an explicit thought to verify it is preserved
    ds_enabled.messages[1].parts.insert(
        0,
        CanonicalPart::Thinking {
            text: "let me inspect Cargo.toml".into(),
            signature: None,
            signature_protocol: None,
            sealed: None,
        },
    );
    let out_ds_on = encode_strict(&ds_enabled);
    assert_eq!(
        out_ds_on["messages"][1]["reasoning_content"],
        "let me inspect Cargo.toml"
    );
    assert_eq!(out_ds_on["messages"][3]["reasoning_content"], " ");
    assert!(out_ds_on["messages"][5].get("reasoning_content").is_none());

    let ds_disabled = CanonicalRequest {
        model: "deepseek-chat".into(),
        messages: sample_tool_loop_messages(),
        thinking: Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        }),
        ..Default::default()
    };
    let out_ds_off = encode_strict(&ds_disabled);
    assert!(out_ds_off["messages"][1].get("reasoning_content").is_none());
    assert!(out_ds_off["messages"][3].get("reasoning_content").is_none());

    // 3. Anthropic/Gemini-style Role::User wrapping ToolResult (with no user text) triggers after_tool
    let anth_style_req = CanonicalRequest {
        model: "kimi-k2.5".into(),
        messages: vec![
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("Run ls".into())],
            },
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![CanonicalPart::ToolCall {
                    id: "t1".into(),
                    name: "bash".into(),
                    arguments: json!({"cmd": "ls"}),
                    thought_signature: None,
                }],
            },
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::ToolResult {
                    call_id: "t1".into(),
                    name: Some("bash".into()),
                    content: "README.md".into(),
                    images: Vec::new(),
                    is_error: false,
                }],
            },
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![CanonicalPart::Text("Found README.md".into())],
            },
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("Great".into())],
            },
        ],
        ..Default::default()
    };
    let out_anth = encode_strict(&anth_style_req);
    assert_eq!(out_anth["messages"][1]["reasoning_content"], " ");
    assert_eq!(out_anth["messages"][3]["reasoning_content"], " ");
}

#[test]
fn v8_deepseek_sampling_max_tokens_pattern_escape_and_decode_thinking() {
    // 1. deepseek-reasoner omits temperature/top_p and defaults max_tokens to 32768
    let reasoner_req = CanonicalRequest {
        model: "deepseek-reasoner".into(),
        messages: vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("Solve this".into())],
        }],
        temperature: Some(0.2),
        top_p: Some(0.9),
        ..Default::default()
    };
    let out_r = encode_strict(&reasoner_req);
    assert_eq!(out_r["max_tokens"], 32_768);
    assert!(out_r.get("temperature").is_none());
    assert!(out_r.get("top_p").is_none());

    // Explicit max_tokens on deepseek-reasoner is respected
    let mut reasoner_explicit = reasoner_req.clone();
    reasoner_explicit.max_tokens = Some(8_000);
    assert_eq!(encode_strict(&reasoner_explicit)["max_tokens"], 8_000);

    // Plain non-thinking deepseek-chat keeps temperature/top_p and does NOT force 32768 max_tokens
    let plain_chat = CanonicalRequest {
        model: "deepseek-chat".into(),
        messages: reasoner_req.messages.clone(),
        temperature: Some(0.3),
        top_p: Some(0.8),
        ..Default::default()
    };
    let out_plain = encode_strict(&plain_chat);
    assert!(out_plain.get("max_tokens").is_none());
    assert_eq!(out_plain["temperature"], 0.3);
    assert_eq!(out_plain["top_p"], 0.8);

    // deepseek-chat with thinking enabled omits temperature/top_p and emits thinking + reasoning_effort
    let mut thinking_chat = plain_chat.clone();
    thinking_chat.thinking = Some(CanonicalThinking {
        enabled: true,
        budget_tokens: None,
        effort: Some("max".into()),
    });
    let out_th = encode_strict(&thinking_chat);
    assert!(out_th.get("temperature").is_none());
    assert!(out_th.get("top_p").is_none());
    assert_eq!(out_th["thinking"], json!({"type": "enabled"}));
    assert_eq!(out_th["reasoning_effort"], "high");

    // 2. Schema pattern \0 escape on deepseek* (handles odd/even backslashes, octal \07, and property named "pattern")
    let schema_req = CanonicalRequest {
        model: "deepseek-chat".into(),
        messages: reasoner_req.messages.clone(),
        tools: vec![CanonicalTool {
            name: "grep".into(),
            description: None,
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "pattern": r"^[^\0]+$"},
                    "escaped_backslash": {"type": "string", "pattern": r"^\\0+$"},
                    "odd_backslash": {"type": "string", "pattern": r"^\\\0+$"},
                    "octal": {"type": "string", "pattern": r"^\07+$"},
                    "pattern": {
                        "type": "string",
                        "pattern": r"^\0$",
                        "default": {"pattern": r"^\0$"}
                    }
                }
            }),
            strict: None,
            responses_shape: None,
        }],
        ..Default::default()
    };
    let out_schema = encode_strict(&schema_req);
    let props = &out_schema["tools"][0]["function"]["parameters"]["properties"];
    assert_eq!(props["path"]["pattern"], r"^[^\u0000]+$");
    assert_eq!(props["escaped_backslash"]["pattern"], r"^\\0+$");
    assert_eq!(props["odd_backslash"]["pattern"], r"^\\\u0000+$");
    assert_eq!(props["octal"]["pattern"], r"^\07+$");
    assert_eq!(props["pattern"]["pattern"], r"^\u0000$");
    // Non-schema literal inside `default` must remain untouched
    assert_eq!(props["pattern"]["default"]["pattern"], r"^\0$");

    // 3. decode_chat_thinking supports Qwen enable_thinking + thinking_budget and extra_body.google.thinking_config
    let qwen_in = json!({
        "model": "qwen3-coder-plus",
        "stream": true,
        "enable_thinking": true,
        "thinking_budget": 16000,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let ir_qwen = decode_strict(&qwen_in, "qwen3-coder-plus", true);
    assert_eq!(
        ir_qwen.thinking,
        Some(CanonicalThinking {
            enabled: true,
            budget_tokens: Some(16_000),
            effort: Some("high".into()),
        })
    );

    let qwen_off_in = json!({
        "model": "qwen3-coder-plus",
        "enable_thinking": false,
        "messages": [{"role": "user", "content": "hi"}]
    });
    assert_eq!(
        decode_strict(&qwen_off_in, "qwen3-coder-plus", false).thinking,
        Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        })
    );

    let google_eb_in = json!({
        "model": "gemini-3-pro",
        "extra_body": {
            "google": {
                "thinking_config": {
                    "include_thoughts": true,
                    "thinking_level": "high"
                }
            }
        },
        "messages": [{"role": "user", "content": "hi"}]
    });
    assert_eq!(
        decode_strict(&google_eb_in, "gemini-3-pro", false).thinking,
        Some(CanonicalThinking {
            enabled: true,
            budget_tokens: None,
            effort: Some("high".into()),
        })
    );

    let google_eb_off = json!({
        "model": "gemini-2.5-pro",
        "extra_body": {
            "google": {
                "thinking_config": {
                    "include_thoughts": false,
                    "thinking_budget": 128
                }
            }
        },
        "messages": [{"role": "user", "content": "hi"}]
    });
    assert_eq!(
        decode_strict(&google_eb_off, "gemini-2.5-pro", false).thinking,
        Some(CanonicalThinking {
            enabled: false,
            budget_tokens: Some(128),
            effort: None,
        })
    );
}

#[test]
fn v9_glm_thinking_switch_and_glm_5_3_always_thinks() {
    let user_msgs = vec![CanonicalMessage {
        role: Role::User,
        parts: vec![CanonicalPart::Text("hi".into())],
    }];

    // Toggle-only GLM / ChatGLM models emit thinking: {type: enabled | disabled}, never reasoning_effort
    for model in ["glm-4.7", "glm-5", "chatglm-4"] {
        let on = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: user_msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("high".into()),
            }),
            ..Default::default()
        });
        assert_eq!(on["thinking"], json!({"type": "enabled"}), "model={model}");
        assert!(on.get("reasoning_effort").is_none(), "model={model}");

        let off = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: user_msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        assert_eq!(
            off["thinking"],
            json!({"type": "disabled"}),
            "model={model}"
        );
        assert!(off.get("reasoning_effort").is_none(), "model={model}");
    }

    // glm-5.2 supports toggle + reasoning_effort (high | max)
    let glm52_max = encode_strict(&CanonicalRequest {
        model: "glm-5.2".into(),
        messages: user_msgs.clone(),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: None,
            effort: Some("max".into()),
        }),
        ..Default::default()
    });
    assert_eq!(
        glm52_max["thinking"],
        json!({"type": "enabled", "clear_thinking": false})
    );
    assert_eq!(glm52_max["reasoning_effort"], "max");
    let glm52_off = encode_strict(&CanonicalRequest {
        model: "glm-5.2".into(),
        messages: user_msgs.clone(),
        thinking: Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        }),
        ..Default::default()
    });
    assert_eq!(glm52_off["thinking"], json!({"type": "disabled"}));

    // glm-5.3* / glm-5.4* always think and take reasoning_effort (low | high | max)
    for model in [
        "glm-5.3",
        "glm-5.3-flash",
        "zai-org/glm-5.3",
        "zai-glm-5-3-flash",
        "z-ai/glm-5.4",
    ] {
        let on = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: user_msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("max".into()),
            }),
            ..Default::default()
        });
        assert_eq!(
            on["thinking"],
            json!({"type": "enabled", "clear_thinking": false}),
            "model={model}"
        );
        assert_eq!(on["reasoning_effort"], "max", "model={model}");

        let off = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: user_msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        assert!(
            off.get("thinking").is_none(),
            "glm-5.3+ family must never receive thinking.type=disabled: {off}"
        );
        assert!(off.get("reasoning_effort").is_none(), "model={model}");
    }
}

#[test]
fn v10_minimax_temperature_clamp_inline_think_and_m2_7_no_disabled() {
    let base_msgs = vec![CanonicalMessage {
        role: Role::User,
        parts: vec![CanonicalPart::Text("hi".into())],
    }];

    // 1. Temperature clamped strictly into (0.0, 1.0]
    for (raw_temp, expected) in [(0.0, 0.01), (-0.2, 0.01), (1.5, 1.0), (0.6, 0.6)] {
        let out = encode_strict(&CanonicalRequest {
            model: "MiniMax-M2.7".into(),
            messages: base_msgs.clone(),
            temperature: Some(raw_temp),
            ..Default::default()
        });
        assert_eq!(out["temperature"], json!(expected), "raw_temp={raw_temp}");
    }

    // 2. Interleaved <think> history prepended to assistant.content (both text+think and tool_call+think)
    let hist_req = CanonicalRequest {
        model: "minimax/MiniMax-M2.7".into(),
        messages: vec![
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("Check file".into())],
            },
            // Assistant turn with thinking + tool_calls and empty text -> content becomes "<think>...</think>\n\n"
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![
                    CanonicalPart::Thinking {
                        text: "need to read file".into(),
                        signature: None,
                        signature_protocol: None,
                        sealed: None,
                    },
                    CanonicalPart::ToolCall {
                        id: "c1".into(),
                        name: "read".into(),
                        arguments: json!({}),
                        thought_signature: None,
                    },
                ],
            },
            CanonicalMessage {
                role: Role::Tool,
                parts: vec![CanonicalPart::ToolResult {
                    call_id: "c1".into(),
                    name: Some("read".into()),
                    content: "ok".into(),
                    images: Vec::new(),
                    is_error: false,
                }],
            },
            // Assistant turn with thinking + text -> prepended inline
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![
                    CanonicalPart::Thinking {
                        text: "all clear".into(),
                        signature: None,
                        signature_protocol: None,
                        sealed: None,
                    },
                    CanonicalPart::Text("Done!".into()),
                ],
            },
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("Next".into())],
            },
        ],
        thinking: Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        }),
        ..Default::default()
    };
    let out_hist = encode_strict(&hist_req);
    assert_eq!(
        out_hist["messages"][1]["content"],
        "<think>need to read file</think>\n\n"
    );
    assert!(out_hist["messages"][1].get("reasoning_content").is_none());
    assert_eq!(
        out_hist["messages"][3]["content"],
        "<think>all clear</think>\n\nDone!"
    );
    assert!(out_hist["messages"][3].get("reasoning_content").is_none());
    // MiniMax-M2.7 / M3 never receives disabled thinking or reasoning_effort="none"
    assert!(out_hist.get("thinking").is_none());
    assert!(out_hist.get("reasoning_effort").is_none());
}
