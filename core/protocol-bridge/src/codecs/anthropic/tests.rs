use super::{decode_request, encode_request};
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalThinking, CanonicalTool,
    FileSource, LossyMode, ProtocolKind, Role, SealedThinking, WarningSink,
};
use serde_json::json;

#[test]
fn v1_strips_claude_code_billing_header_across_system_shapes() {
    let make_turn = |cch: &str| {
        json!({
            "model": "claude-opus-4-6",
            "max_tokens": 1024,
            "system": [
                {
                    "type": "text",
                    "text": format!("x-anthropic-billing-header: cc_version=2.1.114.aff; cc_entrypoint=sdk-cli; cch={cch};")
                },
                {
                    "type": "text",
                    "text": "You are a Claude agent, built on Anthropic's Claude Agent SDK."
                },
                {
                    "type": "text",
                    "text": "Follow workspace rules."
                }
            ],
            "messages": [{"role": "user", "content": "hi"}]
        })
    };
    let mut w1 = WarningSink::new(LossyMode::Strict);
    let mut w2 = WarningSink::new(LossyMode::Strict);
    let r1 = decode_request(&make_turn("9ebf3"), "m", false, &mut w1).unwrap();
    let r2 = decode_request(&make_turn("0218c"), "m", false, &mut w2).unwrap();
    assert_eq!(r1.system, r2.system);
    assert_eq!(
        r1.system,
        vec![
            "You are a Claude agent, built on Anthropic's Claude Agent SDK.",
            "Follow workspace rules.",
        ]
    );

    // String system with inline billing header (no newline)
    let mut w = WarningSink::new(LossyMode::Strict);
    let inline_req = json!({
        "model": "m",
        "system": "x-anthropic-billing-header: cc_version=2.1.114.aff; cch=0218c;You are <it>.",
        "messages": [{"role": "user", "content": "hi"}]
    });
    let r_inline = decode_request(&inline_req, "m", false, &mut w).unwrap();
    assert_eq!(r_inline.system, vec!["You are <it>."]);

    // Block with leading billing line + newline(s)
    let multiline_req = json!({
        "model": "m",
        "system": [{"type": "text", "text": "x-anthropic-billing-header: cch=0218c;\n\nYou are it."}],
        "messages": [{"role": "user", "content": "hi"}]
    });
    let r_multi = decode_request(&multiline_req, "m", false, &mut w).unwrap();
    assert_eq!(r_multi.system, vec!["You are it."]);

    // System consisting solely of the billing line -> empty system
    let only_billing_req = json!({
        "model": "m",
        "system": [{"type": "text", "text": "x-anthropic-billing-header: cc_version=2.1.114.aff; cch=0218c;"}],
        "messages": [{"role": "user", "content": "hi"}]
    });
    let r_empty = decode_request(&only_billing_req, "m", false, &mut w).unwrap();
    assert!(r_empty.system.is_empty());

    // Mid-sentence mention, non-key=value prose, and user message content must remain untouched
    let keep_req = json!({
        "model": "m",
        "system": [
            {"type": "text", "text": "Rules mention x-anthropic-billing-header: cch=1; here"},
            {"type": "text", "text": "x-anthropic-billing-header: is documented above"}
        ],
        "messages": [{"role": "user", "content": "x-anthropic-billing-header: cch=1;"}]
    });
    let r_keep = decode_request(&keep_req, "m", false, &mut w).unwrap();
    assert_eq!(
        r_keep.system,
        vec![
            "Rules mention x-anthropic-billing-header: cch=1; here",
            "x-anthropic-billing-header: is documented above",
        ]
    );
    assert_eq!(
        r_keep.messages[0].parts,
        vec![CanonicalPart::Text(
            "x-anthropic-billing-header: cch=1;".into()
        )]
    );
}

