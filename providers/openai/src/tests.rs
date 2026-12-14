use super::*;
use zenpie_decl::{
    DeclNode, PageLayout, PluginUiDescribe, validate_actions, validate_config_schema,
    validate_layout, validate_status_view, validate_tree,
};

#[test]
fn routing_whitelist_and_method_enforcement() {
    assert_eq!(
        upstream_url("POST", "/v1/chat/completions").as_deref(),
        Some(CHAT_URL)
    );
    assert_eq!(
        upstream_url("post", "/v1/responses").as_deref(),
        Some(RESPONSES_URL)
    );
    assert_eq!(
        upstream_url("POST", "/v1/embeddings").as_deref(),
        Some(EMBEDDINGS_URL)
    );
    assert_eq!(
        upstream_url("POST", "/v1/images/generations").as_deref(),
        Some(IMAGES_GENERATIONS_URL)
    );
    assert_eq!(
        upstream_url("POST", "/v1/images/edits").as_deref(),
        Some(IMAGES_EDITS_URL)
    );
    assert_eq!(
        upstream_url("POST", "/v1/videos").as_deref(),
        Some(VIDEOS_URL)
    );
    assert_eq!(
        upstream_url("GET", "/v1/videos/video_abc-123").as_deref(),
        Some("https://api.openai.com/v1/videos/video_abc-123")
    );
    assert_eq!(
        upstream_url("get", "/v1/videos/video_abc-123/content").as_deref(),
        Some("https://api.openai.com/v1/videos/video_abc-123/content")
    );

    // 方法不匹配全部拒绝
    for (method, path) in [
        ("GET", "/v1/chat/completions"),
        ("GET", "/v1/responses"),
        ("GET", "/v1/embeddings"),
        ("GET", "/v1/images/generations"),
        ("GET", "/v1/images/edits"),
        ("GET", "/v1/videos"),
        ("POST", "/v1/videos/video_abc-123"),
        ("POST", "/v1/videos/video_abc-123/content"),
        ("DELETE", "/v1/videos/video_abc-123"),
    ] {
        assert_eq!(upstream_url(method, path), None, "应拒绝 {method} {path}");
    }

    // 未知路径、查询注入、片段、空白与路径穿越全部拒绝
    for (method, path) in [
        ("GET", "/v1/models"),
        ("POST", "/v1/messages"),
        ("POST", "/v1/chat/completions?foo=bar"),
        ("POST", "/v1/chat/completions#frag"),
        ("POST", "/v1/chat/completions\n"),
        ("GET", "/v1/videos/"),
        ("GET", "/v1/videos//content"),
        ("GET", "/v1/videos/../models"),
        ("GET", "/v1/videos/a/b"),
        ("GET", "/v1/videos/a/b/content"),
        ("GET", "/v1/videos/vid_1?variant=video"),
        ("GET", "/v1/videos/vid_1#frag"),
        ("GET", "/v1/videos/vid 1"),
    ] {
        assert_eq!(
            upstream_url(method, path),
            None,
            "应拒绝非法路径 {method} {path}"
        );
    }
}

