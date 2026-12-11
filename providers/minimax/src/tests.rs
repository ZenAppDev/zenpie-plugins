use serde_json::{Value, json};
use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};
use zenpie_plugins_kit::{header, header_value};

use super::*;

#[test]
fn settings_support_global_cn_both_and_cn_host_allowlist() {
    let default = Settings::parse(&json!({})).expect("default");
    assert_eq!(default.region, RegionMode::Both);
    assert_eq!(default.cn_host, CN_DEFAULT_HOST);
    assert_eq!(
        default
            .active_sites()
            .iter()
            .map(|s| (s.id, s.host))
            .collect::<Vec<_>>(),
        vec![
            ("minimax", "api.minimax.io"),
            ("minimax-cn", "api.minimaxi.com")
        ]
    );
    assert_eq!(
        default.resolve_site("minimax").expect("global").host,
        "api.minimax.io"
    );
    assert_eq!(
        default.resolve_site("minimax-cn").expect("cn").host,
        "api.minimaxi.com"
    );

    let cn_only = Settings::parse(&json!({"region": "cn", "cn_host": "https://api.minimax.cn/"}))
        .expect("cn_only");
    assert_eq!(cn_only.region, RegionMode::China);
    assert_eq!(cn_only.cn_host, "api.minimax.cn");
    assert_eq!(
        cn_only
            .active_sites()
            .iter()
            .map(|s| (s.id, s.host))
            .collect::<Vec<_>>(),
        vec![("minimax-cn", "api.minimax.cn")]
    );
    // 仅国内站模式下 minimax 与 minimax-cn 均落到国内站主机
    assert_eq!(
        cn_only.resolve_site("minimax-cn").expect("cn").host,
        "api.minimax.cn"
    );
    assert_eq!(
        cn_only.resolve_site("minimax").expect("alias").host,
        "api.minimax.cn"
    );

    let global_only = Settings::parse(&json!({"region": "international"})).expect("global");
    assert_eq!(global_only.region, RegionMode::Global);
    assert_eq!(
        global_only
            .active_sites()
            .iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec!["minimax"]
    );
    assert_eq!(
        global_only
            .resolve_site("minimax-cn")
            .expect_err("cn disabled")
            .code,
        "invalid-input"
    );

    for bad in [
        json!({"region": "mars"}),
        json!({"region": 123}),
        json!({"cn_host": "evil.example.com"}),
        json!({"cn_host": 42}),
        json!("not-an-object"),
    ] {
        assert_eq!(
            Settings::parse(&bad).expect_err("bad").code,
            "invalid-input",
            "{bad}"
        );
    }
}

#[test]
fn key_validation_accepts_payg_and_coding_plan_and_rejects_malformed() {
    assert_eq!(
        check_key("  sk-cp-abc_123-XYZ  \n").as_deref(),
        Ok("sk-cp-abc_123-XYZ")
    );
    assert_eq!(
        check_key("eyJhbGciOiJSUzI1NiJ9.payload.sig").as_deref(),
        Ok("eyJhbGciOiJSUzI1NiJ9.payload.sig")
    );
    assert_eq!(
        check_key("sk-api-token-01").as_deref(),
        Ok("sk-api-token-01")
    );
    assert!(is_coding_plan_key(" sk-cp-test "));
    assert!(!is_coding_plan_key("eyJhbGciOiJSUzI1NiJ9.a.b"));
    assert!(!is_coding_plan_key("sk-api-test"));

    for malformed in [
        "",
        "   ",
        "sk-cp-bad key",
        "sk-cp-bad\r\nx: 1",
        "sk-cp-中文",
    ] {
        assert_eq!(
            check_key(malformed).expect_err(malformed).code,
            "unauthorized"
        );
    }
}

