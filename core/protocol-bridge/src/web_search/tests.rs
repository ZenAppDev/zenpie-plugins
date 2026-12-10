use serde_json::{Value, json};

use super::*;
use crate::{
    ir::{CanonicalStreamEvent, FinishReason, ProtocolKind, RequestMeta},
    translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
};

#[test]
fn cross_protocol_native_web_search_all_four_protocols() {
    let anth_req = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 512,
        "messages": [{"role": "user", "content": "latest rust release"}],
        "tools": [{
            "type": "web_search_20250305",
            "name": "web_search",
            "max_uses": 3,
            "allowed_domains": ["rust-lang.org"],
            "user_location": {
                "type": "approximate",
                "city": "Tokyo",
                "country": "JP",
                "timezone": "Asia/Tokyo"
            }
        }]
    }))
    .unwrap();

    // 1. Anthropic -> OpenAI Responses (default includes sources)
    let out_resp = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "gpt-5.2"
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let resp_body: Value = serde_json::from_slice(&out_resp.body).unwrap();
    assert_eq!(resp_body["tools"][0]["type"], "web_search");
    assert_eq!(
        resp_body["tools"][0]["filters"]["allowed_domains"],
        json!(["rust-lang.org"])
    );
    assert_eq!(resp_body["tools"][0]["user_location"]["city"], "Tokyo");
    assert!(
        resp_body["include"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "web_search_call.action.sources")
    );

    // 2. Anthropic -> OpenAI Responses with xAI quirk (`omit_include_sources`)
    let out_xai = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "grok-4",
            "web_search_quirks": ["omit_include_sources"]
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let xai_body: Value = serde_json::from_slice(&out_xai.body).unwrap();
    assert_eq!(xai_body["tools"][0]["type"], "web_search");
    assert!(xai_body.get("include").is_none());

    // 3. Anthropic -> OpenAI Responses with Volcengine Ark quirk (`ark_minimal_tool`)
    let out_ark = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_responses",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "doubao-seed-2.0",
            "web_search_quirks": ["ark_minimal_tool"]
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let ark_body: Value = serde_json::from_slice(&out_ark.body).unwrap();
    assert_eq!(ark_body["tools"][0]["type"], "web_search");
    assert!(ark_body["tools"][0].get("filters").is_none());
    assert!(
        ark_body["tools"][0]["user_location"]
            .get("timezone")
            .is_none()
    );
    assert!(ark_body.get("include").is_none());

    // 4. Anthropic -> OpenAI Chat (standard web_search_options w/ nested approximate)
    let out_chat = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "gpt-4o-search-preview"
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let chat_body: Value = serde_json::from_slice(&out_chat.body).unwrap();
    assert_eq!(
        chat_body["web_search_options"]["user_location"]["approximate"]["city"],
        "Tokyo"
    );

    // 5. Anthropic -> OpenAI Chat with OpenRouter quirk (`openrouter_web_plugin`)
    let out_or = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "openai_chat",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "openai/gpt-4o",
            "web_search_quirks": ["openrouter_web_plugin"]
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let or_body: Value = serde_json::from_slice(&out_or.body).unwrap();
    assert_eq!(or_body["plugins"][0]["id"], "web");
    assert!(or_body.get("web_search_options").is_none());

    // 6. Anthropic -> Gemini (no function tools -> emits googleSearch)
    let out_gm = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "gemini",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "gemini-2.5-pro"
        }),
        &json!([]),
        &anth_req,
    )
    .unwrap();
    let gm_body: Value = serde_json::from_slice(&out_gm.body).unwrap();
    assert_eq!(gm_body["tools"], json!([{"googleSearch": {}}]));

    // 7. Anthropic + function tools -> Gemini (must NOT mix googleSearch with functionDeclarations)
    let anth_mixed = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 512,
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [
            {"type": "web_search_20250305", "name": "web_search"},
            {"name": "read_file", "input_schema": {"type": "object", "properties": {"p": {"type": "string"}}}}
        ]
    }))
    .unwrap();
    let out_gm_mixed = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "gemini",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "gemini-2.5-pro"
        }),
        &json!([]),
        &anth_mixed,
    )
    .unwrap();
    let gm_mixed_body: Value = serde_json::from_slice(&out_gm_mixed.body).unwrap();
    assert!(
        gm_mixed_body["tools"][0]
            .get("functionDeclarations")
            .is_some()
    );
    assert!(gm_mixed_body["tools"][0].get("googleSearch").is_none());
    assert!(
        out_gm_mixed
            .warnings
            .iter()
            .any(|w| w == "dropped:hosted_tool:google_search_with_functions")
    );
}

