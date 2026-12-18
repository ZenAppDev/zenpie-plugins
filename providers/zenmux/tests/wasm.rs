//! 真实 `plugin.wasm` 在 `zenpie-host` 的 wasmi 运行时里的端到端测试。
//!
//! 做法与主仓 `tests/e2e` 的进程内夹具相同（05-e2e-testing.md §5.2 第 2 条）：测试运行时用 cargo 把本 crate
//! 编译成 `wasm32-unknown-unknown`，再注入假 HTTP 传输与真实 KeyPool，按真实的 `plugin.toml` 走一遍 Stage 4 后
//! 调用导出函数。纯函数的单测在 `src/lib.rs`；这里只验证 Wasm 胶水层：参数键名、宿主导入的线格式、
//! 句柄直通与 KeyPool 回报。
//!
//! 外层用 `cargo --config <文件>` 覆盖了本地 SDK 时，请设置 `ZENPIE_SDK_CONFIG=<同一个文件>`：
//! 内层的 wasm 构建要用同一份覆盖，否则会改用 git 上的 SDK 并改写 `Cargo.lock`。CI 把覆盖写进了
//! `.cargo/config.toml`，内外层自动一致，不需要这个变量。

use std::time::Duration;

use serde_json::{Value, json};
use zenpie_core::Health;
use zenpie_host::bus::{ErrorCode, PluginError};
use zenpie_plugins_test_support::{Reply, Response, Sent};

zenpie_plugins_test_support::define_fixture!();

/// 与 `plugin.toml` 导出的两个 provider id（也是缺省 KeyPool 名）一致。
const BUILDER: &str = "zenmux-builder";
const PAYG: &str = "zenmux-payg";
/// 存放管理 Key 的池。
const MANAGEMENT: &str = "zenmux-management";
const CHAT_PATH: &str = "/v1/chat/completions";
const RESPONSES_PATH: &str = "/v1/responses";
const MESSAGES_PATH: &str = "/v1/messages";
const GEMINI_GENERATE_PATH: &str = "/v1beta/models/google/gemini-2.5-pro:generateContent";
const GEMINI_STREAM_PATH: &str =
    "/v1beta/models/google/gemini-2.5-pro:streamGenerateContent?key=zpk_gateway_key&alt=sse";
const AGENT_UA: &str = "claude-cli/1.0.42 (external, cli)";
const CHAT_BODY: &[u8] =
    br#"{"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}],"stream":true}"#;
const ACCESS_DENIED: &[u8] =
    br#"{"error":{"code":"403","type":"access_denied","message":"You have no permission to access this resource"}}"#;
const SAFETY_CHECK: &[u8] =
    br#"{"error":{"code":"403","type":"safety_check_failed","message":"blocked"}}"#;
const BUILDER_KEY: &str = "sk-subs-1";
const PAYG_KEY: &str = "sk-payg-1";
/// 网关会透传的客户端请求头，外加不该到达上游的凭据与保留头。
const CLIENT_HEADERS: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("accept", "text/event-stream"),
    ("user-agent", AGENT_UA),
    ("authorization", "Bearer zpk_gateway_key"),
    ("x-api-key", "zpk_gateway_key"),
    ("x-goog-api-key", "zpk_gateway_key"),
    ("host", "zenmux.ai"),
    ("content-length", "12"),
];

/// 发一次 Chat Completions 请求，Key 取 provider 同名的池。
async fn chat(fx: &Fixture, provider: &str) -> Result<Response, PluginError> {
    fx.inference(provider, json!({}), CHAT_PATH, CLIENT_HEADERS, CHAT_BODY)
        .await
}

/// `models` / `quota` 的参数。
fn args(provider: &str) -> Value {
    json!({ "provider-id": provider })
}

#[tokio::test]
async fn stage4_accepts_the_real_manifest_and_lists_both_plans() {
    let fx = Fixture::new(&[]);
    let abi = fx.plugin.module().abi();
    assert_eq!(abi.abi, "1.0");
    assert!(abi.worlds.iter().any(|w| w == "provider-plugin"));

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed, provider_zenmux::providers_payload());
    let items = listed.as_array().expect("providers array");
    assert_eq!(items.len(), 2);
    for (item, id, name) in [
        (&items[0], BUILDER, "ZenMux Builder Plan"),
        (&items[1], PAYG, "ZenMux Pay As You Go"),
    ] {
        assert_eq!(item["id"], id);
        assert_eq!(item["name"], name);
        assert_eq!(item["kind"], "zenmux");
        assert_eq!(
            item["protocols"],
            json!(["openai", "openai_responses", "anthropic", "gemini"])
        );
        assert_eq!(item["auth"], json!(["api_key"]));
        assert_eq!(item["quota_supported"], true);
        assert_eq!(item["quota_pool"], MANAGEMENT);
        assert_eq!(item["extra_pools"][0]["pool"], MANAGEMENT);
        assert_eq!(item["extra_pools"][0]["purpose"], "quota");
        assert_eq!(item["extra_pools"][0]["optional"], true);
    }

    // 纯 API Key：没有 OAuth 流程可走，设置页也没有可调用的动作
    for function in ["authorize", "finish", "refresh"] {
        let err = fx.provider(function, json!({})).await.expect_err(function);
        assert_eq!(err.code, ErrorCode::Unsupported, "{function}");
    }
    let err = fx
        .call("ui-decl", "invoke-action", json!({}))
        .await
        .expect_err("invoke-action");
    assert_eq!(err.code, ErrorCode::Unsupported);
    assert!(fx.http.sent().is_empty(), "控制面不应发请求");
}

