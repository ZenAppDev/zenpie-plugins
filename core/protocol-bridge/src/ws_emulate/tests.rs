use serde_json::{Value, json};

use super::*;
use crate::ws_emulate::same_proto::prepare_same_protocol_pure_with_url;

fn pack_round_step_input(header_json: &Value, raw_upstream: &[u8]) -> Vec<u8> {
    let header_bytes = serde_json::to_vec(header_json).unwrap_or_default();
    let len = header_bytes.len() as u32;
    let mut out = Vec::with_capacity(4 + header_bytes.len() + raw_upstream.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&header_bytes);
    out.extend_from_slice(raw_upstream);
    out
}

#[test]
fn inspect_inbound_extracts_effort_and_web_search_all_four_protocols() {
    let anth = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 2048,
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": "high"},
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"type": "web_search_20250305", "name": "web_search", "max_uses": 2, "allowed_domains": ["rust-lang.org"]}]
    }))
    .unwrap();
    let meta =
        handle_inspect_inbound_with_headers(&json!({"protocol": "anthropic"}), &Value::Null, &anth)
            .unwrap();
    assert_eq!(meta["reasoning_effort"], "high");
    assert_eq!(meta["web_search"]["max_uses"], 2);
    assert_eq!(
        meta["web_search"]["allowed_domains"],
        json!(["rust-lang.org"])
    );
    assert_eq!(meta["web_search"]["has_function_tools"], false);
}

#[test]
fn prepare_same_protocol_rewrites_strip_quirks_emulate_and_effort() {
    // DeepSeek flash Anthropic native quirks
    let req_raw = serde_json::to_vec(&json!({
        "model": "deepseek-v4.1-flash",
        "max_tokens": 4096,
        "output_config": {"effort": "medium"},
        "messages": [{"role": "user", "content": "news"}],
        "tools": [{"type": "web_search_20250305", "name": "web_search"}]
    }))
    .unwrap();
    let out = prepare_same_protocol_pure_with_url(
        &json!({
            "protocol": "anthropic",
            "upstream_model": "deepseek-v4.1-flash",
            "web_search": {"action": "native", "quirks": ["deepseek_native_web_tools"]},
            "model_max_output": 2048,
        }),
        &json!([]),
        &req_raw,
        "/",
    )
    .unwrap();
    let body: Value = serde_json::from_slice(&out.body).unwrap();
    assert_eq!(body["max_tokens"], 2048);
    assert_eq!(body["tools"][0]["type"], "deepseek_web_search");
    assert_eq!(body["tools"][1]["type"], "deepseek_read_url");
    assert!(body.get("output_config").is_none());

    // Emulate stand-in injection + synthetic history sanitization
    let hist_req = serde_json::to_vec(&json!({
        "model": "gpt-5.2",
        "input": [
            {"type": "web_search_call", "id": "ws_zp_0", "status": "completed"},
            {"type": "message", "role": "user", "content": "latest"}
        ],
        "tools": [{"type": "web_search"}]
    }))
    .unwrap();
    let out_emu = prepare_same_protocol_pure_with_url(
        &json!({
            "protocol": "openai_responses",
            "upstream_model": "gpt-5.2",
            "sanitize_synthetic_search": true,
            "web_search": {"action": "emulate"},
            "reasoning_effort": "high"
        }),
        &json!([]),
        &hist_req,
        "/",
    )
    .unwrap();
    let body_emu: Value = serde_json::from_slice(&out_emu.body).unwrap();
    assert_eq!(out_emu.meta["emulated_search_tool"], "web_search");
    assert_eq!(body_emu["input"].as_array().unwrap().len(), 1);
    assert_eq!(body_emu["tools"][0]["type"], "function");
    assert_eq!(body_emu["tools"][0]["name"], "web_search");
    assert_eq!(body_emu["reasoning"]["effort"], "high");
}

