use super::encode_strict;
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalThinking, CanonicalTool, Role,
};
use serde_json::json;

#[test]
fn v11_kimi_locked_sampling_thinking_switch_and_moonshot_schema_sanitizer() {
    let msgs = vec![CanonicalMessage {
        role: Role::User,
        parts: vec![CanonicalPart::Text("hi".into())],
    }];

    // 1a. Locked sampling & thinking switch on Kimi K2.5 / K2.6 / For-Coding
    for model in ["kimi-k2.5", "kimi-k2.6", "kimi-for-coding"] {
        let out_on = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: msgs.clone(),
            temperature: Some(0.0),
            top_p: Some(0.9),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("high".into()),
            }),
            ..Default::default()
        });
        assert!(out_on.get("temperature").is_none(), "model={model}");
        assert!(out_on.get("top_p").is_none(), "model={model}");
        assert_eq!(
            out_on["thinking"],
            json!({"type": "enabled"}),
            "model={model}"
        );
        assert!(out_on.get("reasoning_effort").is_none(), "model={model}");

        let out_off = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: msgs.clone(),
            temperature: Some(0.6),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        assert!(out_off.get("temperature").is_none(), "model={model}");
        assert_eq!(
            out_off["thinking"],
            json!({"type": "disabled"}),
            "model={model}"
        );
        assert!(out_off.get("reasoning_effort").is_none(), "model={model}");
    }

    // 1b. Kimi K2.7+ / K3 / K3.1-pro emit reasoning_effort (preserving max) and locked sampling
    for (model, effort, expected) in [
        ("kimi-k3", "max", "max"),
        ("kimi-k3", "medium", "high"),
        ("moonshotai/kimi-k3.1-pro", "medium", "medium"),
        ("moonshotai/kimi-k3.1-pro", "max", "max"),
        ("kimi-k2.7-code", "medium", "high"),
        ("kimi-k2.7-code", "max", "max"),
    ] {
        let out_on = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: msgs.clone(),
            temperature: Some(0.0),
            top_p: Some(0.9),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some(effort.into()),
            }),
            ..Default::default()
        });
        assert!(out_on.get("temperature").is_none(), "model={model}");
        assert!(out_on.get("top_p").is_none(), "model={model}");
        assert_eq!(out_on["reasoning_effort"], expected, "model={model}");

        let out_off = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: msgs.clone(),
            temperature: Some(0.6),
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        // K2.7 在部分端点上是常开思考模型，关闭时不传 disabled；K3 传
        let expected_off = if model.starts_with("kimi-k2") {
            json!(null)
        } else {
            json!({"type": "disabled"})
        };
        assert_eq!(out_off["thinking"], expected_off, "model={model}");
        assert!(out_off.get("reasoning_effort").is_none(), "model={model}");
    }

    // kimi-k2-thinking also omits locked sampling; moonshot-v1-8k keeps sampling
    let out_k2_th = encode_strict(&CanonicalRequest {
        model: "kimi-k2-thinking".into(),
        messages: msgs.clone(),
        temperature: Some(0.2),
        top_p: Some(0.8),
        ..Default::default()
    });
    assert!(out_k2_th.get("temperature").is_none());
    assert!(out_k2_th.get("top_p").is_none());

    let out_v1 = encode_strict(&CanonicalRequest {
        model: "moonshot-v1-8k".into(),
        messages: msgs.clone(),
        temperature: Some(0.3),
        top_p: Some(0.8),
        ..Default::default()
    });
    assert_eq!(out_v1["temperature"], 0.3);
    assert_eq!(out_v1["top_p"], 0.8);

    // 2. Moonshot JSON Schema 3-rule sanitizer (enum/const type, untyped $ref inline + cycle guard, strip sibling type)
    let kimi_schema_req = CanonicalRequest {
        model: "kimi-k2.5".into(),
        messages: msgs,
        tools: vec![CanonicalTool {
            name: "complex_tool".into(),
            description: None,
            parameters: json!({
                "type": "object",
                "$defs": {
                    "TypedRecord": {
                        "type": "object",
                        "properties": {"id": {"const": 7}}
                    },
                    "UntypedUnion": {
                        "type": "object",
                        "anyOf": [
                            {"enum": ["fast", "deep"]},
                            {"type": "null"}
                        ]
                    },
                    "ChainedUnion": {
                        "$ref": "#/$defs/UntypedUnion"
                    },
                    "CyclicExpr": {
                        "anyOf": [
                            {"type": "string"},
                            {"type": "array", "items": {"$ref": "#/$defs/CyclicExpr"}}
                        ]
                    }
                },
                "properties": {
                    "str_enum": {"enum": [null, "a", "b"]},
                    "bool_const": {"const": true},
                    "int_enum": {"enum": [1, 2]},
                    "num_enum": {"enum": [1, 2.5]},
                    "arr_const": {"const": [1, 2]},
                    "obj_const": {"const": {"k": "v"}},
                    "typed_ref": {
                        "type": "object",
                        "$ref": "#/$defs/TypedRecord"
                    },
                    "union_ref": {
                        "type": "string",
                        "$ref": "#/$defs/ChainedUnion",
                        "description": "mode union"
                    },
                    " inline_anyof": {
                        "type": "string",
                        "anyOf": [{"type": "string"}, {"type": "integer"}]
                    },
                    "expr": {
                        "$ref": "#/$defs/CyclicExpr"
                    }
                }
            }),
            strict: None,
            responses_shape: None,
        }],
        ..Default::default()
    };
    let out_ks = encode_strict(&kimi_schema_req);
    let params = &out_ks["tools"][0]["function"]["parameters"];
    let props = &params["properties"];
    // Rule 1: enum / const type inference (skipping null when mixed with single non-null type)
    assert_eq!(props["str_enum"]["type"], "string");
    assert_eq!(props["bool_const"]["type"], "boolean");
    assert_eq!(props["int_enum"]["type"], "integer");
    assert_eq!(props["num_enum"]["type"], "number");
    assert_eq!(props["arr_const"]["type"], "array");
    assert_eq!(props["obj_const"]["type"], "object");
    assert_eq!(
        params["$defs"]["TypedRecord"]["properties"]["id"]["type"],
        "integer"
    );
    // Rule 3: sibling `type` removed beside `$ref` and `anyOf`
    assert!(props["typed_ref"].get("type").is_none());
    assert_eq!(props["typed_ref"]["$ref"], "#/$defs/TypedRecord");
    assert!(props[" inline_anyof"].get("type").is_none());
    // Rule 2: `$ref` to untyped `ChainedUnion -> UntypedUnion` inlined cleanly, keeping description & stripping sibling type
    assert!(props["union_ref"].get("$ref").is_none());
    assert!(props["union_ref"].get("type").is_none());
    assert_eq!(props["union_ref"]["description"], "mode union");
    assert_eq!(props["union_ref"]["anyOf"][0]["type"], "string");
    // Cyclic untyped `$ref` terminates cleanly with cycle guard and no remaining untyped `$ref`
    assert!(props["expr"].get("$ref").is_none());
    assert!(
        props["expr"]["anyOf"][1]["items"].get("$ref").is_none(),
        "cyclic untyped $ref must be broken cleanly: {}",
        props["expr"]
    );
}

