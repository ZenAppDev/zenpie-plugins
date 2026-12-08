//! 真实 `plugin.wasm` 在 `zenpie-host` 的 wasmi 运行时里的端到端测试。
//!
//! 做法与主仓 `tests/e2e` 的进程内夹具相同（06-e2e-testing.md §5.2 第 2 条）：测试运行时用 cargo 把本 crate
//! 编译成 `wasm32-unknown-unknown`，再注入假 HTTP 传输与真实 KeyPool，按真实的 `plugin.toml` 走一遍 Stage 4 后
//! 调用导出函数。纯函数的单测在 `src/lib.rs`；这里只验证 Wasm 胶水层：参数键名、宿主导入的线格式、
//! 句柄直通与 KeyPool 回报。
//!
//! 外层用 `cargo --config <文件>` 覆盖了本地 SDK 时，请设置 `ZENPIE_SDK_CONFIG=<同一个文件>`：
//! 内层的 wasm 构建要用同一份覆盖，否则会改用 git 上的 SDK 并改写 `Cargo.lock`。CI 把覆盖写进了
//! `.cargo/config.toml`，内外层自动一致，不需要这个变量。

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{Fixture, Reply, Response, Sent};
use zenpie_core::Health;
use zenpie_host::bus::{ErrorCode, PluginError};

