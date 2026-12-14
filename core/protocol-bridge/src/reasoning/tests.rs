use serde_json::json;

use super::*;

#[test]
fn four_protocol_extract_inject_clamp_and_refusal() {
    assert_eq!(
        extract_inbound_reasoning_effort(
            ProtocolKind::OpenAiChat,
            &json!({"reasoning_effort": "HIGH"})
        ),
        Some("high".into())
    );
    assert_eq!(
        extract_inbound_reasoning_effort(
            ProtocolKind::OpenAiResponses,
            &json!({"reasoning": {"effort": "xhigh"}})
        ),
        Some("xhigh".into())
    );
    assert_eq!(
        extract_inbound_reasoning_effort(
            ProtocolKind::Anthropic,
            &json!({"thinking": {"type": "enabled", "budget_tokens": 8000}})
        ),
        Some("budget:8k".into())
    );
    assert_eq!(
        extract_inbound_reasoning_effort(
            ProtocolKind::Gemini,
            &json!({"generationConfig": {"thinkingConfig": {"thinkingLevel": "low"}}})
        ),
        Some("low".into())
    );

    let mut glm_chat = json!({"model": "z-ai/glm-5.3", "messages": []});
    inject_reasoning_effort(
        &mut glm_chat,
        ProtocolKind::OpenAiChat,
        "z-ai/glm-5.3",
        None,
        "high",
    );
    assert_eq!(glm_chat["reasoning_effort"], "high");
    assert_eq!(glm_chat["thinking"]["type"], "enabled");
    inject_reasoning_effort(
        &mut glm_chat,
        ProtocolKind::OpenAiChat,
        "z-ai/glm-5.3",
        None,
        "off",
    );
    assert!(glm_chat.get("thinking").is_none());
    assert!(glm_chat.get("reasoning_effort").is_none());

    let mut gem = json!({"contents": [], "generationConfig": {"maxOutputTokens": 8192}});
    inject_reasoning_effort(
        &mut gem,
        ProtocolKind::Gemini,
        "gemini-2.5-pro",
        Some(16000),
        "high",
    );
    assert_eq!(
        gem["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        16384
    );
    assert!(clamp_request_token_limits(
        ProtocolKind::Gemini,
        &mut gem,
        Some(4096),
        None
    ));
    assert_eq!(
        gem["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        4095
    );

    let err_body =
        br#"{"error":{"message":"Unsupported reasoning effort 'xhigh', supported values: low, medium, high"}}"#;
    assert_eq!(
        parse_effort_refusal_accepted(err_body, "xhigh"),
        Some(vec!["low".into(), "medium".into(), "high".into()])
    );
}

#[test]
fn openai_chat_inbound_reasoning_extracts_thinking_extra_body_qwen_and_google_configs() {
    let extract = |body: Value| extract_inbound_reasoning_effort(ProtocolKind::OpenAiChat, &body);

    // 1) thinking 对象（type / effort / budget_tokens）
    assert_eq!(
        extract(json!({"thinking": {"type": "disabled"}})),
        Some("off".into())
    );
    assert_eq!(
        extract(json!({"thinking": {"type": "adaptive"}})),
        Some("auto".into())
    );
    assert_eq!(
        extract(json!({"thinking": {"type": "enabled", "effort": "MAX"}})),
        Some("max".into())
    );
    assert_eq!(
        extract(json!({"thinking": {"type": "enabled", "budget_tokens": 12000}})),
        Some("budget:12k".into())
    );
    assert_eq!(
        extract(json!({"thinking": {"type": "enabled"}})),
        Some("auto".into())
    );
    assert_eq!(
        extract(json!({"thinking": {"effort": "medium"}})),
        Some("medium".into())
    );

    // 2) enable_thinking + thinking_budget（顶层 / extra_body / chat_template_kwargs）
    assert_eq!(
        extract(json!({"enable_thinking": false})),
        Some("off".into())
    );
    assert_eq!(
        extract(json!({"enable_thinking": true})),
        Some("auto".into())
    );
    assert_eq!(
        extract(json!({"enable_thinking": true, "thinking_budget": 6000})),
        Some("budget:6k".into())
    );
    assert_eq!(
        extract(json!({"enable_thinking": true, "thinking_budget": 0})),
        Some("auto".into())
    );
    assert_eq!(
        extract(json!({"extra_body": {"enable_thinking": true, "thinking_budget": 4000}})),
        Some("budget:4k".into())
    );
    assert_eq!(
        extract(json!({"chat_template_kwargs": {"enable_thinking": false}})),
        Some("off".into())
    );
    assert_eq!(
        extract(
            json!({"extra_body": {"chat_template_kwargs": {"enable_thinking": true, "thinking_budget": 8000}}})
        ),
        Some("budget:8k".into())
    );
    assert_eq!(
        extract(json!({"extra_body": {"thinking_budget": 0}})),
        Some("off".into())
    );

    // 3) extra_body.{reasoning_effort, reasoning.effort, thinking}
    assert_eq!(
        extract(json!({"extra_body": {"reasoning_effort": "low"}})),
        Some("low".into())
    );
    assert_eq!(
        extract(json!({"extra_body": {"reasoning": {"effort": "high"}}})),
        Some("high".into())
    );
    assert_eq!(
        extract(json!({"extra_body": {"thinking": {"type": "enabled", "budget_tokens": 16000}}})),
        Some("budget:16k".into())
    );

    // 4) extra_body.google.thinking_config / thinkingConfig（含顶层 google 兼容与 include_thoughts=false）
    assert_eq!(
        extract(json!({"extra_body": {"google": {"thinking_config": {"thinking_level": "HIGH"}}}})),
        Some("high".into())
    );
    assert_eq!(
        extract(json!({"extra_body": {"google": {"thinkingConfig": {"thinkingBudget": 8192}}}})),
        Some("budget:8k".into())
    );
    assert_eq!(
        extract(
            json!({"extra_body": {"google": {"thinking_config": {"include_thoughts": false, "thinking_level": "minimal"}}}})
        ),
        Some("off".into())
    );
    assert_eq!(
        extract(json!({"google": {"thinking_config": {"include_thoughts": true}}})),
        Some("auto".into())
    );
}

#[test]
fn safety_warnings_block_post_translation_effort_and_anthropic_rules() {
    assert!(should_skip_post_translation_effort(
        &["disabled:thinking_with_forced_tool_choice".into()],
        "high"
    ));
    assert!(!should_skip_post_translation_effort(
        &["disabled:thinking_with_forced_tool_choice".into()],
        "off"
    ));

    let mut forced = json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 4096,
        "temperature": 0.7,
        "tool_choice": {"type": "any"},
        "messages": [{"role": "user", "content": "hi"}]
    });
    inject_reasoning_effort(
        &mut forced,
        ProtocolKind::Anthropic,
        "claude-sonnet-4-6",
        None,
        "high",
    );
    assert!(forced.get("thinking").is_none());
    assert_eq!(forced["temperature"], 0.7);

    let mut c46 = json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 4096,
        "temperature": 0.5,
        "messages": [{"role": "user", "content": "hi"}]
    });
    inject_reasoning_effort(
        &mut c46,
        ProtocolKind::Anthropic,
        "claude-sonnet-4-6",
        None,
        "xhigh",
    );
    assert_eq!(c46["thinking"]["type"], "adaptive");
    assert_eq!(c46["output_config"]["effort"], "high");
    assert!(c46.get("temperature").is_none());
}

#[test]
fn openai_chat_off_only_sends_none_for_adaptive_models() {
    for adaptive in ["gpt-5.2", "gpt-5.3-codex", "gpt-6"] {
        let mut body = json!({"model": adaptive, "messages": []});
        inject_reasoning_effort(&mut body, ProtocolKind::OpenAiChat, adaptive, None, "off");
        assert_eq!(body["reasoning_effort"], "none", "for {adaptive}");
    }
    for non_adaptive in ["gpt-5", "gpt-5-codex", "gpt-5.2-pro", "o3"] {
        let mut body = json!({"model": non_adaptive, "messages": []});
        inject_reasoning_effort(
            &mut body,
            ProtocolKind::OpenAiChat,
            non_adaptive,
            None,
            "off",
        );
        assert!(body.get("reasoning_effort").is_none(), "for {non_adaptive}");
    }
}