#[test]
fn deepseek_flash_quirk_swaps_tools_and_strips_effort() {
    let req = serde_json::to_vec(&json!({
        "model": "deepseek-v4.1-flash",
        "max_tokens": 1024,
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": "high"},
        "messages": [{"role": "user", "content": "search news"}],
        "tools": [{"type": "web_search_20250305", "name": "web_search"}]
    }))
    .unwrap();
    let out = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "anthropic",
            "inbound_model": "deepseek-v4.1-flash",
            "upstream_model": "deepseek-v4.1-flash",
            "web_search_mode": "native",
            "web_search_quirks": ["deepseek_native_web_tools"]
        }),
        &json!([]),
        &req,
    )
    .unwrap();
    let body: Value = serde_json::from_slice(&out.body).unwrap();
    assert_eq!(body["tools"][0]["type"], "deepseek_web_search");
    assert_eq!(body["tools"][1]["type"], "deepseek_read_url");
    assert!(body.pointer("/output_config/effort").is_none());
}

#[test]
fn emulate_mode_works_same_protocol_and_handles_name_collision() {
    let req = serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 256,
        "messages": [{"role": "user", "content": "latest news"}],
        "tools": [
            {"type": "web_search_20250305", "name": "web_search", "max_uses": 4, "allowed_domains": ["example.com"]},
            {"name": "web_search", "input_schema": {"type": "object", "properties": {"q": {"type": "string"}}}}
        ]
    }))
    .unwrap();
    let out = translate_request_pure(
        &json!({
            "from_protocol": "anthropic",
            "to_protocol": "anthropic",
            "inbound_model": "claude-sonnet-4-6",
            "upstream_model": "glm-5",
            "web_search_mode": "emulate"
        }),
        &json!([]),
        &req,
    )
    .unwrap();
    let body: Value = serde_json::from_slice(&out.body).unwrap();
    assert_eq!(out.meta["emulated_search_tool"], "zenpie_web_search");
    assert_eq!(out.meta["emulated_search_config"]["max_uses"], 4);
    assert_eq!(
        out.meta["emulated_search_config"]["allowed_domains"],
        json!(["example.com"])
    );
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().any(|t| t["name"] == "zenpie_web_search"));
    assert!(
        !tools
            .iter()
            .any(|t| t.get("type") == Some(&json!("web_search_20250305")))
    );
}

#[test]
fn synthetic_history_sanitization_strips_own_cards_and_client_rewrites() {
    let mut anth = json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 100,
        "messages": [
            {"role": "user", "content": "hello"},
            {
                "role": "assistant",
                "content": [
                    {"type": "server_tool_use", "id": "srvtoolu_zp_abc123", "name": "web_search", "input": {"query": "rust"}},
                    {"type": "web_search_tool_result", "tool_use_id": "srvtoolu_zp_abc123", "content": []},
                    {"type": "server_tool_use", "id": "srvtoolu_01native99", "name": "web_search", "input": {"query": "real"}},
                    {"type": "text", "text": "answer", "citations": [
                        {"type": "web_search_result_location", "url": "https://a.test", "encrypted_index": "", "cited_text": "a"},
                        {"type": "web_search_result_location", "url": "https://b.test", "encrypted_index": "REAL_ENC", "cited_text": "b"}
                    ]}
                ]
            },
            {
                "role": "assistant",
                "content": [
                    {"type": "tool_use", "id": "srvtoolu_zp_kelivo", "name": "web_search", "input": {"query": "x"}}
                ]
            },
            {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "srvtoolu_zp_kelivo", "content": "res"}
                ]
            },
            {"role": "user", "content": "follow up"}
        ]
    });
    sanitize_synthetic_search_history(ProtocolKind::Anthropic, &mut anth);
    let msgs = anth["messages"].as_array().unwrap();
    // Empty Kelivo synthetic turns were dropped cleanly, leaving user -> assistant -> user.
    assert_eq!(msgs.len(), 3);
    let blocks = msgs[1]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["id"], "srvtoolu_01native99");
    assert_eq!(blocks[1]["citations"].as_array().unwrap().len(), 1);
    assert_eq!(blocks[1]["citations"][0]["encrypted_index"], "REAL_ENC");
}