#[test]
fn v12_qwen_enable_thinking_strictly_follows_decision_2() {
    let msgs = vec![CanonicalMessage {
        role: Role::User,
        parts: vec![CanonicalPart::Text("hi".into())],
    }];

    for model in ["qwen3-coder-plus", "qwq-32b", "qvq-max", "qwen/qwen3.8-max"] {
        // 1. stream == false: ALWAYS force enable_thinking = false and NEVER upgrade stream to true
        for th in [
            None,
            Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            Some(CanonicalThinking {
                enabled: true,
                budget_tokens: Some(16_000),
                effort: Some("high".into()),
            }),
        ] {
            let out = encode_strict(&CanonicalRequest {
                model: model.into(),
                messages: msgs.clone(),
                stream: false,
                thinking: th,
                ..Default::default()
            });
            assert_eq!(out["stream"], false, "must never upgrade stream on {model}");
            assert_eq!(out["enable_thinking"], false, "model={model}");
            assert!(out.get("thinking_budget").is_none(), "model={model}");
            assert!(out.get("reasoning_effort").is_none(), "model={model}");
        }

        // 2. stream == true + thinking enabled: enable_thinking = true + thinking_budget
        let stream_on = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: msgs.clone(),
            stream: true,
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: Some(12_345),
                effort: Some("high".into()),
            }),
            ..Default::default()
        });
        assert_eq!(stream_on["stream"], true);
        assert_eq!(stream_on["enable_thinking"], true);
        assert_eq!(stream_on["thinking_budget"], 12_345);
        assert!(stream_on.get("reasoning_effort").is_none());

        // 3. stream == true + thinking disabled: enable_thinking = false
        let stream_off = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: msgs.clone(),
            stream: true,
            thinking: Some(CanonicalThinking {
                enabled: false,
                budget_tokens: None,
                effort: None,
            }),
            ..Default::default()
        });
        assert_eq!(stream_off["stream"], true);
        assert_eq!(stream_off["enable_thinking"], false);
        assert!(stream_off.get("thinking_budget").is_none());
        assert!(stream_off.get("reasoning_effort").is_none());
    }
}

