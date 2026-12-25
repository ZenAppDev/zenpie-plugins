use serde_json::json;

use super::*;

fn inject_reasoning_effort(
    body: &mut Value,
    target_protocol: ProtocolKind,
    model_id: &str,
    max_output: Option<u64>,
    effort: &str,
) -> bool {
    inject_reasoning_effort_with_caps(body, target_protocol, model_id, max_output, effort, None)
}

fn inject_reasoning_effort_with_caps(
    body: &mut Value,
    target_protocol: ProtocolKind,
    model_id: &str,
    max_output: Option<u64>,
    effort: &str,
    model_capabilities: Option<&Value>,
) -> bool {
    inject_reasoning_effort_detailed(
        body,
        target_protocol,
        model_id,
        max_output,
        effort,
        model_capabilities,
        false,
    )
    .applied
}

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
    // Claude 4.6 支持 max 不支持 xhigh：上调为 max
    assert_eq!(c46["output_config"]["effort"], "max");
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

#[test]
fn model_caps_snap_to_nearest_level_tie_goes_up_and_never_none() {
    let snap = |eff: &str, levels: Value| {
        let mut body = json!({"model": "gpt-5.2", "messages": []});
        let caps = json!({ "reasoning_efforts": levels });
        inject_reasoning_effort_with_caps(
            &mut body,
            ProtocolKind::OpenAiChat,
            "gpt-5.2",
            None,
            eff,
            Some(&caps),
        );
        body["reasoning_effort"].clone()
    };
    assert_eq!(snap("medium", json!(["low", "high", "max"])), "high");
    assert_eq!(snap("xhigh", json!(["high", "max"])), "max");
    assert_eq!(snap("max", json!(["low", "medium", "high"])), "high");
    assert_eq!(snap("minimal", json!(["none", "low", "high"])), "low");
    assert_eq!(snap("low", json!(["none", "high"])), "high");
}

#[test]
fn kimi_k2_7_and_newer_keep_reasoning_effort_older_k2_drop_it() {
    for model in ["kimi-k2.7-code", "moonshotai/kimi-k2.7", "kimi-k3.1-pro"] {
        let mut body = json!({"model": model, "messages": [], "thinking": {"type": "enabled"}});
        inject_reasoning_effort(&mut body, ProtocolKind::OpenAiChat, model, None, "high");
        assert_eq!(body["reasoning_effort"], "high", "for {model}");
        assert!(body.get("thinking").is_none(), "for {model}");
    }
    for model in ["kimi-k2", "kimi-k2-0905-preview", "kimi-k2-thinking"] {
        let mut body = json!({"model": model, "messages": [], "reasoning_effort": "low"});
        inject_reasoning_effort(&mut body, ProtocolKind::OpenAiChat, model, None, "high");
        assert!(body.get("reasoning_effort").is_none(), "for {model}");
    }
}

#[test]
fn kimi_k2_7_effort_follows_host_caps_and_off_never_disables() {
    let listed = json!({"reasoning_efforts": ["low", "high", "max"]});
    let unlisted = json!({"reasoning": true});
    for (caps, kept) in [
        (Some(&listed), true),
        (Some(&unlisted), false),
        (None, true),
    ] {
        let mut body = json!({"model": "kimi-k2.7", "messages": []});
        inject_reasoning_effort_with_caps(
            &mut body,
            ProtocolKind::OpenAiChat,
            "kimi-k2.7",
            None,
            "high",
            caps,
        );
        assert_eq!(
            body.get("reasoning_effort").is_some(),
            kept,
            "caps {caps:?}"
        );
    }
    // K3 不受宿主档位影响
    let mut k3 = json!({"model": "kimi-k3", "messages": []});
    inject_reasoning_effort_with_caps(
        &mut k3,
        ProtocolKind::OpenAiChat,
        "kimi-k3",
        None,
        "high",
        Some(&unlisted),
    );
    assert_eq!(k3["reasoning_effort"], "high");
    // 关闭：K2.7 不传 disabled，K3 传
    let mut off = json!({"model": "kimi-k2.7", "messages": [], "reasoning_effort": "high"});
    inject_reasoning_effort(&mut off, ProtocolKind::OpenAiChat, "kimi-k2.7", None, "off");
    assert!(off.get("reasoning_effort").is_none() && off.get("thinking").is_none());
    let mut off3 = json!({"model": "kimi-k3", "messages": []});
    inject_reasoning_effort(&mut off3, ProtocolKind::OpenAiChat, "kimi-k3", None, "off");
    assert_eq!(off3["thinking"]["type"], "disabled");
}