#[test]
fn auth_headers_strip_inject_and_respect_client_overrides() {
    let client_headers = json!([
        header("authorization", "Bearer gateway-secret"),
        header("x-api-key", "leaked-key"),
        header("cookie", "sid=1"),
        header("host", "localhost:8080"),
        header("user-agent", "codex/1.2"),
        header("openai-beta", "assistants=v2"),
        header("content-type", "application/json")
    ]);
    let cfg = json!({
        "organization": "  org-team-1  ",
        "project": "proj_alpha"
    });
    let headers = auth_headers(&client_headers, "sk-live-openai", &cfg);
    let hdr_val = Value::Array(headers);

    assert_eq!(
        header_value(&hdr_val, "authorization").as_deref(),
        Some("Bearer sk-live-openai")
    );
    assert_eq!(header_value(&hdr_val, "x-api-key"), None);
    assert_eq!(header_value(&hdr_val, "cookie"), None);
    assert_eq!(header_value(&hdr_val, "host"), None);
    assert_eq!(
        header_value(&hdr_val, "user-agent").as_deref(),
        Some("codex/1.2")
    );
    assert_eq!(
        header_value(&hdr_val, "openai-beta").as_deref(),
        Some("assistants=v2")
    );
    assert_eq!(
        header_value(&hdr_val, "openai-organization").as_deref(),
        Some("org-team-1")
    );
    assert_eq!(
        header_value(&hdr_val, "openai-project").as_deref(),
        Some("proj_alpha")
    );

    // 客户端显式传入时优先保留客户端值，不重复注入
    let with_client_scope = json!([
        header("OpenAI-Organization", "org-client"),
        header("OpenAI-Project", "proj_client")
    ]);
    let overridden = Value::Array(auth_headers(&with_client_scope, "sk-live-openai", &cfg));
    let org_headers: Vec<&Value> = overridden
        .as_array()
        .expect("array")
        .iter()
        .filter(|h| {
            h.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case("openai-organization"))
        })
        .collect();
    assert_eq!(org_headers.len(), 1);
    assert_eq!(
        header_value(&overridden, "openai-organization").as_deref(),
        Some("org-client")
    );
    assert_eq!(
        header_value(&overridden, "openai-project").as_deref(),
        Some("proj_client")
    );

    // 含控制字符或空白的 org/project 不应注入
    let bad_cfg = json!({
        "organization": "org-bad\r\nX-Injected: 1",
        "project": "   "
    });
    let safe = Value::Array(auth_headers(&json!([]), "sk-live-openai", &bad_cfg));
    assert_eq!(header_value(&safe, "openai-organization"), None);
    assert_eq!(header_value(&safe, "openai-project"), None);

    // models_headers 携带 accept、Bearer 与可选组织/项目头
    let m_hdr = Value::Array(models_headers("sk-live-openai", &cfg));
    assert_eq!(
        header_value(&m_hdr, "accept").as_deref(),
        Some("application/json")
    );
    assert_eq!(
        header_value(&m_hdr, "authorization").as_deref(),
        Some("Bearer sk-live-openai")
    );
    assert_eq!(
        header_value(&m_hdr, "openai-organization").as_deref(),
        Some("org-team-1")
    );
    assert_eq!(
        header_value(&m_hdr, "openai-project").as_deref(),
        Some("proj_alpha")
    );
}

#[test]
fn key_validation_and_allowlist_parsing() {
    assert_eq!(
        check_key("  sk-proj-abc123  ").expect("valid key"),
        "sk-proj-abc123"
    );
    for bad in ["", "   ", "sk-has space", "sk-has\nnewline"] {
        let err = check_key(bad).expect_err("invalid key");
        assert_eq!(err.code, "unauthorized");
    }

    assert_eq!(parse_allowlist(&json!({})), None);
    assert_eq!(parse_allowlist(&json!({"models": []})), None);
    assert_eq!(
        parse_allowlist(&json!({"models": ["  gpt-5.4 ", "", "o3-mini"]})),
        Some(vec!["gpt-5.4".to_string(), "o3-mini".to_string()])
    );
}

#[test]
fn parse_models_enriches_protocols_reasoning_web_search_and_media() {
    let payload = json!({
        "object": "list",
        "data": [
            {"id": "gpt-5.4", "object": "model"},
            {"id": "o3-mini", "object": "model"},
            {"id": "gpt-4o-search-preview", "object": "model"},
            {"id": "text-embedding-3-large", "object": "model"},
            {"id": "dall-e-3", "object": "model"},
            {"id": "gpt-image-1", "object": "model"},
            {"id": "sora-2", "object": "model"},
            {"id": "whisper-1", "object": "model"},
            {"id": "tts-1", "object": "model"},
            {"id": "omni-moderation-latest", "object": "model"},
            {"id": "babbage-002", "object": "model"}
        ]
    });

    let all = parse_models(&payload, None).expect("parse models");
    let ids: Vec<&str> = all
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    assert_eq!(
        ids,
        vec![
            "gpt-5.4",
            "o3-mini",
            "gpt-4o-search-preview",
            "text-embedding-3-large",
            "dall-e-3",
            "gpt-image-1",
            "sora-2"
        ]
    );

    let gpt5 = all.iter().find(|m| m["id"] == "gpt-5.4").expect("gpt-5.4");
    assert_eq!(gpt5["protocols"], json!(["openai", "openai_responses"]));
    assert_eq!(gpt5["capabilities"]["reasoning"], json!(true));
    assert_eq!(
        gpt5["web_search"],
        json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": [],
        })
    );

    let search = all
        .iter()
        .find(|m| m["id"] == "gpt-4o-search-preview")
        .expect("search");
    assert_eq!(
        search["web_search"]["protocols"],
        json!(["openai_responses", "openai_chat"])
    );

    let embed = all
        .iter()
        .find(|m| m["id"] == "text-embedding-3-large")
        .expect("embed");
    assert_eq!(embed["protocols"], json!(["embeddings"]));

    let img = all
        .iter()
        .find(|m| m["id"] == "gpt-image-1")
        .expect("gpt-image-1");
    assert_eq!(img["protocols"], json!(["images"]));
    assert_eq!(img["capabilities"]["output"]["image"], json!(true));

    let sora = all.iter().find(|m| m["id"] == "sora-2").expect("sora-2");
    assert_eq!(sora["protocols"], json!(["videos"]));
    assert_eq!(sora["capabilities"]["output"]["video"], json!(true));

    let allow = vec!["gpt-5.4".to_string(), "sora-2".to_string()];
    let filtered = parse_models(&payload, Some(&allow)).expect("filtered");
    assert_eq!(filtered.len(), 2);

    assert!(parse_models(&json!({"unexpected": true}), None).is_err());
}