#[tokio::test]
async fn describe_page_survives_the_abi_roundtrip() {
    let fx = Fixture::new(&[]);
    let described = fx
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("describe");
    assert_eq!(
        described,
        provider_zenmux::describe(),
        "导出的设置页应与纯函数逐字段一致"
    );
    assert_eq!(
        described["config_schema"]["fields"][2]["kind"],
        json!({"type": "secret", "pool": MANAGEMENT}),
        "zenpie-decl 1.1 config_schema 应通过 ABI 完整透出管理 KeyPool"
    );
    let rendered = fx
        .call("ui-decl", "render-view", json!({}))
        .await
        .expect("render-view");
    assert_eq!(
        rendered, described,
        "没有子视图：render-view 与 describe 相同"
    );
}

#[tokio::test]
async fn chat_completions_is_forwarded_with_the_plan_key_and_bodies_pass_through() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    let events = [
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"你\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"好\"}}]}\n\n",
        "data: [DONE]\n\n",
    ];
    fx.http.push(Reply::sse(&events));

    let resp = chat(&fx, PAYG).await.expect("call");

    // 恰好一个请求：池里的 Key、原生 User-Agent 与网关透传头、逐字节直通请求体；凭据与保留头都被去掉
    assert_eq!(
        fx.http.sent(),
        vec![Sent {
            method: "POST".into(),
            url: "https://zenmux.ai/api/v1/chat/completions".into(),
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("accept".into(), "text/event-stream".into()),
                ("user-agent".into(), AGENT_UA.into()),
                ("authorization".into(), format!("Bearer {PAYG_KEY}")),
            ],
            body: CHAT_BODY.to_vec(),
        }]
    );

    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("content-type"), Some("text/event-stream"));
    assert_eq!(
        resp.body,
        events.concat().into_bytes(),
        "SSE 分片逐字节直通"
    );
    assert_eq!(fx.health(PAYG), vec![Health::Healthy]);
}

#[tokio::test]
async fn passthrough_keeps_body_bytes_out_of_wasm_memory() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    // 1 MiB 响应体：若字节进了 Wasm 线性内存，至少要涨 16 页
    let big = vec![b'x'; 1024 * 1024];
    let mut memory_after_warmup = 0;
    for round in 0..3 {
        fx.http.push(Reply::ok(big.clone()));
        assert_eq!(chat(&fx, PAYG).await.expect("call").body, big);
        if round == 0 {
            memory_after_warmup = fx.plugin.idle_memory_bytes();
        }
    }
    assert_eq!(fx.plugin.idle_instances(), 1, "三次调用复用同一个实例");
    assert_eq!(
        fx.plugin.idle_memory_bytes(),
        memory_after_warmup,
        "直通路径不得让线性内存随上游字节增长"
    );
}

#[tokio::test]
async fn messages_go_to_the_anthropic_endpoint_and_keep_the_client_version() {
    let fx = Fixture::new(&[(BUILDER, BUILDER_KEY)]);
    let body = br#"{"model":"anthropic/claude-sonnet-4.5","max_tokens":32,"messages":[{"role":"user","content":"hi"}]}"#;
    for _ in 0..2 {
        fx.http.push(Reply::json(
            200,
            &json!({"id": "msg_1", "type": "message", "content": [{"type": "text", "text": "你好"}]}),
        ));
    }

    fx.inference(
        BUILDER,
        json!({}),
        MESSAGES_PATH,
        &[("content-type", "application/json")],
        body,
    )
    .await
    .expect("不带版本的 Messages 请求");
    fx.inference(
        BUILDER,
        json!({}),
        MESSAGES_PATH,
        &[
            ("anthropic-version", "2023-01-01"),
            ("anthropic-beta", "output-128k"),
        ],
        body,
    )
    .await
    .expect("带版本的 Messages 请求");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 2);
    for req in &sent {
        assert_eq!(
            (req.method.as_str(), req.url.as_str()),
            ("POST", "https://zenmux.ai/api/anthropic/v1/messages")
        );
        assert_eq!(req.header("authorization"), Some("Bearer sk-subs-1"));
        assert_eq!(req.body, body);
    }
    assert_eq!(
        sent[0].header("anthropic-version"),
        Some("2023-06-01"),
        "缺省补上"
    );
    assert_eq!(
        sent[1].header("anthropic-version"),
        Some("2023-01-01"),
        "客户端带的优先"
    );
    assert_eq!(sent[1].header("anthropic-beta"), Some("output-128k"));
}