/// 与 `plugin.toml` 导出的两个 provider id（也是缺省 KeyPool 名）一致。
const BUILDER: &str = "zenmux-builder";
const PAYG: &str = "zenmux-payg";
/// 存放管理 Key 的池。
const MANAGEMENT: &str = "zenmux-management";
const CHAT_PATH: &str = "/v1/chat/completions";
const MESSAGES_PATH: &str = "/v1/messages";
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
    ("authorization", "Bearer zpk_gateway_key"),
    ("x-api-key", "zpk_gateway_key"),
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
    assert_eq!(
        listed,
        json!([
            {
                "id": "zenmux-builder", "name": "ZenMux Builder Plan", "kind": "zenmux",
                "protocols": ["openai", "anthropic"], "auth": ["api_key"],
            },
            {
                "id": "zenmux-payg", "name": "ZenMux Pay As You Go", "kind": "zenmux",
                "protocols": ["openai", "anthropic"], "auth": ["api_key"],
            }
        ])
    );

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

    // 恰好一个请求：池里的 Key、网关透传的头、逐字节直通的请求体；凭据与保留头都被去掉
    assert_eq!(
        fx.http.sent(),
        vec![Sent {
            method: "POST".into(),
            url: "https://zenmux.ai/api/v1/chat/completions".into(),
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("accept".into(), "text/event-stream".into()),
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
async fn unknown_paths_and_wrong_plan_keys_never_reach_zenmux() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    for path in [
        "/v1/responses",
        "/v1/models",
        "https://evil.example/v1/messages",
    ] {
        let err = fx
            .inference(PAYG, json!({}), path, &[], CHAT_BODY)
            .await
            .expect_err(path);
        assert_eq!(err.code, ErrorCode::InvalidInput, "{path}");
    }
    assert!(fx.http.sent().is_empty(), "未知路径不发请求");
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
            health: Health::Cooldown,
            cooldown: Some(Duration::from_secs(7)),
        },
        case(
            "429 不带 Retry-After",
            429,
            br#"{"error":{"type":"rate_limit"}}"#,
            Health::Cooldown,
            Some(Duration::from_millis(5_000)),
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
            Health::Cooldown,
            Some(Duration::from_secs(15)),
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
    fx.http
        .push(Reply::raw(429, &[b""]).with_header("retry-after", "7"));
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
        .push(Reply::raw(429, &[b""]).with_header("retry-after", "60"));
    fx.http.push(Reply::ok(b"{}".to_vec()));

    assert_eq!(chat(&fx, BUILDER).await.expect("call").status, 429);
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
    let cases = [
        (
            ErrorCode::Timeout,
            Health::Cooldown,
            Some(Duration::from_secs(15)),
        ),
        (
            ErrorCode::Internal,
            Health::Cooldown,
            Some(Duration::from_secs(15)),
        ),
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
            "{code:?}：连不上或超时才让 Key 冷却"
        );
    }
}

#[tokio::test]
async fn models_lists_chat_models_with_the_plan_key() {
    let fx = Fixture::new(&[(BUILDER, BUILDER_KEY)]);
    fx.http.push(Reply::json(
        200,
        &json!({"data": [
            {"id": "anthropic/claude-sonnet-4.5", "object": "model", "output_modalities": ["text"]},
            {"id": "alibaba/happywan", "object": "model", "output_modalities": ["video"]}
        ]}),
    ));
    let models = fx.provider("models", args(BUILDER)).await.expect("models");
    assert_eq!(
        models,
        json!([{"id": "anthropic/claude-sonnet-4.5", "object": "model", "output_modalities": ["text"]}])
    );
    let sent = fx.http.sent();
    assert_eq!(
        (sent[0].method.as_str(), sent[0].url.as_str()),
        ("GET", "https://zenmux.ai/api/v1/models")
    );
    assert_eq!(sent[0].header("authorization"), Some("Bearer sk-subs-1"));
    assert!(sent[0].body.is_empty());
    assert_eq!(fx.health(BUILDER), vec![Health::Healthy]);

    // 被限流：报额度问题并带上上游的 Retry-After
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
    let fx = Fixture::new(&[(MANAGEMENT, "sk-mgmt-1")]);
    fx.http.push(Reply::json(
        200,
        &json!({"success": true, "data": {
            "plan": {"tier": "ultra", "expires_at": "2026-04-12T08:26:56.000Z"},
            "account_status": "healthy",
            "quota_5_hour": {"max_flows": 800, "used_flows": 57.2, "resets_at": "2026-03-24T08:35:09.000Z", "remaining_resets": 1},
            "quota_7_day": {"max_flows": 6182, "used_flows": 416.11, "resets_at": "2026-03-26T02:15:05.000Z"},
            "quota_monthly": {"max_flows": 34560}
        }}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({"success": true, "data": {"currency": "usd", "total_credits": 482.74, "top_up_credits": 35.0, "bonus_credits": 447.74}}),
    ));

    let builder = fx
        .provider("quota", args(BUILDER))
        .await
        .expect("builder quota");
    assert_eq!(builder["tier"], "ultra");
    assert_eq!(builder["unit"], "Flows");
    assert_eq!(builder["windows"].as_array().expect("windows").len(), 3);
    let payg = fx.provider("quota", args(PAYG)).await.expect("payg quota");
    assert_eq!(payg["balance"], 482.74);

    let sent = fx.http.sent();
    let urls: Vec<&str> = sent.iter().map(|r| r.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://zenmux.ai/api/v1/management/subscription/detail",
            "https://zenmux.ai/api/v1/management/payg/balance",
        ]
    );
    for req in &sent {
        assert_eq!(req.method, "GET");
        assert_eq!(
            req.header("authorization"),
            Some("Bearer sk-mgmt-1"),
            "用管理 Key，不是推理 Key"
        );
    }
    assert_eq!(fx.health(MANAGEMENT), vec![Health::Healthy]);

    // 没配管理 Key：给出可操作的提示，不发请求
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);
    let err = fx.provider("quota", args(PAYG)).await.expect_err("quota");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert!(
        err.message.contains("sk-mgmt-") && err.message.contains(MANAGEMENT),
        "{}",
        err.message
    );
    assert!(fx.http.sent().is_empty());
    assert_eq!(
        fx.health(PAYG),
        vec![Health::Healthy],
        "推理 Key 不参与查额度"
    );

    // 管理池里放的不是管理 Key
    let fx = Fixture::new(&[(MANAGEMENT, PAYG_KEY)]);
    let err = fx.provider("quota", args(PAYG)).await.expect_err("quota");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert!(fx.http.sent().is_empty());
    assert_eq!(fx.health(MANAGEMENT), vec![Health::Invalid]);

    // 管理接口的 422 是限流：报额度问题，管理 Key 冷却
    let fx = Fixture::new(&[(MANAGEMENT, "sk-mgmt-1")]);
    fx.http.push(Reply::raw(
        422,
        &[br#"{"success":false,"message":"rate limited"}"#],
    ));
    let err = fx.provider("quota", args(PAYG)).await.expect_err("quota");
    assert_eq!(err.code, ErrorCode::QuotaExhausted);
    assert_eq!(fx.health(MANAGEMENT), vec![Health::Cooldown]);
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