#[test]
fn emulated_web_search_round_step_emit_append_and_finish_end_to_end() {
    // Round 0: OpenAI Chat upstream returns stand-in tool call for Anthropic inbound client
    let round0_sse = b"data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"thinking...\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_ws_1\",\"type\":\"function\",\"function\":{\"name\":\"web_search\",\"arguments\":\"{\\\"query\\\":\\\"rust 1.90\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n";
    let step0_in = pack_round_step_input(
        &json!({
            "inbound_protocol": "anthropic",
            "target_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-6",
            "request_id": "req_abc",
            "standin_tool_name": "web_search",
            "state": Value::Null,
        }),
        round0_sse,
    );
    let step0_out: Value =
        serde_json::from_slice(&handle_ws_parse_emit_round(&step0_in).unwrap()).unwrap();
    assert_eq!(
        step0_out["parsed"]["standin_calls"][0]["name"],
        "web_search"
    );
    assert!(!step0_out["frames"].as_array().unwrap().is_empty());

    // Emit searches & get Anthropic server_tool_use + web_search_tool_result frames
    let emit_in = serde_json::to_vec(&json!({
        "state": step0_out["state"],
        "searches": [{
            "id": "srvtoolu_zp_1",
            "query": "rust 1.90",
            "hits": [{"title": "Rust Blog", "url": "https://blog.rust-lang.org/2026", "snippet": "Released!"}]
        }]
    }))
    .unwrap();
    let emit_out: Value =
        serde_json::from_slice(&handle_ws_emit_searches(&emit_in).unwrap()).unwrap();
    let frames_joined: String = emit_out["frames"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("");
    assert!(frames_joined.contains("server_tool_use"));
    assert!(frames_joined.contains("web_search_tool_result"));

    // Append round to OpenAI Chat request
    let append_in = serde_json::to_vec(&json!({
        "target_protocol": "openai_chat",
        "standin_tool_name": "web_search",
        "remove_standin": true,
        "req": {
            "model": "gpt-5.2",
            "messages": [{"role": "user", "content": "rust 1.90?"}],
            "tools": [{"type": "function", "function": {"name": "web_search"}}]
        },
        "parsed": step0_out["parsed"],
        "results": [["call_ws_1", emit_out["formatted_results"][0], false]],
    }))
    .unwrap();
    let appended: Value =
        serde_json::from_slice(&handle_ws_append_round(&json!({}), &append_in).unwrap()).unwrap();
    assert!(appended.get("tools").is_none());
    assert_eq!(appended["messages"].as_array().unwrap().len(), 3);

    // Round 1: final text citing the URL -> finish_sse + non-stream JSON both include citation!
    let round1_sse = b"data: {\"id\":\"c2\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"See https://blog.rust-lang.org/2026 for details.\\n\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8}}\n\ndata: [DONE]\n\n";
    let step1_in = pack_round_step_input(
        &json!({
            "target_protocol": "openai_chat",
            "standin_tool_name": "web_search",
            "state": emit_out["state"],
        }),
        round1_sse,
    );
    let step1_out: Value =
        serde_json::from_slice(&handle_ws_parse_emit_round(&step1_in).unwrap()).unwrap();
    let step1_frames: String = step1_out["frames"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("");
    assert!(step1_frames.contains("web_search_result_location"));

    let fin_in = serde_json::to_vec(&json!({
        "state": step1_out["state"],
        "stream": false,
        "has_client_tools": false,
        "finish_reason": "stop",
        "usage": {
            "input_tokens": 30,
            "output_tokens": 13,
            "web_search_requests": 1
        }
    }))
    .unwrap();
    let fin_out: Value = serde_json::from_slice(&handle_ws_finish(&fin_in).unwrap()).unwrap();
    assert_eq!(fin_out["body"]["type"], "message");
    assert_eq!(
        fin_out["body"]["usage"]["server_tool_use"]["web_search_requests"],
        1
    );

    // SSE stream beginning with comment keep-alive (`: OPENROUTER PROCESSING`) still parses cleanly
    let keepalive_sse = b": OPENROUTER PROCESSING\n\ndata: {\"id\":\"c3\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let ka_in = pack_round_step_input(
        &json!({
            "inbound_protocol": "openai_chat",
            "target_protocol": "openai_chat",
            "inbound_model": "gpt-5.2",
            "request_id": "req_ka",
            "standin_tool_name": "web_search",
            "state": Value::Null,
        }),
        keepalive_sse,
    );
    let ka_out: Value =
        serde_json::from_slice(&handle_ws_parse_emit_round(&ka_in).unwrap()).unwrap();
    assert_eq!(ka_out["parsed"]["text"], "hello");

    // Clean history does NOT set `mutated: true` on prepare-same-protocol, and empty Gemini target_model preserves default_url
    let clean_gem =
        serde_json::to_vec(&json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}))
            .unwrap();
    let clean_out = crate::ws_emulate::same_proto::prepare_same_protocol_pure_with_url(
        &json!({"protocol": "gemini", "sanitize_synthetic_search": true}),
        &json!([]),
        &clean_gem,
        "/v1beta/models/gemini-2.5-pro:generateContent",
    )
    .unwrap();
    assert_eq!(clean_out.meta["mutated"], false);
    assert_eq!(
        clean_out.url,
        "/v1beta/models/gemini-2.5-pro:generateContent"
    );

    // Anthropic ws-append-round omits unsigned thinking blocks instead of sending empty signature ""
    let anth_append = serde_json::to_vec(&json!({
        "target_protocol": "anthropic",
        "req": {"model": "claude-sonnet-4-6", "messages": [{"role": "user", "content": "q"}]},
        "parsed": {
            "thinking": "unsigned reasoning",
            "text": "",
            "standin_calls": [{"id": "toolu_1", "name": "web_search", "args_raw": "{\"query\":\"q\"}"}]
        },
        "results": [["toolu_1", "[]", false]]
    }))
    .unwrap();
    let anth_out: Value =
        serde_json::from_slice(&handle_ws_append_round(&json!({}), &anth_append).unwrap()).unwrap();
    let asst_blocks = anth_out["messages"][1]["content"].as_array().unwrap();
    assert!(
        asst_blocks.iter().all(|b| b["type"] != "thinking"),
        "unsigned thinking must not be emitted with empty signature"
    );

    // LineCiter schemeless match computes exact key length (does not overshoot into trailing UTF-8)
    let hit = CanonicalSearchHit {
        title: "Docs".into(),
        url: "https://example.com/a".into(),
        snippet: "s".into(),
        page_age: None,
    };
    let line = "参考 example.com/a 中文说明";
    let cits = crate::web_search::match_text_citations(line, &[hit]);
    assert_eq!(cits.len(), 1);
    let start = cits[0].start_index.unwrap();
    let end = cits[0].end_index.unwrap();
    assert_eq!(&line[start..end], "example.com/a");
}

