//! 真实 `plugin.wasm` 在 `zenpie-host` 的 wasmi 运行时里的端到端测试。
//!
//! 覆盖 Stage 0 清单校验 + Stage 4 编译校验、国际站 / 国内站区域选择、`cn_host` 切换、
//! OpenAI Chat / Responses 与 Anthropic Messages / count_tokens 零拷贝直通、原生 `User-Agent` 透传、
//! KeyPool 健康与冷却、`/v1/models` 合并与白名单、以及 `/v1/token_plan/remains` 统一配额视图。

use std::time::Duration;

use serde_json::{Value, json};
use zenpie_core::Health;
use zenpie_host::bus::{ErrorCode, PluginError};
use zenpie_plugins_test_support::{Reply, Response, Sent};

zenpie_plugins_test_support::define_fixture!();

const GLOBAL: &str = "minimax";
const CHINA: &str = "minimax-cn";
const CHAT_PATH: &str = "/v1/chat/completions";
const RESPONSES_PATH: &str = "/v1/responses";
const MESSAGES_PATH: &str = "/v1/messages";
const COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";
const AGENT_UA: &str = "claude-cli/2.1.0 (external, cli)";
const CHAT_BODY: &[u8] =
    br#"{"model":"MiniMax-M3","messages":[{"role":"user","content":"hi"}],"stream":true}"#;
const CP_KEY: &str = "sk-cp-test-plan-key";
const PAYG_KEY: &str = "eyJhbGciOiJSUzI1NiJ9.payg.sig";

const CLIENT_HEADERS: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("accept", "text/event-stream"),
    ("user-agent", AGENT_UA),
    ("authorization", "Bearer zpk_gateway_key"),
    ("x-api-key", "zpk_gateway_key"),
    ("x-goog-api-key", "zpk_gateway_key"),
    ("host", "api.minimaxi.com"),
    ("content-length", "12"),
];

async fn chat(fx: &Fixture, provider: &str) -> Result<Response, PluginError> {
    fx.inference(provider, json!({}), CHAT_PATH, CLIENT_HEADERS, CHAT_BODY)
        .await
}

fn args(provider: &str) -> Value {
    json!({ "provider-id": provider })
}

#[tokio::test]
async fn stage4_accepts_manifest_and_lists_regions_per_settings() {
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
                "id": "minimax",
                "name": "MiniMax (Global)",
                "kind": "minimax",
                "region": "global",
                "endpoint": "https://api.minimax.io",
                "protocols": ["openai", "openai_responses", "anthropic"],
                "auth": ["api_key"],
                "quota_supported": true
            },
            {
                "id": "minimax-cn",
                "name": "MiniMax (China)",
                "kind": "minimax",
                "region": "cn",
                "endpoint": "https://api.minimaxi.com",
                "protocols": ["openai", "openai_responses", "anthropic"],
                "auth": ["api_key"],
                "quota_supported": true
            }
        ])
    );

    // 仅国内站 + 切换 api.minimax.cn
    let fx_cn = Fixture::with_settings(&[], json!({"region": "cn", "cn_host": "api.minimax.cn"}));
    let listed_cn = fx_cn
        .provider("list-providers", json!({}))
        .await
        .expect("cn list");
    assert_eq!(
        listed_cn,
        json!([{
            "id": "minimax-cn",
            "name": "MiniMax (China)",
            "kind": "minimax",
            "region": "cn",
            "endpoint": "https://api.minimax.cn",
            "protocols": ["openai", "openai_responses", "anthropic"],
            "auth": ["api_key"],
            "quota_supported": true
        }])
    );

    // 仅国际站
    let fx_global = Fixture::with_settings(&[], json!({"region": "global"}));
    let listed_global = fx_global
        .provider("list-providers", json!({}))
        .await
        .expect("global list");
    assert_eq!(listed_global.as_array().expect("arr").len(), 1);
    assert_eq!(listed_global[0]["id"], "minimax");

    // 纯 API Key：不支持 OAuth 与 UI action
    for function in ["authorize", "finish", "refresh"] {
        let err = fx.provider(function, json!({})).await.expect_err(function);
        assert_eq!(err.code, ErrorCode::Unsupported, "{function}");
    }
    let err = fx
        .call("ui-decl", "invoke-action", json!({}))
        .await
        .expect_err("invoke-action");
    assert_eq!(err.code, ErrorCode::Unsupported);
    assert!(fx.http.sent().is_empty());
}