#[tokio::test]
async fn responses_and_gemini_endpoints_forward_with_vertex_rewrite_and_ua_passthrough() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    let responses_body = br#"{"model":"openai/gpt-5.3-codex","input":"hi"}"#;
    let gemini_body = br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#;
    let gemini_sse =
        ["data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]}}]}\n\n"];
    fx.http
        .push(Reply::json(200, &json!({"id": "resp_1", "output": []})));
    fx.http.push(Reply::json(
        200,
        &json!({"candidates": [{"content": {"parts": [{"text": "ok"}]}}]}),
    ));
    fx.http.push(Reply::sse(&gemini_sse));
    fx.http.push(Reply::ok(b"[{\"candidates\":[]}]".to_vec()));

    let resp = fx
        .inference(
            PAYG,
            json!({}),
            RESPONSES_PATH,
            &[
                ("content-type", "application/json"),
                ("user-agent", "codex-cli/0.9.0"),
                ("authorization", "Bearer zpk_gateway_key"),
            ],
            responses_body,
        )
        .await
        .expect("responses");
    assert_eq!(resp.status, 200);

    let g1 = fx
        .inference(
            PAYG,
            json!({}),
            GEMINI_GENERATE_PATH,
            &[
                ("content-type", "application/json"),
                ("user-agent", "google-genai-sdk/1.5.0"),
                ("x-goog-api-client", "genai-js/1.5.0"),
                ("x-goog-api-key", "zpk_gateway_key"),
            ],
            gemini_body,
        )
        .await
        .expect("gemini generateContent");
    assert_eq!(g1.status, 200);

    let g2 = fx
        .inference(
            PAYG,
            json!({}),
            GEMINI_STREAM_PATH,
            &[
                ("content-type", "application/json"),
                ("accept", "text/event-stream"),
                ("user-agent", "google-genai-sdk/1.5.0"),
                ("x-goog-api-key", "zpk_gateway_key"),
            ],
            gemini_body,
        )
        .await
        .expect("gemini streamGenerateContent");
    assert_eq!(g2.status, 200);
    assert_eq!(g2.body, gemini_sse.concat().into_bytes());

    // 未带 alt=sse 且带 %2F 编码斜杠：重写为 publishers 路径且不强加 ?alt=sse
    let g3 = fx
        .inference(
            PAYG,
            json!({}),
            "/v1beta/models/google%2Fgemini-4-neon:streamGenerateContent",
            &[("content-type", "application/json")],
            gemini_body,
        )
        .await
        .expect("gemini chunked stream");
    assert_eq!(g3.status, 200);

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].url, "https://zenmux.ai/api/v1/responses");
    assert_eq!(sent[0].header("authorization"), Some("Bearer sk-payg-1"));
    assert_eq!(sent[0].header("user-agent"), Some("codex-cli/0.9.0"));
    assert_eq!(sent[0].body, responses_body);

    assert_eq!(
        sent[1].url,
        "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:generateContent"
    );
    assert_eq!(sent[1].header("authorization"), Some("Bearer sk-payg-1"));
    assert_eq!(sent[1].header("x-goog-api-key"), None);
    assert_eq!(sent[1].header("user-agent"), Some("google-genai-sdk/1.5.0"));
    assert_eq!(sent[1].header("x-goog-api-client"), Some("genai-js/1.5.0"));
    assert_eq!(sent[1].body, gemini_body);

    assert_eq!(
        sent[2].url,
        "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
        "保留 alt=sse 并剥离网关 key= 查询参数"
    );
    assert_eq!(sent[2].header("x-goog-api-key"), None);
    assert_eq!(sent[2].header("user-agent"), Some("google-genai-sdk/1.5.0"));

    assert_eq!(
        sent[3].url,
        "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-4-neon:streamGenerateContent"
    );
    assert_eq!(
        sent[3].header("user-agent"),
        None,
        "客户端未带 UA 时不私自注入"
    );
    assert_eq!(fx.health(PAYG), vec![Health::Healthy]);
}

#[tokio::test]
async fn unknown_paths_methods_and_wrong_plan_keys_never_reach_zenmux() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    for path in [
        "/v1/models",
        "/v1beta/models/gemini-2.5-pro:generateContent",
        "/v1beta/models/google/gemini-2.5-pro:countTokens",
        "/v1beta/models/../etc/passwd:generateContent",
        "https://evil.example/v1/messages",
    ] {
        let err = fx
            .inference(PAYG, json!({}), path, &[], CHAT_BODY)
            .await
            .expect_err(path);
        assert_eq!(err.code, ErrorCode::InvalidInput, "{path}");
    }
    let err = fx
        .inference_with_method("GET", PAYG, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect_err("GET inference");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert!(fx.http.sent().is_empty(), "未知路径或非 POST 不发请求");
    assert_eq!(
        fx.health(PAYG),
        vec![Health::Healthy],
        "与 Key 无关，不回报"
    );

    // Builder 的池里放了 PAYG 的 Key：发请求之前就拒绝，并把这把 Key 标记失效
    let fx = Fixture::new(&[(BUILDER, PAYG_KEY)]);
    let err = chat(&fx, BUILDER).await.expect_err("放错池");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert!(err.message.contains("sk-subs-"), "{}", err.message);
    assert!(fx.http.sent().is_empty(), "前缀不符的 Key 不发请求");
    assert_eq!(fx.health(BUILDER), vec![Health::Invalid]);
    let err = chat(&fx, BUILDER).await.expect_err("池里已没有有效 Key");
    assert_eq!(err.code, ErrorCode::NeedsReauth);
    assert!(fx.http.sent().is_empty());

    // 含空格的非法 Key 后缀同样不发请求并标记失效
    let fx = Fixture::new(&[(PAYG, "sk-payg-bad key")]);
    let err = chat(&fx, PAYG).await.expect_err("非法字符");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert!(fx.http.sent().is_empty());
    assert_eq!(fx.health(PAYG), vec![Health::Invalid]);
}

