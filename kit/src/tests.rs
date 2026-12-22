use super::*;

#[test]
fn sha256_and_percent_encode_match_standards() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(sha256_hex_prefix("abc"), "ba7816bf8f01cfea414140de5dae2223");
    let id = uuid_v4_from_seed(b"zenpie-seed-1");
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4");
    assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));

    assert_eq!(percent_encode("abc-_.~123"), "abc-_.~123");
    assert_eq!(percent_encode("a/b c?d=e"), "a%2Fb%20c%3Fd%3De");
    assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(utc_date_from_secs(1_735_689_600), "2025-01-01");
}

#[test]
fn base64_roundtrip() {
    for s in ["", "a", "ab", "abc", "Bearer sk-123", "中文"] {
        assert_eq!(
            b64_decode(&b64_encode(s.as_bytes())).expect("decode"),
            s.as_bytes()
        );
        assert_eq!(
            b64url_decode(&b64url_encode(s.as_bytes())).expect("b64url decode"),
            s.as_bytes()
        );
    }
    assert_eq!(b64_encode(b"text/event-stream"), "dGV4dC9ldmVudC1zdHJlYW0=");
    assert_eq!(b64url_encode(&[0xfb, 0xff, 0xfe]), "-__-");
    assert_eq!(b64url_decode("-__-"), Some(vec![0xfb, 0xff, 0xfe]));
    assert!(b64_decode("@@@@").is_none());
    assert!(b64url_decode("a").is_none());
    assert_eq!(
        form_urlencoded(&[("a", "x y"), ("grant_type", "urn:ietf:params:oauth")]),
        "a=x+y&grant_type=urn%3Aietf%3Aparams%3Aoauth"
    );
}

#[test]
fn headers_and_outcomes() {
    let h = json!([header("Retry-After", "30"), header("x-a", "1")]);
    assert_eq!(header_value(&h, "retry-after").as_deref(), Some("30"));
    assert_eq!(retry_after_ms(&h), Some(30_000));
    assert_eq!(without_headers(&h, &["X-A"]).len(), 1);
    assert_eq!(key_outcome(401, None), ("unauthorized", None));
    assert_eq!(
        key_outcome(402, Some(5_000)),
        ("quota-exhausted", Some(5_000))
    );
    assert_eq!(
        key_outcome(429, Some(5)),
        ("rate-limited", Some(5)),
        "未确认配额耗尽的瞬时 429 只报 rate-limited，不得报 quota-exhausted 拉黑 Key"
    );
    assert_eq!(
        key_outcome_for_response(
            429,
            Some(5_000),
            Some(&json!({"error": {"code": "insufficient_quota", "message": "exceeded quota"}}))
        ),
        ("quota-exhausted", Some(5_000))
    );
    assert_eq!(
        key_outcome_for_response(
            429,
            Some(5_000),
            Some(
                &json!({"error": {"code": "rate_limit_exceeded", "message": "too many requests"}})
            )
        ),
        ("rate-limited", Some(5_000))
    );
    assert_eq!(key_outcome(502, None), ("transient-error", None));
    assert_eq!(key_outcome(503, None), ("transient-error", None));
    assert_eq!(key_outcome(504, None), ("transient-error", None));
    assert_eq!(key_outcome(400, None), ("ok", None));
    assert!(is_confirmed_quota_exhaustion_text("账户余额不足，请充值"));
    assert!(!is_confirmed_quota_exhaustion_text(
        "Rate limit reached for RPM"
    ));
    assert_eq!(join_url("https://a.com/", "/v1/x"), "https://a.com/v1/x");
}

#[test]
fn passthrough_protocol_normalization_and_metadata_extraction() {
    for alias in [
        "embeddings",
        "embedding",
        "openai_embeddings",
        "openai-embeddings",
        "/v1/embeddings",
    ] {
        assert_eq!(normalize_catalog_protocol(alias), Some("embeddings"));
        assert!(is_passthrough_protocol(alias));
    }
    for alias in [
        "rerank",
        "reranking",
        "openai_rerank",
        "cohere_rerank",
        "/v1/rerank",
    ] {
        assert_eq!(normalize_catalog_protocol(alias), Some("rerank"));
        assert!(is_passthrough_protocol(alias));
    }
    for alias in [
        "systemone",
        "system_one",
        "system-one",
        "decisions",
        "decision",
        "jev",
        "/v1/systemone",
    ] {
        assert_eq!(normalize_catalog_protocol(alias), Some("systemone"));
        assert!(is_passthrough_protocol(alias));
    }
    assert_eq!(
        normalize_catalog_protocol("chat.completions"),
        Some("openai")
    );
    assert!(!is_passthrough_protocol("chat.completions"));
    assert_eq!(
        normalize_catalog_protocol("responses"),
        Some("openai_responses")
    );

    assert_eq!(
        infer_passthrough_protocol_from_id("text-embedding-3-large"),
        Some("embeddings")
    );
    assert_eq!(
        infer_passthrough_protocol_from_id("embo-01"),
        Some("embeddings")
    );
    assert_eq!(
        infer_passthrough_protocol_from_id("baai/bge-reranker-v2-m3"),
        Some("rerank")
    );
    assert_eq!(
        infer_passthrough_protocol_from_id("typesafe/jev-router-v1"),
        Some("systemone")
    );
    assert_eq!(infer_passthrough_protocol_from_id("gpt-5.2"), None);

    let pure_api = json!({
        "id": "custom-model",
        "protocols": ["openai"],
        "supported_apis": ["decisions"]
    });
    let (protos, apis) =
        extract_model_protocols_and_apis("custom-model", pure_api.as_object().expect("obj"));
    assert_eq!(protos, vec!["systemone"]);
    assert_eq!(apis, vec!["decisions"]);

    let hybrid = json!({
        "id": "hybrid-1",
        "supported_apis": ["chat.completions", "embeddings"]
    });
    let (protos, apis) =
        extract_model_protocols_and_apis("hybrid-1", hybrid.as_object().expect("obj"));
    assert_eq!(protos, vec!["openai", "embeddings"]);
    assert_eq!(apis, vec!["chat.completions", "embeddings"]);
}