#[test]
fn off_sends_none_when_host_caps_declare_none() {
    let caps = json!({"reasoning_efforts": ["none", "low", "high"]});
    let mut chat = json!({"model": "acme-reasoner", "messages": []});
    inject_reasoning_effort_with_caps(
        &mut chat,
        ProtocolKind::OpenAiChat,
        "acme-reasoner",
        None,
        "off",
        Some(&caps),
    );
    assert_eq!(chat["reasoning_effort"], "none");
    let mut resp = json!({"model": "acme-reasoner", "input": []});
    inject_reasoning_effort_with_caps(
        &mut resp,
        ProtocolKind::OpenAiResponses,
        "acme-reasoner",
        None,
        "off",
        Some(&caps),
    );
    assert_eq!(resp["reasoning"]["effort"], "none");

    // 无 caps 声明时仍按模型名判断，未知模型不发 none
    let mut chat_plain = json!({"model": "acme-reasoner", "messages": []});
    inject_reasoning_effort(
        &mut chat_plain,
        ProtocolKind::OpenAiChat,
        "acme-reasoner",
        None,
        "off",
    );
    assert!(chat_plain.get("reasoning_effort").is_none());
    let mut resp_plain = json!({"model": "acme-reasoner", "input": []});
    inject_reasoning_effort(
        &mut resp_plain,
        ProtocolKind::OpenAiResponses,
        "acme-reasoner",
        None,
        "off",
    );
    assert!(resp_plain.get("reasoning").is_none());
}

#[test]
fn anthropic_inbound_effort_requires_thinking_and_reads_turn_effort() {
    let extract = |body: Value| extract_inbound_reasoning_effort(ProtocolKind::Anthropic, &body);
    // Claude Code 标题请求：只有 output_config.effort，无 thinking
    assert_eq!(extract(json!({"output_config": {"effort": "high"}})), None);
    assert_eq!(
        extract(
            json!({"thinking": {"type": "between_tools"}, "output_config": {"effort": "high"}})
        ),
        Some("off".into())
    );
    assert_eq!(
        extract(json!({"thinking": {"type": "disabled"}, "output_config": {"effort": "high"}})),
        Some("off".into())
    );
    assert_eq!(
        extract(json!({"thinking": {"type": "adaptive"}, "output_config": {"effort": "max"}})),
        Some("max".into())
    );
    // 顶层缺省时取最后一条携带 output_config.effort 的消息
    let turn = json!({
        "thinking": {"type": "enabled", "budget_tokens": 31999},
        "messages": [
            {"role": "system", "content": "x", "output_config": {"effort": "low"}},
            {"role": "user", "content": "hi"},
            {"role": "system", "content": "y", "output_config": {"effort": "high"}},
            {"role": "user", "content": "again"}
        ]
    });
    assert_eq!(extract(turn), Some("high".into()));
    assert_eq!(
        extract(json!({"thinking": {"type": "adaptive"}, "messages": []})),
        Some("auto".into())
    );
}

#[test]
fn minimax_m3_base_enables_adaptive_without_effort_or_budget() {
    for model in ["MiniMax-M3", "minimax/minimax-m3"] {
        let mut body = json!({
            "model": model,
            "max_tokens": 512,
            "output_config": {"effort": "high"},
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(inject_reasoning_effort(
            &mut body,
            ProtocolKind::Anthropic,
            model,
            None,
            "high"
        ));
        assert_eq!(body["thinking"], json!({"type": "adaptive"}), "for {model}");
        assert!(body["output_config"].get("effort").is_none(), "for {model}");

        inject_reasoning_effort(&mut body, ProtocolKind::Anthropic, model, None, "off");
        assert_eq!(body["thinking"], json!({"type": "disabled"}), "for {model}");
    }
}