#[test]
fn v2_deferred_tools_tool_search_references_and_inline_definitions() {
    let req_json = json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 1024,
        "tools": [
            {
                "name": "__deferred_tools_placeholder__",
                "description": "Reserved placeholder",
                "input_schema": {"type": "object", "properties": {}}
            },
            {
                "name": "DeferredToolPlaceholder",
                "description": "Legacy placeholder",
                "input_schema": {"type": "object", "properties": {}}
            },
            {
                "name": "mcp__gh__get_pr",
                "description": "Explicit top-level schema wins",
                "input_schema": {
                    "type": "object",
                    "properties": {"number": {"type": "integer"}},
                    "required": ["number"]
                }
            }
        ],
        "messages": [
            {
                "role": "system",
                "content": [
                    {
                        "type": "tool_addition",
                        "tool": {
                            "type": "tool_definition",
                            "definition": {
                                "name": "mcp__gh__get_pr",
                                "description": "Inline duplicate should not clobber explicit",
                                "input_schema": {"type": "object", "properties": {}}
                            }
                        }
                    },
                    {
                        "type": "tool_addition",
                        "tool": {
                            "name": "mcp__slack__post",
                            "description": "Post to channel",
                            "input_schema": {
                                "type": "object",
                                "properties": {"channel": {"type": "string"}}
                            }
                        }
                    }
                ]
            },
            {"role": "user", "content": [
                {"type": "text", "text": "Find and call GitHub and DB tools"},
                {"type": "tool_removal", "tool_name": "old_tool"},
                {"type": "tool_reference", "tool_name": "bare_msg_ref"}
            ]},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "ToolSearch", "input": {"query": "github"}},
                {"type": "tool_use", "id": "toolu_2", "name": "ToolSearch", "input": {"query": "db"}}
            ]},
            {"role": "user", "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": [
                        {"type": "tool_reference", "tool_name": "mcp__gh__get_pr"},
                        {"type": "tool_reference", "name": "mcp__slack__post"}
                    ]
                },
                {
                    "type": "tool_result",
                    "tool_use_id": "toolu_2",
                    "content": [
                        {
                            "type": "tool_definition",
                            "definition": {
                                "name": "mcp__db__query",
                                "description": "Run SQL query",
                                "input_schema": {
                                    "type": "object",
                                    "properties": {"sql": {"type": "string"}}
                                }
                            }
                        },
                        {
                            "type": "tool_definition",
                            "name": "mcp__db__ping",
                            "description": "Ping DB",
                            "input_schema": {"type": "object", "properties": {}}
                        }
                    ]
                }
            ]},
            {
                "role": "user",
                "content": [
                    {"type": "tool_removal", "tool_name": "mcp__db__ping"}
                ]
            }
        ]
    });

    let mut w = WarningSink::new(LossyMode::Strict);
    let req = decode_request(&req_json, "claude-sonnet-4-6", false, &mut w).unwrap();

    let tool_names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        tool_names,
        vec![
            "mcp__gh__get_pr",
            "mcp__slack__post",
            "mcp__db__query",
            "mcp__db__ping",
        ]
    );
    assert_eq!(
        req.tools[0].description.as_deref(),
        Some("Explicit top-level schema wins")
    );
    assert_eq!(req.tools[0].parameters["required"], json!(["number"]));

    // Metadata-only messages (system tool_addition & trailing tool_removal) produce no turns
    assert_eq!(req.messages.len(), 3);
    assert_eq!(
        req.messages[0].parts,
        vec![CanonicalPart::Text(
            "Find and call GitHub and DB tools".into()
        )]
    );
    match &req.messages[2].parts[0] {
        CanonicalPart::ToolResult { content, .. } => {
            assert_eq!(
                content,
                "Tool mcp__gh__get_pr is loaded and can be called now.\nTool mcp__slack__post is loaded and can be called now."
            );
        }
        other => panic!("expected ToolResult, got {other:?}"),
    }
    match &req.messages[2].parts[1] {
        CanonicalPart::ToolResult { content, .. } => {
            assert_eq!(
                content,
                "Tool mcp__db__query is loaded and can be called now.\nTool mcp__db__ping is loaded and can be called now."
            );
        }
        other => panic!("expected ToolResult, got {other:?}"),
    }
}

