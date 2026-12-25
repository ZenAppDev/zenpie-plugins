use serde_json::json;

use crate::codecs::format_sse;
use crate::ir::{ProtocolKind, unwrap_foreign_signature, wrap_foreign_signature};
use crate::translate_response_non_stream_pure;
use crate::ws_emulate::same_proto::prepare_same_protocol_pure_with_url;

use super::fixtures::{parse_sse_json_events, sample_meta_json, xlat_req, xlat_resp_sse};

#[test]
fn openai_chat_pi_to_anthropic_deepseek_and_claude_multi_turn_thinking_and_switch_isolation() {
    // (a) OpenAI Chat (`pi`) <-> Anthropic (`deepseek-v4.1-flash`) multi-turn tool loop without `extra_content`:
    //     must keep `content[].thinking` and `thinking: {type: "enabled"}` with zero unsigned/missing_sig warnings!
    let pi_turn2_deepseek = json!({
        "model": "deepseek-v4.1-flash",
        "reasoning_effort": "high",
        "tools": [{
            "type": "function",
            "function": {
                "name": "bash",
                "parameters": { "type": "object", "properties": { "cmd": { "type": "string" } } }
            }
        }],
        "messages": [
            { "role": "user", "content": "Check cargo version" },
            {
                "role": "assistant",
                "content": null,
                "reasoning_content": "I will run cargo --version via bash.",
                "tool_calls": [{
                    "id": "call_pi_ds_1",
                    "type": "function",
                    "function": { "name": "bash", "arguments": "{\"cmd\":\"cargo --version\"}" }
                }]
            },
            { "role": "tool", "tool_call_id": "call_pi_ds_1", "content": "cargo 1.100.1" }
        ]
    });
    let (ds_req, _, ds_warnings) = xlat_req(
        ProtocolKind::OpenAiChat,
        ProtocolKind::Anthropic,
        &pi_turn2_deepseek,
        "deepseek-v4.1-flash",
        true,
    )
    .expect("pi OpenAI Chat -> Anthropic deepseek-v4.1-flash");
    assert!(
        !ds_warnings
            .iter()
            .any(|w| w == "dropped:thinking.unsigned_block"
                || w == "disabled:thinking_missing_history_signature"),
        "unexpected warnings on deepseek-v4.1-flash tool turn: {ds_warnings:?}"
    );
    assert_eq!(ds_req["thinking"]["type"], "enabled");
    assert_eq!(
        ds_req["messages"][1]["content"][0],
        json!({
            "type": "thinking",
            "thinking": "I will run cargo --version via bash.",
            "signature": ""
        })
    );

    // Also verify DeepSeek `/anthropic` warm cache when client strips `reasoning_content` completely
    let ds_turn1_resp = json!({
        "id": "msg_ds_1",
        "type": "message",
        "role": "assistant",
        "model": "deepseek-v4.1-flash",
        "content": [
            { "type": "thinking", "thinking": "DeepSeek cached unsigned thought.", "signature": "" },
            { "type": "tool_use", "id": "call_ds_cached_1", "name": "bash", "input": { "cmd": "ls" } }
        ],
        "stop_reason": "tool_use",
        "usage": { "input_tokens": 20, "output_tokens": 12 }
    });
    let _ = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "deepseek-v4.1-flash",
            "request_meta": sample_meta_json("deepseek-v4.1-flash", false),
        }),
        200,
        &serde_json::to_vec(&ds_turn1_resp).unwrap(),
    )
    .expect("DeepSeek Anthropic -> Chat");
    let ds_stripped_turn2 = json!({
        "model": "deepseek-v4.1-flash",
        "reasoning_effort": "high",
        "tools": [{ "type": "function", "function": { "name": "bash", "parameters": { "type": "object" } } }],
        "messages": [
            { "role": "user", "content": "List files" },
            {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_ds_cached_1",
                    "type": "function",
                    "function": { "name": "bash", "arguments": "{\"cmd\":\"ls\"}" }
                }]
            },
            { "role": "tool", "tool_call_id": "call_ds_cached_1", "content": "Cargo.toml" }
        ]
    });
    let (ds_cached_out, _, ds_cached_warn) = xlat_req(
        ProtocolKind::OpenAiChat,
        ProtocolKind::Anthropic,
        &ds_stripped_turn2,
        "deepseek-v4.1-flash",
        true,
    )
    .expect("DeepSeek stripped Turn 2");
    assert!(ds_cached_warn.is_empty(), "{ds_cached_warn:?}");
    assert_eq!(ds_cached_out["thinking"]["type"], "enabled");
    assert_eq!(
        ds_cached_out["messages"][1]["content"][0]["thinking"],
        "DeepSeek cached unsigned thought."
    );

    // (b.1) Stateless `extra_content` wire round-trip: `OpenAI Chat <-> Anthropic (claude-sonnet-4-6)`
    //       1) Verify Turn 1 non-streaming & SSE carry `zp_sig:anthropic:<sig>` without `dropped:thinking.signature`
    let anth_turn1_resp = json!({
        "id": "msg_c46_1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-6",
        "content": [
            { "type": "thinking", "thinking": "Inspecting src/main.rs.", "signature": "sig_claude_wire_only" },
            { "type": "tool_use", "id": "toolu_01999999999999999999999999999999999999999999", "name": "read", "input": { "path": "src/main.rs" } }
        ],
        "stop_reason": "tool_use",
        "usage": { "input_tokens": 50, "output_tokens": 25 }
    });
    let (raw_turn1_body, raw_turn1_warnings) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-6",
            "lossy_mode": "best_effort",
            "request_meta": sample_meta_json("claude-sonnet-4-6", false),
        }),
        200,
        &serde_json::to_vec(&anth_turn1_resp).unwrap(),
    )
    .expect("Anthropic -> OpenAI Chat non-stream");
    assert!(
        !raw_turn1_warnings
            .iter()
            .any(|w| w == "dropped:thinking.signature"),
        "preserved signature must not warn dropped:thinking.signature: {raw_turn1_warnings:?}",
    );
    let chat_turn1: serde_json::Value = serde_json::from_slice(&raw_turn1_body).unwrap();
    let wire_tc_id = chat_turn1["choices"][0]["message"]["tool_calls"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(wire_tc_id.len(), 40);
    let wire_wrapped_sig = chat_turn1["choices"][0]["message"]["tool_calls"][0]["extra_content"]
        ["google"]["thought_signature"]
        .as_str()
        .expect("extra_content.google.thought_signature on Chat tool_call")
        .to_string();
    assert!(wire_wrapped_sig.starts_with("zp_sig:anthropic:"));

    // Also verify streaming SSE carries `zp_sig:anthropic:*` on `tool_calls[0].extra_content`
    let mut anth_sse = Vec::new();
    anth_sse.extend_from_slice(&format_sse(
        Some("message_start"),
        &json!({"type":"message_start","message":{"id":"msg_s46","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":1}}}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("content_block_start"),
        &json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("content_block_delta"),
        &json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Streamed Claude thought."}}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("content_block_delta"),
        &json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig_part_A_"}}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("content_block_delta"),
        &json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig_part_B"}}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("content_block_stop"),
        &json!({"type":"content_block_stop","index":0}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("content_block_start"),
        &json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_stream_pi_stripped_1","name":"read","input":{}}}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("content_block_delta"),
        &json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"Cargo.toml\"}"}}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("content_block_stop"),
        &json!({"type":"content_block_stop","index":1}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("message_delta"),
        &json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}).to_string(),
    ));
    anth_sse.extend_from_slice(&format_sse(
        Some("message_stop"),
        r#"{"type":"message_stop"}"#,
    ));
    let chat_sse = xlat_resp_sse(
        ProtocolKind::Anthropic,
        ProtocolKind::OpenAiChat,
        &anth_sse,
        "claude-sonnet-4-6",
    );
    let chat_sse_events = parse_sse_json_events(&chat_sse);
    let stream_wrapped_sig = chat_sse_events
        .iter()
        .find_map(|(_, v)| {
            v["choices"][0]["delta"]["tool_calls"][0]["extra_content"]["google"]["thought_signature"]
                .as_str()
                .map(str::to_string)
        })
        .expect("Chat SSE must emit zp_sig:anthropic:* on tool_call start");
    assert_eq!(
        unwrap_foreign_signature(&stream_wrapped_sig),
        Some((ProtocolKind::Anthropic, "sig_part_A_sig_part_B".into()))
    );

    //       2) Cold-instance wire round-trip (fresh uncached call_id + extra_content)
    let cold_sig = wrap_foreign_signature(ProtocolKind::Anthropic, "sig_cold_wire_1");
    let chat_turn2_cold = json!({
        "model": "claude-sonnet-4-6",
        "reasoning_effort": "high",
        "tools": [{ "type": "function", "function": { "name": "read", "parameters": { "type": "object" } } }],
        "messages": [
            { "role": "user", "content": "Read file" },
            {
                "role": "assistant",
                "content": null,
                "reasoning_content": "Cold wire thought.",
                "tool_calls": [{
                    "id": "call_uncached_cold_wire_99",
                    "type": "function",
                    "function": { "name": "read", "arguments": "{}" },
                    "extra_content": { "google": { "thought_signature": cold_sig } }
                }]
            },
            { "role": "tool", "tool_call_id": "call_uncached_cold_wire_99", "content": "ok" }
        ]
    });
    let (claude_cold_req, _, cold_warnings) = xlat_req(
        ProtocolKind::OpenAiChat,
        ProtocolKind::Anthropic,
        &chat_turn2_cold,
        "claude-sonnet-4-6",
        true,
    )
    .expect("cold wire OpenAI Chat -> Claude 4.6");
    assert!(cold_warnings.is_empty(), "cold warnings: {cold_warnings:?}");
    assert_eq!(claude_cold_req["thinking"]["type"], "adaptive");
    assert_eq!(
        claude_cold_req["messages"][1]["content"][0],
        json!({
            "type": "thinking",
            "thinking": "Cold wire thought.",
            "signature": "sig_cold_wire_1"
        })
    );

    // (b.2) Warm tool-call cache: client (`pi`) strips BOTH `extra_content` AND `reasoning_content`!
    //       Tests both streamed `toolu_stream_pi_stripped_1` and 40-char truncated `wire_tc_id`.
    for (tc_id, expected_text, expected_sig) in [
        (
            "toolu_stream_pi_stripped_1",
            "Streamed Claude thought.",
            "sig_part_A_sig_part_B",
        ),
        (
            wire_tc_id.as_str(),
            "Inspecting src/main.rs.",
            "sig_claude_wire_only",
        ),
    ] {
        let pi_stripped_turn2 = json!({
            "model": "claude-sonnet-4-6",
            "reasoning_effort": "high",
            "tools": [{ "type": "function", "function": { "name": "read", "parameters": { "type": "object" } } }],
            "messages": [
                { "role": "user", "content": "Read file" },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": tc_id,
                        "type": "function",
                        "function": { "name": "read", "arguments": "{\"path\":\"Cargo.toml\"}" }
                    }]
                },
                { "role": "tool", "tool_call_id": tc_id, "content": "[package]" }
            ]
        });
        let (claude_cached_req, _, cached_warnings) = xlat_req(
            ProtocolKind::OpenAiChat,
            ProtocolKind::Anthropic,
            &pi_stripped_turn2,
            "claude-sonnet-4-6",
            true,
        )
        .expect("warm cache OpenAI Chat -> Claude 4.6");
        assert!(
            cached_warnings.is_empty(),
            "warm cache must restore thinking with zero warnings ({tc_id}): {cached_warnings:?}"
        );
        assert_eq!(claude_cached_req["thinking"]["type"], "adaptive");
        assert_eq!(
            claude_cached_req["messages"][1]["content"][0],
            json!({
                "type": "thinking",
                "thinking": expected_text,
                "signature": expected_sig
            })
        );
    }

    // (c) Mid-conversation provider switch: Turn 2 carrying `zp_sig:anthropic:*` MUST NOT leak to any upstream!
    for (target_proto, target_model) in [
        (ProtocolKind::OpenAiChat, "gpt-5.4"),
        (ProtocolKind::OpenAiChat, "gemini-2.5-pro"),
        (ProtocolKind::OpenAiResponses, "gpt-5.4"),
        (ProtocolKind::Gemini, "gemini-2.5-pro"),
    ] {
        let (switched_req, _, sw_warnings) = xlat_req(
            ProtocolKind::OpenAiChat,
            target_proto,
            &chat_turn2_cold,
            target_model,
            false,
        )
        .expect("mid-conversation switch translation");
        assert!(
            !switched_req.to_string().contains("zp_sig:"),
            "leaked zp_sig:* on switch to {target_proto:?} ({target_model}): {switched_req}"
        );
        assert!(
            sw_warnings
                .iter()
                .any(|w| w == "dropped:thinking.signature"),
            "expected dropped:thinking.signature on switch to {target_proto:?}: {sw_warnings:?}"
        );
    }
    for same_target in ["gpt-5.4", "gemini-2.5-pro"] {
        let same_out = prepare_same_protocol_pure_with_url(
            &json!({
                "protocol": "openai_chat",
                "inbound_model": same_target,
                "upstream_model": same_target
            }),
            &json!([]),
            &serde_json::to_vec(&chat_turn2_cold).unwrap(),
            "/",
        )
        .expect("prepare_same_protocol openai_chat");
        let same_json: serde_json::Value = serde_json::from_slice(&same_out.body).unwrap();
        assert!(
            !same_json.to_string().contains("zp_sig:"),
            "prepare_same_protocol leaked zp_sig:* for {same_target}: {same_json}"
        );
    }
}
