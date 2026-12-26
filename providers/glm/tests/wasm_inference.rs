//! `provider-glm` 的真实 `wasmi` 端到端测试（区域/推理/模型目录/额度）。
//!
//! 把本 crate 编译成真实的 `wasm32-unknown-unknown` 产物，经 Stage 0 / Stage 4 校验装入 `WasmRuntime`，
//! 驱动完整导入表（`http-send`、`body-*`、`keypool-*`、`settings`、`storage-*`），验证所有协议、
//! 区域选择、原生 `User-Agent` 透传、Responses 200 信封解包、模型目录合并与统一 Schema `quota`。

use std::time::Duration;

use serde_json::{Value, json};
use zenpie_core::Health;
use zenpie_decl::{DeclNode, MAX_NODES, PageLayout, validate_layout, validate_tree};
use zenpie_host::bus::{ErrorCode, PluginError};
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

const BM_CODING: &str = "glm-bigmodel-coding";
const BM_PAYG: &str = "glm-bigmodel";
const ZAI_CODING: &str = "glm-zai-coding";
const ZAI_PAYG: &str = "glm-zai";

const BM_KEY: &str = "bm_id.bm_secret_123456";
const ZAI_KEY: &str = "zai_id.zai_secret_654321";

#[tokio::test]
async fn list_providers_and_ui_decl_reflect_region_settings() {
    // 默认 both：暴露全部 4 个 provider，均声明 quota_supported = true
    let both = Fixture::new(&[]);
    let list = both
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    let items = list.as_array().expect("array");
    assert_eq!(items.len(), 4);
    assert_eq!(
        items
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [BM_CODING, BM_PAYG, ZAI_CODING, ZAI_PAYG]
    );
    for item in items {
        assert_eq!(item["quota_supported"], true);
    }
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

    // 声明式页面通过 zenpie-decl 校验，invoke-action 返回 unsupported
    for func in ["describe", "render-view"] {
        let page = both.call("ui-decl", func, json!({})).await.expect(func);
        let layout: PageLayout = serde_json::from_value(page["layout"].clone()).expect("layout");
        validate_layout(&layout).expect("layout valid");
        let nodes: Vec<DeclNode> = serde_json::from_value(page["nodes"].clone()).expect("nodes");
        assert!(nodes.iter().map(DeclNode::node_count).sum::<usize>() <= MAX_NODES);
        for node in &nodes {
            validate_tree(node).expect("tree valid");
        }
    }
    let act_err = both
        .call("ui-decl", "invoke-action", json!({"action": "noop"}))
        .await
        .expect_err("invoke-action unsupported");
    assert_eq!(act_err.code, ErrorCode::Unsupported);

    // region = cn：仅列出国内两个 provider，逻辑别名 `glm` 走国内端点并自动落到国内 KeyPool
    let cn = Fixture::with_settings(
        &[(BM_CODING, BM_KEY), (BM_PAYG, BM_KEY)],
        json!({"region": "cn", "default_plan": "payg"}),
    );
    let cn_list = cn
        .provider("list-providers", json!({}))
        .await
        .expect("cn list");
    assert_eq!(
        cn_list
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [BM_CODING, BM_PAYG]
    );
    cn.http.push(Reply::json(200, &json!({"id": "c1"})));
    let resp = cn
        .inference(
            "glm",
            json!({}),
            "/v1/chat/completions",
            &[("content-type", "application/json")],
            br#"{"model":"glm-4.7"}"#,
        )
        .await
        .expect("cn alias");
    assert_eq!(resp.status, 200);
    assert_eq!(
        cn.http.sent()[0].url,
        "https://open.bigmodel.cn/api/paas/v4/chat/completions"
    );
    // region = cn 时拒绝显式调用国际站点（零出站请求）
    let blocked = cn
        .inference(
            ZAI_CODING,
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{"model":"glm-5.3"}"#,
        )
        .await
        .expect_err("cn blocks global provider");
    assert_eq!(blocked.code, ErrorCode::InvalidInput);
    assert_eq!(cn.http.sent().len(), 1);

    // region = global：仅列出国际两个 provider，逻辑别名 `glm` 走国际 Coding Plan
    let global = Fixture::with_settings(&[(ZAI_CODING, ZAI_KEY)], json!({"region": "global"}));
    let global_list = global
        .provider("list-providers", json!({}))
        .await
        .expect("global list");
    assert_eq!(
        global_list
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [ZAI_CODING, ZAI_PAYG]
    );
    global.http.push(Reply::json(200, &json!({"id": "c2"})));
    let resp = global
        .inference(
            "glm",
            json!({}),
            "/v1/chat/completions",
            &[("content-type", "application/json")],
            br#"{"model":"glm-5.3"}"#,
        )
        .await
        .expect("global alias");
    assert_eq!(resp.status, 200);
    assert_eq!(
        global.http.sent()[0].url,
        "https://api.z.ai/api/coding/paas/v4/chat/completions"
    );
}