#[test]
fn v2_system_role_in_messages_hoisting_reminders_and_turn_effort() {
    let req_json = json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 4096,
        "system": "Top system.",
        "thinking": {"type": "enabled", "budget_tokens": 31999},
        "messages": [
            {
                "role": "system",
                "content": "x-anthropic-billing-header: cch=abc12;\nHoisted early system."
            },
            {
                "role": "system",
                "content": [],
                "output_config": {"effort": "low"}
            },
            {"role": "user", "content": "Hello"},
            {"role": "assistant", "content": "Hi there"},
            {
                "role": "system",
                "content": [{"type": "text", "text": "Mid-turn reminder."}],
                "output_config": {"effort": "high"}
            },
            {"role": "user", "content": "Continue"}
        ]
    });

    let mut w = WarningSink::new(LossyMode::Strict);
    let req = decode_request(&req_json, "claude-sonnet-4-6", false, &mut w).unwrap();
    assert_eq!(req.system, vec!["Top system.", "Hoisted early system."]);
    assert_eq!(req.messages.len(), 4);
    assert_eq!(req.messages[0].role, Role::User);
    assert_eq!(req.messages[1].role, Role::Assistant);
    assert_eq!(
        req.messages[2],
        CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text(
                "<system-reminder>\nMid-turn reminder.\n</system-reminder>".into()
            )],
        }
    );
    assert_eq!(req.messages[3].role, Role::User);
    // Latest per-turn output_config.effort ("high") wins over budget_tokens (31999 -> "xhigh")
    let th = req.thinking.expect("thinking must be present");
    assert!(th.enabled);
    assert_eq!(th.effort.as_deref(), Some("high"));

    // Without top-level `thinking`, per-turn output_config.effort alone must NOT enable thinking
    let no_think_json = json!({
        "model": "claude-sonnet-4-6",
        "messages": [
            {"role": "system", "content": "", "output_config": {"effort": "high"}},
            {"role": "user", "content": "Title"}
        ]
    });
    let no_think = decode_request(&no_think_json, "claude-sonnet-4-6", false, &mut w).unwrap();
    assert!(no_think.thinking.is_none());
    assert_eq!(no_think.messages.len(), 1);
}

#[test]
fn d3_v10_video_decoding_plain_text_document_and_strict_file_contract() {
    // 1. Decode `video` blocks (base64 default video/mp4, explicit media_type, and url)
    let video_req = json!({
        "model": "MiniMax-M2.7",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "video", "source": {"type": "base64", "data": "AAAA"}},
                {"type": "video", "source": {"type": "url", "media_type": "video/webm", "url": "https://example.com/v.webm"}}
            ]
        }]
    });
    let mut w = WarningSink::new(LossyMode::Strict);
    let decoded = decode_request(&video_req, "MiniMax-M2.7", false, &mut w).unwrap();
    assert_eq!(
        decoded.messages[0].parts,
        vec![
            CanonicalPart::File(FileSource::Base64 {
                media_type: "video/mp4".into(),
                data: "AAAA".into(),
                filename: None,
            }),
            CanonicalPart::File(FileSource::Url {
                media_type: Some("video/webm".into()),
                url: "https://example.com/v.webm".into(),
                filename: None,
            }),
        ]
    );

    // 2. Encode valid UTF-8 base64 `text/plain` natively as Anthropic text document in strict mode
    let plain_b64 = zenpie_plugins_kit::b64_encode(b"Hello, Anthropic plain text!\n");
    let txt_ir = CanonicalRequest {
        model: "claude-sonnet-4-6".into(),
        messages: vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::File(FileSource::Base64 {
                media_type: "text/plain; charset=utf-8".into(),
                data: plain_b64.trim_end_matches('=').to_string(),
                filename: Some("notes.txt".into()),
            })],
        }],
        ..Default::default()
    };
    let mut strict_w = WarningSink::new(LossyMode::Strict);
    let encoded_txt = encode_request(&txt_ir, &mut strict_w).unwrap();
    assert_eq!(
        encoded_txt["messages"][0]["content"][0],
        json!({
            "type": "document",
            "source": {
                "type": "text",
                "media_type": "text/plain",
                "data": "Hello, Anthropic plain text!\n"
            }
        })
    );
    assert!(strict_w.into_vec().is_empty());

    // 3. Unsupported binary attachment (`audio/wav` or foreign `file_id`) rejected in strict, degraded in best_effort
    for bad_src in [
        FileSource::Base64 {
            media_type: "audio/wav".into(),
            data: "UklGRg==".into(),
            filename: None,
        },
        FileSource::Url {
            media_type: Some("application/pdf".into()),
            url: "file-openai123".into(),
            filename: None,
        },
    ] {
        let bad_ir = CanonicalRequest {
            model: "claude-sonnet-4-6".into(),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::File(bad_src)],
            }],
            ..Default::default()
        };
        let mut sw = WarningSink::new(LossyMode::Strict);
        let err = encode_request(&bad_ir, &mut sw)
            .expect_err("strict mode must reject unsupported binary/foreign file");
        assert!(err.to_string().contains("degraded:file_attachment"));

        let mut bw = WarningSink::new(LossyMode::BestEffort);
        let ok = encode_request(&bad_ir, &mut bw).unwrap();
        assert_eq!(ok["messages"][0]["content"][0]["type"], "text");
        assert!(
            bw.into_vec()
                .iter()
                .any(|code| code == "degraded:file_attachment")
        );
    }
}