#[test]
fn hmac_sha256_matches_rfc4231_test_vectors() {
    // Test Case 1
    assert_eq!(
        hex_lower(&hmac_sha256(&[0x0b; 20], b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    // Test Case 2
    assert_eq!(
        hex_lower(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    // Test Case 3
    assert_eq!(
        hex_lower(&hmac_sha256(&[0xaa; 20], &[0xdd; 50])),
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
    );
    // Test Case 4
    let key4: Vec<u8> = (0x01u8..=0x19).collect();
    assert_eq!(
        hex_lower(&hmac_sha256(&key4, &[0xcd; 50])),
        "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
    );
    // Test Case 5 (128-bit truncation prefix)
    assert_eq!(
        &hex_lower(&hmac_sha256(&[0x0c; 20], b"Test With Truncation"))[..32],
        "a3b6167473100ee06e0c796c2955552b"
    );
    // Test Case 6 (key > 64 bytes)
    assert_eq!(
        hex_lower(&hmac_sha256(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        )),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
    // Test Case 7 (key > 64 bytes, data > 64 bytes)
    assert_eq!(
        hex_lower(&hmac_sha256(
            &[0xaa; 131],
            b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm."
        )),
        "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
    );
}

#[test]
fn provider_shared_helpers_work_across_formats() {
    assert_eq!(parse_json_f64(Some(&json!(12.5))), Some(12.5));
    assert_eq!(parse_json_f64(Some(&json!(" 42.50 "))), Some(42.5));
    assert_eq!(parse_json_f64(Some(&json!("bad"))), None);
    assert_eq!(parse_json_f64(None), None);

    assert_eq!(
        parse_unix_timestamp_secs(Some(&json!(1_735_689_600))),
        Some(1_735_689_600)
    );
    assert_eq!(
        parse_unix_timestamp_secs(Some(&json!(1_735_689_600_123_i64))),
        Some(1_735_689_600)
    );
    assert_eq!(
        parse_unix_timestamp_secs(Some(&json!("1735689600"))),
        Some(1_735_689_600)
    );
    assert_eq!(parse_unix_timestamp_secs(Some(&json!(0))), None);
    assert_eq!(parse_unix_timestamp_secs(Some(&json!(-5))), None);

    assert_eq!(
        parse_utc_datetime_to_rfc3339("2026-04-01"),
        Some("2026-04-01T00:00:00Z".into())
    );
    assert_eq!(
        parse_utc_datetime_to_rfc3339("2026-04-01T12:34:56.789Z"),
        Some("2026-04-01T12:34:56Z".into())
    );
    assert_eq!(
        parse_utc_datetime_to_rfc3339("2026-04-01 12:34:56 UTC"),
        Some("2026-04-01T12:34:56Z".into())
    );
    assert_eq!(
        parse_utc_datetime_to_rfc3339("2026-04-01T20:34:56+08:00"),
        Some("2026-04-01T12:34:56Z".into())
    );
    assert_eq!(
        parse_utc_datetime_to_unix_secs("2026-01-01T00:00:00Z"),
        Some(1_767_225_600)
    );
    assert_eq!(
        parse_utc_datetime_to_unix_secs("2026-01-01T08:00:00+08:00"),
        Some(1_767_225_600)
    );
    assert_eq!(parse_utc_datetime_to_rfc3339("2026-02-30"), None);
    assert_eq!(parse_utc_datetime_to_rfc3339("not-a-date"), None);

    assert_eq!(currency_symbol("usd"), "$");
    assert_eq!(currency_symbol("CNY"), "¥");
    assert_eq!(currency_symbol("eur"), "€");
    assert_eq!(currency_symbol("gbp"), "£");
    assert_eq!(currency_symbol("cad"), "");

    assert_eq!(format_money(12.345, "USD"), "$12.35");
    assert_eq!(format_money(-5.0, "CNY"), "-¥5.00");
    assert_eq!(format_money(-0.001, "USD"), "$0.00");
    assert_eq!(format_money(9.5, "cad"), "9.50 CAD");
    assert_eq!(format_money(f64::NAN, "USD"), "");

    assert_eq!(
        check_non_blank_key("  sk-test-123 \n", "Test").as_deref(),
        Ok("sk-test-123")
    );
    assert_eq!(
        check_non_blank_key("   ", "Test").unwrap_err().code,
        "unauthorized"
    );
    assert_eq!(
        check_non_blank_key("sk bad", "Test").unwrap_err().code,
        "unauthorized"
    );
}

#[test]
fn media_shared_helpers_cover_routes_refs_ratios_and_gemini() {
    use crate::media::*;

    assert_eq!(
        parse_media_route("POST", "/v1/images/generations"),
        Some(MediaRoute::ImageGenerations)
    );
    assert_eq!(
        parse_media_route("GET", "/v1/videos/task_123/content"),
        Some(MediaRoute::VideoContent("task_123".into()))
    );
    assert_eq!(parse_media_route("GET", "/v1/videos/a/b"), None);
    assert_eq!(parse_media_route("POST", "/v1/videos?x=1"), None);

    assert_eq!(
        parse_media_route_with_operation_id(
            "GET",
            "/v1/videos/models%2Fveo-3%2Foperations%2Fop1/content?foo=1",
            true
        ),
        Some(MediaRoute::VideoContent(
            "models/veo-3/operations/op1".into()
        ))
    );
    assert_eq!(
        parse_media_route_with_operation_id("GET", "/v1/videos/../etc", true),
        None
    );

    let refs = collect_image_urls(&json!({
        "image": "https://cdn.example/first.png",
        "images": ["https://cdn.example/second.webp", {"image_url": {"url": "https://cdn.example/second.webp"}}],
        "reference_images": [{"url": "data:image/png;base64,iVBOR"}]
    }));
    assert_eq!(
        refs,
        vec![
            "https://cdn.example/first.png",
            "https://cdn.example/second.webp",
            "data:image/png;base64,iVBOR",
        ]
    );

    assert_eq!(size_to_aspect_ratio("4:5"), Some("4:5"));
    assert_eq!(size_to_aspect_ratio("2560x1080"), Some("21:9"));
    assert_eq!(size_to_aspect_ratio("1920x1080"), Some("16:9"));
    assert_eq!(size_to_aspect_ratio("1024*1024"), Some("1:1"));
    assert_eq!(size_to_aspect_ratio("0x100"), None);

    assert_eq!(
        parse_data_url("data:image/webp;base64,UklGR=="),
        Some(("image/webp", "UklGR=="))
    );
    assert_eq!(parse_data_url("https://example.com/a.png"), None);
    assert_eq!(guess_image_mime("https://a.test/x.JPG?v=1"), "image/jpeg");
    assert_eq!(infer_image_mime(Some("iVBORw0"), None), "image/png");
    assert_eq!(
        infer_image_mime(None, Some("https://a.test/pic.webp")),
        "image/webp"
    );

    assert!(is_gemini_multimodal_image_model(
        "google/gemini-nano-banana-3"
    ));
    assert!(!is_gemini_multimodal_image_model("imagen-3.0-generate-002"));

    let body = build_gemini_generate_content_image_body(
        "draw a cat",
        &[
            "data:image/png;base64,AAA".into(),
            "https://cdn.example/ref.webp".into(),
        ],
        Some("16:9"),
        Some("2k"),
        ["TEXT", "IMAGE"],
        Some("bad ref"),
        false,
    )
    .expect("build gemini body");
    assert_eq!(
        body["generationConfig"]["imageConfig"]["aspectRatio"],
        "16:9"
    );
    assert_eq!(body["generationConfig"]["imageConfig"]["imageSize"], "2K");
    assert_eq!(
        body["contents"][0]["parts"][2]["fileData"]["mimeType"],
        "image/webp"
    );
    assert!(
        build_gemini_generate_content_image_body(
            "draw",
            &["ftp://bad".into()],
            None,
            None,
            ["TEXT", "IMAGE"],
            Some("bad ref"),
            false,
        )
        .is_err()
    );

    let imgs = extract_gemini_generate_content_images(&json!({
        "candidates": [{
            "content": {
                "parts": [
                    {"inlineData": {"mimeType": "image/jpeg", "data": "BBB"}},
                    {"text": "refined prompt"}
                ]
            }
        }]
    }));
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0]["b64_json"], "BBB");
    assert_eq!(imgs[0]["mime_type"], "image/jpeg");
    assert_eq!(imgs[0]["revised_prompt"], "refined prompt");
}

#[test]
fn provider_shared_helpers_cover_headers_allowlist_and_efforts() {
    use crate::provider::*;

    assert!(is_post_only("post"));
    assert!(!is_post_only("GET"));
    assert!(is_anthropic_path("/v1/messages?beta=true"));
    assert!(is_anthropic_path("/v1/messages/count_tokens"));
    assert!(!is_anthropic_path("/v1/chat/completions"));

    let base = json!([
        header("authorization", "Bearer old"),
        header("user-agent", "test-ua")
    ]);
    let anth = auth_headers_for_path(&base, "sk-1", "/v1/messages", DEFAULT_ANTHROPIC_VERSION);
    assert_eq!(
        header_value(&Value::Array(anth.clone()), "x-api-key").as_deref(),
        Some("sk-1")
    );
    assert_eq!(
        header_value(&Value::Array(anth.clone()), "anthropic-version").as_deref(),
        Some("2023-06-01")
    );
    assert_eq!(
        header_value(&Value::Array(anth), "user-agent").as_deref(),
        Some("test-ua")
    );

    let oai = bearer_auth_headers(&base, "sk-2");
    assert_eq!(
        header_value(&Value::Array(oai), "authorization").as_deref(),
        Some("Bearer sk-2")
    );

    assert_eq!(
        key_outcome_with_default_retry(429, None, 30_000),
        ("rate-limited", Some(30_000))
    );
    assert_eq!(
        non_empty_str(&json!({"a": " hi ", "b": "   "}), "a"),
        Some("hi")
    );
    assert_eq!(non_empty_str(&json!({"b": "   "}), "b"), None);
    assert_eq!(positive_u64(Some(&json!(0)), 42), 42);
    assert_eq!(positive_u64(Some(&json!(100)), 42), 100);
    assert!(is_valid_model_id("gpt-5.2"));
    assert!(!is_valid_model_id("bad id"));
    assert_eq!(
        normalize_efforts(Some(&json!(["High", "high", " ", "low"]))),
        vec!["high", "low"]
    );
    assert_eq!(
        protocols_for_apis(&["chat.completions", "messages"]),
        vec!["openai", "anthropic"]
    );
    assert_eq!(
        parse_simple_allowlist(&json!({"models": [" a ", "", "b"]})),
        Some(vec!["a".into(), "b".into()])
    );
    assert_eq!(parse_simple_allowlist(&json!({"models": []})), None);
}

#[test]
fn provider_routing_url_loopback_and_auth_helpers() {
    use crate::provider::*;

    for p in [
        "/v1beta/models",
        "/v1beta/models?pageSize=50",
        "/v1beta/models/gemini-2.5-pro:generateContent",
        "/v1/models/gemini-2.5-pro:countTokens",
        "/v1beta/publishers/google/models/x",
        "/v1/publishers/google/models/x",
    ] {
        assert!(is_gemini_native_path(p), "should be gemini native: {p}");
    }
    for p in ["/v1/chat/completions", "/v1/models", "/v1/messages"] {
        assert!(!is_gemini_native_path(p), "not gemini native: {p}");
    }

    assert_eq!(
        gemini_api_root("https://generativelanguage.googleapis.com/v1beta/openai/"),
        "https://generativelanguage.googleapis.com"
    );
    assert_eq!(
        gemini_api_root("https://proxy.example.com/gm/v1beta/"),
        "https://proxy.example.com/gm"
    );
    assert_eq!(
        gemini_api_root("https://proxy.example.com/v1"),
        "https://proxy.example.com"
    );
    assert_eq!(
        gemini_api_root("http://192.168.1.50:9999/gm/"),
        "http://192.168.1.50:9999/gm"
    );

    assert!(is_allowed_inference_method("GET", "/v1/videos/op1"));
    assert!(is_allowed_inference_method(
        "get",
        "/v1/videos/op1/content?a=1"
    ));
    assert!(!is_allowed_inference_method("POST", "/v1/videos/op1"));
    assert!(is_allowed_inference_method(
        "POST",
        "/v1/images/generations"
    ));
    assert!(is_allowed_inference_method("POST", "/v1/images/edits"));
    assert!(is_allowed_inference_method("POST", "/v1/videos"));
    assert!(!is_allowed_inference_method(
        "GET",
        "/v1/images/generations"
    ));
    assert!(!is_allowed_inference_method("GET", "/v1/images/edits"));
    assert!(!is_allowed_inference_method("GET", "/v1/videos"));
    assert!(is_allowed_inference_method("POST", "/v1/chat/completions"));
    assert!(is_allowed_inference_method("GET", "/v1/models"));
    assert!(!is_allowed_inference_method(
        "DELETE",
        "/v1/chat/completions"
    ));

    for loopback in [
        "http://localhost:11434",
        "HTTPS://LOCALHOST/v1",
        "http://127.0.0.1:8000/v1",
        "http://user:pass@127.0.0.1:8080/v1",
        "http://[::1]:11434/v1",
    ] {
        assert!(is_loopback_url(loopback), "expected loopback: {loopback}");
    }
    for non_loopback in [
        "http://192.168.1.50:11434",
        "https://api.openai.com/v1",
        "http://[fd00::1]:8000",
    ] {
        assert!(
            !is_loopback_url(non_loopback),
            "expected non-loopback: {non_loopback}"
        );
    }

    assert_eq!(
        normalize_http_base_url("  https://api.example.com/v1/// ", "api_base").expect("norm"),
        "https://api.example.com/v1"
    );
    assert_eq!(
        normalize_http_base_url("http://192.168.1.50:11434/", "base_url").expect("lan"),
        "http://192.168.1.50:11434"
    );
    for bad in [
        "",
        "ftp://example.com",
        "https://",
        "https://api.example.com/v1 bad",
    ] {
        let err = normalize_http_base_url(bad, "api_base").unwrap_err();
        assert_eq!(err.code, "invalid-input");
        assert!(err.message.contains("api_base"));
    }

    let client = json!([
        header("Authorization", "Bearer gw"),
        header("x-api-key", "gw-ant"),
        header("x-goog-api-key", "gw-gm"),
        header("User-Agent", "claude-cli/2.1"),
        header("anthropic-beta", "prompt-caching-2024"),
        header("x-goog-api-client", "genai-js/0.24.0")
    ]);
    let ant = Value::Array(anthropic_auth_headers(
        &client,
        "sk-ant-up",
        DEFAULT_ANTHROPIC_VERSION,
    ));
    assert_eq!(
        header_value(&ant, "x-api-key").as_deref(),
        Some("sk-ant-up")
    );
    assert_eq!(
        header_value(&ant, "anthropic-version").as_deref(),
        Some("2023-06-01")
    );
    assert_eq!(
        header_value(&ant, "anthropic-beta").as_deref(),
        Some("prompt-caching-2024")
    );
    assert!(header_value(&ant, "authorization").is_none());

    let client_with_ver = json!([header("anthropic-version", "2024-01-01")]);
    let ant_custom = Value::Array(anthropic_auth_headers(
        &client_with_ver,
        "sk-ant-up",
        DEFAULT_ANTHROPIC_VERSION,
    ));
    assert_eq!(
        header_value(&ant_custom, "anthropic-version").as_deref(),
        Some("2024-01-01")
    );

    let gm = Value::Array(gemini_native_auth_headers(&client, "AIza-up"));
    assert_eq!(
        header_value(&gm, "x-goog-api-key").as_deref(),
        Some("AIza-up")
    );
    assert!(header_value(&gm, "authorization").is_none());
    assert!(header_value(&gm, "x-api-key").is_none());
    assert_eq!(
        header_value(&gm, "x-goog-api-client").as_deref(),
        Some("genai-js/0.24.0")
    );
    assert_eq!(
        header_value(&gm, "user-agent").as_deref(),
        Some("claude-cli/2.1")
    );
}

#[test]
fn catalog_reasoning_and_claude_version_inference() {
    use crate::catalog::*;

    for (raw, want) in [
        ("claude-opus-4-7", Some(("opus", 4, 7))),
        ("Claude-Sonnet-4.6", Some(("sonnet", 4, 6))),
        ("claude-3-7-sonnet-20250219", Some(("sonnet", 3, 7))),
        ("claude-haiku-4", Some(("haiku", 4, 0))),
        ("gpt-5.4", None),
    ] {
        assert_eq!(parse_claude_version(raw), want, "claude version: {raw}");
    }

    for m in ["gpt-4.1", "gpt-3.5-turbo", "claude-3-5-sonnet"] {
        assert_eq!(infer_known_reasoning(m), Some((false, &[][..])), "{m}");
    }
    assert_eq!(
        infer_known_reasoning("deepseek-chat"),
        Some((true, &["none", "high"][..]))
    );
    for m in ["o10-fake", "gemini-2.5-flash-image"] {
        assert_eq!(infer_known_reasoning(m), None, "{m}");
    }
    let check_r = |model: &str, want: &[&str]| {
        assert_eq!(infer_known_reasoning(model), Some((true, want)), "{model}");
    };
    check_r(
        "claude-opus-4-7",
        &["low", "medium", "high", "xhigh", "max"],
    );
    check_r("claude-opus-4-5", &["low", "medium", "high"]);
    check_r("claude-sonnet-4-6", &["low", "medium", "high", "max"]);
    check_r("gpt-5-pro", &["high"]);
    check_r("gpt-5.2-pro", &["medium", "high", "xhigh"]);
    check_r("gpt-5.4", &["none", "low", "medium", "high", "xhigh"]);
    check_r("gpt-5.2-codex", &["low", "medium", "high", "xhigh"]);
    check_r("gpt-5.1-codex-max", &["low", "medium", "high", "xhigh"]);
    check_r("gpt-5-mini", &["minimal", "low", "medium", "high"]);
    check_r(
        "gpt-6-sol",
        &["none", "low", "medium", "high", "xhigh", "max"],
    );
    check_r(
        "gpt-6.2-preview",
        &["low", "medium", "high", "xhigh", "max"],
    );
    check_r("o3-mini", &["low", "medium", "high"]);
    check_r("gemini-4-neon", &["low", "medium", "high", "xhigh"]);
    check_r("gemini-3-flash", &["minimal", "low", "medium", "high"]);
    check_r("gemini-3-flash-image", &["minimal", "high"]);
    check_r("gemini-2.5-pro", &["low", "medium", "high", "max"]);
    check_r(
        "gemini-2.5-flash",
        &["none", "low", "medium", "high", "max"],
    );

    // Explicit disable overrides inference and efforts
    let src_disabled = json!({
        "reasoning_efforts": ["low", "high"],
        "capabilities": {"reasoning": false}
    });
    let mut entry = serde_json::Map::new();
    attach_reasoning_metadata("o3", src_disabled.as_object().unwrap(), &mut entry);
    assert!(entry.get("reasoning_efforts").is_none());

    // Unknown thinking=true preserves existing capabilities without fabricating efforts
    let src_unknown = json!({"thinking": true, "default_reasoning_effort": "High"});
    let mut entry2 = serde_json::Map::new();
    entry2.insert("capabilities".into(), json!({"tool_call": true}));
    attach_reasoning_metadata(
        "acme/future-think",
        src_unknown.as_object().unwrap(),
        &mut entry2,
    );
    assert_eq!(entry2["capabilities"]["reasoning"], true);
    assert_eq!(entry2["capabilities"]["tool_call"], true);
    assert!(entry2.get("reasoning_efforts").is_none());
    assert_eq!(entry2["default_reasoning_effort"], "high");
}

#[test]
fn catalog_web_search_media_classification_and_model_parsers() {
    use crate::catalog::*;

    assert_eq!(
        url_host_lower("https://API.OpenAI.com:443/v1/models?x=1"),
        "api.openai.com"
    );
    assert_eq!(url_host_lower("http://[::1]:8080/v1"), "::1");

    let check_ws = |host: &str, model: &str, key: &str, want: &[&str]| {
        let ws = infer_web_search_capability_for_host(host, model).expect("web_search");
        assert_eq!(ws[key], json!(want), "{host}/{model}");
    };
    check_ws(
        "api.openai.com",
        "gpt-5.2",
        "protocols",
        &["openai_responses"],
    );
    check_ws(
        "api.openai.com",
        "gpt-4o-search-preview",
        "protocols",
        &["openai_responses", "openai_chat"],
    );
    check_ws(
        "api.anthropic.com",
        "claude-sonnet-4-6",
        "protocols",
        &["anthropic"],
    );
    check_ws(
        "generativelanguage.googleapis.com",
        "gemini-2.5-pro",
        "protocols",
        &["gemini"],
    );
    check_ws(
        "generativelanguage.googleapis.com",
        "gemini-2.5-flash-image",
        "protocols",
        &[],
    );
    check_ws(
        "api.deepseek.com",
        "deepseek-v4",
        "quirks",
        &["deepseek_native_web_tools"],
    );
    check_ws("api.x.ai", "grok-4", "quirks", &["omit_include_sources"]);
    check_ws(
        "ark.cn-beijing.volces.com",
        "doubao",
        "quirks",
        &["ark_minimal_tool"],
    );
    check_ws("api.z.ai", "glm-5", "protocols", &["openai_responses"]);
    check_ws(
        "openrouter.ai",
        "openai/gpt-4o",
        "quirks",
        &["openrouter_web_plugin"],
    );
    check_ws("api.minimax.io", "MiniMax-M1", "protocols", &[]);
    assert!(infer_web_search_capability_for_host("relay.example.com", "gpt-5").is_none());

    let empty = serde_json::Map::new();
    assert_eq!(
        classify_media_model("dall-e-3", &empty),
        Some(MediaKind::Image)
    );
    assert_eq!(
        classify_media_model("sora-2", &empty),
        Some(MediaKind::Video)
    );
    let api_img = json!({"supported_apis": ["images"]});
    assert_eq!(
        classify_media_model("custom-draw", api_img.as_object().unwrap()),
        Some(MediaKind::Image)
    );
    let mod_vid = json!({"architecture": {"output_modalities": ["video"]}});
    assert_eq!(
        classify_media_model("custom-vid", mod_vid.as_object().unwrap()),
        Some(MediaKind::Video)
    );
    assert!(is_multimodal_image_model("gemini-nano-banana-3", &empty));
    assert!(is_multimodal_image_model(
        "custom-mm",
        json!({"output_modalities": ["text", "image"]})
            .as_object()
            .unwrap()
    ));
    assert!(is_unsupported_media_model("whisper-1"));
    assert!(is_unsupported_media_model("gemini-2.5-flash-tts"));
    assert!(!is_unsupported_media_model("text-embedding-3-large"));

    // OpenAI-compatible parser (data[] + dedup + media + passthrough + allowlist + strip prefix)
    let oai_body = json!({
        "data": [
            {"id": "models/gpt-5.4", "name": "gpt-5.4-slug", "display_name": "GPT 5.4"},
            {"id": "models/gpt-5.4"},
            {"id": "models/dall-e-3"},
            {"id": "models/text-embedding-3-large"},
            {"id": "models/whisper-1"}
        ]
    });
    let parsed = parse_openai_compatible_models(
        &oai_body,
        &["openai", "openai_responses"],
        "api.openai.com",
        true,
        None,
    )
    .expect("oai parse");
    let ids: Vec<&str> = parsed.iter().filter_map(|m| m["id"].as_str()).collect();
    assert_eq!(ids, ["gpt-5.4", "dall-e-3", "text-embedding-3-large"]);
    assert_eq!(parsed[0]["name"], "GPT 5.4");
    assert_eq!(
        parsed[0]["protocols"],
        json!(["openai", "openai_responses"])
    );
    assert_eq!(
        parsed[0]["reasoning_efforts"],
        json!(["none", "low", "medium", "high", "xhigh"])
    );
    assert_eq!(parsed[1]["protocols"], json!(["images"]));
    assert_eq!(parsed[2]["protocols"], json!(["embeddings"]));

    let filtered = parse_openai_compatible_models(
        &json!([{"id": "a"}, {"id": "b"}]),
        &["openai"],
        "relay.example.com",
        false,
        Some(&["b".to_string()]),
    )
    .expect("top-level array");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["id"], "b");
    assert!(
        parse_openai_compatible_models(&json!({"models": []}), &["openai"], "", false, None)
            .is_err()
    );

    // Gemini native parser
    let gm_body = json!({
        "models": [
            {
                "name": "models/gemini-2.5-pro",
                "displayName": "Gemini 2.5 Pro",
                "inputTokenLimit": 1048576,
                "outputTokenLimit": 65536,
                "thinking": true,
                "supportedGenerationMethods": ["generateContent", "streamGenerateContent"]
            },
            {
                "name": "models/gemini-nano-banana-3",
                "displayName": "Nano Banana 3",
                "supportedGenerationMethods": ["generateContent"]
            },
            {
                "name": "models/imagen-3.0-generate-002",
                "supportedGenerationMethods": ["predict"]
            },
            {
                "name": "models/veo-2.0-generate-001",
                "supportedGenerationMethods": ["predictLongRunning"]
            },
            {
                "name": "models/embedding-001",
                "supportedGenerationMethods": ["embedContent"]
            }
        ]
    });
    let gm_parsed = parse_gemini_native_models(
        &gm_body,
        &["gemini", "openai"],
        "generativelanguage.googleapis.com",
        None,
    )
    .expect("gm native");
    assert_eq!(gm_parsed.len(), 5);
    assert_eq!(
        gm_parsed[0]["limit"],
        json!({"context": 1048576, "output": 65536})
    );
    assert_eq!(gm_parsed[0]["web_search"]["protocols"], json!(["gemini"]));
    assert_eq!(
        gm_parsed[1]["capabilities"]["output"],
        json!({"text": true, "image": true, "video": false})
    );
    assert_eq!(gm_parsed[2]["protocols"], json!(["images"]));
    assert_eq!(gm_parsed[3]["protocols"], json!(["videos"]));
    assert_eq!(gm_parsed[4]["protocols"], json!(["embeddings"]));

    let gm_allow = parse_gemini_native_models(
        &gm_body,
        &["gemini"],
        "generativelanguage.googleapis.com",
        Some(&["models/gemini-2.5-pro".to_string()]),
    )
    .expect("gm allowlist");
    assert_eq!(gm_allow.len(), 1);
    assert_eq!(gm_allow[0]["id"], "gemini-2.5-pro");
    assert!(parse_gemini_native_models(&json!({"data": []}), &["gemini"], "", None).is_err());
}

#[test]
fn gemini_media_request_and_response_translators() {
    use crate::media::*;

    let base = "https://generativelanguage.googleapis.com/v1beta/openai";
    let (img_url, img_body, is_gc) = build_gemini_image_request(
        base,
        &json!({
            "model": "models/imagen-3.0-generate-002",
            "prompt": "a red panda",
            "size": "1280x720",
            "n": 8,
            "resolution": "2K",
            "image": "data:image/png;base64,AAAA"
        }),
        true,
    )
    .expect("imagen");
    assert!(!is_gc);
    assert_eq!(
        img_url,
        "https://generativelanguage.googleapis.com/v1beta/models/imagen-3.0-generate-002:predict"
    );
    assert_eq!(img_body["parameters"]["sampleCount"], 4);
    assert_eq!(img_body["parameters"]["aspectRatio"], "16:9");
    assert_eq!(img_body["parameters"]["imageSize"], "2K");
    assert_eq!(
        img_body["instances"][0]["image"]["bytesBase64Encoded"],
        "AAAA"
    );

    let (nb_url, nb_body, is_gc2) = build_gemini_image_request(
        base,
        &json!({
            "model": "google/gemini-nano-banana-3",
            "prompt": "golden banana",
            "aspect_ratio": "16:9",
            "image_size": "2k",
            "images": [{"image_url": "https://cdn.example/ref.png"}]
        }),
        false,
    )
    .expect("nano banana");
    assert!(is_gc2);
    assert_eq!(
        nb_url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-nano-banana-3:generateContent"
    );
    assert_eq!(
        nb_body["generationConfig"]["imageConfig"]["imageSize"],
        "2K"
    );
    assert!(build_gemini_image_request(base, &json!({"prompt": "  "}), false).is_err());

    let img_resp = translate_gemini_image_response(
        "models/imagen-3.0-generate-002",
        &json!({"predictions": [{"bytesBase64Encoded": "iVBOR", "mimeType": "image/png", "prompt": "rev"}]}),
        false,
    )
    .expect("imagen resp");
    assert_eq!(img_resp["model"], "imagen-3.0-generate-002");
    assert_eq!(img_resp["data"][0]["b64_json"], "iVBOR");
    assert_eq!(img_resp["data"][0]["revised_prompt"], "rev");
    let gc_resp = translate_gemini_image_response(
        "gemini-nano-banana-3",
        &json!({"candidates": [{"content": {"parts": [{"inlineData": {"mimeType": "image/jpeg", "data": "CCC"}}]}}]}),
        true,
    )
    .expect("gc resp");
    assert_eq!(gc_resp["data"][0]["b64_json"], "CCC");
    assert!(translate_gemini_image_response("imagen", &json!({"predictions": []}), false).is_err());

    let (veo_url, veo_body) = build_gemini_veo_create_request(
        base,
        &json!({
            "model": "veo-2.0-generate-001",
            "prompt": "waves",
            "seconds": "6",
            "size": "1280x720",
            "input_reference": {"image_url": "data:image/png;base64,BBBB"}
        }),
    )
    .expect("veo req");
    assert_eq!(
        veo_url,
        "https://generativelanguage.googleapis.com/v1beta/models/veo-2.0-generate-001:predictLongRunning"
    );
    assert_eq!(veo_body["parameters"]["durationSeconds"], 6);
    assert_eq!(
        veo_body["instances"][0]["image"]["bytesBase64Encoded"],
        "BBBB"
    );
    assert!(build_gemini_veo_create_request(base, &json!({})).is_err());

    assert_eq!(
        gemini_veo_operation_url(base, "/v1beta/models/veo-2/operations/op1").expect("op url"),
        "https://generativelanguage.googleapis.com/v1beta/models/veo-2/operations/op1"
    );
    assert!(gemini_veo_operation_url(base, "../etc").is_err());

    let created = translate_gemini_veo_create_response(
        "models/veo-2.0-generate-001",
        &json!({"name": "models/veo-2.0-generate-001/operations/op-1"}),
    )
    .expect("create resp");
    assert_eq!(created["status"], "queued");
    assert_eq!(created["model"], "veo-2.0-generate-001");
    assert!(translate_gemini_veo_create_response("veo-2", &json!({})).is_err());

    let in_prog = translate_gemini_veo_status_response("op-1", &json!({"metadata": {"pct": 50}}));
    assert_eq!(in_prog["status"], "in_progress");
    let failed = translate_gemini_veo_status_response(
        "op-1",
        &json!({"done": true, "error": {"message": "safety"}}),
    );
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["message"], "safety");
    let completed = translate_gemini_veo_status_response(
        "models/veo-2/operations/op-1",
        &json!({
            "done": true,
            "response": {
                "generateVideoResponse": {
                    "generatedSamples": [{"video": {"uri": "https://generativelanguage.googleapis.com/v1beta/files/v1:download"}}]
                }
            }
        }),
    );
    assert_eq!(completed["status"], "completed");
    assert_eq!(
        gemini_video_download_url(completed["video_url"].as_str().unwrap()).expect("dl"),
        "https://generativelanguage.googleapis.com/v1beta/files/v1:download?alt=media"
    );
    assert_eq!(
        gemini_video_download_url("https://example.com/files/v1?foo=1").expect("dl2"),
        "https://example.com/files/v1?foo=1&alt=media"
    );
    assert_eq!(
        gemini_video_download_url("https://example.com/files/v1?alt=media").expect("dl3"),
        "https://example.com/files/v1?alt=media"
    );
    assert!(gemini_video_download_url("ftp://bad").is_err());
}