#[test]
fn list_providers_and_unsupported_contracts() {
    let listed = zenpie_plugin::unwrap_result(list_providers(Value::Null).expect("reply"))
        .expect("list-providers ok");
    assert_eq!(listed[0]["id"], "openai");
    assert_eq!(listed[0]["name"], "OpenAI");
    assert_eq!(listed[0]["kind"], "openai");
    assert_eq!(listed[0]["brand_label"], "OpenAI");
    assert_eq!(listed[0]["short_label"], "OpenAI");
    assert_eq!(
        listed[0]["protocols"],
        json!(["openai", "openai_responses"])
    );
    assert_eq!(listed[0]["auth"], json!(["api_key"]));
    assert_eq!(listed[0]["quota_supported"], false);
    assert_eq!(listed[0]["default_base_url"], "https://api.openai.com");
    assert_eq!(listed[0]["key_prefixes"], json!(["sk-proj-", "sk-"]));
    assert_eq!(listed[0]["console_url"], API_KEYS_URL);
    assert_eq!(listed[0]["auth_methods"][0]["id"], "api_key");

    let auth_err = zenpie_plugin::unwrap_result(__zp_api_key_only(Value::Null).expect("reply"))
        .expect_err("authorize unsupported");
    assert_eq!(auth_err.code, "unsupported");
    assert!(auth_err.message.contains("API 密钥"));

    let quota_err =
        zenpie_plugin::unwrap_result(__zp_quota_unsupported(Value::Null).expect("reply"))
            .expect_err("quota unsupported");
    assert_eq!(quota_err.code, "unsupported");
    assert!(quota_err.message.contains("配额"));
}

#[test]
fn ui_decl_validates_with_empty_and_populated_settings() {
    for cfg in [
        json!({}),
        json!({
            "organization": "org-123",
            "project": "proj_456",
            "models": ["gpt-5.4", "o3-mini"]
        }),
    ] {
        let raw = describe(&cfg);
        let layout: PageLayout =
            serde_json::from_value(raw["layout"].clone()).expect("valid layout");
        validate_layout(&layout).expect("layout");
        for node in raw["nodes"].as_array().expect("nodes array") {
            let decl: DeclNode = serde_json::from_value(node.clone()).expect("decl node");
            validate_tree(&decl).expect("valid decl tree");
        }

        let ui: PluginUiDescribe = serde_json::from_value(raw.clone()).expect("PluginUiDescribe");
        let schema = ui.config_schema.as_ref().expect("config_schema");
        validate_config_schema(schema).expect("valid config_schema");
        validate_actions(&ui.actions).expect("valid actions");
        let status = ui.status.as_ref().expect("status");
        validate_status_view(status).expect("valid status");

        let field_keys: Vec<&str> = schema.fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(
            field_keys,
            vec!["api_key", "organization", "project", "models"]
        );
        assert_eq!(ui.actions[0].id, "test_connection");
        assert!(raw.to_string().contains(API_KEYS_URL));
    }
}