#[tokio::test]
async fn inference_routes_all_lanes_and_preserves_native_agent_headers() {
    let f = Fixture::new(&[
        (BM_CODING, BM_KEY),
        (BM_PAYG, BM_KEY),
        (ZAI_CODING, ZAI_KEY),
        (ZAI_PAYG, ZAI_KEY),
    ]);

    // 1. BigModel Coding /v1/messages：保留原生 UA 与自定义头、剥离网关凭据头、补齐默认 anthropic-version
    f.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let resp = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/messages",
            &[
                ("authorization", "Bearer zpk_client_secret"),
                ("x-api-key", "zpk_client_secret"),
                ("cookie", "sid=secret"),
                ("host", "127.0.0.1:8787"),
                ("user-agent", "claude-cli/1.0.50 (external, cli)"),
                ("anthropic-beta", "prompt-caching-2024-07-31"),
                ("x-stainless-lang", "js"),
                ("content-type", "application/json"),
            ],
            br#"{"model":"glm-5.3","max_tokens":64}"#,
        )
        .await
        .expect("bm messages");
    assert_eq!(resp.status, 200);
    let sent = &f.http.sent()[0];
    assert_eq!(
        sent.url,
        "https://open.bigmodel.cn/api/anthropic/v1/messages"
    );
    assert_eq!(sent.header("x-api-key"), Some(BM_KEY));
    assert_eq!(
        sent.header("authorization"),
        Some("Bearer bm_id.bm_secret_123456")
    );
    assert_eq!(sent.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        sent.header("user-agent"),
        Some("claude-cli/1.0.50 (external, cli)")
    );
    assert_eq!(
        sent.header("anthropic-beta"),
        Some("prompt-caching-2024-07-31")
    );
    assert_eq!(sent.header("x-stainless-lang"), Some("js"));
    assert!(sent.header("cookie").is_none());
    assert!(sent.header("host").is_none());

    // 2. Z.ai Coding /v1/chat/completions：客户端未带 User-Agent 时绝不私自注入
    f.http.push(Reply::json(200, &json!({"id": "chat_1"})));
    f.inference(
        ZAI_CODING,
        json!({"pool": ZAI_CODING}),
        "/v1/chat/completions",
        &[("content-type", "application/json")],
        br#"{"model":"glm-5.4"}"#,
    )
    .await
    .expect("zai chat");
    let sent = &f.http.sent()[1];
    assert_eq!(
        sent.url,
        "https://api.z.ai/api/coding/paas/v4/chat/completions"
    );
    assert_eq!(
        sent.header("authorization"),
        Some("Bearer zai_id.zai_secret_654321")
    );
    assert!(sent.header("x-api-key").is_none());
    assert!(sent.header("user-agent").is_none());

    // 3. Z.ai PAYG /v1/chat/completions vs 不支持 /v1/responses
    f.http.push(Reply::json(200, &json!({"id": "payg_1"})));
    f.inference(
        ZAI_PAYG,
        json!({"pool": ZAI_PAYG}),
        "/v1/chat/completions",
        &[("content-type", "application/json")],
        br#"{"model":"glm-4.7"}"#,
    )
    .await
    .expect("zai payg");
    assert_eq!(
        f.http.sent()[2].url,
        "https://api.z.ai/api/paas/v4/chat/completions"
    );

    let err = f
        .inference(
            ZAI_PAYG,
            json!({"pool": ZAI_PAYG}),
            "/v1/responses",
            &[("content-type", "application/json")],
            br#"{"model":"glm-5.3"}"#,
        )
        .await
        .expect_err("payg responses rejected");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert_eq!(f.http.sent().len(), 3, "被拒绝的请求不应出站");

    // 4. 非 POST 方法与未知路径均在出站前拒绝
    let bad_method = f
        .inference_with_method(
            "GET",
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            b"",
        )
        .await
        .expect_err("GET rejected");
    assert_eq!(bad_method.code, ErrorCode::InvalidInput);
    let bad_path = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/audio/transcriptions",
            &[],
            b"{}",
        )
        .await
        .expect_err("unknown path rejected");
    assert_eq!(bad_path.code, ErrorCode::InvalidInput);
    assert_eq!(f.http.sent().len(), 3);

    // 5. 同协议透传端点（/v1/embeddings、/v1/rerank、/v1/systemone）原样转发载荷与 Bearer 凭据
    for (path, expected_url, body) in [
        (
            "/v1/embeddings",
            "https://open.bigmodel.cn/api/coding/paas/v4/embeddings",
            br#"{"model":"embedding-3","input":["a"],"dimensions":512}"#.as_slice(),
        ),
        (
            "/v1/rerank",
            "https://open.bigmodel.cn/api/coding/paas/v4/rerank",
            br#"{"model":"rerank","query":"q","documents":["d1","d2"],"top_n":1}"#.as_slice(),
        ),
        (
            "/v1/systemone",
            "https://open.bigmodel.cn/api/coding/paas/v4/systemone",
            br#"{"model":"jev-1","state":{},"questions":{}}"#.as_slice(),
        ),
    ] {
        f.http.push(Reply::json(200, &json!({"ok": true})));
        let resp = f
            .inference(
                BM_CODING,
                json!({"pool": BM_CODING}),
                path,
                &[
                    ("content-type", "application/json"),
                    ("x-api-key", "zpk_gateway_key"),
                ],
                body,
            )
            .await
            .expect(path);
        assert_eq!(resp.status, 200);
        let last = f.http.sent().last().expect("sent").clone();
        assert_eq!(last.url, expected_url);
        assert_eq!(
            last.header("authorization"),
            Some("Bearer bm_id.bm_secret_123456")
        );
        assert_eq!(last.header("x-api-key"), None);
        assert_eq!(last.body, body);
    }
}