#[tokio::test]
async fn upstream_statuses_drive_keypool_health() {
    struct Case {
        name: &'static str,
        reply: Reply,
        health: Health,
        /// 冷却剩余时长；`None` 表示不在冷却中。
        cooldown: Option<Duration>,
    }
    fn case(
        name: &'static str,
        status: u16,
        body: &[u8],
        health: Health,
        cooldown: Option<Duration>,
    ) -> Case {
        Case {
            name,
            reply: Reply::raw(status, &[body]),
            health,
            cooldown,
        }
    }
    let cases = [
        Case {
            name: "429 带 Retry-After",
            reply: Reply::raw(429, &[br#"{"error":{"type":"rate_limit"}}"#])
                .with_header("retry-after", "7"),
            health: Health::Healthy,
            cooldown: None,
        },
        case(
            "429 不带 Retry-After",
            429,
            br#"{"error":{"type":"rate_limit"}}"#,
            Health::Healthy,
            None,
        ),
        case(
            "402 订阅额度用完",
            402,
            br#"{"error":{"type":"quote_exceeded"}}"#,
            Health::Cooldown,
            Some(Duration::from_secs(15)),
        ),
        case(
            "403 access_denied",
            403,
            ACCESS_DENIED,
            Health::Invalid,
            None,
        ),
        case(
            "403 safety_check_failed",
            403,
            SAFETY_CHECK,
            Health::Healthy,
            None,
        ),
        case("401", 401, b"", Health::Invalid, None),
        case(
            "404 model_not_available",
            404,
            br#"{"error":{"type":"model_not_available"}}"#,
            Health::Healthy,
            None,
        ),
        case(
            "500 provider_error",
            500,
            br#"{"error":{"type":"provider_error"}}"#,
            Health::Healthy,
            None,
        ),
    ];
    for c in cases {
        let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
        fx.http.push(c.reply.clone());
        let resp = chat(&fx, PAYG)
            .await
            .unwrap_or_else(|e| panic!("{}：{e}", c.name));
        assert_eq!(
            resp.status, c.reply.status,
            "{}：状态码原样交回网关",
            c.name
        );
        assert_eq!(
            resp.body,
            c.reply.body(),
            "{}：错误体原样交回客户端",
            c.name
        );
        assert_eq!(fx.health(PAYG), vec![c.health], "{}", c.name);
        assert_eq!(fx.cooldown_left(PAYG), c.cooldown, "{}：冷却时长", c.name);
    }
}

#[tokio::test]
async fn forbidden_bodies_are_inspected_then_handed_back() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    // 分多块到达的 403：读完、认出类型、原样装回，响应头不丢
    fx.http.push(
        Reply::raw(403, &[&SAFETY_CHECK[..30], &SAFETY_CHECK[30..]])
            .with_header("content-type", "application/json"),
    );
    let resp = chat(&fx, PAYG).await.expect("call");
    assert_eq!((resp.status, resp.body.as_slice()), (403, SAFETY_CHECK));
    assert_eq!(resp.header("content-type"), Some("application/json"));
    assert_eq!(
        fx.health(PAYG),
        vec![Health::Healthy],
        "内容被安全策略拦截不是 Key 的问题"
    );

    // 超长的错误体只保留前 64 KiB（只是为了看 error.type），Key 不受影响
    let huge = vec![b'<'; 100 * 1024];
    fx.http.push(Reply::raw(403, &[&huge]));
    let resp = chat(&fx, PAYG).await.expect("call");
    assert_eq!(resp.body, huge[..64 * 1024]);
    assert_eq!(fx.health(PAYG), vec![Health::Healthy]);
}

#[tokio::test]
async fn a_cooldown_blocks_requests_until_it_expires_into_a_probe() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    // 402 额度/余额耗尽触发冷却；瞬时 429 不拉黑 Key
    fx.http
        .push(Reply::raw(402, &[b""]).with_header("retry-after", "7"));
    chat(&fx, PAYG).await.expect("call");
    assert_eq!(fx.health(PAYG), vec![Health::Cooldown]);

    // 冷却中领不到 Key：保留宿主的 quota-exhausted（网关据此换下一个候选），不发请求
    let err = chat(&fx, PAYG).await.expect_err("冷却中领不到 Key");
    assert_eq!(err.code, ErrorCode::QuotaExhausted);
    assert!(err.message.contains(PAYG), "{}", err.message);
    assert_eq!(fx.http.sent().len(), 1, "冷却中不发请求");

    // 到期后放行一次探活，成功即恢复健康
    fx.clock.advance(Duration::from_secs(7));
    fx.http.push(Reply::ok(b"{}".to_vec()));
    chat(&fx, PAYG).await.expect("探活请求");
    assert_eq!(fx.health(PAYG), vec![Health::Healthy]);
}

