use serde_json::json;
use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};
use zenpie_host::wasm::validate_storage_key;
use zenpie_plugins_kit::{header, header_value};

use super::*;

#[test]
fn settings_defaults_and_overrides() {
    let d = Settings::from_value(&json!({}));
    assert_eq!(d.control_base, DEFAULT_CONTROL_BASE);
    assert_eq!(d.api_base, DEFAULT_API_BASE);
    assert_eq!(d.device_host, DEFAULT_DEVICE_HOST);

    let custom = Settings::from_value(&json!({
        "control_base": "https://ctrl.example.test/",
        "api_base": "https://link.example.test/v1/",
        "device_host": "workstation-1"
    }));
    assert_eq!(custom.control_base, "https://ctrl.example.test");
    assert_eq!(custom.api_base, "https://link.example.test/v1");
    assert_eq!(custom.device_host, "workstation-1");
}

#[test]
fn provider_id_and_authorize_method_validation() {
    assert!(validate_provider_id("").is_ok());
    assert!(validate_provider_id("opendesign").is_ok());
    assert_eq!(
        validate_provider_id("openai").expect_err("unknown").code,
        "invalid-input"
    );

    for ok in ["", "oauth", "OAUTH", "device_code", "device-code"] {
        assert!(validate_authorize_method(ok).is_ok(), "{ok}");
    }
    assert_eq!(
        validate_authorize_method("pkce")
            .expect_err("unsupported method")
            .code,
        "invalid-input"
    );
}

#[test]
fn credential_parsing_supports_oauth_magpie_and_api_key() {
    let api = parse_credential("  sk-amr-abc123 \n").expect("api key");
    assert_eq!(api.runtime_key.as_deref(), Some("sk-amr-abc123"));
    assert_eq!(api.control_key, None);
    assert!(!api.is_oauth);
    assert_eq!(
        api.require_control_key().expect_err("no control").code,
        "invalid-input"
    );

    let ctrl_only = parse_credential("vela_ctrl_xyz").expect("control key");
    assert_eq!(ctrl_only.runtime_key, None);
    assert_eq!(ctrl_only.control_key.as_deref(), Some("vela_ctrl_xyz"));
    assert_eq!(
        ctrl_only
            .require_runtime_key()
            .expect_err("no runtime")
            .code,
        "unauthorized"
    );

    let oauth_json = json!({
        "auth_type": "oauth",
        "runtime_key": "sk-amr-rt1",
        "control_key": "vela_ctrl_ct1",
        "email": "ada@example.com",
        "uid": "u1"
    })
    .to_string();
    let oauth = parse_credential(&oauth_json).expect("oauth json");
    assert!(oauth.is_oauth);
    assert_eq!(oauth.runtime_key.as_deref(), Some("sk-amr-rt1"));
    assert_eq!(oauth.control_key.as_deref(), Some("vela_ctrl_ct1"));
    assert_eq!(oauth.email.as_deref(), Some("ada@example.com"));
    assert_eq!(oauth.account_id.as_deref(), Some("ada@example.com"));
    assert_eq!(oauth.uid.as_deref(), Some("u1"));

    // 兼容 Magpie access/control/metadata.control 结构
    let magpie_json = json!({
        "access": "sk-amr-m1",
        "metadata": {"control": "vela_ctrl_m2"},
        "accountId": "dev@example.com",
        "appUserId": "u2"
    })
    .to_string();
    let magpie = parse_credential(&magpie_json).expect("magpie json");
    assert!(magpie.is_oauth);
    assert_eq!(magpie.runtime_key.as_deref(), Some("sk-amr-m1"));
    assert_eq!(magpie.control_key.as_deref(), Some("vela_ctrl_m2"));
    assert_eq!(magpie.account_id.as_deref(), Some("dev@example.com"));
    assert_eq!(magpie.uid.as_deref(), Some("u2"));

    // 控制 Key 放在 access 字段时不得被误用为 runtime_key
    let bad_swap =
        parse_credential(&json!({"access": "vela_ctrl_only"}).to_string()).expect_err("swap");
    assert_eq!(bad_swap.code, "unauthorized");

    // 防头注入：含空白或 CRLF 一律拒绝
    for bad in [
        "",
        "   ",
        "sk-amr-a b",
        "sk-amr-a\r\nx: 1",
        "{invalid",
        "{}",
    ] {
        assert_eq!(
            parse_credential(bad).expect_err(bad).code,
            "unauthorized",
            "{bad:?}"
        );
    }
}