#[tokio::test]
async fn body_handle_passthrough_keeps_wasm_memory_flat() {
    let f = Fixture::new(&[(BM_CODING, BM_KEY)]);
    // 9 MiB 超过宿主实例池化内存上限（8 MiB）：若负载进入 Wasm 线性内存，实例会被丢弃而无法复用
    let payload = vec![b'z'; 9 * 1024 * 1024];

    for _ in 0..3 {
        f.http.push(Reply::ok(payload.clone()));
        let resp = f
            .inference(
                BM_CODING,
                json!({"pool": BM_CODING}),
                "/v1/chat/completions",
                &[("content-type", "application/json")],
                &payload,
            )
            .await
            .expect("9MiB passthrough");
        assert_eq!(resp.body.len(), payload.len());
    }
    assert_eq!(f.plugin.idle_instances(), 1, "三次调用复用同一个实例");
    assert_eq!(
        f.plugin.instantiations(),
        1,
        "连续 9 MiB 透传不得导致 Wasm 线性内存超过池化上限"
    );
}

#[tokio::test]
async fn responses_200_envelope_unwraps_refusal_and_preserves_sse_and_large_json() {
    let f = Fixture::new(&[(BM_CODING, BM_KEY), (BM_CODING, "bm2.secret2")]);

    // 1. /v1/responses 返回 HTTP 200 + code:1000 拒绝信封 → 还原为 401 并标 Invalid
    f.http.push(Reply::json(
        200,
        &json!({"code": 1000, "msg": "身份验证失败。", "success": false}),
    ));
    let r1 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/responses",
            &[("content-type", "application/json")],
            br#"{"model":"glm-5.3","input":"hi"}"#,
        )
        .await
        .expect("unwrapped 401");
    assert_eq!(r1.status, 401);
    let body1: Value = serde_json::from_slice(&r1.body).expect("json");
    assert_eq!(body1["error"]["code"], "1000");
    assert_eq!(f.health(BM_CODING), [Health::Invalid, Health::Healthy]);

    // 2. 自动切换到第二把 Key：HTTP 200 + code:1113 → 还原为 429 并标 Cooldown
    f.http.push(Reply::json(
        200,
        &json!({"code": 1113, "msg": "余额不足或无可用资源包", "success": false}),
    ));
    let r2 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/responses",
            &[("content-type", "application/json")],
            br#"{"model":"glm-5.3","input":"hi"}"#,
        )
        .await
        .expect("unwrapped 429");
    assert_eq!(r2.status, 429);
    assert_eq!(f.health(BM_CODING), [Health::Invalid, Health::Cooldown]);

    // 3. SSE 流与 > 64 KiB 正常 JSON 回复均完整保留不截断
    let f2 = Fixture::new(&[(ZAI_CODING, ZAI_KEY)]);
    f2.http.push(Reply::sse(&[
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
        "data: [DONE]\n\n",
    ]));
    let sse = f2
        .inference(
            ZAI_CODING,
            json!({"pool": ZAI_CODING}),
            "/v1/responses",
            &[("content-type", "application/json")],
            br#"{"model":"glm-5.3","stream":true}"#,
        )
        .await
        .expect("sse");
    assert_eq!(sse.status, 200);
    assert_eq!(sse.header("content-type"), Some("text/event-stream"));
    assert!(String::from_utf8_lossy(&sse.body).contains("[DONE]"));

    let big_text = "A".repeat(80 * 1024);
    let big_json = serde_json::to_vec(&json!({"id": "resp_big", "output_text": big_text})).unwrap();
    f2.http
        .push(Reply::raw(200, &[&big_json]).with_header("content-type", "application/json"));
    let big = f2
        .inference(
            ZAI_CODING,
            json!({"pool": ZAI_CODING}),
            "/v1/responses",
            &[("content-type", "application/json")],
            br#"{"model":"glm-5.3","input":"big"}"#,
        )
        .await
        .expect("big json");
    assert_eq!(big.status, 200);
    assert_eq!(big.body, big_json, "超过 64 KiB 的正常响应不得被截断");
}