#[tokio::test]
async fn a_rate_limited_key_hands_over_to_the_next_key_in_the_pool() {
    let fx = Fixture::new(&[(BUILDER, "sk-subs-1"), (BUILDER, "sk-subs-2")]);
    fx.http
        .push(Reply::raw(402, &[b""]).with_header("retry-after", "60"));
    fx.http.push(Reply::ok(b"{}".to_vec()));

    assert_eq!(chat(&fx, BUILDER).await.expect("call").status, 402);
    assert_eq!(chat(&fx, BUILDER).await.expect("call").status, 200);

    let sent = fx.http.sent();
    let auth: Vec<&str> = sent
        .iter()
        .map(|r| r.header("authorization").expect("authorization"))
        .collect();
    assert_eq!(
        auth,
        ["Bearer sk-subs-1", "Bearer sk-subs-2"],
        "回报落在用到的那把 Key 上，下一次请求顺延到备用 Key"
    );
    assert_eq!(fx.health(BUILDER), vec![Health::Cooldown, Health::Healthy]);
}

#[tokio::test]
async fn only_unreachable_upstreams_cool_the_key_on_transport_failures() {
    // 传输层暂时性错误（Timeout / Internal）与调用参数错均不得将健康 Key 拉黑进冷却
    let cases = [
        (ErrorCode::Timeout, Health::Healthy, None),
        (ErrorCode::Internal, Health::Healthy, None),
        (ErrorCode::InvalidInput, Health::Healthy, None),
        (ErrorCode::CapabilityDenied, Health::Healthy, None),
    ];
    for (code, health, cooldown) in cases {
        let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
        fx.http.push_error(PluginError::new(code, "传输层失败"));
        let err = chat(&fx, PAYG).await.expect_err("传输层失败");
        assert_eq!(err.code, code, "保留宿主的错误码");
        assert_eq!(fx.health(PAYG), vec![health], "{code:?}");
        assert_eq!(
            fx.cooldown_left(PAYG),
            cooldown,
            "{code:?}：传输层故障回报 transient-error，不拉黑 Key"
        );
    }
}