#[test]
fn gateway_paths_map_to_minimax_endpoints_strictly() {
    assert_eq!(
        upstream_url("api.minimax.io", CHAT_PATH).as_deref(),
        Some("https://api.minimax.io/v1/chat/completions")
    );
    assert_eq!(
        upstream_url("api.minimaxi.com", RESPONSES_PATH).as_deref(),
        Some("https://api.minimaxi.com/v1/responses")
    );
    assert_eq!(
        upstream_url("api.minimaxi.com", MESSAGES_PATH).as_deref(),
        Some("https://api.minimaxi.com/anthropic/v1/messages")
    );
    assert_eq!(
        upstream_url("api.minimax.cn", COUNT_TOKENS_PATH).as_deref(),
        Some("https://api.minimax.cn/anthropic/v1/messages/count_tokens")
    );

    for rejected in [
        "",
        "/v1/models",
        "/v1/chat/completions/",
        "/v1/chat/completions?foo=1",
        "/v1/messages?beta=true",
        "/v1/messages#frag",
        "/v1beta/models/gemini:generateContent",
        "https://evil.example/v1/messages",
    ] {
        assert_eq!(upstream_url("api.minimax.io", rejected), None, "{rejected}");
    }

    assert!(is_allowed_inference_method("POST"));
    assert!(is_allowed_inference_method("post"));
    assert!(is_allowed_inference_method("GET"));
    assert!(!is_allowed_inference_method("DELETE"));
    assert_eq!(parse_media_route("GET", CHAT_PATH), None);
}

#[test]
fn auth_headers_strip_client_credentials_and_preserve_native_ua_verbatim() {
    let client = json!([
        header("Authorization", "Bearer zpk_gateway_key"),
        header("x-api-key", "zpk_gateway_key"),
        header("x-goog-api-key", "zpk_gateway_key"),
        header("api-key", "zpk_gateway_key"),
        header("User-Agent", "claude-cli/2.1.0 (external, cli)"),
        header("anthropic-beta", "interleaved-thinking-2025-05-14"),
        header("openai-beta", "responses=v1"),
        header("x-stainless-os", "Windows"),
        header("content-type", "application/json"),
        header("accept", "text/event-stream"),
        header("Host", "api.minimaxi.com"),
        header("content-length", "42"),
        header("cookie", "sid=1"),
    ]);

    let chat = Value::Array(auth_headers(&client, "sk-cp-live", CHAT_PATH));
    assert_eq!(
        header_value(&chat, "authorization").as_deref(),
        Some("Bearer sk-cp-live")
    );
    assert_eq!(
        header_value(&chat, "user-agent").as_deref(),
        Some("claude-cli/2.1.0 (external, cli)"),
        "原生 Agent User-Agent 必须原样透传"
    );
    for gone in [
        "x-api-key",
        "x-goog-api-key",
        "api-key",
        "host",
        "content-length",
        "cookie",
    ] {
        assert!(header_value(&chat, gone).is_none(), "{gone} 应被去掉");
    }
    for kept in [
        "content-type",
        "accept",
        "anthropic-beta",
        "openai-beta",
        "x-stainless-os",
    ] {
        assert!(header_value(&chat, kept).is_some(), "{kept} 应保留");
    }
    assert!(header_value(&chat, "anthropic-version").is_none());

    // 客户端未带 User-Agent 时绝不私自注入
    let bare = Value::Array(auth_headers(
        &json!([header("content-type", "application/json")]),
        "sk-cp-live",
        CHAT_PATH,
    ));
    assert!(header_value(&bare, "user-agent").is_none());

    // Anthropic Messages 缺 anthropic-version 时补 2023-06-01；自带时优先保留
    let msg_default = Value::Array(auth_headers(&client, "sk-cp-live", MESSAGES_PATH));
    assert_eq!(
        header_value(&msg_default, "anthropic-version").as_deref(),
        Some("2023-06-01")
    );
    assert_eq!(
        header_value(&msg_default, "authorization").as_deref(),
        Some("Bearer sk-cp-live")
    );
    assert!(header_value(&msg_default, "x-api-key").is_none());

    let msg_custom = Value::Array(auth_headers(
        &json!([
            header("anthropic-version", "2024-01-01"),
            header("user-agent", "claude-cli/2.1.0")
        ]),
        "sk-cp-live",
        COUNT_TOKENS_PATH,
    ));
    assert_eq!(
        header_value(&msg_custom, "anthropic-version").as_deref(),
        Some("2024-01-01")
    );
    assert_eq!(
        header_value(&msg_custom, "user-agent").as_deref(),
        Some("claude-cli/2.1.0")
    );
}