#[test]
fn device_auth_start_poll_storage_key_and_scrubbing() {
    // 存储键必须始终通过宿主的 validate_storage_key 校验
    for raw_id in [
        "dev_123",
        "../weird/id:with:colons",
        &"x".repeat(250),
        ".dotstart",
    ] {
        let k = device_storage_key(raw_id);
        validate_storage_key(&k).unwrap_or_else(|e| panic!("bad key `{k}`: {e}"));
    }

    let started = interpret_device_start(
        200,
        &json!({
            "deviceId": "dev/1",
            "deviceSecret": "sec_1",
            "userCode": "4HYFNA",
            "activationUrl": "https://open-design.ai/cloud/cli/activate?code=4HYFNA",
            "pollIntervalSeconds": 3,
            "expiresAt": "2026-12-09T10:00:00Z"
        }),
    )
    .expect("start");
    assert_eq!(started.device_id, "dev/1");
    assert_eq!(started.device_secret, "sec_1");
    assert_eq!(started.public_payload["auth_id"], "dev/1");
    assert_eq!(started.public_payload["user_code"], "4HYFNA");
    assert_eq!(
        started.public_payload["verification_uri"],
        "https://open-design.ai/cloud/cli/activate?code=4HYFNA"
    );
    assert_eq!(started.public_payload["interval"], 3);
    assert!(
        !started.public_payload.to_string().contains("sec_1"),
        "deviceSecret 不得暴露在公共返回体中"
    );
    assert_eq!(
        device_token_url(DEFAULT_CONTROL_BASE, "dev/1"),
        "https://amr-api.open-design.ai/api/v1/cli/device-authorizations/dev%2F1/token"
    );

    assert_eq!(
        interpret_device_poll(
            200,
            &json!({"status": "pending", "controlKey": null, "runtimeKey": null})
        ),
        DevicePoll::Pending
    );
    match interpret_device_poll(
        200,
        &json!({
            "status": "approved",
            "controlKey": "vela_ctrl_a",
            "runtimeKey": "sk-amr-b",
            "user": {"id": "u1", "email": "ada@example.com"}
        }),
    ) {
        DevicePoll::Approved(cred) => {
            assert!(cred.is_oauth);
            assert_eq!(cred.runtime_key.as_deref(), Some("sk-amr-b"));
            assert_eq!(cred.control_key.as_deref(), Some("vela_ctrl_a"));
            assert_eq!(cred.email.as_deref(), Some("ada@example.com"));
            assert_eq!(cred.uid.as_deref(), Some("u1"));
        }
        other => panic!("expected Approved, got {other:?}"),
    }
    assert!(matches!(
        interpret_device_poll(200, &json!({"status": "expired"})),
        DevicePoll::Expired(_)
    ));
    assert!(matches!(
        interpret_device_poll(404, &json!({})),
        DevicePoll::Expired(_)
    ));
    assert!(matches!(
        interpret_device_poll(401, &json!({"error": "invalid_device_secret"})),
        DevicePoll::Expired(_)
    ));
    assert!(matches!(
        interpret_device_poll(503, &json!({"message": "busy"})),
        DevicePoll::Transient(_)
    ));

    // 脱敏必须在截断前运行，避免半截密钥残留
    assert_eq!(scrub("bad vela_ctrl_abc.def here"), "bad vela_ctrl_… here");
    assert_eq!(scrub("leak sk-amr-XYZ-99"), "leak sk-amr-…");
    let long = format!("{} vela_ctrl_supersecret", "x".repeat(400));
    let cleaned = said(&json!({"error": {"message": long}}), "fallback");
    assert!(!cleaned.contains("supersecret"), "{cleaned}");
    assert_eq!(said(&json!("<html>502</html>"), "fallback"), "fallback");
}