#[tokio::test]
async fn keypool_health_failover_and_cooldown_durations() {
    let f = Fixture::new(&[(BM_CODING, "k1.s1"), (BM_CODING, "k2.s2")]);

    // 瞬态 429 (1302) 只报 rate-limited，不将 Key 拉黑进冷却
    f.http.push(
        Reply::json(429, &json!({"error": {"code": "1302"}})).with_header("Retry-After", "12"),
    );
    let r_transient = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            b"{}",
        )
        .await
        .expect("transient 429");
    assert_eq!(r_transient.status, 429);
    assert_eq!(f.health(BM_CODING), [Health::Healthy, Health::Healthy]);
    assert_eq!(f.cooldown_left(BM_CODING), None);

    // 402 明确余额/额度耗尽 → 报 quota-exhausted，Key 1 冷却 12 秒，自动切 Key 2
    f.http.push(
        Reply::json(402, &json!({"error": {"code": "1113"}})).with_header("Retry-After", "12"),
    );
    let r1 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            b"{}",
        )
        .await
        .expect("402");
    assert_eq!(r1.status, 402);
    assert_eq!(f.health(BM_CODING), [Health::Cooldown, Health::Healthy]);
    assert_eq!(f.cooldown_left(BM_CODING), Some(Duration::from_secs(12)));

    // Key 2 遇到 400 客户端参数错：保持健康
    f.http
        .push(Reply::json(400, &json!({"error": {"code": "1214"}})));
    let r2 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            b"{}",
        )
        .await
        .expect("400");
    assert_eq!(r2.status, 400);
    assert_eq!(
        f.http.sent()[2].header("authorization"),
        Some("Bearer k2.s2")
    );
    assert_eq!(f.health(BM_CODING), [Health::Cooldown, Health::Healthy]);

    // Key 2 遇到传输超时：回报 transient-error，不将健康 Key 拉黑进冷却
    f.http
        .push_error(PluginError::new(ErrorCode::Timeout, "upstream timed out"));
    let err = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            b"{}",
        )
        .await
        .expect_err("timeout");
    assert_eq!(err.code, ErrorCode::Timeout);
    assert_eq!(f.health(BM_CODING), [Health::Cooldown, Health::Healthy]);

    // 时钟推进 13 秒后 Key 1 恢复，遇到 401 永久标 Invalid
    f.clock.advance(Duration::from_secs(13));
    f.http
        .push(Reply::json(401, &json!({"error": {"code": "1001"}})));
    let r3 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            b"{}",
        )
        .await
        .expect("401");
    assert_eq!(r3.status, 401);
    assert_eq!(f.health(BM_CODING)[0], Health::Invalid);
}

