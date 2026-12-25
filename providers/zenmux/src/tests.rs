mod catalog_quota;
mod slugs;

use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};
use zenpie_plugins_kit::{header, header_value};

use super::*;

#[test]
fn plans_are_found_by_id_and_never_share_key_prefixes() {
    assert_eq!(plan("zenmux-builder"), Some(&BUILDER));
    assert_eq!(plan("zenmux-payg"), Some(&PAYG));
    assert_eq!(plan("openai"), None);
    // 任一把 Key 只可能属于一套计费方式，管理 Key 也不会被当成推理 Key
    let all = || {
        PLANS
            .iter()
            .flat_map(|p| p.key_prefixes.iter())
            .chain(MANAGEMENT_KEY_PREFIXES.iter())
    };
    for a in all() {
        for b in all() {
            if a != b {
                assert!(!a.starts_with(b), "`{a}` 与 `{b}` 前缀重叠");
            }
        }
    }
}

#[test]
fn keys_are_checked_against_plan_prefixes_and_charset() {
    assert_eq!(
        check_key(&PAYG, "  sk-ai-v1-abc_DEF-123 \n").as_deref(),
        Ok("sk-ai-v1-abc_DEF-123")
    );
    assert!(check_key(&PAYG, "sk-payg-abc").is_ok());
    assert!(check_key(&BUILDER, "sk-subs-abc").is_ok());
    assert!(check_key(&BUILDER, "sk-ss-v1-abc").is_ok());

    // Builder 的 Key 放进了 PAYG 池
    let err = check_key(&PAYG, "sk-subs-abc").expect_err("放错池");
    assert_eq!(err.code, "unauthorized");
    assert!(err.message.contains("sk-payg-"), "{}", err.message);

    // 前缀不对、空后缀、占位符、含空白/非法字符：一律拒绝
    for malformed in [
        "",
        "sk-payg-",
        "sk-payg-...",
        "sk-payg-abc def",
        "sk-payg-abc\r\nx: 1",
        "sk-subs-abc",
        "sk-mg-v1-abc",
        "sk-mgmt-abc",
    ] {
        assert!(check_key(&PAYG, malformed).is_err(), "{malformed:?}");
    }
    assert_eq!(
        check_management_key(" sk-mg-v1-xyz_123-A ").as_deref(),
        Ok("sk-mg-v1-xyz_123-A")
    );
    assert_eq!(
        check_management_key(" sk-mgmt-xyz_123-A ").as_deref(),
        Ok("sk-mgmt-xyz_123-A")
    );
    for malformed in [
        "",
        "sk-payg-xyz",
        "sk-ai-v1-xyz",
        "sk-subs-xyz",
        "sk-ss-v1-xyz",
        "sk-mg-v1-",
        "sk-mgmt-",
        "sk-mg-v1-bad key",
        "sk-mgmt-bad key",
    ] {
        let err = check_management_key(malformed).expect_err(malformed);
        assert_eq!(err.code, "unauthorized", "{malformed:?}");
        assert!(
            err.message.contains("sk-mg-v1-") && err.message.contains("sk-mgmt-"),
            "{}",
            err.message
        );
    }
}