#[tokio::test]
async fn describe_page_reflects_region_setting_and_survives_abi_roundtrip() {
    for cfg in [
        json!({}),
        json!({"region": "cn", "cn_host": "api.minimax.cn"}),
        json!({"region": "global"}),
    ] {
        let fx = Fixture::with_settings(&[], cfg.clone());
        let described = fx
            .call("ui-decl", "describe", json!({}))
            .await
            .expect("describe");
        assert_eq!(described, provider_minimax::describe(&cfg));
        let rendered = fx
            .call("ui-decl", "render-view", json!({}))
            .await
            .expect("render-view");
        assert_eq!(rendered, described);
    }
}

#[tokio::test]
async fn chat_responses_messages_and_count_tokens_route_across_global_and_china_with_ua_passthrough()
 {
    let fx = Fixture::new(&[(GLOBAL, PAYG_KEY), (CHINA, CP_KEY)]);
    let events = [
        "data: {\"id\":\"cmpl-1\",\"choices\":[{\"delta\":{\"content\":\"你\"}}]}\n\n",
        "data: {\"id\":\"cmpl-1\",\"choices\":[{\"delta\":{\"content\":\"好\"}}]}\n\n",
        "data: [DONE]\n\n",
    ];
    fx.http.push(Reply::sse(&events));
    fx.http
        .push(Reply::json(200, &json!({"id": "resp_1", "output": []})));
    fx.http.push(Reply::json(
        200,
        &json!({"id": "msg_1", "type": "message", "content": [{"type": "text", "text": "OK"}]}),
    ));
    fx.http
        .push(Reply::json(200, &json!({"input_tokens": 194})));

    // 1. 国际站 OpenAI Chat Completions（SSE 流式直通 + 原生 UA 透传）
    let resp = chat(&fx, GLOBAL).await.expect("global chat");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("content-type"), Some("text/event-stream"));
    assert_eq!(resp.body, events.concat().into_bytes());

    // 2. 国内站 OpenAI Responses（原生 Codex UA 透传）
    let responses_body = br#"{"model":"MiniMax-M4","input":"hi"}"#;
    let r2 = fx
        .inference(
            CHINA,
            json!({}),
            RESPONSES_PATH,
            &[
                ("content-type", "application/json"),
                ("user-agent", "codex-cli/0.9.0"),
                ("openai-beta", "responses=v1"),
                ("authorization", "Bearer zpk_gateway_key"),
            ],
            responses_body,
        )
        .await
        .expect("cn responses");
    assert_eq!(r2.status, 200);

    // 3. 国内站 Anthropic Messages（缺 anthropic-version 自动补 2023-06-01，无 UA 时不私自注入）
    let msg_body =
        br#"{"model":"MiniMax-M4","max_tokens":32,"messages":[{"role":"user","content":"hi"}]}"#;
    let r3 = fx
        .inference(
            CHINA,
            json!({}),
            MESSAGES_PATH,
            &[
                ("content-type", "application/json"),
                ("anthropic-beta", "interleaved-thinking-2025-05-14"),
                ("x-api-key", "zpk_gateway_key"),
            ],
            msg_body,
        )
        .await
        .expect("cn messages");
    assert_eq!(r3.status, 200);

    // 4. 国际站 Anthropic count_tokens（保留客户端自带的 anthropic-version 与 User-Agent）
    let r4 = fx
        .inference(
            GLOBAL,
            json!({}),
            COUNT_TOKENS_PATH,
            &[
                ("content-type", "application/json"),
                ("anthropic-version", "2024-01-01"),
                ("user-agent", AGENT_UA),
            ],
            msg_body,
        )
        .await
        .expect("global count_tokens");
    assert_eq!(r4.status, 200);

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(
        sent[0],
        Sent {
            method: "POST".into(),
            url: "https://api.minimax.io/v1/chat/completions".into(),
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("accept".into(), "text/event-stream".into()),
                ("user-agent".into(), AGENT_UA.into()),
                ("authorization".into(), format!("Bearer {PAYG_KEY}")),
            ],
            body: CHAT_BODY.to_vec(),
        }
    );

    assert_eq!(sent[1].url, "https://api.minimaxi.com/v1/responses");
    assert_eq!(
        sent[1].header("authorization"),
        Some("Bearer sk-cp-test-plan-key")
    );
    assert_eq!(sent[1].header("user-agent"), Some("codex-cli/0.9.0"));
    assert_eq!(sent[1].header("openai-beta"), Some("responses=v1"));
    assert_eq!(sent[1].body, responses_body);

    assert_eq!(
        sent[2].url,
        "https://api.minimaxi.com/anthropic/v1/messages"
    );
    assert_eq!(
        sent[2].header("authorization"),
        Some("Bearer sk-cp-test-plan-key")
    );
    assert_eq!(sent[2].header("x-api-key"), None);
    assert_eq!(sent[2].header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        sent[2].header("anthropic-beta"),
        Some("interleaved-thinking-2025-05-14")
    );
    assert_eq!(sent[2].header("user-agent"), None, "未带 UA 时不私自注入");

    assert_eq!(
        sent[3].url,
        "https://api.minimax.io/anthropic/v1/messages/count_tokens"
    );
    assert_eq!(sent[3].header("anthropic-version"), Some("2024-01-01"));
    assert_eq!(sent[3].header("user-agent"), Some(AGENT_UA));
    assert_eq!(fx.health(GLOBAL), vec![Health::Healthy]);
    assert_eq!(fx.health(CHINA), vec![Health::Healthy]);
}

