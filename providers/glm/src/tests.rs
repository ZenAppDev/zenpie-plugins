use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};
use zenpie_plugins_kit::{header, header_value};

use super::*;

#[test]
fn sha256_matches_nist_vectors_and_uuid_shape() {
    assert_eq!(
        zenpie_plugins_kit::sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        zenpie_plugins_kit::sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let id = zenpie_plugins_kit::uuid_v4_from_seed(b"glm-device-1");
    assert_eq!(id.len(), 36);
    assert_eq!(&id[14..15], "4");
    assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
}

#[test]
fn region_settings_control_visible_providers_and_aliases() {
    let both = PluginSettings::parse(&json!({})).expect("default");
    assert_eq!(both.region, RegionSelection::Both);
    assert_eq!(visible_providers(both).len(), 4);
    assert_eq!(resolve_provider("glm", both), Some(&BIGMODEL_CODING));
    assert_eq!(resolve_provider("zhipu", both), Some(&BIGMODEL_CODING));
    assert_eq!(resolve_provider("zhipu-payg", both), Some(&BIGMODEL_PAYG));
    assert_eq!(resolve_provider("zai", both), Some(&ZAI_CODING));
    assert_eq!(resolve_provider("zai-payg", both), Some(&ZAI_PAYG));

    let cn = PluginSettings::parse(&json!({"region": "cn", "default_plan": "payg"})).expect("cn");
    assert_eq!(
        visible_providers(cn)
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        ["glm-bigmodel-coding", "glm-bigmodel"]
    );
    assert_eq!(resolve_provider("glm", cn), Some(&BIGMODEL_PAYG));
    assert_eq!(resolve_provider("zhipu", cn), Some(&BIGMODEL_PAYG));
    assert_eq!(resolve_provider("glm-coding", cn), Some(&BIGMODEL_CODING));
    assert_eq!(resolve_provider("glm-zai-coding", cn), None);
    assert_eq!(resolve_provider("zai", cn), None);

    let global = PluginSettings::parse(&json!({"region": "global"})).expect("global");
    assert_eq!(
        visible_providers(global)
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        ["glm-zai-coding", "glm-zai"]
    );
    assert_eq!(resolve_provider("glm", global), Some(&ZAI_CODING));
    assert_eq!(resolve_provider("glm-payg", global), Some(&ZAI_PAYG));
    assert_eq!(resolve_provider("glm-bigmodel-coding", global), None);

    assert!(PluginSettings::parse(&json!({"region": "mars"})).is_err());
    assert!(PluginSettings::parse(&json!({"default_plan": "free"})).is_err());
    assert!(PluginSettings::parse(&json!({"region": 123})).is_err());
    assert!(PluginSettings::parse(&json!({"default_plan": true})).is_err());
    assert_eq!(
        PluginSettings::parse(&json!({"region": null, "default_plan": null})).expect("nulls"),
        PluginSettings::default()
    );
}

#[test]
fn protocols_advertise_openai_responses_only_on_coding_plan() {
    let cfg = PluginSettings::default();
    let payload = providers_payload(cfg);
    let items = payload.as_array().expect("providers array");
    assert_eq!(items.len(), 4);
    assert_eq!(
        items[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(items[1]["protocols"], json!(["openai", "anthropic"]));
    assert_eq!(
        items[2]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(items[3]["protocols"], json!(["openai", "anthropic"]));

    // 逻辑别名解析后的规格同样按套餐区分协议声明
    assert_eq!(
        resolve_provider("glm-coding", cfg).unwrap().protocols(),
        ["openai", "openai_responses", "anthropic"]
    );
    assert_eq!(
        resolve_provider("glm-payg", cfg).unwrap().protocols(),
        ["openai", "anthropic"]
    );

    // catalog 条目：Coding Plan 含 responses 与 openai_responses；PAYG 均不含
    let coding_models = curated_models(&BIGMODEL_CODING);
    assert!(!coding_models.is_empty());
    for m in &coding_models {
        assert_eq!(
            m["supported_apis"],
            json!(["chat.completions", "responses", "messages"])
        );
        assert_eq!(
            m["protocols"],
            json!(["openai", "openai_responses", "anthropic"])
        );
        assert_eq!(
            m["web_search"],
            json!({
                "protocols": ["openai_responses"],
                "with_function_tools": true,
                "quirks": [],
            })
        );
    }
    let merged_coding = merge_upstream_models(&ZAI_CODING, &json!({"data": [{"id": "glm-5.3"}]}));
    assert_eq!(
        merged_coding[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(
        merged_coding[0]["web_search"],
        json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": [],
        })
    );

    let payg_models = curated_models(&BIGMODEL_PAYG);
    assert!(!payg_models.is_empty());
    for m in &payg_models {
        assert_eq!(m["supported_apis"], json!(["chat.completions", "messages"]));
        assert_eq!(m["protocols"], json!(["openai", "anthropic"]));
        assert_eq!(
            m["web_search"],
            json!({
                "protocols": [],
                "with_function_tools": false,
                "quirks": [],
            })
        );
    }
    let merged_payg = merge_upstream_models(
        &ZAI_PAYG,
        &json!({"data": [
            {"id": "glm-4.7"},
            {"id": "glm-5.3-resp", "supported_apis": ["responses"]}
        ]}),
    );
    assert_eq!(merged_payg[0]["protocols"], json!(["openai", "anthropic"]));
    assert_eq!(
        merged_payg[0]["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );
    assert_eq!(
        merged_payg[1]["web_search"],
        json!({"protocols": ["openai_responses"], "with_function_tools": true, "quirks": []})
    );
}

#[test]
fn upstream_urls_separate_coding_plan_and_payg_across_regions() {
    assert_eq!(
        upstream_url(&BIGMODEL_CODING, CHAT_PATH).as_deref(),
        Some("https://open.bigmodel.cn/api/coding/paas/v4/chat/completions")
    );
    assert_eq!(
        upstream_url(&BIGMODEL_CODING, RESPONSES_PATH).as_deref(),
        Some("https://open.bigmodel.cn/api/v1/responses")
    );
    assert_eq!(
        upstream_url(&BIGMODEL_CODING, MESSAGES_PATH).as_deref(),
        Some("https://open.bigmodel.cn/api/anthropic/v1/messages")
    );
    assert_eq!(
        upstream_url(&BIGMODEL_PAYG, CHAT_PATH).as_deref(),
        Some("https://open.bigmodel.cn/api/paas/v4/chat/completions")
    );
    assert_eq!(upstream_url(&BIGMODEL_PAYG, RESPONSES_PATH), None);
    assert_eq!(
        upstream_url(&ZAI_CODING, CHAT_PATH).as_deref(),
        Some("https://api.z.ai/api/coding/paas/v4/chat/completions")
    );
    assert_eq!(
        upstream_url(&ZAI_CODING, RESPONSES_PATH).as_deref(),
        Some("https://api.z.ai/api/v1/responses")
    );
    assert_eq!(
        upstream_url(&ZAI_CODING, MESSAGES_PATH).as_deref(),
        Some("https://api.z.ai/api/anthropic/v1/messages")
    );
    assert_eq!(
        upstream_url(&ZAI_PAYG, CHAT_PATH).as_deref(),
        Some("https://api.z.ai/api/paas/v4/chat/completions")
    );
    assert_eq!(upstream_url(&ZAI_PAYG, RESPONSES_PATH), None);

    for bad in [
        "/v1/models",
        "/v1/chat/completions?foo=1",
        "/v1/messages#frag",
        "https://evil.example/v1/messages",
    ] {
        assert_eq!(upstream_url(&BIGMODEL_CODING, bad), None, "{bad}");
    }
}

#[test]
fn auth_headers_strip_client_credentials_and_preserve_native_agent_ua() {
    let client = json!([
        header("Authorization", "Bearer zpk_gateway_key"),
        header("x-api-key", "zpk_gateway_key"),
        header("x-goog-api-key", "zpk_gateway_key"),
        header("User-Agent", "claude-cli/1.0.50 (external, cli)"),
        header("anthropic-beta", "prompt-caching"),
        header("x-session-id", "sess-123"),
        header("content-type", "application/json"),
        header("Host", "open.bigmodel.cn"),
        header("content-length", "42"),
        header("cookie", "sid=1"),
    ]);

    let chat = Value::Array(auth_headers(&client, "id.secret", CHAT_PATH));
    assert_eq!(
        header_value(&chat, "authorization").as_deref(),
        Some("Bearer id.secret")
    );
    assert!(header_value(&chat, "x-api-key").is_none());
    assert_eq!(
        header_value(&chat, "user-agent").as_deref(),
        Some("claude-cli/1.0.50 (external, cli)")
    );
    assert_eq!(
        header_value(&chat, "x-session-id").as_deref(),
        Some("sess-123")
    );
    for gone in ["x-goog-api-key", "host", "content-length", "cookie"] {
        assert!(header_value(&chat, gone).is_none(), "{gone}");
    }

    let msgs = Value::Array(auth_headers(&client, "id.secret", MESSAGES_PATH));
    assert_eq!(
        header_value(&msgs, "x-api-key").as_deref(),
        Some("id.secret")
    );
    assert_eq!(
        header_value(&msgs, "authorization").as_deref(),
        Some("Bearer id.secret")
    );
    assert_eq!(
        header_value(&msgs, "anthropic-version").as_deref(),
        Some(ANTHROPIC_VERSION)
    );
    assert_eq!(
        header_value(&msgs, "user-agent").as_deref(),
        Some("claude-cli/1.0.50 (external, cli)")
    );

    // 客户端未带 User-Agent 时绝不私自注入
    let bare = Value::Array(auth_headers(
        &json!([header("content-type", "application/json")]),
        "id.secret",
        CHAT_PATH,
    ));
    assert!(header_value(&bare, "user-agent").is_none());
}

#[test]
fn zhipu_envelope_maps_codes_to_real_http_statuses_and_key_outcomes() {
    let auth_fail =
        parse_zhipu_envelope(r#"{"code":1000,"msg":"身份验证失败。","success":false}"#.as_bytes())
            .expect("envelope");
    assert_eq!(auth_fail.code, 1000);
    assert_eq!(zhipu_code_status(auth_fail.code), 401);
    assert_eq!(key_outcome(401, Some(1000), None), ("unauthorized", None));

    let no_bal = parse_zhipu_envelope(
        r#"{"code":"1113","msg":"余额不足或无可用资源包","success":false}"#.as_bytes(),
    )
    .expect("1113");
    assert_eq!(zhipu_code_status(no_bal.code), 429);
    assert_eq!(
        key_outcome(429, Some(1113), None),
        ("quota-exhausted", None)
    );
    assert_eq!(key_outcome(402, None, None), ("quota-exhausted", None));
    assert_eq!(
        key_outcome(429, Some(1302), None),
        ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
    );
    assert_eq!(zhipu_code_status(1220), 403);
    assert_eq!(zhipu_code_status(1214), 400);
    assert_eq!(zhipu_code_status(500), 502);

    // 正常响应不是拒绝信封
    assert!(parse_zhipu_envelope(br#"{"id":"resp_1","output":[]}"#).is_none());
    assert!(parse_zhipu_envelope(br#"{"code":200,"success":true,"data":{}}"#).is_none());
}

#[test]
fn oauth_url_rewriting_poll_parsing_and_project_selection_match_zcode() {
    assert_eq!(
        resolve_oauth_method(&BIGMODEL_CODING, "").expect("default"),
        (OAuthLogin::BigModel, false)
    );
    assert_eq!(
        resolve_oauth_method(&BIGMODEL_CODING, "zai_cn").expect("zai_cn"),
        (OAuthLogin::ZaiCn, false)
    );
    assert_eq!(
        resolve_oauth_method(&BIGMODEL_CODING, "zai_cn_team").expect("zai_cn_team"),
        (OAuthLogin::ZaiCn, true)
    );
    assert_eq!(
        resolve_oauth_method(&ZAI_CODING, "team").expect("zai team"),
        (OAuthLogin::Zai, true)
    );
    assert_eq!(
        resolve_oauth_method(&BIGMODEL_PAYG, "")
            .expect_err("payg")
            .code,
        "unsupported"
    );

    let bm_url = build_authorize_url(
        "https://bigmodel.cn/login?client_id=c1&redirect=https%3A%2F%2Fold.example",
        OAuthLogin::BigModel,
    )
    .expect("bm");
    assert!(bm_url.contains("client_id=c1"));
    assert!(bm_url.contains("redirect=https%3A%2F%2Fzcode.z.ai%2Fapp%2Foauth%2Flogin"));
    assert!(!bm_url.contains("old.example"));

    let cn_url = build_authorize_url(
        "https://zchat.z.ai/api/oauth/authorize?client_id=cn&redirect_uri=old",
        OAuthLogin::ZaiCn,
    )
    .expect("cn");
    assert!(cn_url.contains("redirect_uri="));
    assert!(cn_url.contains("provider%3Dzai_cn"));
    assert!(build_authorize_url("http://insecure.example", OAuthLogin::Zai).is_err());

    // ready 但缺 OAuth access token 必须显式报错（对应 zcode/oauth.test.mjs）
    assert_eq!(
        parse_poll_data(OAuthLogin::Zai, &json!({"status": "pending"})).expect("pending"),
        PollOutcome::Pending
    );
    assert!(
        parse_poll_data(
            OAuthLogin::Zai,
            &json!({"status": "ready", "token": "jwt.only", "user": {"email": "a@b.c"}})
        )
        .is_err()
    );
    assert_eq!(
        parse_poll_data(
            OAuthLogin::Zai,
            &json!({"status": "ready", "zai": {"access_token": "za-tok"}, "user": {"email": "a@b.c"}})
        )
        .expect("ready"),
        PollOutcome::Ready {
            oauth_token: "za-tok".into(),
            account: "a@b.c".into(),
        }
    );

    let info = json!({
        "organizations": [
            {"organizationId": "o1", "organizationName": "其它", "projects": [{"projectId": "p1", "projectName": "P1", "projectType": 1}]},
            {"organizationId": "o2", "organizationName": "默认机构", "projects": [
                {"projectId": "p2a", "projectName": "自定义", "projectType": 1},
                {"projectId": "p2b", "projectName": "默认项目", "projectType": 1},
                {"projectId": "pt1", "projectName": "Team", "projectType": 2}
            ]}
        ]
    });
    assert_eq!(
        select_personal_project(&info),
        Some(ProjectRef {
            org_id: "o2".into(),
            project_id: "p2b".into()
        })
    );
    assert_eq!(
        select_team_projects(&info),
        vec![ProjectRef {
            org_id: "o2".into(),
            project_id: "pt1".into()
        }]
    );
}

#[test]
fn stored_credentials_parse_api_key_oauth_and_pat_with_site_isolation() {
    assert_eq!(
        parse_stored_credential(&BIGMODEL_CODING, "  abc.secret  ").expect("api"),
        StoredCredential::ApiKey("abc.secret".into())
    );
    assert!(parse_stored_credential(&BIGMODEL_CODING, "bad key").is_err());

    let oauth_json = make_oauth_key_cred(
        Site::BigModel,
        "k1.s1",
        "user@cn",
        Some("GLM Coding Pro"),
        "dev-1",
        false,
    )
    .to_string();
    assert_eq!(
        parse_stored_credential(&BIGMODEL_CODING, &oauth_json).expect("oauth"),
        StoredCredential::OAuthKey {
            api_key: "k1.s1".into(),
            site: Site::BigModel,
        }
    );
    // 跨站点串用 OAuth 凭据必须被拒绝
    assert!(parse_stored_credential(&ZAI_CODING, &oauth_json).is_err());

    let pat_json = make_oauth_pat_cred(&OAuthPatCredParams {
        site: Site::BigModel,
        biz_root: "https://bigmodel.cn",
        org: "org1",
        project: "proj1",
        api_key_id: "key1",
        biz_token: "Bearer biz-jwt",
        account: "user@cn",
        plan: Some("GLM Coding Pro"),
        device: "dev-1",
        team: false,
    })
    .to_string();
    assert_eq!(
        parse_stored_credential(&BIGMODEL_CODING, &pat_json).expect("pat"),
        StoredCredential::OAuthPat {
            site: Site::BigModel,
            biz_root: "https://bigmodel.cn".into(),
            org: "org1".into(),
            project: "proj1".into(),
            api_key_id: "key1".into(),
            biz_token: "biz-jwt".into(),
            team: false,
        }
    );
}

#[test]
fn quota_and_balance_views_normalize_coding_and_payg_responses() {
    assert_eq!(
        parse_beijing_timestamp("2026-10-18 12:00:00").as_deref(),
        Some("2026-10-18T04:00:00Z")
    );
    // 订阅 valid 字段三种形态：ASCII 日期时间区间、纯日期区间、含中文多字节分隔符（绝不 panic）
    assert_eq!(
        find_last_beijing_timestamp("2026-09-18 12:00:00-2026-10-18 12:00:00").as_deref(),
        Some("2026-10-18T04:00:00Z")
    );
    assert_eq!(
        find_last_beijing_timestamp("2026-09-18-2026-10-18").as_deref(),
        Some("2026-10-17T16:00:00Z")
    );
    assert_eq!(
        find_last_beijing_timestamp("2026-09-18 至 2026-10-18").as_deref(),
        Some("2026-10-17T16:00:00Z")
    );
    assert_eq!(
        find_last_beijing_timestamp("非日期中文字符串长度超过十九字节测试"),
        None
    );
    let limit = json!({
        "level": "pro",
        "limits": [
            {"type": "TIME_LIMIT", "unit": 5, "number": 1, "usage": 1000, "currentValue": 50, "percentage": 5},
            {"type": "CREDIT_LIMIT", "unit": 1, "number": 30, "usage": 100, "remaining": 80, "percentage": 20},
            {"type": "CREDIT_LIMIT", "unit": 3, "number": 5, "usage": 2000, "remaining": 1500, "percentage": 25, "nextResetTime": 1_760_000_000_000i64},
            {"type": "CREDIT_LIMIT", "unit": 6, "number": 1, "usage": 10000, "remaining": 9000, "percentage": 10}
        ]
    });
    let subs = json!([
        {"status": "VALID", "productName": "GLM Coding Pro", "autoRenew": 1, "nextRenewTime": "2026-10-18 12:00:00"}
    ]);
    let view = coding_quota_view(&ZAI_CODING, &limit, Some(&subs));
    assert_eq!(view["tier"], "GLM Coding Pro");
    assert_eq!(view["healthy"], true);
    assert_eq!(view["warning"], Value::Null);
    assert_eq!(view["expires_at"], "2026-10-18T04:00:00Z");
    assert_eq!(view["renew"], "auto");
    let wins = view["windows"].as_array().expect("windows");
    assert_eq!(wins.len(), 4);
    assert_eq!(wins[0]["name"], "30 分钟");
    assert_eq!(wins[1]["name"], "5 小时");
    assert_eq!(wins[1]["display"], "500 / 2000");
    assert_eq!(wins[2]["name"], "7 天");
    assert_eq!(wins[3]["name"], "MCP · 本月");
    assert_eq!(wins[3]["aside"], true);

    // 非自动续费 valid 中文日期范围解析 + 主窗口耗尽置 healthy=false 并附带 warning（aside 窗口满不误报）
    let exhausted = coding_quota_view(
        &BIGMODEL_CODING,
        &json!({
            "level": "max",
            "limits": [
                {"type": "CREDIT_LIMIT", "unit": 3, "number": 5, "usage": 100, "remaining": 0, "percentage": 100}
            ]
        }),
        Some(&json!([
            {"status": "VALID", "productName": "GLM Coding Max", "autoRenew": 0, "valid": "2026-09-18 至 2026-10-18"}
        ])),
    );
    assert_eq!(exhausted["healthy"], false);
    assert!(exhausted["warning"].as_str().is_some());
    assert_eq!(exhausted["expires_at"], "2026-10-17T16:00:00Z");
    assert_eq!(exhausted["renew"], "off");

    let aside_full = coding_quota_view(
        &BIGMODEL_CODING,
        &json!({
            "level": "pro",
            "limits": [
                {"type": "TIME_LIMIT", "unit": 5, "number": 1, "usage": 100, "currentValue": 100, "percentage": 100},
                {"type": "CREDIT_LIMIT", "unit": 3, "number": 5, "usage": 100, "remaining": 50, "percentage": 50}
            ]
        }),
        None,
    );
    assert_eq!(aside_full["healthy"], true);
    assert_eq!(aside_full["warning"], Value::Null);

    let report = json!({
        "balance": 15.5,
        "availableBalance": 12.5,
        "frozenBalance": 3.0,
        "totalSpendAmount": 4.5
    });
    let cn_bal = payg_balance_view(&BIGMODEL_PAYG, &report).expect("cn");
    assert_eq!(cn_bal["currency"], "CNY");
    assert_eq!(cn_bal["balance"], 12.5);
    assert_eq!(cn_bal["total_balance"], 15.5);
    assert_eq!(cn_bal["healthy"], true);
    assert_eq!(cn_bal["display"], "¥12.50");
    let zai_bal = payg_balance_view(&ZAI_PAYG, &report).expect("zai");
    assert_eq!(zai_bal["currency"], "USD");
    assert_eq!(zai_bal["balance"], 12.5);
    assert_eq!(zai_bal["display"], "$12.50");
    let arrears =
        payg_balance_view(&BIGMODEL_PAYG, &json!({"availableBalance": -2.5})).expect("arrears");
    assert_eq!(arrears["healthy"], false);
    assert_eq!(arrears["display"], "-¥2.50");
    assert!(arrears["warning"].as_str().is_some());
    assert!(payg_balance_view(&BIGMODEL_PAYG, &json!({"cash": 1})).is_err());
}

#[test]
fn describe_renders_valid_form_settings_for_each_region() {
    for raw in [
        json!({}),
        json!({"region": "cn"}),
        json!({"region": "global"}),
    ] {
        let page = describe(&raw);
        let layout: PageLayout = serde_json::from_value(page["layout"].clone()).expect("layout");
        validate_layout(&layout).expect("layout valid");
        let nodes: Vec<DeclNode> = serde_json::from_value(page["nodes"].clone()).expect("nodes");
        assert!(nodes.iter().map(DeclNode::node_count).sum::<usize>() <= MAX_NODES);
        for node in &nodes {
            validate_tree(node).expect("tree valid");
        }
    }
    let cn_text = describe(&json!({"region": "cn"})).to_string();
    assert!(cn_text.contains("open.bigmodel.cn"));
    assert!(!cn_text.contains("glm-zai-coding"));
    let global_text = describe(&json!({"region": "global"})).to_string();
    assert!(global_text.contains("api.z.ai"));
    assert!(!global_text.contains("glm-bigmodel-coding"));
}

#[test]
fn passthrough_paths_and_upstream_models_preserve_metadata() {
    assert_eq!(
        upstream_url(&BIGMODEL_PAYG, EMBEDDINGS_PATH).as_deref(),
        Some("https://open.bigmodel.cn/api/paas/v4/embeddings")
    );
    assert_eq!(
        upstream_url(&BIGMODEL_PAYG, RERANK_PATH).as_deref(),
        Some("https://open.bigmodel.cn/api/paas/v4/rerank")
    );
    assert_eq!(
        upstream_url(&BIGMODEL_PAYG, SYSTEMONE_PATH).as_deref(),
        Some("https://open.bigmodel.cn/api/paas/v4/systemone")
    );
    assert_eq!(
        upstream_url(&ZAI_CODING, EMBEDDINGS_PATH).as_deref(),
        Some("https://api.z.ai/api/coding/paas/v4/embeddings")
    );
    assert_eq!(
        upstream_url(&ZAI_CODING, RERANK_PATH).as_deref(),
        Some("https://api.z.ai/api/coding/paas/v4/rerank")
    );
    assert_eq!(
        upstream_url(&ZAI_CODING, SYSTEMONE_PATH).as_deref(),
        Some("https://api.z.ai/api/coding/paas/v4/systemone")
    );

    for path in [EMBEDDINGS_PATH, RERANK_PATH, SYSTEMONE_PATH] {
        let hdrs = Value::Array(auth_headers(
            &json!([
                header("x-api-key", "zpk_gateway_key"),
                header("content-type", "application/json")
            ]),
            "id.secret",
            path,
        ));
        assert_eq!(
            header_value(&hdrs, "authorization").as_deref(),
            Some("Bearer id.secret")
        );
        assert!(header_value(&hdrs, "x-api-key").is_none());
        assert!(header_value(&hdrs, "anthropic-version").is_none());
    }

    let merged = merge_upstream_models(
        &BIGMODEL_PAYG,
        &json!({
            "data": [
                {"id": "glm-5.3"},
                {"id": "embedding-3"},
                {"id": "rerank", "supported_apis": ["rerank"]},
                {"id": "glm-judge", "supported_apis": ["systemone"]}
            ]
        }),
    );
    assert_eq!(merged.len(), 4);
    assert_eq!(merged[0]["protocols"], json!(["openai", "anthropic"]));
    assert_eq!(merged[1]["id"], "embedding-3");
    assert_eq!(merged[1]["protocols"], json!(["embeddings"]));
    assert_eq!(merged[1]["supported_apis"], json!(["embeddings"]));
    assert!(merged[1].get("reasoning_efforts").is_none());

    assert_eq!(merged[2]["id"], "rerank");
    assert_eq!(merged[2]["protocols"], json!(["rerank"]));
    assert_eq!(merged[2]["supported_apis"], json!(["rerank"]));

    assert_eq!(merged[3]["id"], "glm-judge");
    assert_eq!(merged[3]["protocols"], json!(["systemone"]));
    assert_eq!(merged[3]["supported_apis"], json!(["systemone"]));
}