#[test]
fn d5_adaptive_claude_default_max_tokens_raised_while_explicit_preserved() {
    for (effort, expected_cap) in [
        ("low", 16_384u64),
        ("medium", 18_192),
        ("high", 32_192),
        ("xhigh", 36_192),
        ("max", 40_192),
    ] {
        let ir = CanonicalRequest {
            model: "claude-opus-4-7".into(),
            max_tokens: None,
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some(effort.into()),
            }),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("solve".into())],
            }],
            ..Default::default()
        };
        let mut w = WarningSink::new(LossyMode::Strict);
        let out = encode_request(&ir, &mut w).unwrap();
        assert_eq!(out["max_tokens"], json!(expected_cap), "effort={effort}");
        assert_eq!(out["thinking"]["type"], "adaptive");
    }

    // Explicit max_tokens must never be overridden
    let explicit_ir = CanonicalRequest {
        model: "claude-sonnet-4-6".into(),
        max_tokens: Some(2048),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: None,
            effort: Some("high".into()),
        }),
        messages: vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("solve".into())],
        }],
        ..Default::default()
    };
    let mut w = WarningSink::new(LossyMode::Strict);
    let out = encode_request(&explicit_ir, &mut w).unwrap();
    assert_eq!(out["max_tokens"], json!(2048));
}

#[test]
fn v3_thinking_off_rules_sonnet_5_5_opus_5_5_fable_and_always_thinking_models() {
    // 1. decode_request treats `between_tools` as enabled: false
    let mut w = WarningSink::new(LossyMode::Strict);
    let bt_req = json!({
        "model": "claude-sonnet-5-5",
        "thinking": {"type": "between_tools"},
        "messages": [{"role": "user", "content": "hi"}]
    });
    let decoded = decode_request(&bt_req, "claude-sonnet-5-5", false, &mut w).unwrap();
    assert_eq!(
        decoded.thinking,
        Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        })
    );

    let make_off_ir = |model: &str| CanonicalRequest {
        model: model.into(),
        thinking: Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        }),
        messages: vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("hi".into())],
        }],
        ..Default::default()
    };

    // 2. claude-sonnet-5-5 -> thinking: {"type": "between_tools"}
    for m in ["claude-sonnet-5-5", "claude-5.5-sonnet"] {
        let out = encode_request(&make_off_ir(m), &mut w).unwrap();
        assert_eq!(out["thinking"], json!({"type": "between_tools"}), "{m}");
    }

    // 3. claude-opus-5-5 / fable 5+ / mythos 5+ -> omit thinking, set output_config.effort = "low"
    for m in ["claude-opus-5-5", "claude-fable-5", "claude-mythos-5-1"] {
        let out = encode_request(&make_off_ir(m), &mut w).unwrap();
        assert!(out.get("thinking").is_none(), "{m}: {out}");
        assert_eq!(out["output_config"]["effort"], "low", "{m}");
    }

    // 4. Always-thinking non-Claude models -> omit thinking (no `disabled` 1210/2013 400)
    for m in [
        "glm-5.3",
        "z-ai/glm-5.3-flash",
        "z-ai/glm-6",
        "MiniMax-M2.5",
        "MiniMax-M2.7",
        "minimax/MiniMax-M3.1-Flash",
        "MiniMax-M4",
    ] {
        let out = encode_request(&make_off_ir(m), &mut w).unwrap();
        assert!(out.get("thinking").is_none(), "{m}: {out}");
    }
    // Base MiniMax-M3 supports toggle ["none", "high"] -> emits `thinking: {"type": "disabled"}`
    let out_m3 = encode_request(&make_off_ir("MiniMax-M3"), &mut w).unwrap();
    assert_eq!(out_m3["thinking"], json!({"type": "disabled"}));

    // 5. Standard Claude models -> thinking: {"type": "disabled"}
    let out_46 = encode_request(&make_off_ir("claude-sonnet-4-6"), &mut w).unwrap();
    assert_eq!(out_46["thinking"], json!({"type": "disabled"}));
}