#[test]
fn providers_payload_exposes_quota_pool_and_generic_extra_pools() {
    let payload = providers_payload();
    let list = payload.as_array().expect("providers array");
    assert_eq!(list.len(), 2);
    for (item, plan) in list.iter().zip(PLANS.iter()) {
        assert_eq!(item["id"], plan.id);
        assert_eq!(item["name"], plan.label);
        assert_eq!(item["kind"], "aggregator");
        assert_eq!(
            item["protocols"],
            json!(["openai", "openai_responses", "anthropic", "gemini"])
        );
        assert_eq!(item["auth"], json!(["api_key"]));
        assert_eq!(item["quota_supported"], true);
        assert_eq!(item["quota_pool"], MANAGEMENT_POOL);

        let extra = item["extra_pools"].as_array().expect("extra_pools array");
        assert_eq!(extra.len(), 1);
        assert_eq!(extra[0]["pool"], MANAGEMENT_POOL);
        assert_eq!(extra[0]["purpose"], "quota");
        assert_eq!(extra[0]["optional"], true);
        assert!(
            extra[0]["label"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
        );
        assert!(
            extra[0]["description"]
                .as_str()
                .is_some_and(|s| s.contains("sk-mg-v1-") && s.contains("sk-mgmt-"))
        );
        assert_eq!(extra[0]["prefixes"], json!(["sk-mg-v1-", "sk-mgmt-"]));
        assert_eq!(extra[0]["console_url"], MANAGEMENT_CONSOLE_URL);
    }
}

#[test]
fn quota_pool_of_isolates_management_pool_from_inference_pools() {
    assert_eq!(
        quota_pool_of(&json!({"provider-id": "zenmux-builder"})),
        MANAGEMENT_POOL
    );
    assert_eq!(
        quota_pool_of(&json!({
            "provider-id": "zenmux-builder",
            "cred": {"pool": "zenmux-management"}
        })),
        MANAGEMENT_POOL
    );
    // 旧版宿主未识别 quota_pool 时传入推理池名：强制回退管理池，不碰推理 Key
    assert_eq!(
        quota_pool_of(&json!({
            "provider-id": "zenmux-builder",
            "cred": {"pool": "zenmux-builder"}
        })),
        MANAGEMENT_POOL
    );
    assert_eq!(
        quota_pool_of(&json!({
            "provider-id": "zenmux-payg",
            "cred": {"pool": "zenmux-payg"}
        })),
        MANAGEMENT_POOL
    );
    // 显式指定自定义管理池（非推理池）时原样使用
    assert_eq!(
        quota_pool_of(&json!({
            "provider-id": "zenmux-payg",
            "cred": {"pool": "team-zenmux-mgr"}
        })),
        "team-zenmux-mgr"
    );
}

#[test]
fn gateway_paths_map_to_zenmux_endpoints() {
    assert_eq!(
        upstream_url(CHAT_PATH).as_deref(),
        Some("https://zenmux.ai/api/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(RESPONSES_PATH).as_deref(),
        Some("https://zenmux.ai/api/v1/responses")
    );
    assert_eq!(
        upstream_url(MESSAGES_PATH).as_deref(),
        Some("https://zenmux.ai/api/anthropic/v1/messages")
    );
    assert_eq!(
        upstream_url("/v1beta/models/google/gemini-2.5-pro:generateContent").as_deref(),
        Some(
            "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:generateContent"
        )
    );
    assert_eq!(
        upstream_url("/v1beta/models/google/gemini-2.5-pro:streamGenerateContent?alt=sse")
            .as_deref(),
        Some(
            "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        )
    );
    assert_eq!(
        upstream_url("/v1beta/models/google/gemini-2.5-pro:streamGenerateContent").as_deref(),
        Some(
            "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:streamGenerateContent"
        ),
        "未带 alt=sse 时不强行改成 SSE"
    );
    // 兼容 %2F 编码斜杠、/v1/models 别名、/v1/publishers 写法，并剥离 key= 等多余参数
    assert_eq!(
        upstream_url(
            "/v1beta/models/google%2Fgemini-3.1-pro-preview:streamGenerateContent?key=zpk_secret&alt=sse"
        )
        .as_deref(),
        Some(
            "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-3.1-pro-preview:streamGenerateContent?alt=sse"
        )
    );
    assert_eq!(
        upstream_url("/v1/models/google/gemini-4-neon:generateContent?key=zpk_secret&alt=sse")
            .as_deref(),
        Some(
            "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-4-neon:generateContent"
        ),
        "非流式 generateContent 不透传 alt=sse 或 key"
    );
    assert_eq!(
        upstream_url("/v1/publishers/google/models/gemini-4-neon:generateContent").as_deref(),
        Some(
            "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-4-neon:generateContent"
        )
    );

    for rejected in [
        "/v1/models",
        "",
        "/v1/chat/completions/",
        "/v1/chat/completions?foo=1",
        "/v1/responses?foo=1",
        "/v1/messages?beta=true",
        "/v1beta/models/gemini-2.5-pro:generateContent",
        "/v1beta/models/google/gemini-2.5-pro:countTokens",
        "/v1beta/models/google/gemini-2.5-pro:predict",
        "/v1beta/models/../etc/passwd:generateContent",
        "/v1beta/models/google/a/b:generateContent",
        "/v1beta/models/google/gemini-2.5-pro:generateContent#frag",
        "https://evil.example/v1/messages",
    ] {
        assert_eq!(upstream_url(rejected), None, "{rejected}");
    }

    assert!(is_allowed_inference_method("POST"));
    assert!(is_allowed_inference_method("post"));
    assert!(is_allowed_inference_method("GET"));
    assert!(!is_allowed_inference_method("DELETE"));
    assert_eq!(
        upstream_url("/v1/images/generations").as_deref(),
        Some("https://zenmux.ai/api/v1/images/generations")
    );
    assert_eq!(
        upstream_url("/v1/videos/job-1/content").as_deref(),
        Some("https://zenmux.ai/api/v1/videos/job-1/content")
    );
    assert_eq!(upstream_url("/v1/videos/../etc/passwd"), None);
}

#[test]
fn auth_headers_replace_client_credentials_and_preserve_native_agent_headers() {
    let client = json!([
        header("Authorization", "Bearer zpk_gateway_key"),
        header("x-api-key", "zpk_gateway_key"),
        header("x-goog-api-key", "zpk_gateway_key"),
        header("User-Agent", "claude-cli/1.0.42 (external, cli)"),
        header("x-goog-api-client", "genai-js/1.5.0 gl-node/22.0.0"),
        header("x-stainless-os", "Windows"),
        header("openai-beta", "responses=v1"),
        header("content-type", "application/json"),
        header("accept", "text/event-stream"),
        header("anthropic-beta", "prompt-caching"),
        header("Host", "zenmux.ai"),
        header("content-length", "12"),
        header("cookie", "session=1"),
    ]);
    let chat = Value::Array(auth_headers(&client, "sk-up", CHAT_PATH));
    assert_eq!(
        header_value(&chat, "authorization").as_deref(),
        Some("Bearer sk-up"),
        "网关 Key 不得透传上游"
    );
    assert_eq!(
        header_value(&chat, "user-agent").as_deref(),
        Some("claude-cli/1.0.42 (external, cli)"),
        "原生 Agent 的 User-Agent 必须原样透传，不得改写或注入"
    );
    assert_eq!(
        chat.as_array()
            .expect("array")
            .iter()
            .filter(|h| {
                h.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case("user-agent"))
            })
            .count(),
        1,
        "只保留客户端自带的 User-Agent，不额外注入"
    );
    assert_eq!(
        chat.as_array()
            .expect("array")
            .iter()
            .filter(|h| h.get("name").and_then(Value::as_str) == Some("authorization"))
            .count(),
        1,
        "只保留一个 authorization"
    );
    for gone in [
        "x-api-key",
        "x-goog-api-key",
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
        "x-goog-api-client",
        "x-stainless-os",
    ] {
        assert!(header_value(&chat, kept).is_some(), "{kept} 应保留");
    }
    assert!(
        header_value(&chat, "anthropic-version").is_none(),
        "Chat Completions 请求不加 anthropic-version"
    );

    // 客户端未带 User-Agent 时，插件也不得私自注入
    let bare = Value::Array(auth_headers(
        &json!([header("content-type", "application/json")]),
        "sk-up",
        CHAT_PATH,
    ));
    assert!(header_value(&bare, "user-agent").is_none());

    let gemini = Value::Array(auth_headers(
        &client,
        "sk-up",
        "/v1beta/models/google/gemini-2.5-pro:generateContent",
    ));
    assert_eq!(
        header_value(&gemini, "authorization").as_deref(),
        Some("Bearer sk-up")
    );
    assert_eq!(
        header_value(&gemini, "user-agent").as_deref(),
        Some("claude-cli/1.0.42 (external, cli)")
    );
    assert_eq!(
        header_value(&gemini, "x-goog-api-client").as_deref(),
        Some("genai-js/1.5.0 gl-node/22.0.0")
    );
    assert!(header_value(&gemini, "x-goog-api-key").is_none());
    assert!(header_value(&gemini, "anthropic-version").is_none());

    let messages = Value::Array(auth_headers(&client, "sk-up", MESSAGES_PATH));
    assert_eq!(
        header_value(&messages, "anthropic-version").as_deref(),
        Some(ANTHROPIC_VERSION),
        "缺省补上"
    );
    assert_eq!(
        header_value(&messages, "user-agent").as_deref(),
        Some("claude-cli/1.0.42 (external, cli)")
    );
    let versioned = json!([header("anthropic-version", "2023-01-01")]);
    let messages = Value::Array(auth_headers(&versioned, "sk-up", MESSAGES_PATH));
    assert_eq!(
        header_value(&messages, "anthropic-version").as_deref(),
        Some("2023-01-01"),
        "客户端带了就原样用"
    );
}

#[test]
fn key_outcomes_follow_inference_and_management_error_tables() {
    assert_eq!(
        key_outcome(429, Some("rate_limit"), Some(7_000)),
        ("rate-limited", Some(7_000))
    );
    assert_eq!(
        key_outcome(429, Some("rate_limit"), None),
        ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
    );
    assert_eq!(
        key_outcome(402, Some("quote_exceeded"), None),
        ("quota-exhausted", None),
        "订阅额度用完：触发冷却并切 Key"
    );
    assert_eq!(
        key_outcome(402, Some("reject_no_credit"), None).0,
        "quota-exhausted"
    );
    assert_eq!(
        key_outcome(403, Some("access_denied"), None),
        ("unauthorized", None)
    );
    assert_eq!(
        key_outcome(403, Some("safety_check_failed"), None),
        ("ok", None),
        "内容被安全策略拦截不是 Key 的问题"
    );
    assert_eq!(
        key_outcome(403, None, None),
        ("ok", None),
        "看不出错误类型时不惩罚 Key"
    );
    assert_eq!(key_outcome(401, None, None), ("unauthorized", None));
    assert_eq!(
        key_outcome(404, Some("model_not_available"), None),
        ("ok", None)
    );
    assert_eq!(
        key_outcome(422, Some("provider_unprocessable_entity_error"), None),
        ("ok", None)
    );
    assert_eq!(
        key_outcome(500, Some("provider_error"), None),
        ("transient-error", None)
    );
    assert_eq!(key_outcome(524, None, None), ("transient-error", None));
    assert_eq!(key_outcome(200, None, None), ("ok", None));

    // 管理接口：403 直接视为无效管理 Key，422 限流保留 Retry-After
    assert_eq!(management_key_outcome(401, None), ("unauthorized", None));
    assert_eq!(management_key_outcome(403, None), ("unauthorized", None));
    assert_eq!(
        management_key_outcome(422, Some(9_000)),
        ("rate-limited", Some(9_000))
    );
    assert_eq!(management_key_outcome(422, None), ("rate-limited", None));
    assert_eq!(
        management_key_outcome(429, None),
        ("rate-limited", Some(RATE_LIMIT_RETRY_MS))
    );
    assert_eq!(management_key_outcome(503, None), ("transient-error", None));
}

#[test]
fn error_type_is_read_from_object_or_array_envelope() {
    assert_eq!(
        error_type(br#"{"error":{"code":"403","type":"safety_check_failed","message":"x"}}"#)
            .as_deref(),
        Some("safety_check_failed")
    );
    assert_eq!(
        error_type(br#"[{"error":{"code":403,"type":"access_denied","message":"no"}}]"#).as_deref(),
        Some("access_denied")
    );
    assert_eq!(error_type(b"<html>"), None);
    assert_eq!(error_type(br#"{"error":{"type":42}}"#), None);
    assert_eq!(
        error_type(br#"{"success":false,"message":"API key not provided"}"#),
        None
    );
}

#[test]
fn describe_renders_a_valid_form_settings_page() {
    let page = describe();
    let layout: PageLayout = serde_json::from_value(page["layout"].clone()).expect("layout");
    validate_layout(&layout).expect("layout 合法");
    let nodes: Vec<DeclNode> = serde_json::from_value(page["nodes"].clone()).expect("nodes");
    assert!(nodes.iter().map(DeclNode::node_count).sum::<usize>() <= MAX_NODES);
    for node in &nodes {
        validate_tree(node).expect("节点树合法");
        // 表格每行的列数必须与表头一致：`validate_tree` 只管形状，行列对齐留给渲染层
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
    // zenpie-decl 1.1 增量 config_schema 自查：确保字段键与 Secret pool 符合宿主校验不变量
    let schema = page["config_schema"]
        .as_object()
        .expect("config_schema 存在");
    assert_eq!(schema["module"], "default");
    let fields = schema["fields"].as_array().expect("fields array");
    assert_eq!(fields.len(), 5);
    let is_safe_key = |k: &str| {
        let b = k.as_bytes();
        (1..=64).contains(&b.len())
            && b[0].is_ascii_alphanumeric()
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
    };
    let is_safe_pool = |p: &str| {
        let b = p.as_bytes();
        (1..=64).contains(&b.len())
            && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
            && b.iter().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-' | b'.')
            })
    };
    let mut pools = Vec::new();
    for f in fields {
        let key = f["key"].as_str().expect("field key");
        assert!(is_safe_key(key), "非法字段键 {key}");
        if key == "endpoint_domain" {
            assert_eq!(f["kind"]["type"], "select");
            continue;
        }
        if key == "custom_models" {
            assert_eq!(f["kind"]["type"], "multiline_text");
            assert_eq!(f["required"], false);
            continue;
        }
        assert_eq!(f["kind"]["type"], "secret");
        let pool = f["kind"]["pool"].as_str().expect("secret pool");
        assert!(is_safe_pool(pool), "非法 KeyPool 名称 {pool}");
        assert_eq!(f["required"], false);
        pools.push(pool);
    }
    assert_eq!(pools, [BUILDER.id, PAYG.id, MANAGEMENT_POOL]);

    let text = page.to_string();
    let primary_host = EndpointDomain::Primary.display_host();
    let chat_url = upstream_url_for(primary_host, CHAT_PATH).expect("chat url");
    let responses_url = upstream_url_for(primary_host, RESPONSES_PATH).expect("responses url");
    let messages_url = upstream_url_for(primary_host, MESSAGES_PATH).expect("messages url");
    let gemini_base = gemini_base_for(primary_host);
    for expected in [
        "zenmux-builder",
        "zenmux-payg",
        "provider-zenmux/zenmux-management",
        "sk-mg-v1-",
        "sk-mgmt-",
        MANAGEMENT_CONSOLE_URL,
        chat_url.as_str(),
        responses_url.as_str(),
        messages_url.as_str(),
        gemini_base.as_str(),
    ] {
        assert!(text.contains(expected), "设置页应提到 {expected}");
    }
}

#[test]
fn manifest_self_check_passes_stage0_and_decl_exposes_management_pool() {
    let manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    let raw = std::fs::read_to_string(&manifest_path).expect("读取 plugin.toml");
    let manifest = zenpie_host::Manifest::parse(&raw).expect("解析 plugin.toml");
    manifest
        .validate(&zenpie_host::HostPolicy::default())
        .expect("plugin.toml 通过 Stage 0 校验");
    assert_eq!(manifest.id, "provider-zenmux");
    assert_eq!(manifest.license.as_deref(), Some("MIT"));
    assert_eq!(
        manifest.capabilities.http_allow_hosts,
        vec!["zenmux.ai", "zenmux.dev"]
    );
    assert!(manifest.capabilities.storage);
    assert!(!raw.contains("[[key_pools]]"));

    let ui = describe();
    let ui_text = serde_json::to_string(&ui).expect("json");
    assert!(ui_text.contains("zenmux-management"));
    assert!(ui_text.contains("sk-mg-v1-"));
    assert!(ui_text.contains("endpoint_domain"));
    assert!(ui_text.contains("zenmux.dev"));
}

#[test]
fn dual_domain_parsing_routing_and_ui_describe() {
    assert_eq!(EndpointDomain::parse(&json!({})), EndpointDomain::Auto);
    assert_eq!(
        EndpointDomain::parse(&json!({"endpoint_domain": "zenmux.dev"})),
        EndpointDomain::Fallback
    );
    assert_eq!(
        EndpointDomain::parse(&json!({"domain": "zenmux.ai"})),
        EndpointDomain::Primary
    );
    assert_eq!(alternate_host(PRIMARY_DOMAIN), FALLBACK_DOMAIN);
    assert_eq!(alternate_host(FALLBACK_DOMAIN), PRIMARY_DOMAIN);
    assert_eq!(
        upstream_url_for(FALLBACK_DOMAIN, CHAT_PATH).as_deref(),
        Some("https://zenmux.dev/api/v1/chat/completions")
    );
    assert_eq!(
        upstream_url_for(FALLBACK_DOMAIN, MESSAGES_PATH).as_deref(),
        Some("https://zenmux.dev/api/anthropic/v1/messages")
    );
    assert_eq!(
        upstream_url_for(
            FALLBACK_DOMAIN,
            "/v1beta/models/google/gemini-2.5-pro:streamGenerateContent?alt=sse"
        )
        .as_deref(),
        Some(
            "https://zenmux.dev/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        )
    );
    let ui_dev = describe_with_settings(&json!({"endpoint_domain": "zenmux.dev"}));
    let decl: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(ui_dev.clone()).expect("decl 1.1");
    zenpie_decl::validate_config_schema(decl.config_schema.as_ref().expect("schema"))
        .expect("valid schema");
    assert!(
        serde_json::to_string(&ui_dev)
            .unwrap()
            .contains("https://zenmux.dev/api/v1/chat/completions")
    );
}