#[test]
fn routing_and_native_user_agent_passthrough() {
    assert_eq!(
        Endpoint::from_gateway_path(CHAT_PATH).map(|e| e.upstream_url(DEFAULT_API_BASE)),
        Some("https://amr-link.open-design.ai/v1/chat/completions".to_string())
    );
    assert_eq!(
        Endpoint::from_gateway_path(RESPONSES_PATH).map(|e| e.upstream_url(DEFAULT_API_BASE)),
        Some("https://amr-link.open-design.ai/v1/responses".to_string())
    );
    assert_eq!(
        Endpoint::from_gateway_path(MESSAGES_PATH).map(|e| e.upstream_url(DEFAULT_API_BASE)),
        Some("https://amr-link.open-design.ai/v1/messages".to_string())
    );
    assert_eq!(
        Endpoint::from_gateway_path(MESSAGES_COUNT_TOKENS_PATH)
            .map(|e| e.upstream_url(DEFAULT_API_BASE)),
        Some("https://amr-link.open-design.ai/v1/messages/count_tokens".to_string())
    );
    for bad in [
        "",
        "/v1/models",
        "/v1/chat/completions/",
        "/v1/chat/completions?x=1",
        "/v1/messages#frag",
        "https://evil.example/v1/messages",
    ] {
        assert_eq!(Endpoint::from_gateway_path(bad), None, "{bad}");
    }

    let client = json!([
        header("Authorization", "Bearer zpk_gateway_key"),
        header("x-api-key", "zpk_gateway_key"),
        header("x-goog-api-key", "zpk_gateway_key"),
        header("User-Agent", "claude-cli/1.0.42 (external, cli)"),
        header("anthropic-beta", "prompt-caching-2024-07-31"),
        header("openai-beta", "responses=v1"),
        header("x-stainless-os", "Windows"),
        header("content-type", "application/json"),
        header("Host", "amr-link.open-design.ai"),
        header("content-length", "42"),
        header("cookie", "sid=1"),
    ]);

    // Chat / Responses: Bearer + 原生 UA 透传 + 不加 anthropic-version
    let chat_h = Value::Array(auth_headers(&client, "sk-amr-1", Endpoint::ChatCompletions));
    assert_eq!(
        header_value(&chat_h, "authorization").as_deref(),
        Some("Bearer sk-amr-1")
    );
    assert!(header_value(&chat_h, "x-api-key").is_none());
    assert!(header_value(&chat_h, "anthropic-version").is_none());
    assert_eq!(
        header_value(&chat_h, "user-agent").as_deref(),
        Some("claude-cli/1.0.42 (external, cli)")
    );
    assert_eq!(
        header_value(&chat_h, "x-stainless-os").as_deref(),
        Some("Windows")
    );
    for gone in ["x-goog-api-key", "host", "content-length", "cookie"] {
        assert!(header_value(&chat_h, gone).is_none(), "{gone}");
    }

    // Messages: x-api-key + 缺省 anthropic-version + 原生 UA 透传 + 无 authorization
    let msg_h = Value::Array(auth_headers(&client, "sk-amr-1", Endpoint::Messages));
    assert_eq!(
        header_value(&msg_h, "x-api-key").as_deref(),
        Some("sk-amr-1")
    );
    assert!(header_value(&msg_h, "authorization").is_none());
    assert_eq!(
        header_value(&msg_h, "anthropic-version").as_deref(),
        Some("2023-06-01")
    );
    assert_eq!(
        header_value(&msg_h, "user-agent").as_deref(),
        Some("claude-cli/1.0.42 (external, cli)")
    );
    assert_eq!(
        header_value(&msg_h, "anthropic-beta").as_deref(),
        Some("prompt-caching-2024-07-31")
    );

    // 客户端未带 User-Agent 时绝不私自注入
    let bare = Value::Array(auth_headers(
        &json!([header("content-type", "application/json")]),
        "sk-amr-1",
        Endpoint::Responses,
    ));
    assert!(header_value(&bare, "user-agent").is_none());

    // 客户端自定义 anthropic-version 时原样保留
    let custom_ver = Value::Array(auth_headers(
        &json!([header("anthropic-version", "2024-01-01")]),
        "sk-amr-1",
        Endpoint::Messages,
    ));
    assert_eq!(
        header_value(&custom_ver, "anthropic-version").as_deref(),
        Some("2024-01-01")
    );
}