#[test]
fn v7_v10_v11_v12_non_claude_anthropic_upstreams() {
    let mut w = WarningSink::new(LossyMode::BestEffort);

    // 1. DeepSeek `/anthropic`: defaults to thinking ON if omitted -> must emit `disabled` when !thinking_enabled,
    //    and must drop `redacted_thinking` (`SealedThinking`) to avoid HTTP 422.
    let ds_default_off = CanonicalRequest {
        model: "deepseek-chat".into(),
        thinking: None,
        messages: vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("title".into())],
        }],
        ..Default::default()
    };
    let ds_out1 = encode_request(&ds_default_off, &mut w).unwrap();
    assert_eq!(ds_out1["thinking"], json!({"type": "disabled"}));

    // DeepSeek with `redacted_thinking` + unsigned tool turn -> drops `redacted_thinking` and disables thinking
    let ds_sealed_tool = CanonicalRequest {
        model: "deepseek/deepseek-reasoner".into(),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: Some(8192),
            effort: Some("medium".into()),
        }),
        tools: vec![CanonicalTool {
            name: "ls".into(),
            description: None,
            parameters: json!({"type": "object", "properties": {}}),
            strict: None,
            responses_shape: None,
        }],
        messages: vec![
            CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("run".into())],
            },
            CanonicalMessage {
                role: Role::Assistant,
                parts: vec![
                    CanonicalPart::Thinking {
                        text: String::new(),
                        signature: None,
                        signature_protocol: Some(ProtocolKind::Anthropic),
                        sealed: Some(SealedThinking {
                            protocol: ProtocolKind::Anthropic,
                            raw: json!({"type": "redacted_thinking", "data": "enc_blob"}),
                        }),
                    },
                    CanonicalPart::ToolCall {
                        id: "call_1".into(),
                        name: "ls".into(),
                        arguments: json!({}),
                        thought_signature: None,
                    },
                ],
            },
            CanonicalMessage {
                role: Role::Tool,
                parts: vec![CanonicalPart::ToolResult {
                    call_id: "call_1".into(),
                    name: Some("ls".into()),
                    content: "ok".into(),
                    images: Vec::new(),
                    is_error: false,
                }],
            },
        ],
        ..Default::default()
    };
    let ds_out2 = encode_request(&ds_sealed_tool, &mut w).unwrap();
    assert_eq!(ds_out2["thinking"], json!({"type": "disabled"}));
    assert!(
        !ds_out2["messages"]
            .to_string()
            .contains("redacted_thinking"),
        "deepseek must never receive redacted_thinking: {ds_out2}"
    );

    // 2. MiniMax `/anthropic`: temperature clamped to (0.0, 1.0]
    for (in_temp, expected) in [(0.0, 0.01), (-0.3, 0.01), (0.4, 0.4), (1.5, 1.0)] {
        let mm_ir = CanonicalRequest {
            model: "MiniMax-M2.7".into(),
            temperature: Some(in_temp),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("hi".into())],
            }],
            ..Default::default()
        };
        let mm_out = encode_request(&mm_ir, &mut w).unwrap();
        assert_eq!(mm_out["temperature"], json!(expected), "in_temp={in_temp}");
    }

    // 3. Kimi `/anthropic`: locked sampling models omit temperature and top_p
    for m in [
        "kimi-k2.5",
        "kimi-k2.6",
        "kimi-k2-thinking",
        "kimi-k3",
        "kimi-for-coding",
        "moonshotai/kimi-k2.5",
    ] {
        let kimi_ir = CanonicalRequest {
            model: m.into(),
            temperature: Some(0.0),
            top_p: Some(0.9),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("hi".into())],
            }],
            ..Default::default()
        };
        let kimi_out = encode_request(&kimi_ir, &mut w).unwrap();
        assert!(kimi_out.get("temperature").is_none(), "{m}: {kimi_out}");
        assert!(kimi_out.get("top_p").is_none(), "{m}: {kimi_out}");
    }

    // 4. Qwen `/apps/anthropic`: never emits `thinking.display`
    let qwen_ir = CanonicalRequest {
        model: "qwen3-coder-plus".into(),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: Some(4096),
            effort: Some("low".into()),
        }),
        messages: vec![CanonicalMessage {
            role: Role::User,
            parts: vec![CanonicalPart::Text("code".into())],
        }],
        ..Default::default()
    };
    let qwen_out = encode_request(&qwen_ir, &mut w).unwrap();
    assert_eq!(qwen_out["thinking"]["type"], "enabled");
    assert!(qwen_out["thinking"].get("display").is_none());
}