#[tokio::test]
async fn cn_region_mode_routes_minimax_and_minimax_cn_to_selected_cn_host() {
    // 仅在 minimax-cn 池放 Key：验证 region="cn" 时 minimax 别名也走 minimax-cn 池，绝不误取残留的国际站池
    let fx = Fixture::with_settings(
        &[(CHINA, CP_KEY)],
        json!({"region": "cn", "cn_host": "api.minimax.cn"}),
    );
    fx.http.push(Reply::ok(b"{}".to_vec()));
    fx.http.push(Reply::ok(b"{}".to_vec()));

    chat(&fx, CHINA).await.expect("cn");
    chat(&fx, GLOBAL).await.expect("minimax alias in cn mode");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].url, "https://api.minimax.cn/v1/chat/completions");
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer sk-cp-test-plan-key")
    );
    assert_eq!(sent[1].url, "https://api.minimax.cn/v1/chat/completions");
    assert_eq!(
        sent[1].header("authorization"),
        Some("Bearer sk-cp-test-plan-key")
    );
    assert_eq!(fx.health(CHINA), vec![Health::Healthy]);

    // global 模式下禁用 minimax-cn，不发请求
    let fx_g = Fixture::with_settings(&[(CHINA, CP_KEY)], json!({"region": "global"}));
    let err = chat(&fx_g, CHINA).await.expect_err("cn disabled");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert!(fx_g.http.sent().is_empty());
}