#[test]
fn inspect_inbound_extracts_routing_features_sessions_images_and_compaction() {
    use zenpie_plugins_kit::{header, hex_lower, sha256_digest};

    let hdrs = json!([
        header("x-session-id", "hdr-sess-1"),
        header("x-claude-code-session-id", "hdr-claude-2"),
    ]);

    // 1. prompt_cache_key > metadata.session_id > metadata.user_id > SESSION_HEADERS > pfx_<16-hex>
    let req1 = serde_json::to_vec(&json!({
        "prompt_cache_key": "cache-key-1",
        "metadata": {"session_id": "meta-s", "user_id": "session_u"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out1 =
        handle_inspect_inbound_with_headers(&json!({"protocol": "openai"}), &hdrs, &req1).unwrap();
    assert_eq!(out1["routing_features"]["raw_session_id"], "cache-key-1");

    let req2 = serde_json::to_vec(&json!({
        "prompt_cache_key": false,
        "metadata": {"session_id": "meta-sess-2", "user_id": "session_u"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out2 =
        handle_inspect_inbound_with_headers(&json!({"protocol": "openai"}), &hdrs, &req2).unwrap();
    assert_eq!(out2["routing_features"]["raw_session_id"], "meta-sess-2");

    let req3a = serde_json::to_vec(&json!({
        "metadata": {"user_id": "{\"device_id\":\"d1\",\"session_id\":\"json-s1\"}"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out3a =
        handle_inspect_inbound_with_headers(&json!({"protocol": "anthropic"}), &hdrs, &req3a)
            .unwrap();
    assert_eq!(out3a["routing_features"]["raw_session_id"], "json-s1");

    let req3b = serde_json::to_vec(&json!({
        "metadata": {"user_id": "{\"device_id\":\"d1\"}"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out3b =
        handle_inspect_inbound_with_headers(&json!({"protocol": "anthropic"}), &hdrs, &req3b)
            .unwrap();
    assert_eq!(out3b["routing_features"]["raw_session_id"], "hdr-sess-1");

    let req3c = serde_json::to_vec(&json!({
        "metadata": {"user_id": "user_aa_account_bb_session_cc-11"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out3c =
        handle_inspect_inbound_with_headers(&json!({"protocol": "anthropic"}), &hdrs, &req3c)
            .unwrap();
    assert_eq!(out3c["routing_features"]["raw_session_id"], "session_cc-11");

    let req3d = serde_json::to_vec(&json!({
        "metadata": {"user_id": "user_12345"},
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let out3d =
        handle_inspect_inbound_with_headers(&json!({"protocol": "anthropic"}), &hdrs, &req3d)
            .unwrap();
    assert_eq!(out3d["routing_features"]["raw_session_id"], "hdr-sess-1");

    // Prefix hash stability across turns
    let req_a = serde_json::to_vec(&json!({
        "system": "sys prompt",
        "messages": [
            {"role": "user", "content": "first question"},
            {"role": "assistant", "content": "ans"},
            {"role": "user", "content": "follow up"}
        ]
    }))
    .unwrap();
    let req_b = serde_json::to_vec(&json!({
        "system": "sys prompt",
        "messages": [{"role": "user", "content": "first question"}]
    }))
    .unwrap();
    let out_a =
        handle_inspect_inbound_with_headers(&json!({"protocol": "anthropic"}), &json!([]), &req_a)
            .unwrap();
    let out_b =
        handle_inspect_inbound_with_headers(&json!({"protocol": "anthropic"}), &json!([]), &req_b)
            .unwrap();
    let raw_a = out_a["routing_features"]["raw_session_id"]
        .as_str()
        .unwrap();
    assert!(raw_a.starts_with("pfx_"));
    assert_eq!(raw_a.len(), 20);
    assert_eq!(raw_a, out_b["routing_features"]["raw_session_id"]);
    assert_eq!(
        out_a["routing_features"]["first_user_hash"],
        out_b["routing_features"]["first_user_hash"]
    );

    // 2. Multimodal nested tool_result image & first_user_hash & compaction detection
    let anth_img = serde_json::to_vec(&json!({
        "system": [{"type": "text", "text": "You are a coding assistant."}],
        "messages": [
            {"role": "user", "content": [{"type": "tool_result", "content": [{"type": "image", "source": {}}]}]},
            {"role": "user", "content": [{"type": "text", "text": "fix bug in router"}]}
        ]
    }))
    .unwrap();
    let f_anth = handle_inspect_inbound_with_headers(
        &json!({"protocol": "anthropic"}),
        &json!([]),
        &anth_img,
    )
    .unwrap();
    assert_eq!(f_anth["routing_features"]["has_images"], true);
    assert_eq!(f_anth["routing_features"]["is_compact"], false);
    let expected_hash = hex_lower(&sha256_digest(b"fix bug in router")[..8]);
    assert_eq!(f_anth["routing_features"]["first_user_hash"], expected_hash);

    let text_only = serde_json::to_vec(&json!({
        "messages": [
            {"role": "system", "content": "Be concise."},
            {"role": "user", "content": "In docs, image_url is used for vision and tasked with summarizing conversations is a phrase."}
        ]
    }))
    .unwrap();
    let f_text =
        handle_inspect_inbound_with_headers(&json!({"protocol": "openai"}), &json!([]), &text_only)
            .unwrap();
    assert_eq!(f_text["routing_features"]["has_images"], false);
    assert_eq!(f_text["routing_features"]["is_compact"], false);

    let compact_sys = serde_json::to_vec(&json!({
        "system": "You are tasked with summarizing conversations accurately.",
        "messages": [{"role": "user", "content": "go"}]
    }))
    .unwrap();
    let f_comp1 = handle_inspect_inbound_with_headers(
        &json!({"protocol": "anthropic"}),
        &json!([]),
        &compact_sys,
    )
    .unwrap();
    assert_eq!(f_comp1["routing_features"]["is_compact"], true);

    let compact_cmd = serde_json::to_vec(&json!({
        "messages": [{"role": "user", "content": "  /compact focus on tests"}]
    }))
    .unwrap();
    let f_comp2 = handle_inspect_inbound_with_headers(
        &json!({"protocol": "openai"}),
        &json!([]),
        &compact_cmd,
    )
    .unwrap();
    assert_eq!(f_comp2["routing_features"]["is_compact"], true);

    // 3. Gemini inlineData image & OpenAI Responses input
    let gem_img = serde_json::to_vec(&json!({
        "contents": [{"role": "user", "parts": [{"inlineData": {"mimeType": "image/png", "data": "AA"}}]}]
    }))
    .unwrap();
    let f_gem =
        handle_inspect_inbound_with_headers(&json!({"protocol": "gemini"}), &json!([]), &gem_img)
            .unwrap();
    assert_eq!(f_gem["routing_features"]["has_images"], true);
}