#[test]
fn anthropic_usage_ephemeral_cache_creation_and_stream_zero_clobber() {
    use super::{StreamDecoder, decode_response};
    use crate::ir::{CanonicalStreamEvent, RequestMeta};

    let meta = RequestMeta {
        inbound_model: "claude-sonnet-4-6".into(),
        response_id: "msg_1".into(),
        ..Default::default()
    };
    let mut w = WarningSink::new(LossyMode::BestEffort);
    let resp = decode_response(
        &json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-6",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 120,
                "output_tokens": 45,
                "cache_read_input_tokens": 500,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 300,
                    "ephemeral_1h_input_tokens": 100
                }
            }
        }),
        &meta,
        &mut w,
    )
    .unwrap();
    assert_eq!(resp.usage.input_tokens, 120);
    assert_eq!(resp.usage.cached_tokens, Some(500));
    assert_eq!(resp.usage.cache_write_tokens, Some(400));

    // Stream: message_start carries cache_read/cache_creation, message_delta carries 0 -> must not clobber
    let mut dec = StreamDecoder::default();
    let _ = dec.decode_frame(&crate::codecs::SseFrame {
        event: Some("message_start".into()),
        data: json!({
            "type": "message_start",
            "message": {
                "id": "msg_s",
                "model": "claude-sonnet-4-6",
                "usage": {
                    "input_tokens": 120,
                    "output_tokens": 1,
                    "cache_read_input_tokens": 500,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 300,
                        "ephemeral_1h_input_tokens": 100
                    }
                }
            }
        })
        .to_string(),
    });
    let _ = dec.decode_frame(&crate::codecs::SseFrame {
        event: Some("message_delta".into()),
        data: json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn"},
            "usage": {
                "output_tokens": 60,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0
            }
        })
        .to_string(),
    });
    let stop_events = dec.decode_frame(&crate::codecs::SseFrame {
        event: Some("message_stop".into()),
        data: r#"{"type":"message_stop"}"#.into(),
    });
    let fin_usage = stop_events
        .into_iter()
        .find_map(|ev| match ev {
            CanonicalStreamEvent::Finish { usage, .. } => usage,
            _ => None,
        })
        .expect("finish usage");
    assert_eq!(fin_usage.input_tokens, 120);
    assert_eq!(fin_usage.output_tokens, 60);
    assert_eq!(fin_usage.cached_tokens, Some(500));
    assert_eq!(fin_usage.cache_write_tokens, Some(400));
}