#[tokio::test]
async fn models_merges_upstream_falls_back_on_404_and_reports_auth_errors() {
    let f = Fixture::new(&[(BM_CODING, BM_KEY), (ZAI_PAYG, ZAI_KEY)]);

    // 上游返回模型列表：补齐内置 GLM 能力并保留未知新模型
    f.http.push(Reply::json(
        200,
        &json!({
            "data": [
                {"id": "glm-5.3"},
                {"id": "glm-next-experimental"}
            ]
        }),
    ));
    let list = f
        .provider(
            "models",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect("models merge");
    let items = list.as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], "glm-5.3");
    assert_eq!(items[0]["limit"]["context"], 1_000_000);
    assert_eq!(items[0]["limit"]["output"], 131_072);
    assert_eq!(
        items[0]["supported_apis"],
        json!(["chat.completions", "responses", "messages"])
    );
    assert_eq!(
        items[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(items[1]["id"], "glm-next-experimental");
    assert_eq!(
        items[1]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(
        f.http.sent()[0].url,
        "https://open.bigmodel.cn/api/coding/paas/v4/models"
    );

    // 404 时回退到内置精选 GLM 清单且 Key 保持健康
    f.http
        .push(Reply::json(404, &json!({"error": "not found"})));
    let fallback = f
        .provider(
            "models",
            json!({"provider-id": ZAI_PAYG, "cred": {"pool": ZAI_PAYG}}),
        )
        .await
        .expect("models 404 fallback");
    let fallback_items = fallback.as_array().unwrap();
    assert!(fallback_items.len() >= 5);
    for m in fallback_items {
        assert_eq!(m["supported_apis"], json!(["chat.completions", "messages"]));
        assert_eq!(m["protocols"], json!(["openai", "anthropic"]));
    }
    assert_eq!(f.health(ZAI_PAYG), [Health::Healthy]);

    // HTTP 200 智谱 code:1000 拒绝信封 → Unauthorized + Key Invalid
    f.http.push(Reply::json(
        200,
        &json!({"code": 1000, "msg": "身份验证失败。", "success": false}),
    ));
    let err = f
        .provider(
            "models",
            json!({"provider-id": ZAI_PAYG, "cred": {"pool": ZAI_PAYG}}),
        )
        .await
        .expect_err("models refused");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert_eq!(f.health(ZAI_PAYG), [Health::Invalid]);
}

#[tokio::test]
async fn quota_covers_coding_windows_payg_balances_unconfigured_and_refused() {
    let f = Fixture::new(&[
        (ZAI_CODING, ZAI_KEY),
        (BM_PAYG, BM_KEY),
        (ZAI_PAYG, ZAI_KEY),
    ]);

    // 1. Coding Plan 额度窗口 + 订阅到期时间（北京时间转 UTC），走裸 Authorization（不加 Bearer）
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "level": "pro",
                "limits": [
                    {"type": "CREDIT_LIMIT", "unit": 3, "number": 5, "usage": 2000, "remaining": 1500, "percentage": 25, "nextResetTime": 1_760_000_000_000i64},
                    {"type": "TIME_LIMIT", "unit": 5, "number": 1, "usage": 1000, "currentValue": 50, "percentage": 5}
                ]
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": [{"status": "VALID", "productName": "GLM Coding Pro", "autoRenew": 1, "nextRenewTime": "2026-10-18 12:00:00"}]
        }),
    ));
    let q = f
        .provider(
            "quota",
            json!({"provider-id": ZAI_CODING, "cred": {"pool": ZAI_CODING}}),
        )
        .await
        .expect("coding quota");
    assert_eq!(q["plan"], ZAI_CODING);
    assert_eq!(q["tier"], "GLM Coding Pro");
    assert_eq!(q["unit"], "Credits");
    assert_eq!(q["healthy"], true);
    assert_eq!(q["warning"], Value::Null);
    assert_eq!(q["expires_at"], "2026-10-18T04:00:00Z");
    assert_eq!(q["windows"][0]["name"], "5 小时");
    assert_eq!(q["windows"][0]["used"], 500.0);
    assert_eq!(q["windows"][0]["limit"], 2000.0);
    assert_eq!(q["windows"][0]["usage_percent"], 25.0);
    assert_eq!(q["windows"][1]["name"], "MCP · 本月");
    // 确认监控与订阅接口使用裸 Key（无 Bearer 前缀）
    assert_eq!(
        f.http.sent()[0].url,
        "https://api.z.ai/api/monitor/usage/quota/limit"
    );
    assert_eq!(f.http.sent()[0].header("authorization"), Some(ZAI_KEY));
    assert_eq!(
        f.http.sent()[1].url,
        "https://api.z.ai/api/biz/subscription/list"
    );
    assert_eq!(f.http.sent()[1].header("authorization"), Some(ZAI_KEY));

    // 2. 国内 PAYG 余额（CNY ¥12.50，Authorization: Bearer <key>）
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {"balance": 15.5, "availableBalance": 12.5, "frozenBalance": 3.0, "totalSpendAmount": 4.5},
            "success": true
        }),
    ));
    let cn_bal = f
        .provider(
            "quota",
            json!({"provider-id": BM_PAYG, "cred": {"pool": BM_PAYG}}),
        )
        .await
        .expect("cn balance");
    assert_eq!(cn_bal["plan"], BM_PAYG);
    assert_eq!(cn_bal["currency"], "CNY");
    assert_eq!(cn_bal["balance"], 12.5);
    assert_eq!(cn_bal["display"], "¥12.50");
    assert_eq!(cn_bal["healthy"], true);
    assert_eq!(cn_bal["windows"], json!([]));
    assert_eq!(
        f.http.sent()[2].url,
        "https://open.bigmodel.cn/api/biz/account/query-customer-account-report"
    );
    assert_eq!(
        f.http.sent()[2].header("authorization"),
        Some("Bearer bm_id.bm_secret_123456")
    );

    // 3. 国际 PAYG 余额（USD $12.50）
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"availableBalance": 12.5}, "success": true}),
    ));
    let zai_bal = f
        .provider(
            "quota",
            json!({"provider-id": ZAI_PAYG, "cred": {"pool": ZAI_PAYG}}),
        )
        .await
        .expect("zai balance");
    assert_eq!(zai_bal["currency"], "USD");
    assert_eq!(zai_bal["display"], "$12.50");

    // 4. 未配置 KeyPool → 规范 status: "unconfigured" 并附带明确提示
    let unconf = f
        .provider(
            "quota",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect("unconfigured");
    assert_eq!(unconf["status"], "unconfigured");
    assert_eq!(unconf["quota_pool"], BM_CODING);
    assert!(
        unconf["message"]
            .as_str()
            .is_some_and(|m| m.contains("尚未配置"))
    );

    // 5. 上游返回 HTTP 200 code:1000 拒绝信封 → Unauthorized 并标 Key Invalid
    f.http.push(Reply::json(
        200,
        &json!({"code": 1000, "msg": "身份验证失败。", "success": false}),
    ));
    let refused = f
        .provider(
            "quota",
            json!({"provider-id": BM_PAYG, "cred": {"pool": BM_PAYG}}),
        )
        .await
        .expect_err("quota refused");
    assert_eq!(refused.code, ErrorCode::Unauthorized);
    assert_eq!(f.health(BM_PAYG), [Health::Invalid]);
}