#[test]
fn v6_gemini_openai_compat_extra_body_thinking_config() {
    let msgs = vec![CanonicalMessage {
        role: Role::User,
        parts: vec![CanonicalPart::Text("hi".into())],
    }];

    // Gemini 3.0 Pro: minimal -> low, medium -> high, xhigh -> high; disabled -> include_thoughts=false, level=low
    for (eff, expected_level) in [("minimal", "low"), ("medium", "high"), ("xhigh", "high")] {
        let out = encode_strict(&CanonicalRequest {
            model: "gemini-3-pro".into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some(eff.into()),
            }),
            ..Default::default()
        });
        assert!(out.get("reasoning_effort").is_none());
        assert_eq!(
            out["extra_body"]["google"]["thinking_config"],
            json!({"include_thoughts": true, "thinking_level": expected_level})
        );
    }
    let g3_off = encode_strict(&CanonicalRequest {
        model: "gemini-3-pro".into(),
        messages: msgs.clone(),
        thinking: Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        }),
        ..Default::default()
    });
    assert!(g3_off.get("reasoning_effort").is_none());
    assert_eq!(
        g3_off["extra_body"]["google"]["thinking_config"],
        json!({"include_thoughts": false, "thinking_level": "low"})
    );

    // Gemini 3 Flash: supports minimal and medium; disabled -> level=minimal
    let g3_flash = encode_strict(&CanonicalRequest {
        model: "gemini-3-flash".into(),
        messages: msgs.clone(),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: None,
            effort: Some("minimal".into()),
        }),
        ..Default::default()
    });
    assert_eq!(
        g3_flash["extra_body"]["google"]["thinking_config"],
        json!({"include_thoughts": true, "thinking_level": "minimal"})
    );

    // Gemini 3.1 Pro & Gemini 4 Pro: support medium, clamp xhigh/max -> high (never xhigh)
    for model in ["gemini-3.1-pro", "gemini-4-pro"] {
        let med = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("medium".into()),
            }),
            ..Default::default()
        });
        assert_eq!(
            med["extra_body"]["google"]["thinking_config"]["thinking_level"],
            "medium"
        );

        let xh = encode_strict(&CanonicalRequest {
            model: model.into(),
            messages: msgs.clone(),
            thinking: Some(CanonicalThinking {
                enabled: true,
                budget_tokens: None,
                effort: Some("xhigh".into()),
            }),
            ..Default::default()
        });
        assert_eq!(
            xh["extra_body"]["google"]["thinking_config"]["thinking_level"],
            "high"
        );
    }

    // Gemini 2.5 budget clamping: 2.5-pro [128, 32768] (disabled=128), flash-lite [512, 24576] (disabled=0), flash [1, 24576]
    let g25_pro_low = encode_strict(&CanonicalRequest {
        model: "gemini-2.5-pro".into(),
        messages: msgs.clone(),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: Some(64),
            effort: None,
        }),
        ..Default::default()
    });
    assert_eq!(
        g25_pro_low["extra_body"]["google"]["thinking_config"],
        json!({"include_thoughts": true, "thinking_budget": 128})
    );
    let g25_pro_off = encode_strict(&CanonicalRequest {
        model: "gemini-2.5-pro".into(),
        messages: msgs.clone(),
        thinking: Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        }),
        ..Default::default()
    });
    assert_eq!(
        g25_pro_off["extra_body"]["google"]["thinking_config"],
        json!({"include_thoughts": false, "thinking_budget": 128})
    );

    let g25_lite = encode_strict(&CanonicalRequest {
        model: "gemini-2.5-flash-lite".into(),
        messages: msgs.clone(),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: Some(100),
            effort: None,
        }),
        ..Default::default()
    });
    assert_eq!(
        g25_lite["extra_body"]["google"]["thinking_config"],
        json!({"include_thoughts": true, "thinking_budget": 512})
    );
    let g25_lite_high = encode_strict(&CanonicalRequest {
        model: "gemini-2.5-flash-lite".into(),
        messages: msgs.clone(),
        thinking: Some(CanonicalThinking {
            enabled: true,
            budget_tokens: Some(50_000),
            effort: None,
        }),
        ..Default::default()
    });
    assert_eq!(
        g25_lite_high["extra_body"]["google"]["thinking_config"],
        json!({"include_thoughts": true, "thinking_budget": 24_576})
    );
    let g25_flash_off = encode_strict(&CanonicalRequest {
        model: "gemini-2.5-flash".into(),
        messages: msgs,
        thinking: Some(CanonicalThinking {
            enabled: false,
            budget_tokens: None,
            effort: None,
        }),
        ..Default::default()
    });
    assert_eq!(
        g25_flash_off["extra_body"]["google"]["thinking_config"],
        json!({"include_thoughts": false, "thinking_budget": 0})
    );
}
