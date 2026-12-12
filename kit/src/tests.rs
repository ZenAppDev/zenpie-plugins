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