#[tokio::test]
async fn models_merges_catalog_and_details_without_leaking_key_to_frontend() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    fx.http.push(Reply::json(
        200,
        &json!({"data": [
            {
                "id": "anthropic/claude-sonnet-4.5",
                "object": "model",
                "output_modalities": ["text"],
                "context_length": 200000,
                "pricings": {
                    "prompt": [{"value": 3, "unit": "perMTokens", "currency": "USD"}],
                    "completion": [{"value": 15, "unit": "perMTokens", "currency": "USD"}]
                }
            },
            {"id": "alibaba/happywan", "object": "model", "output_modalities": ["video"]}
        ]}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({"success": true, "data": [
            {
                "slug": "anthropic/claude-sonnet-4.5",
                "name": "Anthropic: Claude Sonnet 4.5",
                "output_modalities": ["text"],
                "context_length": 200000,
                "max_completion_tokens": 64000,
                "supports_reasoning": 2,
                "endpoints": [{"suitable_api": "messages,chat.completions"}]
            },
            {
                "slug": "google/gemini-3-pro-image",
                "name": "Google: Gemini 3 Pro Image",
                "input_modalities": ["text", "image"],
                "output_modalities": ["image", "text"],
                "context_length": 65536,
                "max_completion_tokens": 8192,
                "endpoints": [{"suitable_api": "gemini"}]
            },
            {
                "slug": "openai/gpt-5.3-codex",
                "name": "OpenAI: GPT-5.3 Codex",
                "input_modalities": ["text"],
                "output_modalities": ["text"],
                "context_length": 400000,
                "max_completion_tokens": 128000,
                "supports_reasoning": 2,
                "endpoints": [{"suitable_api": "responses,chat.completions"}]
            }
        ]}),
    ));

    let models = fx.provider("models", args(PAYG)).await.expect("models");
    let arr = models.as_array().expect("array");
    assert_eq!(arr.len(), 4);
    assert_eq!(arr[0]["id"], "anthropic/claude-sonnet-4.5");
    assert_eq!(arr[0]["preferred_api"], "messages");
    assert_eq!(arr[0]["preferred_protocol"], "anthropic");
    assert_eq!(arr[0]["protocols"], json!(["openai", "anthropic"]));
    assert_eq!(arr[0]["limit"], json!({"context": 200000, "output": 64000}));
    assert_eq!(
        arr[0]["cost"],
        json!({"input": 3.0, "output": 15.0, "cache": {}})
    );
    assert_eq!(arr[1]["id"], "alibaba/happywan");
    assert_eq!(arr[1]["protocols"], json!(["videos"]));
    assert_eq!(
        arr[1]["capabilities"]["output_modalities"],
        json!(["video"])
    );
    assert_eq!(arr[2]["id"], "google/gemini-3-pro-image");
    assert_eq!(arr[2]["preferred_api"], "gemini");
    assert_eq!(arr[2]["protocols"], json!(["gemini"]));
    assert_eq!(arr[2]["capabilities"]["output"]["image"], true);
    assert_eq!(arr[3]["id"], "openai/gpt-5.3-codex");
    assert_eq!(arr[3]["preferred_api"], "responses");
    assert_eq!(arr[3]["preferred_protocol"], "openai_responses");
    assert_eq!(arr[3]["protocols"], json!(["openai", "openai_responses"]));

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        (sent[0].method.as_str(), sent[0].url.as_str()),
        ("GET", "https://zenmux.ai/api/v1/models")
    );
    assert_eq!(sent[0].header("authorization"), Some("Bearer sk-payg-1"));
    assert_eq!(
        (sent[1].method.as_str(), sent[1].url.as_str()),
        ("GET", "https://zenmux.ai/api/frontend/model/available/list")
    );
    assert_eq!(
        sent[1].header("authorization"),
        None,
        "前端公开接口绝不能带推理 Key"
    );
    assert_eq!(fx.health(PAYG), vec![Health::Healthy]);

    // 前端详情接口故障时平滑降级到 /api/v1/models
    let fx = Fixture::new(&[(BUILDER, BUILDER_KEY)]);
    fx.http.push(Reply::json(
        200,
        &json!({"data": [
            {"id": "google/gemini-4-neon", "output_modalities": ["text"]}
        ]}),
    ));
    fx.http.push(Reply::raw(503, &[b"down"]));
    let fallback = fx
        .provider("models", args(BUILDER))
        .await
        .expect("fallback models");
    assert_eq!(fallback[0]["id"], "google/gemini-4-neon");
    assert_eq!(fallback[0]["preferred_api"], "gemini");
    assert!(fallback[0].get("cost").is_none());

    // 详情接口成功过一次后偶发失败：沿用上次成功响应，变体模型不消失
    let fx = Fixture::new(&[(BUILDER, BUILDER_KEY)]);
    let list =
        json!({"data": [{"id": "deepseek/deepseek-v4.1-flash", "output_modalities": ["text"]}]});
    let details = json!({"success": true, "data": [{
        "slug": "deepseek/deepseek-v4.1-flash",
        "endpoints": [
            {"provider_slug": "deepseek", "provider": "DeepSeek", "suitable_api": "messages"},
            {"provider_slug": "alibaba", "provider": "Alibaba", "suitable_api": "messages"}
        ]
    }]});
    fx.http.push(Reply::json(200, &list));
    fx.http.push(Reply::json(200, &details));
    let _ = fx
        .provider("models", args(BUILDER))
        .await
        .expect("first models");
    fx.http.push(Reply::json(200, &list));
    fx.http.push(Reply::raw(503, &[b"down"]));
    let cached = fx
        .provider("models", args(BUILDER))
        .await
        .expect("cached models");
    let ids: Vec<&str> = cached
        .as_array()
        .expect("arr")
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(
        ids.contains(&"deepseek/deepseek-v4.1-flash:deepseek"),
        "{ids:?}"
    );

    // 可选设置白名单过滤与空白名单短路（不发任何网络请求）
    let fx = Fixture::with_settings(
        &[(BUILDER, BUILDER_KEY)],
        json!({"builder": {"models": []}}),
    );
    let empty = fx.provider("models", args(BUILDER)).await.expect("empty");
    assert_eq!(empty, json!([]));
    assert!(fx.http.sent().is_empty());

    // 被瞬态限流：返回 QuotaExhausted（带 Retry-After）但不拉黑 Key；402 才触发冷却
    let fx = Fixture::new(&[(BUILDER, BUILDER_KEY)]);
    fx.http
        .push(Reply::raw(429, &[b""]).with_header("retry-after", "3"));
    let err = fx
        .provider("models", args(BUILDER))
        .await
        .expect_err("models");
    assert_eq!(
        (err.code, err.retry_after_ms),
        (ErrorCode::QuotaExhausted, Some(3_000))
    );
    assert_eq!(fx.health(BUILDER), vec![Health::Healthy]);

    fx.http
        .push(Reply::raw(402, &[b""]).with_header("retry-after", "3"));
    let err = fx
        .provider("models", args(BUILDER))
        .await
        .expect_err("models 402");
    assert_eq!(
        (err.code, err.retry_after_ms),
        (ErrorCode::QuotaExhausted, Some(3_000))
    );
    assert_eq!(fx.health(BUILDER), vec![Health::Cooldown]);

    // Key 被拒：同样标记失效
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    fx.http.push(Reply::raw(403, &[ACCESS_DENIED]));
    let err = fx.provider("models", args(PAYG)).await.expect_err("models");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert_eq!(fx.health(PAYG), vec![Health::Invalid]);
}