#[test]
fn thinking_sse_rewriter_fixes_amr_redacted_and_preserves_anthropic_redacted() {
    // amr-link 的伪 redacted_thinking（含 thinking 字段）在 3 字节极小分片下仍被精确改写
    let stream = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"thinking\":\"\",\"signature\":\"\",\"data\":\"u-0\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"plan\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"u-0\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    );
    let mut rw = ThinkingSseRewriter::new();
    let mut out = Vec::new();
    for chunk in stream.as_bytes().chunks(3) {
        out.extend_from_slice(&rw.push(chunk));
    }
    out.extend_from_slice(&rw.finish());
    let text = String::from_utf8(out).expect("utf8");
    assert!(!text.contains("\"redacted_thinking\""), "{text}");
    assert!(text.contains("\"type\":\"thinking\""), "{text}");
    assert!(text.contains("\"signature\":\"u-0\""), "{text}");

    // 真正的 Anthropic redacted_thinking（仅带 data 字段，不含 thinking）必须逐字节原样透传
    let real_anthropic = concat!(
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"EmwK...\"}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let mut rw2 = ThinkingSseRewriter::new();
    let mut out2 = rw2.push(real_anthropic.as_bytes());
    out2.extend_from_slice(&rw2.finish());
    assert_eq!(String::from_utf8(out2).expect("utf8"), real_anthropic);

    // CRLF 换行风格必须保持 CRLF
    let crlf = "event: content_block_start\r\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"thinking\":\"\",\"signature\":\"\",\"data\":\"u-0\"}}\r\n\r\n";
    let mut rw3 = ThinkingSseRewriter::new();
    let mut out3 = rw3.push(crlf.as_bytes());
    out3.extend_from_slice(&rw3.finish());
    let text3 = String::from_utf8(out3).expect("utf8");
    assert!(text3.ends_with("\r\n\r\n"), "{text3:?}");
    assert!(text3.contains("\"type\":\"thinking\""), "{text3}");
}

#[test]
fn catalog_merges_seed_rates_caps_and_filters_media() {
    let live = json!({
        "data": [
            {
                "id": "gpt-6-luna",
                "architecture": {"input_modalities": ["text", "image", "file"], "output_modalities": ["text"]},
                "metadata": {"cost": "low", "capability": "standard", "context_limit": 1050000, "context_budget": 304000}
            },
            {
                "id": "glm-5.3-flash",
                "architecture": {"input_modalities": ["text", "image", "video"], "output_modalities": ["text"]},
                "metadata": {"cost": "low", "capability": "advanced", "context_limit": 1048000, "context_budget": 232000}
            },
            {
                "id": "deepseek-v4.1-flash-eco",
                "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
                "metadata": {"cost": "low", "capability": "advanced", "context_limit": 1048000, "context_budget": 232000}
            },
            {
                "id": "deepseek-v4-pro",
                "architecture": {"input_modalities": ["text"], "output_modalities": ["text"]},
                "metadata": {"cost": "high", "capability": "advanced", "context_limit": 1048000, "context_budget": 232000}
            },
            {
                "id": "brand-new-9",
                "architecture": {"input_modalities": ["text", "image"]},
                "metadata": {"cost": "high", "capability": "advanced"}
            },
            {
                "id": "wan-2.7",
                "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["video"]},
                "metadata": {}
            },
            {
                "id": "seedream-5.0-flash",
                "architecture": {"input_modalities": ["text"], "output_modalities": ["image"]},
                "metadata": {}
            }
        ]
    });

    let models = catalog_models(&live, None);
    let ids: Vec<&str> = models.iter().filter_map(|m| m["id"].as_str()).collect();
    assert_eq!(
        ids,
        [
            "gpt-6-luna",
            "glm-5.3-flash",
            "deepseek-v4.1-flash-eco",
            "deepseek-v4-pro",
            "brand-new-9",
            "wan-2.7",
            "seedream-5.0-flash",
        ]
    );
    // 所有对话模型显式声明空 web_search 能力
    assert_eq!(
        models[0]["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );
    // 媒体模型解禁并带显式媒体元数据（绝不含 chat 协议）
    assert_eq!(models[5]["id"], "wan-2.7");
    assert_eq!(models[5]["protocols"], json!(["videos"]));
    assert_eq!(models[5]["supported_apis"], json!(["videos"]));
    assert_eq!(models[5]["preferred_api"], json!("videos"));
    assert_eq!(models[5]["preferred_protocol"], json!("videos"));
    assert_eq!(
        models[5]["capabilities"]["output_modalities"],
        json!(["video"])
    );
    assert_eq!(
        models[5]["capabilities"]["output"],
        json!({"text": false, "image": false, "video": true})
    );
    assert_eq!(models[6]["id"], "seedream-5.0-flash");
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
    // GPT-6 Luna：x4 倍率、不思考、无档位
    assert_eq!(models[0]["rate"], "x4");
    assert_eq!(models[0]["capabilities"]["reasoning"], false);
    assert_eq!(models[0]["reasoning_efforts"], json!([]));
    assert_eq!(models[0]["preferred_protocol"], "openai");
    assert_eq!(
        models[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    // GLM 5.3 Flash：实测输出上限钳制到 131072、首选 messages
    assert_eq!(models[1]["limit"]["output"], 131_072);
    assert_eq!(models[1]["preferred_api"], "messages");
    assert_eq!(models[1]["preferred_protocol"], "anthropic");
    assert_eq!(models[1]["rate"], "x1");
    // DeepSeek V4.1 Flash Eco：保留种子 image 模态、0.27x 倍率
    assert_eq!(models[2]["capabilities"]["input"]["image"], true);
    assert_eq!(models[2]["rate"], "x0.27");
    // DeepSeek V4 Pro：首选 responses、x1 倍率
    assert_eq!(models[3]["preferred_api"], "responses");
    assert_eq!(models[3]["preferred_protocol"], "openai_responses");
    assert_eq!(
        models[3]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(models[3]["rate"], "x1");
    // 未知新模型：沿用目录 cost 词 high -> x2、默认上限 200k/32k、advanced -> reasoning=true
    assert_eq!(models[4]["rate"], "x2");
    assert_eq!(
        models[4]["limit"],
        json!({"context": 200_000, "output": 32_000})
    );
    assert_eq!(models[4]["capabilities"]["reasoning"], true);

    // 白名单过滤
    let filtered = catalog_models(&live, Some(&["glm-5.3-flash".into()]));
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["id"], "glm-5.3-flash");
    assert_eq!(seed_catalog().len(), SEED_MODELS.len());
}

#[test]
fn quota_formats_windows_balance_and_reset_cards() {
    let preflight = json!({
        "balanceUsd": "1.5000",
        "codingPlan": {
            "eligible": true,
            "tier": "go",
            "windows": [
                {"durationSeconds": 604800, "usedCredits": "16251", "limitCredits": "150000", "resetsAt": "2026-10-18T06:36:14.000Z"},
                {"durationSeconds": 18000, "usedCredits": "16251", "limitCredits": "50000", "resetsAt": "2026-10-11T11:36:14.000Z"},
                {"durationSeconds": 3600, "usedCredits": "10", "limitCredits": "0"}
            ]
        }
    });
    let summary = json!({
        "membershipTier": "go",
        "subscriptionStatus": "active",
        "subscriptionCancelAtPeriodEnd": false,
        "subscriptionCurrentPeriodEnd": "2026-11-11T06:36:14.000Z",
        "balanceUsd": "1.5000"
    });
    let cards = parse_reset_cards(&json!({
        "items": [
            {"id": "c1", "state": "available", "expiresAt": "2026-12-20T00:00:00Z"},
            {"id": "c2", "state": "used", "expiresAt": "2026-12-01T00:00:00Z"},
            {"id": "c3", "state": "available", "expiresAt": "2026-12-15T00:00:00Z"}
        ]
    }))
    .expect("cards");
    assert_eq!(cards.available, 2);
    assert_eq!(
        cards.earliest_expires_at.as_deref(),
        Some("2026-12-15T00:00:00Z")
    );

    let view = quota_view(
        &preflight,
        Some(&summary),
        Some(&cards),
        Some("go"),
        Some("ada@example.com"),
    );
    assert_eq!(view["plan"], "opendesign");
    assert_eq!(view["label"], "Design Plan Go");
    assert_eq!(view["tier"], "go");
    assert_eq!(view["unit"], "Credits");
    assert_eq!(view["account_status"], "active");
    assert_eq!(view["healthy"], true);
    assert_eq!(view["currency"], "usd");
    assert_eq!(view["balance"], 1.5);
    assert_eq!(view["display"], "$1.50");
    assert_eq!(view["renew"], "auto");
    assert_eq!(view["user"], "ada@example.com");
    let windows = view["windows"].as_array().expect("windows");
    assert_eq!(
        windows.len(),
        2,
        "limit<=0 的窗口应被跳过，且短窗口排在前面"
    );
    assert_eq!(windows[0]["name"], "5 小时");
    assert_eq!(windows[0]["usage_percent"], 32.5);
    assert_eq!(windows[0]["display"], "16.3k / 50k credits");
    assert_eq!(windows[0]["remaining_resets"], 2);
    assert_eq!(windows[1]["name"], "7 天");
    assert_eq!(windows[1]["usage_percent"], 10.8);
    assert_eq!(windows[1]["display"], "16.3k / 150k credits");
    assert_eq!(view["reset_cards"]["available"], 2);
}

#[test]
fn describe_ui_validates_against_zenpie_decl() {
    let doc = describe();
    let layout: PageLayout = serde_json::from_value(doc["layout"].clone()).expect("layout");
    validate_layout(&layout).expect("layout 合法");
    let nodes: Vec<DeclNode> =
        serde_json::from_value(doc["nodes"].clone()).expect("合法 DeclNode 树");
    assert!(nodes.iter().map(DeclNode::node_count).sum::<usize>() <= MAX_NODES);
    for node in &nodes {
        validate_tree(node).expect("节点树通过 zenpie-decl 校验");
        if let DeclNode::Section { children, .. } = node {
            for child in children {
                if let DeclNode::Table { columns, rows } = child {
                    assert!(!rows.is_empty(), "{node:?}：空表格");
                    for row in rows {
                        assert_eq!(row.len(), columns.len(), "{row:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn passthrough_endpoints_and_catalog_metadata_are_preserved() {
    for (path, endpoint, expected) in [
        (
            EMBEDDINGS_PATH,
            Endpoint::Embeddings,
            "https://amr-link.open-design.ai/v1/embeddings",
        ),
        (
            RERANK_PATH,
            Endpoint::Rerank,
            "https://amr-link.open-design.ai/v1/rerank",
        ),
        (
            SYSTEMONE_PATH,
            Endpoint::SystemOne,
            "https://amr-link.open-design.ai/v1/systemone",
        ),
        (
            "/v1/images/generations",
            Endpoint::ImagesGenerations,
            "https://amr-link.open-design.ai/v1/images/generations",
        ),
        (
            "/v1/images/edits",
            Endpoint::ImagesEdits,
            "https://amr-link.open-design.ai/v1/images/edits",
        ),
        (
            "/v1/videos",
            Endpoint::VideosCreate,
            "https://amr-link.open-design.ai/v1/videos",
        ),
        (
            "/v1/videos/vid-1",
            Endpoint::VideoStatus("vid-1".into()),
            "https://amr-link.open-design.ai/v1/videos/vid-1",
        ),
        (
            "/v1/videos/vid-1/content",
            Endpoint::VideoContent("vid-1".into()),
            "https://amr-link.open-design.ai/v1/videos/vid-1/content",
        ),
    ] {
        assert_eq!(Endpoint::from_gateway_path(path), Some(endpoint.clone()));
        assert_eq!(endpoint.upstream_url(DEFAULT_API_BASE), expected);
        assert!(!endpoint.is_anthropic_messages());
        let hdrs = Value::Array(auth_headers(
            &json!([header("x-api-key", "zpk_gateway_key")]),
            "sk-amr-rt1",
            endpoint.clone(),
        ));
        assert_eq!(
            header_value(&hdrs, "authorization").as_deref(),
            Some("Bearer sk-amr-rt1")
        );
        assert!(header_value(&hdrs, "x-api-key").is_none());
    }
    assert!(Endpoint::VideoStatus("v1".into()).is_allowed_method("GET"));
    assert!(!Endpoint::VideoStatus("v1".into()).is_allowed_method("POST"));
    assert!(Endpoint::ImagesGenerations.is_allowed_method("POST"));
    assert!(!Endpoint::ImagesGenerations.is_allowed_method("GET"));
    assert_eq!(Endpoint::from_gateway_path("/v1/videos/../bad"), None);

    let live = json!({
        "data": [
            {
                "id": "text-embedding-3-large",
                "architecture": {"output_modalities": ["embeddings"]}
            },
            {
                "id": "od-rerank-1",
                "supported_apis": ["rerank"]
            },
            {
                "id": "od-systemone-1",
                "supported_apis": ["systemone"]
            }
        ]
    });
    let models = catalog_models(&live, None);
    assert_eq!(models.len(), 3);
    assert_eq!(models[0]["protocols"], json!(["embeddings"]));
    assert_eq!(models[0]["supported_apis"], json!(["embeddings"]));
    assert_eq!(models[0]["capabilities"]["reasoning"], false);
    assert_eq!(models[1]["protocols"], json!(["rerank"]));
    assert_eq!(models[2]["protocols"], json!(["systemone"]));
}