#[test]
fn key_outcome_handles_minimax_http_and_base_resp_codes() {
    assert_eq!(key_outcome(401, None, None, None), ("unauthorized", None));
    assert_eq!(
        key_outcome(429, None, None, Some(12_000)),
        ("rate-limited", Some(12_000))
    );
    assert_eq!(
        key_outcome(429, None, None, None),
        ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
    );
    assert_eq!(
        key_outcome(402, None, None, None),
        ("quota-exhausted", None)
    );
    assert_eq!(
        key_outcome(429, Some(CODE_INSUFFICIENT_BALANCE), None, None),
        ("quota-exhausted", None)
    );
    assert_eq!(
        key_outcome(403, Some(CODE_INVALID_API_KEY), None, None),
        ("unauthorized", None)
    );
    assert_eq!(
        key_outcome(403, None, Some("authorized_error"), None),
        ("unauthorized", None)
    );
    assert_eq!(
        key_outcome(403, None, Some("authentication_error"), None),
        ("unauthorized", None)
    );
    assert_eq!(
        key_outcome(403, Some(CODE_USAGE_LIMIT_EXCEEDED), None, None),
        ("quota-exhausted", None)
    );
    assert_eq!(
        key_outcome(403, Some(CODE_RATE_LIMIT), None, None),
        ("rate-limited", None)
    );
    assert_eq!(
        key_outcome(403, Some(routing::CODE_INPUT_SENSITIVE), None, None),
        ("ok", None)
    );
    assert_eq!(
        key_outcome(403, None, Some("safety_check_failed"), None),
        ("ok", None)
    );
    assert_eq!(key_outcome(403, None, None, None), ("ok", None));
    assert_eq!(
        key_outcome(503, None, None, None),
        ("transient-error", None)
    );
    assert_eq!(
        key_outcome(200, Some(CODE_INVALID_API_KEY), None, None),
        ("unauthorized", None)
    );
    assert_eq!(
        key_outcome(200, Some(CODE_RATE_LIMIT), None, None),
        ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
    );
    assert_eq!(key_outcome(200, None, None, None), ("ok", None));

    assert_eq!(
        base_resp_error(br#"{"base_resp":{"status_code":2049,"status_msg":"invalid api key"}}"#),
        Some((2049, "invalid api key".to_string()))
    );
    assert_eq!(
        base_resp_error(br#"{"base_resp":{"status_code":0,"status_msg":"success"}}"#),
        None
    );
}

#[test]
fn catalog_enriches_known_models_filters_media_and_applies_allowlist() {
    let body = json!({
        "object": "list",
        "data": [
            {"id": "MiniMax-M4", "object": "model", "owned_by": "minimax"},
            {"id": "MiniMax-M3.1-Flash", "object": "model", "owned_by": "minimax"},
            {"id": "MiniMax-M2.7", "object": "model", "owned_by": "minimax"},
            {"id": "MiniMax-M9-Future", "object": "model", "owned_by": "minimax"},
            {"id": "speech-02-hd", "object": "model"},
            {"id": "video-01", "object": "model"},
            {"id": "embo-01", "object": "model"}
        ]
    });
    let models = catalog_models(&body, None);
    let ids: Vec<&str> = models
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    assert_eq!(
        ids,
        [
            "MiniMax-M4",
            "MiniMax-M3.1-Flash",
            "MiniMax-M2.7",
            "MiniMax-M9-Future",
            "video-01",
            "embo-01",
            "image-01",
            "MiniMax-Hailuo-02",
            "T2V-01",
            "I2V-01",
        ]
    );
    assert_eq!(models[4]["protocols"], json!(["videos"]));
    assert_eq!(
        models[4]["capabilities"]["output_modalities"],
        json!(["video"])
    );
    assert_eq!(models[5]["protocols"], json!(["embeddings"]));
    assert_eq!(models[5]["supported_apis"], json!(["embeddings"]));
    assert_eq!(models[5]["capabilities"]["reasoning"], false);
    assert_eq!(models[6]["id"], "image-01");
    assert_eq!(models[6]["protocols"], json!(["images"]));
    assert_eq!(models[6]["supported_apis"], json!(["images"]));
    assert_eq!(models[6]["preferred_api"], json!("images"));
    assert_eq!(models[6]["preferred_protocol"], json!("images"));
    assert_eq!(
        models[6]["capabilities"]["output_modalities"],
        json!(["image"])
    );
    assert_eq!(
        models[6]["capabilities"]["output"],
        json!({"text": false, "image": true, "video": false})
    );
    assert_eq!(
        models[6]["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );
    for vid in &models[7..10] {
        assert_eq!(vid["protocols"], json!(["videos"]));
        assert_eq!(vid["supported_apis"], json!(["videos"]));
        assert_eq!(vid["preferred_api"], json!("videos"));
        assert_eq!(vid["preferred_protocol"], json!("videos"));
        assert_eq!(vid["capabilities"]["output_modalities"], json!(["video"]));
        assert_eq!(
            vid["capabilities"]["output"],
            json!({"text": false, "image": false, "video": true})
        );
    }
    assert_eq!(
        models[0]["limit"],
        json!({"context": 1_048_536, "output": 262_144})
    );
    assert_eq!(models[0]["capabilities"]["input"]["image"], true);
    assert_eq!(models[0]["capabilities"]["input"]["video"], true);
    assert_eq!(models[0]["preferred_protocol"], "anthropic");
    assert_eq!(
        models[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(
        models[1]["limit"],
        json!({"context": 1_048_576, "output": 524_288})
    );
    assert_eq!(
        models[2]["limit"],
        json!({"context": 204_800, "output": 131_072})
    );
    assert_eq!(models[2]["capabilities"]["input"]["image"], false);
    assert_eq!(models[3]["preferred_protocol"], "openai");
    assert_eq!(
        models[3]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );

    let allow = vec!["MiniMax-M4".to_string(), "MiniMax-M2.7".to_string()];
    let filtered = catalog_models(&body, Some(&allow));
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0]["id"], "MiniMax-M4");
    assert_eq!(filtered[1]["id"], "MiniMax-M2.7");

    let cfg = Settings::default();
    let parsed = parse_allowlist(&json!({"cn": {"models": ["MiniMax-M4"]}}), &cfg.cn_site())
        .expect("allowlist");
    assert_eq!(parsed, Some(vec!["MiniMax-M4".to_string()]));
}

#[test]
fn quota_view_matches_magpie_semantics_including_video_counts_and_exhausted() {
    let site = Settings::default().cn_site();
    let h: i64 = 3600 * 1000;
    let payload = json!({
        "model_remains": [
            {
                "model_name": "general",
                "start_time": 1791100800000_i64,
                "end_time": 1791100800000_i64 + 5 * h,
                "current_interval_total_count": 0,
                "current_interval_usage_count": 0,
                "current_interval_remaining_percent": 72,
                "current_interval_status": 1,
                "weekly_start_time": 1791043200000_i64,
                "weekly_end_time": 1791043200000_i64 + 168 * h,
                "current_weekly_total_count": 0,
                "current_weekly_usage_count": 0,
                "current_weekly_remaining_percent": 90,
                "current_weekly_status": 1
            },
            {
                "model_name": "video",
                "start_time": 1791043200000_i64,
                "end_time": 1791043200000_i64 + 24 * h,
                "current_interval_total_count": 5,
                "current_interval_usage_count": 1,
                "current_interval_remaining_percent": 80,
                "current_interval_status": 1,
                "weekly_start_time": 1791043200000_i64,
                "weekly_end_time": 1791043200000_i64 + 168 * h,
                "current_weekly_total_count": 35,
                "current_weekly_usage_count": 34,
                "current_weekly_remaining_percent": 97.14,
                "current_weekly_status": 1
            },
            {
                "model_name": "music",
                "current_interval_remaining_percent": 100,
                "current_interval_status": 3,
                "current_interval_total_count": 0,
                "current_weekly_remaining_percent": 100,
                "current_weekly_status": 3,
                "current_weekly_total_count": 0
            }
        ],
        "base_resp": {"status_code": 0, "status_msg": "success"}
    });

    let view = quota_view(&site, &payload).expect("quota_view");
    assert_eq!(view["plan"], "minimax-cn");
    assert_eq!(view["label"], "MiniMax (China)");
    assert_eq!(view["tier"], "coding_plan");
    assert_eq!(view["healthy"], true);
    assert!(view.get("warning").is_none());
    let ws = view["windows"].as_array().expect("windows");
    assert_eq!(ws.len(), 4, "music 无限额且总量为 0 应被忽略");
    assert_eq!(ws[0]["name"], "5 hours");
    assert_eq!(ws[0]["usage_percent"], 28.0);
    assert_eq!(ws[0]["used"], Value::Null);
    assert_eq!(ws[0]["aside"], false);
    assert_eq!(ws[1]["name"], "7 days");
    assert_eq!(ws[1]["usage_percent"], 10.0);
    // video 日窗口 usage_count=1 表示已用 1/5（剩余 80%）
    assert_eq!(ws[2]["name"], "Video · 24 hours");
    assert_eq!(ws[2]["used"], 1.0);
    assert_eq!(ws[2]["limit"], 5.0);
    assert_eq!(ws[2]["remaining"], 4.0);
    assert_eq!(ws[2]["unit"], "videos");
    assert_eq!(ws[2]["aside"], true);
    // video 周窗口 usage_count=34 表示剩余 34/35（剩余 97.14%），换算为已用 1/35
    assert_eq!(ws[3]["name"], "Video · 7 days");
    assert_eq!(ws[3]["used"], 1.0);
    assert_eq!(ws[3]["limit"], 35.0);
    assert_eq!(ws[3]["remaining"], 34.0);
    assert_eq!(ws[3]["unit"], "videos");

    // 主额度耗尽（status=2）时即使 remaining_percent 非 0 也记 100% 且标为不健康
    let exhausted = quota_view(
        &site,
        &json!({
            "model_remains": [{
                "model_name": "general",
                "start_time": 1791100800_i64,
                "end_time": 1791100800_i64 + 5 * 3600,
                "current_interval_remaining_percent": 40,
                "current_interval_status": 2,
                "current_interval_total_count": 0,
                "current_weekly_status": 3,
                "current_weekly_total_count": 0
            }],
            "base_resp": {"status_code": 0}
        }),
    )
    .expect("exhausted");
    assert_eq!(exhausted["healthy"], false);
    assert!(exhausted["warning"].is_string());
    assert_eq!(exhausted["windows"][0]["usage_percent"], 100.0);
    assert!(
        exhausted["windows"][0]["resets_at"]
            .as_str()
            .unwrap()
            .ends_with('Z')
    );

    // 与百分比不一致的计数应忽略
    assert_eq!(resolve_item_count(Some(2.0), Some(5.0), Some(50.0)), None);
    assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");
}

#[test]
fn describe_is_valid_declarative_ui_tree() {
    for cfg in [
        json!({}),
        json!({"region": "cn", "cn_host": "api.minimax.cn"}),
        json!({"region": "global"}),
        json!({"region": "invalid-region"}),
    ] {
        let page = describe(&cfg);
        let layout: PageLayout = serde_json::from_value(page["layout"].clone()).expect("layout");
        assert_eq!(layout, PageLayout::FormSettings);
        let nodes: Vec<DeclNode> = serde_json::from_value(page["nodes"].clone()).expect("nodes");
        assert!(!nodes.is_empty());
        let total: usize = nodes.iter().map(DeclNode::node_count).sum();
        assert!(total <= MAX_NODES);
        validate_layout(&layout).expect("layout valid");
        for node in &nodes {
            validate_tree(node).expect("decl tree valid");
        }
    }
}

#[test]
fn passthrough_paths_and_metadata_are_preserved() {
    for (path, expected) in [
        (EMBEDDINGS_PATH, "https://api.minimax.io/v1/embeddings"),
        (RERANK_PATH, "https://api.minimax.io/v1/rerank"),
        (SYSTEMONE_PATH, "https://api.minimax.io/v1/systemone"),
    ] {
        assert_eq!(
            upstream_url("api.minimax.io", path).as_deref(),
            Some(expected)
        );
        let hdrs = Value::Array(auth_headers(
            &json!([header("x-api-key", "zpk_gateway_key")]),
            "sk-cp-live",
            path,
        ));
        assert_eq!(
            header_value(&hdrs, "authorization").as_deref(),
            Some("Bearer sk-cp-live")
        );
        assert!(header_value(&hdrs, "x-api-key").is_none());
        assert!(header_value(&hdrs, "anthropic-version").is_none());
    }

    let models = catalog_models(
        &json!({
            "data": [
                {"id": "embo-01"},
                {"id": "minimax-rerank-1", "supported_apis": ["rerank"]},
                {"id": "minimax-judge-1", "supported_apis": ["decisions"]}
            ]
        }),
        None,
    );
    assert_eq!(models.len(), 7);
    assert_eq!(models[0]["protocols"], json!(["embeddings"]));
    assert_eq!(models[1]["protocols"], json!(["rerank"]));
    assert_eq!(models[1]["supported_apis"], json!(["rerank"]));
    assert_eq!(models[2]["protocols"], json!(["systemone"]));
    assert_eq!(models[2]["supported_apis"], json!(["decisions"]));
}

#[test]
fn minimax_media_routing_and_translations() {
    assert_eq!(
        parse_media_route("POST", "/v1/images/generations"),
        Some(MediaRoute::ImageGenerations)
    );
    assert_eq!(
        parse_media_route("POST", "/v1/images/edits"),
        Some(MediaRoute::ImageEdits)
    );
    assert_eq!(
        parse_media_route("POST", "/v1/videos"),
        Some(MediaRoute::VideoCreate)
    );
    assert_eq!(
        parse_media_route("GET", "/v1/videos/mm-task-1"),
        Some(MediaRoute::VideoStatus("mm-task-1".into()))
    );
    assert_eq!(
        parse_media_route("GET", "/v1/videos/mm-task-1/content"),
        Some(MediaRoute::VideoContent("mm-task-1".into()))
    );
    assert_eq!(
        image_generation_url(GLOBAL_HOST),
        "https://api.minimax.io/v1/image_generation"
    );
    assert_eq!(
        video_generation_url(CN_DEFAULT_HOST),
        "https://api.minimaxi.com/v1/video_generation"
    );
    assert_eq!(
        video_query_url(CN_DEFAULT_HOST, "task/1"),
        "https://api.minimaxi.com/v1/query/video_generation?task_id=task%2F1"
    );
    assert_eq!(
        file_retrieve_url(CN_DEFAULT_HOST, "file-1"),
        "https://api.minimaxi.com/v1/files/retrieve?file_id=file-1"
    );

    let img_req = build_minimax_image_request(
        &json!({
            "model": "image-01",
            "prompt": "sunrise over mountains",
            "size": "1280x720",
            "n": 2,
            "images": [{"image_url": "https://example.com/ref.png"}]
        }),
        true,
    )
    .expect("img req");
    assert_eq!(img_req["response_format"], "base64");
    assert_eq!(img_req["aspect_ratio"], "16:9");
    assert_eq!(img_req["n"], 2);
    assert_eq!(
        img_req["subject_reference"][0]["image_file"],
        "https://example.com/ref.png"
    );

    let img_resp = translate_minimax_image_response(
        "image-01",
        &json!({
            "data": {"image_base64": ["iVBORw0KGgo="]},
            "base_resp": {"status_code": 0, "status_msg": "success"}
        }),
    )
    .expect("img resp");
    assert_eq!(img_resp["model"], "image-01");
    assert_eq!(img_resp["data"][0]["b64_json"], "iVBORw0KGgo=");
    assert_eq!(img_resp["data"][0]["mime_type"], "image/png");

    let vid_req = build_minimax_video_request(&json!({
        "model": "MiniMax-Hailuo-02",
        "prompt": "ocean drone shot",
        "seconds": 6,
        "size": "1920x1080",
        "input_reference": {"image_url": "https://example.com/frame.png"}
    }))
    .expect("vid req");
    assert_eq!(vid_req["duration"], 6);
    assert_eq!(vid_req["resolution"], "1080P");
    assert_eq!(
        vid_req["first_frame_image"],
        "https://example.com/frame.png"
    );

    let vid_created = translate_minimax_video_create_response(
        "MiniMax-Hailuo-02",
        &json!({"task_id": "mm-99", "base_resp": {"status_code": 0}}),
    )
    .expect("vid created");
    assert_eq!(vid_created["id"], "mm-99");
    assert_eq!(vid_created["status"], "queued");

    assert_eq!(normalize_minimax_video_status("Queueing"), "queued");
    assert_eq!(normalize_minimax_video_status("Preparing"), "in_progress");
    assert_eq!(normalize_minimax_video_status("Processing"), "in_progress");
    assert_eq!(normalize_minimax_video_status("Success"), "completed");
    assert_eq!(normalize_minimax_video_status("Fail"), "failed");

    let dl = extract_minimax_download_url(&json!({
        "file": {"download_url": "https://public-cdn-video-data-algeng.oss-cn-wulanchabu.aliyuncs.com/v.mp4"}
    }));
    let polled = translate_minimax_video_status_response(
        "mm-99",
        &json!({"task_id": "mm-99", "status": "Success", "file_id": "f-1"}),
        dl.as_deref(),
    );
    assert_eq!(polled["status"], "completed");
    assert_eq!(polled["file_id"], "f-1");
    assert_eq!(
        polled["video_url"],
        "https://public-cdn-video-data-algeng.oss-cn-wulanchabu.aliyuncs.com/v.mp4"
    );
}