#[test]
fn responses_web_search_sse_translates_to_anthropic_cards_and_citations() {
    let sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_ws1\",\"model\":\"gpt-5.2\"}}\n\n",
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"ws_1\",\"type\":\"web_search_call\",\"status\":\"completed\",\"action\":{\"type\":\"search\",\"query\":\"rust 1.90\",\"sources\":[{\"type\":\"url\",\"url\":\"https://blog.rust-lang.org/2026/rust\",\"title\":\"Rust Blog\"}]}}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"output_index\":1,\"content_index\":0,\"delta\":\"See https://blog.rust-lang.org/2026/rust for details.\\n\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ws1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":20}}}\n\n"
    );
    let frames = translate_response_stream_pure(
        &json!({
            "from_protocol": "openai_responses",
            "to_protocol": "anthropic",
            "inbound_model": "claude-sonnet-4-6",
            "stream": true,
            "request_meta": {"inbound_model": "claude-sonnet-4-6", "response_id": "msg_ws1"}
        }),
        &[sse.as_bytes()],
    )
    .unwrap();
    let joined: String = frames
        .iter()
        .map(|f| String::from_utf8_lossy(f).into_owned())
        .collect();
    assert!(joined.contains("\"type\":\"server_tool_use\""), "{joined}");
    assert!(
        joined.contains("\"type\":\"web_search_tool_result\""),
        "{joined}"
    );
    assert!(joined.contains("\"type\":\"citations_delta\""), "{joined}");
    assert!(joined.contains("\"web_search_requests\":1"), "{joined}");
}

#[test]
fn gemini_grounding_translates_non_stream_to_responses_and_chat() {
    let gm_resp = serde_json::to_vec(&json!({
        "responseId": "gm_1",
        "modelVersion": "gemini-2.5-pro",
        "candidates": [{
            "index": 0,
            "content": {
                "role": "model",
                "parts": [{"text": "Found at https://docs.rs/zenpie today."}]
            },
            "groundingMetadata": {
                "webSearchQueries": ["zenpie docs"],
                "groundingChunks": [{"web": {"uri": "https://docs.rs/zenpie", "title": "ZenPie Docs"}}]
            },
            "finishReason": "STOP"
        }],
        "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 12}
    }))
    .unwrap();

    let (resp_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_responses",
            "inbound_model": "gpt-5.2",
            "request_meta": {"inbound_model": "gpt-5.2"}
        }),
        200,
        &gm_resp,
    )
    .unwrap();
    let resp_val: Value = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(resp_val["output"][0]["type"], "web_search_call");
    assert_eq!(resp_val["output"][0]["action"]["query"], "zenpie docs");
    assert_eq!(
        resp_val["output"][1]["content"][0]["annotations"][0]["url"],
        "https://docs.rs/zenpie"
    );

    let (chat_bytes, _) = translate_response_non_stream_pure(
        &json!({
            "from_protocol": "gemini",
            "to_protocol": "openai_chat",
            "inbound_model": "gpt-4o",
            "request_meta": {"inbound_model": "gpt-4o"}
        }),
        200,
        &gm_resp,
    )
    .unwrap();
    let chat_val: Value = serde_json::from_slice(&chat_bytes).unwrap();
    assert_eq!(
        chat_val["choices"][0]["message"]["annotations"][0]["url_citation"]["url"],
        "https://docs.rs/zenpie"
    );
}

#[test]
fn line_citer_buffers_only_when_armed_and_clips_cited_text() {
    let mut citer = LineCiter::default();
    assert!(!citer.is_armed());
    let passthrough = citer.feed("no search yet");
    assert_eq!(passthrough.len(), 1);
    assert_eq!(passthrough[0].0, "no search yet");
    assert!(passthrough[0].1.is_empty());

    citer.arm(&[CanonicalSearchHit {
        title: "Rust".into(),
        url: "https://www.rust-lang.org/".into(),
        snippet: String::new(),
        page_age: None,
    }]);
    assert!(citer.is_armed());
    assert!(citer.feed("Check https://www.rust-lang.org").is_empty());
    let flushed = citer.flush().unwrap();
    assert_eq!(flushed.1.len(), 1);
    assert_eq!(flushed.1[0].url, "https://www.rust-lang.org/");
    assert!(flushed.1[0].cited_text.chars().count() <= MAX_CITED_TEXT_CHARS);

    // Sanity-check StreamEncoder::encode_event compiles cleanly with WebSearch + Finish
    let mut enc = crate::codecs::StreamEncoder::new(ProtocolKind::Gemini, RequestMeta::default());
    let _ = enc.encode_event(CanonicalStreamEvent::WebSearch {
        id: "ws_1".into(),
        query: "rust".into(),
        hits: vec![],
        error_code: None,
    });
    let done = enc.encode_event(CanonicalStreamEvent::Finish {
        reason: FinishReason::Stop,
        usage: None,
    });
    assert!(!done.is_empty());
}