#[tokio::test]
async fn quota_uses_the_management_key() {
    let builder_reply = || {
        Reply::json(
            200,
            &json!({"success": true, "data": {
                "plan": {"tier": "ultra", "expires_at": "2026-04-12T08:26:56.000Z"},
                "account_status": "healthy",
                "quota_5_hour": {"max_flows": 800, "used_flows": 57.2, "resets_at": "2026-03-24T08:35:09.000Z", "remaining_resets": 1},
                "quota_7_day": {"max_flows": 6182, "used_flows": 416.11, "resets_at": "2026-03-26T02:15:05.000Z"},
                "quota_monthly": {"max_flows": 34560}
            }}),
        )
    };
    let payg_reply = || {
        Reply::json(
            200,
            &json!({"success": true, "data": {"currency": "usd", "total_credits": 482.74, "top_up_credits": 35.0, "bonus_credits": 447.74}}),
        )
    };

    // 同时支持官方主推的 sk-mg-v1- 与 sk-mgmt- 两种管理 Key 前缀，且忽略宿主误传的推理池名
    for mgmt_key in ["sk-mg-v1-official_1", "sk-mgmt-legacy_1"] {
        let fx = Fixture::new(&[(BUILDER, BUILDER_KEY), (MANAGEMENT, mgmt_key)]);
        fx.http.push(builder_reply());
        fx.http.push(payg_reply());
        fx.http.push(builder_reply());

        let builder = fx
            .provider(
                "quota",
                json!({"provider-id": BUILDER, "cred": {"pool": MANAGEMENT}}),
            )
            .await
            .expect("builder quota");
        assert_eq!(builder["tier"], "ultra");
        assert_eq!(builder["unit"], "Flows");
        assert_eq!(builder["windows"].as_array().expect("windows").len(), 3);

        let payg = fx.provider("quota", args(PAYG)).await.expect("payg quota");
        assert_eq!(payg["balance"], 482.74);

        // 旧版宿主误把推理池名传进 cred.pool：回退到 zenmux-management，绝不碰推理 Key
        let legacy_cred = fx
            .provider(
                "quota",
                json!({"provider-id": BUILDER, "cred": {"pool": BUILDER}}),
            )
            .await
            .expect("legacy cred fallback");
        assert_eq!(legacy_cred["tier"], "ultra");

        let sent = fx.http.sent();
        let urls: Vec<&str> = sent.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://zenmux.ai/api/v1/management/subscription/detail",
                "https://zenmux.ai/api/v1/management/payg/balance",
                "https://zenmux.ai/api/v1/management/subscription/detail",
            ]
        );
        let expected_auth = format!("Bearer {mgmt_key}");
        for req in &sent {
            assert_eq!(req.method, "GET");
            assert_eq!(
                req.header("authorization"),
                Some(expected_auth.as_str()),
                "用管理 Key，不是推理 Key"
            );
        }
        assert_eq!(fx.health(MANAGEMENT), vec![Health::Healthy]);
        assert_eq!(fx.health(BUILDER), vec![Health::Healthy]);
    }

    // 显式指定自定义管理池（非推理池）时正常取用并回报到该池
    let fx = Fixture::new(&[("team-mgmt", "sk-mg-v1-team")]);
    fx.http.push(payg_reply());
    let team = fx
        .provider(
            "quota",
            json!({"provider-id": PAYG, "cred": {"pool": "team-mgmt"}}),
        )
        .await
        .expect("custom management pool");
    assert_eq!(team["balance"], 482.74);
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer sk-mg-v1-team")
    );
    assert_eq!(fx.health("team-mgmt"), vec![Health::Healthy]);

    // 没配管理 Key：返回规范 status: "unconfigured" 与 quota_pool，不发请求，且完全不影响推理
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    let unconf = fx.provider("quota", args(PAYG)).await.expect("quota");
    assert_eq!(unconf["status"], "unconfigured");
    assert_eq!(unconf["quota_pool"], MANAGEMENT);
    let msg = unconf["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("sk-mg-v1-") && msg.contains("sk-mgmt-") && msg.contains(MANAGEMENT),
        "{msg}"
    );
    assert!(fx.http.sent().is_empty());
    assert_eq!(
        fx.health(PAYG),
        vec![Health::Healthy],
        "推理 Key 不参与查额度"
    );
    fx.http.push(Reply::ok(b"{}".to_vec()));
    assert_eq!(
        chat(&fx, PAYG)
            .await
            .expect("无管理 Key 时推理不受影响")
            .status,
        200
    );

    // 管理池里放的不是管理 Key：标记失效，再次查询时返回规范 status: "unconfigured"
    let fx = Fixture::new(&[(MANAGEMENT, PAYG_KEY)]);
    let err = fx.provider("quota", args(PAYG)).await.expect_err("quota");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert!(fx.http.sent().is_empty());
    assert_eq!(fx.health(MANAGEMENT), vec![Health::Invalid]);
    let unconf = fx
        .provider("quota", args(PAYG))
        .await
        .expect("empty valid management keys");
    assert_eq!(unconf["status"], "unconfigured");
    assert_eq!(unconf["quota_pool"], MANAGEMENT);
    let msg = unconf["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("sk-mg-v1-") && msg.contains(MANAGEMENT),
        "{msg}"
    );
    assert!(fx.http.sent().is_empty());

    // 管理接口的 403（即使没有 error.type）也代表管理 Key 无权或已吊销：标记失效
    let fx = Fixture::new(&[(MANAGEMENT, "sk-mg-v1-bad")]);
    fx.http.push(Reply::raw(
        403,
        &[br#"{"success":false,"message":"invalid management key"}"#],
    ));
    let err = fx.provider("quota", args(PAYG)).await.expect_err("quota");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert_eq!(fx.health(MANAGEMENT), vec![Health::Invalid]);

    // 管理接口的 422 是限流：返回 QuotaExhausted 并保留 Retry-After，不拉黑管理 Key
    let fx = Fixture::new(&[(MANAGEMENT, "sk-mg-v1-1")]);
    fx.http.push(
        Reply::raw(422, &[br#"{"success":false,"message":"rate limited"}"#])
            .with_header("retry-after", "11"),
    );
    let err = fx.provider("quota", args(PAYG)).await.expect_err("quota");
    assert_eq!(
        (err.code, err.retry_after_ms),
        (ErrorCode::QuotaExhausted, Some(11_000))
    );
    assert_eq!(fx.health(MANAGEMENT), vec![Health::Healthy]);
    assert_eq!(fx.cooldown_left(MANAGEMENT), None);

    // 管理接口 500：带上游消息摘要且不拉黑管理 Key；200 + success=false：透出消息但不惩罚管理 Key
    let fx = Fixture::new(&[(MANAGEMENT, "sk-mg-v1-1")]);
    fx.http.push(Reply::json(
        500,
        &json!({"success": false, "message": "upstream busy"}),
    ));
    let err = fx.provider("quota", args(PAYG)).await.expect_err("500");
    assert_eq!(err.code, ErrorCode::Internal);
    assert!(err.message.contains("upstream busy"), "{}", err.message);
    assert_eq!(fx.health(MANAGEMENT), vec![Health::Healthy]);

    let fx = Fixture::new(&[(MANAGEMENT, "sk-mg-v1-1")]);
    fx.http.push(Reply::json(
        200,
        &json!({"success": false, "message": "subscription not found"}),
    ));
    let err = fx
        .provider("quota", args(BUILDER))
        .await
        .expect_err("success false");
    assert_eq!(err.code, ErrorCode::Internal);
    assert!(
        err.message.contains("subscription not found"),
        "{}",
        err.message
    );
    assert_eq!(fx.health(MANAGEMENT), vec![Health::Healthy]);
}

#[tokio::test]
async fn the_gateway_can_route_a_candidate_to_a_dedicated_pool() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY), ("team-payg", "sk-payg-team")]);
    fx.http.push(Reply::ok(b"{}".to_vec()));
    fx.inference(
        PAYG,
        json!({"pool": "team-payg"}),
        CHAT_PATH,
        &[],
        CHAT_BODY,
    )
    .await
    .expect("call");

    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer sk-payg-team")
    );
    assert_eq!(fx.health("team-payg"), vec![Health::Healthy]);
    assert_eq!(fx.health(PAYG), vec![Health::Healthy], "缺省池没被用到");
}