#[test]
fn bounded_thinking_cache_respects_entry_and_byte_caps_and_40_char_chat_ids() {
    use super::thinking_cache::{MAX_CACHE_BYTES, MAX_CACHE_ENTRIES, ThinkingCache};
    use crate::ir::bound_chat_call_id;

    let mut cache = ThinkingCache::default();
    let long_anth_id = "toolu_0123456789abcdefghijklmnopqrstuvwxyz_long_id_55";
    assert!(long_anth_id.len() > 40);
    let truncated_chat_id = bound_chat_call_id(long_anth_id);
    assert_eq!(truncated_chat_id.len(), 40);

    cache.insert(
        &[long_anth_id.to_string()],
        &[CanonicalPart::Thinking {
            text: "Exact signed Claude thought.".into(),
            signature: Some("sig_long_id_1".into()),
            signature_protocol: Some(ProtocolKind::Anthropic),
            sealed: None,
        }],
    );
    let hit = cache
        .lookup(&[truncated_chat_id.as_str()], true, false)
        .expect("must match 40-char truncated OpenAI Chat tool_call_id");
    assert_eq!(
        hit,
        vec![CanonicalPart::Thinking {
            text: "Exact signed Claude thought.".into(),
            signature: Some("sig_long_id_1".into()),
            signature_protocol: Some(ProtocolKind::Anthropic),
            sealed: None,
        }]
    );

    // Flood beyond 128 entries and 120 KiB -> must stay strictly bounded
    let big_text = "x".repeat(2048);
    for idx in 0..200 {
        cache.insert(
            &[format!("toolu_cap_{idx}")],
            &[CanonicalPart::Thinking {
                text: big_text.clone(),
                signature: Some(format!("sig_{idx}")),
                signature_protocol: Some(ProtocolKind::Anthropic),
                sealed: None,
            }],
        );
        assert!(cache.len() <= MAX_CACHE_ENTRIES);
        assert!(cache.total_bytes() <= MAX_CACHE_BYTES);
    }
    assert!(
        cache
            .lookup(&[truncated_chat_id.as_str()], true, false)
            .is_none()
    );
    assert!(cache.lookup(&["toolu_cap_199"], true, false).is_some());
}

#[test]
fn adaptive_effort_parity_claude_4_6_xhigh_unset_effort_and_minimax_m3_base() {
    let encode = |model: &str, effort: Option<&str>| {
        let ir = CanonicalRequest {
            model: model.into(),
            messages: vec![CanonicalMessage {
                role: Role::User,
                parts: vec![CanonicalPart::Text("hi".into())],
            }],
            max_tokens: Some(512),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: effort.map(str::to_string),
            }),
            ..Default::default()
        };
        let mut w = WarningSink::new(LossyMode::Strict);
        encode_request(&ir, &mut w).unwrap()
    };
    // Claude 4.6 不支持 xhigh 但支持 max：上调为 max；4.7 原样保留 xhigh
    assert_eq!(
        encode("claude-sonnet-4-6", Some("xhigh"))["output_config"]["effort"],
        "max"
    );
    assert_eq!(
        encode("claude-opus-4-7", Some("xhigh"))["output_config"]["effort"],
        "xhigh"
    );
    // adaptive 未指定强度时不发 effort，交由厂商默认
    let unset = encode("claude-sonnet-4-6", None);
    assert_eq!(unset["thinking"]["type"], "adaptive");
    assert!(unset.get("output_config").is_none());
    // MiniMax-M3 基础版：仅 adaptive，无 effort / budget，且不因小 max_tokens 关闭思考
    let m3 = encode("MiniMax-M3", Some("high"));
    assert_eq!(m3["thinking"], json!({"type": "adaptive"}));
    assert!(m3.get("output_config").is_none());
}