#[tokio::test]
async fn passthrough_keeps_body_bytes_out_of_wasm_memory() {
    let fx = Fixture::new(&[(CHINA, CP_KEY)]);
    let big = vec![b'x'; 1024 * 1024];
    let mut memory_after_warmup = 0;
    for round in 0..3 {
        fx.http.push(Reply::ok(big.clone()));
        assert_eq!(chat(&fx, CHINA).await.expect("call").body, big);
        if round == 0 {
            memory_after_warmup = fx.plugin.idle_memory_bytes();
        }
    }
    assert_eq!(fx.plugin.idle_instances(), 1);
    assert_eq!(
        fx.plugin.idle_memory_bytes(),
        memory_after_warmup,
        "直通路径不得让线性内存随上游字节增长"
    );
}

#[tokio::test]
async fn rejected_paths_methods_and_malformed_keys_never_send_http() {
    let fx = Fixture::new(&[(GLOBAL, CP_KEY)]);
    for path in [
        "/v1/models",
        "/v1/chat/completions?foo=1",
        "/v1/messages#frag",
        "/v1beta/models/gemini:generateContent",
        "https://evil.example/v1/messages",
    ] {
        let err = fx
            .inference(GLOBAL, json!({}), path, &[], CHAT_BODY)
            .await
            .expect_err(path);
        assert_eq!(err.code, ErrorCode::InvalidInput, "{path}");
    }
    let err = fx
        .inference_with_method("GET", GLOBAL, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect_err("GET");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert!(fx.http.sent().is_empty());
    assert_eq!(fx.health(GLOBAL), vec![Health::Healthy]);

    // 含空白或换行符的非法 Key：发请求之前标记失效
    let fx_bad = Fixture::new(&[(CHINA, "sk-cp-bad key")]);
    let err = chat(&fx_bad, CHINA).await.expect_err("bad key");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert!(fx_bad.http.sent().is_empty());
    assert_eq!(fx_bad.health(CHINA), vec![Health::Invalid]);
}

#[tokio::test]
async fn upstream_statuses_drive_keypool_health_and_failover() {
    let cases = [
        (
            "429 带 Retry-After",
            Reply::raw(429, &[br#"{"error":{"type":"rate_limit_error"}}"#])
                .with_header("retry-after", "7"),
            Health::Healthy,
            None,
        ),
        (
            "429 缺省 5s",
            Reply::raw(429, &[br#"{"error":{"type":"rate_limit_error"}}"#]),
            Health::Healthy,
            None,
        ),
        (
            "402 余额/额度不足",
            Reply::raw(402, &[br#"{"base_resp":{"status_code":1008}}"#]),
            Health::Cooldown,
            Some(Duration::from_secs(15)),
        ),
        (
            "401 鉴权失败",
            Reply::raw(401, &[b""]),
            Health::Invalid,
            None,
        ),
        (
            "403 2049 无效 Key",
            Reply::raw(
                403,
                &[br#"{"base_resp":{"status_code":2049,"status_msg":"invalid api key"}}"#],
            ),
            Health::Invalid,
            None,
        ),
        (
            "403 authorized_error 无效 Key",
            Reply::raw(
                403,
                &[br#"{"error":{"type":"authorized_error","message":"invalid api key"}}"#],
            ),
            Health::Invalid,
            None,
        ),
        (
            "403 1026 内容安全审核",
            Reply::raw(
                403,
                &[br#"{"base_resp":{"status_code":1026,"status_msg":"input sensitive"}}"#],
            ),
            Health::Healthy,
            None,
        ),
        (
            "500 上游故障",
            Reply::raw(500, &[b"server error"]),
            Health::Healthy,
            None,
        ),
    ];

    for (name, reply, health, cooldown) in cases {
        let fx = Fixture::new(&[(CHINA, CP_KEY)]);
        fx.http.push(reply.clone());
        let resp = chat(&fx, CHINA)
            .await
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(resp.status, reply.status, "{name}");
        assert_eq!(resp.body, reply.body(), "{name}");
        assert_eq!(fx.health(CHINA), vec![health], "{name}");
        assert_eq!(fx.cooldown_left(CHINA), cooldown, "{name}");
    }

    // 确认余额/额度耗尽（402）时多 Key 顺延与冷却后探活
    let fx = Fixture::new(&[(CHINA, "sk-cp-1"), (CHINA, "sk-cp-2")]);
    fx.http
        .push(Reply::raw(402, &[b""]).with_header("retry-after", "30"));
    fx.http.push(Reply::ok(b"{}".to_vec()));
    assert_eq!(chat(&fx, CHINA).await.expect("1st").status, 402);
    assert_eq!(chat(&fx, CHINA).await.expect("2nd").status, 200);
    assert_eq!(fx.health(CHINA), vec![Health::Cooldown, Health::Healthy]);
    let sent = fx.http.sent();
    assert_eq!(sent[0].header("authorization"), Some("Bearer sk-cp-1"));
    assert_eq!(sent[1].header("authorization"), Some("Bearer sk-cp-2"));

    // 传输层超时回报 transient-error，绝不将健康 Key 拉黑进冷却
    let fx_t = Fixture::new(&[(CHINA, CP_KEY)]);
    fx_t.http
        .push_error(PluginError::new(ErrorCode::Timeout, "timeout"));
    assert_eq!(
        chat(&fx_t, CHINA).await.expect_err("timeout").code,
        ErrorCode::Timeout
    );
    assert_eq!(fx_t.health(CHINA), vec![Health::Healthy]);
    fx_t.http.push(Reply::ok(b"{}".to_vec()));
    assert_eq!(chat(&fx_t, CHINA).await.expect("retry").status, 200);
    assert_eq!(fx_t.health(CHINA), vec![Health::Healthy]);
}

#[tokio::test]
async fn models_fetches_enriches_filters_and_handles_errors() {
    let fx = Fixture::new(&[(CHINA, CP_KEY)]);
    fx.http.push(Reply::json(
        200,
        &json!({
            "object": "list",
            "data": [
                {"id": "MiniMax-M4", "object": "model", "owned_by": "minimax"},
                {"id": "MiniMax-M3.1-Flash", "object": "model", "owned_by": "minimax"},
                {"id": "MiniMax-M2.7", "object": "model", "owned_by": "minimax"},
                {"id": "speech-02-hd", "object": "model"}
            ]
        }),
    ));
    let models = fx.provider("models", args(CHINA)).await.expect("models");
    let arr = models.as_array().expect("array");
    assert_eq!(arr.len(), 7);
    assert_eq!(arr[0]["id"], "MiniMax-M4");
    assert_eq!(
        arr[0]["limit"],
        json!({"context": 1_048_536, "output": 262_144})
    );
    assert_eq!(
        arr[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(arr[0]["preferred_protocol"], "anthropic");
    assert_eq!(arr[2]["id"], "MiniMax-M2.7");
    assert_eq!(
        arr[2]["limit"],
        json!({"context": 204_800, "output": 131_072})
    );
    assert!(
        arr.iter()
            .any(|m| m["id"] == "image-01" && m["protocols"] == json!(["images"]))
    );
    assert!(
        arr.iter()
            .any(|m| m["id"] == "MiniMax-Hailuo-02" && m["protocols"] == json!(["videos"]))
    );

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "GET");
    assert_eq!(sent[0].url, "https://api.minimaxi.com/v1/models");
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer sk-cp-test-plan-key")
    );

    // 空白名单短路：不发请求
    let fx_empty =
        Fixture::with_settings(&[(CHINA, CP_KEY)], json!({"minimax-cn": {"models": []}}));
    assert_eq!(
        fx_empty
            .provider("models", args(CHINA))
            .await
            .expect("empty"),
        json!([])
    );
    assert!(fx_empty.http.sent().is_empty());

    // 401 标记失效
    let fx_unauth = Fixture::new(&[(GLOBAL, CP_KEY)]);
    fx_unauth.http.push(Reply::raw(401, &[b""]));
    let err = fx_unauth
        .provider("models", args(GLOBAL))
        .await
        .expect_err("401");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert_eq!(fx_unauth.health(GLOBAL), vec![Health::Invalid]);
}

#[tokio::test]
async fn quota_returns_unified_windows_and_protects_payg_keys() {
    let h: i64 = 3600 * 1000;
    let fx = Fixture::new(&[(CHINA, CP_KEY)]);
    fx.http.push(Reply::json(
        200,
        &json!({
            "model_remains": [
                {
                    "model_name": "general",
                    "start_time": 1796763600000_i64,
                    "end_time": 1796763600000_i64 + 5 * h,
                    "current_interval_total_count": 0,
                    "current_interval_usage_count": 0,
                    "current_interval_remaining_percent": 75,
                    "current_interval_status": 1,
                    "weekly_start_time": 1796572800000_i64,
                    "weekly_end_time": 1796572800000_i64 + 168 * h,
                    "current_weekly_total_count": 0,
                    "current_weekly_usage_count": 0,
                    "current_weekly_remaining_percent": 100,
                    "current_weekly_status": 3
                },
                {
                    "model_name": "video",
                    "start_time": 1796745600000_i64,
                    "end_time": 1796745600000_i64 + 24 * h,
                    "current_interval_total_count": 5,
                    "current_interval_usage_count": 1,
                    "current_interval_remaining_percent": 80,
                    "current_interval_status": 1,
                    "weekly_start_time": 1796572800000_i64,
                    "weekly_end_time": 1796572800000_i64 + 168 * h,
                    "current_weekly_total_count": 35,
                    "current_weekly_usage_count": 34,
                    "current_weekly_remaining_percent": 97.14,
                    "current_weekly_status": 1
                }
            ],
            "base_resp": {"status_code": 0, "status_msg": "success"}
        }),
    ));

    let q = fx.provider("quota", args(CHINA)).await.expect("quota");
    assert_eq!(q["plan"], "minimax-cn");
    assert_eq!(q["label"], "MiniMax (China)");
    assert_eq!(q["tier"], "coding_plan");
    assert_eq!(q["healthy"], true);
    let windows = q["windows"].as_array().expect("windows");
    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0]["name"], "5 hours");
    assert_eq!(windows[0]["usage_percent"], 25.0);
    assert_eq!(windows[1]["name"], "Video · 24 hours");
    assert_eq!(windows[1]["used"], 1.0);
    assert_eq!(windows[1]["limit"], 5.0);
    assert_eq!(windows[1]["unit"], "videos");
    assert_eq!(windows[2]["name"], "Video · 7 days");
    assert_eq!(windows[2]["used"], 1.0);
    assert_eq!(windows[2]["limit"], 35.0);

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "GET");
    assert_eq!(
        sent[0].url,
        "https://api.minimaxi.com/v1/token_plan/remains"
    );
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer sk-cp-test-plan-key")
    );
    assert_eq!(fx.health(CHINA), vec![Health::Healthy]);

    // 按量付费 Key 在 /v1/token_plan/remains 收到 2049：返回 unsupported 且绝不摘除健康的推理 Key！
    let fx_payg = Fixture::new(&[(CHINA, PAYG_KEY)]);
    fx_payg.http.push(Reply::json(
        200,
        &json!({"base_resp": {"status_code": 2049, "status_msg": "invalid api key"}}),
    ));
    let unsup = fx_payg
        .provider("quota", args(CHINA))
        .await
        .expect("payg unsupported");
    assert_eq!(unsup["status"], "unsupported");
    assert_eq!(
        fx_payg.health(CHINA),
        vec![Health::Healthy],
        "按量付费 Key 不得因套餐额度端点 2049 被误摘"
    );

    // 编程套餐 Key（sk-cp-）在错误站点收到 2049：真实鉴权/站点错误，标记失效
    let fx_wrong_region = Fixture::new(&[(GLOBAL, CP_KEY)]);
    fx_wrong_region.http.push(Reply::json(
        200,
        &json!({"base_resp": {"status_code": 2049, "status_msg": "invalid api key"}}),
    ));
    let err = fx_wrong_region
        .provider("quota", args(GLOBAL))
        .await
        .expect_err("wrong region");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert_eq!(fx_wrong_region.health(GLOBAL), vec![Health::Invalid]);

    // 未配置 Key：返回规范 status: "unconfigured"，不发网络请求
    let fx_unconfigured = Fixture::new(&[]);
    let unconf = fx_unconfigured
        .provider("quota", args(CHINA))
        .await
        .expect("unconfigured");
    assert_eq!(unconf["status"], "unconfigured");
    assert_eq!(unconf["quota_pool"], CHINA);
    assert!(
        unconf["message"]
            .as_str()
            .is_some_and(|m| m.contains(CHINA)),
        "{unconf}"
    );
    assert!(fx_unconfigured.http.sent().is_empty());
}

#[tokio::test]
async fn canonical_media_routes_translate_minimax_image_and_hailuo_video() {
    let fx = Fixture::new(&[(CHINA, CP_KEY)]);
    fx.http.push(Reply::json(
        200,
        &json!({
            "data": {"image_base64": ["iVBORw0KGgo="]},
            "base_resp": {"status_code": 0, "status_msg": "success"}
        }),
    ));
    let img = fx
        .inference(
            CHINA,
            json!({}),
            "/v1/images/generations",
            &[],
            br#"{"model":"image-01","prompt":"neon cat"}"#,
        )
        .await
        .expect("image");
    assert_eq!(img.status, 200);
    let img_v: Value = serde_json::from_slice(&img.body).expect("json");
    assert_eq!(img_v["data"][0]["b64_json"], "iVBORw0KGgo=");
    assert_eq!(img_v["data"][0]["mime_type"], "image/png");

    fx.http.push(Reply::json(
        200,
        &json!({"task_id": "hl-1", "base_resp": {"status_code": 0}}),
    ));
    let vc = fx
        .inference(
            CHINA,
            json!({}),
            "/v1/videos",
            &[],
            br#"{"model":"MiniMax-Hailuo-02","prompt":"waves"}"#,
        )
        .await
        .expect("video create");
    let vc_v: Value = serde_json::from_slice(&vc.body).expect("json");
    assert_eq!(vc_v["id"], "hl-1");
    assert_eq!(vc_v["status"], "queued");

    fx.http.push(Reply::json(
        200,
        &json!({"task_id": "hl-1", "status": "Success", "file_id": "f-77"}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({"file": {"download_url": "https://public-cdn-video-data-algeng.oss-cn-wulanchabu.aliyuncs.com/v.mp4"}}),
    ));
    let vp = fx
        .inference_with_method("GET", CHINA, json!({}), "/v1/videos/hl-1", &[], b"")
        .await
        .expect("video poll");
    let vp_v: Value = serde_json::from_slice(&vp.body).expect("json");
    assert_eq!(vp_v["status"], "completed");
    assert_eq!(
        vp_v["video_url"],
        "https://public-cdn-video-data-algeng.oss-cn-wulanchabu.aliyuncs.com/v.mp4"
    );

    fx.http.push(Reply::json(
        200,
        &json!({"task_id": "hl-1", "status": "Success", "file_id": "f-77"}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({"file": {"download_url": "https://public-cdn-video-data-algeng.oss-cn-wulanchabu.aliyuncs.com/v.mp4"}}),
    ));
    fx.http.push(Reply::ok(b"HAILUOMP4".to_vec()));
    let content = fx
        .inference_with_method("GET", CHINA, json!({}), "/v1/videos/hl-1/content", &[], b"")
        .await
        .expect("video content");
    assert_eq!(content.status, 200);
    assert_eq!(content.body, b"HAILUOMP4");
}