#[tokio::test]
async fn unknown_provider_and_missing_pool_are_reported_without_requests() {
    let fx = Fixture::new(&[]);
    let err = fx
        .provider("models", args("openai"))
        .await
        .expect_err("models");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    let err = chat(&fx, PAYG).await.expect_err("call");
    assert_eq!(err.code, ErrorCode::InvalidInput, "没有 zenmux-payg 这个池");
    assert!(err.message.contains(PAYG), "{}", err.message);
    assert!(fx.http.sent().is_empty());
}

#[tokio::test]
async fn passthrough_endpoints_and_models_forward_end_to_end_in_wasmi() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    for (path, expected_url, payload) in [
        (
            "/v1/embeddings",
            "https://zenmux.ai/api/v1/embeddings",
            br#"{"model":"openai/text-embedding-3-large","input":["hello"],"dimensions":256}"#
                .as_slice(),
        ),
        (
            "/v1/rerank",
            "https://zenmux.ai/api/v1/rerank",
            br#"{"model":"baai/bge-reranker-v2-m3","query":"rust","documents":["a","b"],"top_n":1}"#
                .as_slice(),
        ),
        (
            "/v1/systemone",
            "https://zenmux.ai/api/v1/systemone",
            br#"{"model":"typesafe/jev-1","state":{"protocol":"openai"},"questions":{}}"#
                .as_slice(),
        ),
    ] {
        fx.http.push(Reply::ok(payload.to_vec()));
        let resp = fx
            .inference(
                PAYG,
                json!({}),
                path,
                &[
                    ("content-type", "application/json"),
                    ("x-api-key", "zpk_gateway_key"),
                    ("user-agent", "zenpie-rag/1.0"),
                ],
                payload,
            )
            .await
            .expect(path);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, payload);
        let last = fx.http.sent().last().expect("sent").clone();
        assert_eq!(last.url, expected_url);
        assert_eq!(last.header("authorization"), Some("Bearer sk-payg-1"));
        assert_eq!(last.header("x-api-key"), None);
        assert_eq!(last.header("user-agent"), Some("zenpie-rag/1.0"));
        assert_eq!(last.body, payload);
    }

    fx.http.push(Reply::json(
        200,
        &json!({
            "data": [
                {"id": "openai/text-embedding-3-large", "output_modalities": ["embeddings"]},
                {"id": "baai/bge-reranker-v2-m3", "output_modalities": ["rerank"]},
                {"id": "typesafe/jev-1", "output_modalities": ["decision"]}
            ]
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "success": true,
            "data": [
                {"slug": "openai/text-embedding-3-large", "endpoints": [{"suitable_api": "embeddings"}]},
                {"slug": "baai/bge-reranker-v2-m3", "endpoints": [{"suitable_api": "rerank"}]},
                {"slug": "typesafe/jev-1", "endpoints": [{"suitable_api": "decisions"}]}
            ]
        }),
    ));
    let catalog = fx.provider("models", args(PAYG)).await.expect("models");
    assert_eq!(catalog[0]["protocols"], json!(["embeddings"]));
    assert_eq!(catalog[1]["protocols"], json!(["rerank"]));
    assert_eq!(catalog[2]["protocols"], json!(["systemone"]));
    assert_eq!(catalog[2]["supported_apis"], json!(["decisions"]));
}
