//! `provider-glm` 的真实 `wasmi` 端到端测试。
//!
//! 把本 crate 编译成真实的 `wasm32-unknown-unknown` 产物，经 Stage 0 / Stage 4 校验装入 `WasmRuntime`，
//! 驱动完整导入表（`http-send`、`body-*`、`keypool-*`、`settings`、`storage-*`），验证所有协议、
//! 区域选择、原生 `User-Agent` 透传、ZCode OAuth / 403 PAT 自动刷新重试与统一 Schema `quota`。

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
    let payload = vec![b'z'; 1024 * 1024];

    let mut mem_after = Vec::new();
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
            .expect("1MiB passthrough");
        assert_eq!(resp.body.len(), payload.len());
        mem_after.push(f.plugin.idle_memory_bytes());
    }
    assert_eq!(
        mem_after[1], mem_after[2],
        "连续 1 MiB 透传后 Wasm 线性内存不应持续增长：{mem_after:?}"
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

    // 429 + Retry-After: 12 → Key 1 冷却 12 秒，自动切 Key 2
    f.http.push(
        Reply::json(429, &json!({"error": {"code": "1302"}})).with_header("Retry-After", "12"),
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
        .expect("429");
    assert_eq!(r1.status, 429);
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
        f.http.sent()[1].header("authorization"),
        Some("Bearer k2.s2")
    );
    assert_eq!(f.health(BM_CODING), [Health::Cooldown, Health::Healthy]);

    // Key 2 遇到传输超时：进入冷却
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
    assert_eq!(f.health(BM_CODING), [Health::Cooldown, Health::Cooldown]);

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
async fn oauth_zai_personal_flow_end_to_end_into_inference() {
    let f = Fixture::new(&[]);

    // 1. authorize → POST https://zcode.z.ai/api/v1/oauth/cli/init
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "flow_id": "flow_zai_1",
                "authorize_url": "https://chat.z.ai/api/oauth/authorize?client_id=zc&redirect_uri=https%3A%2F%2Fold.example",
                "poll_interval_sec": 2,
                "expires_at": 1_800_000_000u64
            }
        }),
    ));
    let start = f
        .provider(
            "authorize",
            json!({"provider-id": ZAI_CODING, "method": "zai"}),
        )
        .await
        .expect("authorize");
    assert_eq!(start["auth_id"], "flow_zai_1");
    assert_eq!(start["login"], "zai");
    let uri = start["verification_uri"].as_str().unwrap();
    assert!(uri.starts_with("https://chat.z.ai/api/oauth/authorize?"));
    assert!(uri.contains("redirect_uri=https%3A%2F%2Fzcode.z.ai%2Fapp%2Foauth%2Flogin"));
    assert!(!uri.contains("old.example"));
    assert!(f.storage.read_json("oauth-flow-flow_zai_1").is_some());

    let init_req = &f.http.sent()[0];
    assert_eq!(init_req.url, "https://zcode.z.ai/api/v1/oauth/cli/init");
    assert!(
        init_req
            .header("authorization")
            .unwrap()
            .starts_with("Bearer ")
    );
    assert_eq!(init_req.header("x-device-mid").unwrap().len(), 36);

    // 2. 首次 finish 轮询仍 pending → ErrorCode::Refused("authorization_pending")，流程保留
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"status": "pending"}}),
    ));
    let pending = f
        .provider(
            "finish",
            json!({"provider-id": ZAI_CODING, "auth-id": "flow_zai_1"}),
        )
        .await
        .expect_err("pending");
    assert_eq!(pending.code, ErrorCode::Refused);
    assert_eq!(pending.message, "authorization_pending");
    assert!(f.storage.read_json("oauth-flow-flow_zai_1").is_some());

    // 3. 再次 finish 轮询 ready → /api/auth/z/login → getCustomerInfo → api_keys 列表/创建/copy → subscription/list
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "status": "ready",
                "zai": {"access_token": "zai_oauth_tok"},
                "user": {"email": "dev@z.ai"}
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"access_token": "zai_biz_tok"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "organizations": [{
                    "organizationId": "org_z",
                    "organizationName": "Default Org",
                    "projects": [{"projectId": "proj_z", "projectName": "Default", "projectType": 1}]
                }]
            }
        }),
    ));
    f.http
        .push(Reply::json(200, &json!({"code": 200, "data": []})));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"apiKey": "kid_z"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"secretKey": "sec_z"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": [{"status": "VALID", "productName": "GLM Coding Pro"}]}),
    ));

    let cred = f
        .provider(
            "finish",
            json!({"provider-id": ZAI_CODING, "auth-id": "flow_zai_1"}),
        )
        .await
        .expect("finish ready");
    assert_eq!(cred["auth_type"], "oauth");
    assert_eq!(cred["site"], "zai");
    assert_eq!(cred["api_key"], "kid_z.sec_z");
    assert_eq!(cred["account"], "dev@z.ai");
    assert_eq!(cred["plan"], "GLM Coding Pro");
    assert!(
        f.storage.read_json("oauth-flow-flow_zai_1").is_none(),
        "完成后必须清理临时流程"
    );

    // 4. 模拟宿主把 finish 返回的凭据写入 KeyPool，直接走推理 call
    let cred_str = cred.to_string();
    f.set_pool(ZAI_CODING, &[&cred_str]);
    f.http
        .push(Reply::json(200, &json!({"id": "chat_oauth_ok"})));
    let resp = f
        .inference(
            ZAI_CODING,
            json!({"pool": ZAI_CODING}),
            "/v1/chat/completions",
            &[("user-agent", "codex-cli/0.50")],
            br#"{"model":"glm-5.3"}"#,
        )
        .await
        .expect("oauth call");
    assert_eq!(resp.status, 200);
    let last = f.http.sent().pop().unwrap();
    assert_eq!(
        last.url,
        "https://api.z.ai/api/coding/paas/v4/chat/completions"
    );
    assert_eq!(last.header("authorization"), Some("Bearer kid_z.sec_z"));
    assert_eq!(last.header("user-agent"), Some("codex-cli/0.50"));
}

#[tokio::test]
async fn oauth_bigmodel_403_copy_refused_pat_cache_auto_refresh_and_explicit_refresh() {
    let f = Fixture::new(&[]);

    // 1. authorize(bigmodel)
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "flow_id": "flow_bm_pat",
                "authorize_url": "https://bigmodel.cn/login?client_id=bm&redirect=https%3A%2F%2Fold.example"
            }
        }),
    ));
    let start = f
        .provider(
            "authorize",
            json!({"provider-id": BM_CODING, "method": "bigmodel"}),
        )
        .await
        .expect("authorize bm");
    assert!(
        start["verification_uri"]
            .as_str()
            .unwrap()
            .contains("redirect=https%3A%2F%2Fzcode.z.ai")
    );

    // 2. finish: ready → getCustomerInfo → api_keys 命中已有 zcode-api-key → copy 返回 403 → 降级 PAT
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "status": "ready",
                "bigmodel": {"accessToken": "bm_biz_jwt"},
                "user": {"phone": "138****0000"}
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "organizations": [{
                    "organizationId": "org_bm",
                    "organizationName": "默认机构",
                    "projects": [{"projectId": "proj_bm", "projectName": "默认项目", "projectType": 1}]
                }]
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": [{"name": "zcode-api-key", "apiKey": "bm_key_id", "usageScene": 1}]
        }),
    ));
    // copy 返回 HTTP 403「请求地址不允许访问」
    f.http.push(Reply::json(
        403,
        &json!({"code": 403, "msg": "请求地址不允许访问"}),
    ));
    // 降级 POST .../access_tokens 签发短期 PAT
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"accessToken": "pat_finish_probe"}}),
    ));
    // 查询订阅套餐
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": [{"status": "VALID", "productName": "GLM Coding Max"}]}),
    ));

    let cred = f
        .provider(
            "finish",
            json!({"provider-id": BM_CODING, "auth-id": "flow_bm_pat"}),
        )
        .await
        .expect("finish pat");
    assert_eq!(cred["auth_type"], "oauth_pat");
    assert_eq!(cred["site"], "bigmodel");
    assert_eq!(cred["api_key_id"], "bm_key_id");
    assert_eq!(cred["plan"], "GLM Coding Max");
    assert!(
        !cred.to_string().contains("pat_finish_probe"),
        "返回的持久凭据不得夹带短期 PAT 明文"
    );

    // 3. 写入 KeyPool 后首次 call：签发并缓存 pat_1；第二次 call 直接复用 pat_1
    let cred_str = cred.to_string();
    f.set_pool(BM_CODING, &[&cred_str]);

    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"enable": true, "accessToken": "pat_1"}}),
    ));
    f.http.push(Reply::json(200, &json!({"id": "c1"})));
    let r1 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            br#"{"m":1}"#,
        )
        .await
        .expect("first pat call");
    assert_eq!(r1.status, 200);
    assert_eq!(
        f.http.sent().last().unwrap().header("authorization"),
        Some("Bearer pat_1")
    );
    assert_eq!(
        f.storage.read_json("pat-glm-bigmodel-coding-1").unwrap()["token"],
        "pat_1"
    );

    // 第二次复用缓存，不额外调 access_tokens
    let before = f.http.sent().len();
    f.http.push(Reply::json(200, &json!({"id": "c2"})));
    let r2 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            br#"{"m":2}"#,
        )
        .await
        .expect("cached pat call");
    assert_eq!(r2.status, 200);
    assert_eq!(f.http.sent().len(), before + 1);
    assert_eq!(
        f.http.sent().last().unwrap().header("authorization"),
        Some("Bearer pat_1")
    );

    // 第三次：上游对 pat_1 返回 401 → 自动重签 pat_2 并携带原请求体自动重试一次成功
    f.http
        .push(Reply::json(401, &json!({"error": {"code": "1001"}})));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"accessToken": "pat_2"}}),
    ));
    f.http.push(Reply::json(200, &json!({"id": "c3_retried"})));
    let r3 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[("user-agent", "opencode/1.2")],
            br#"{"m":3,"keep":"payload"}"#,
        )
        .await
        .expect("pat auto refresh retry");
    assert_eq!(r3.status, 200);
    assert_eq!(f.health(BM_CODING), [Health::Healthy]);
    let retried = f.http.sent().last().unwrap().clone();
    assert_eq!(retried.header("authorization"), Some("Bearer pat_2"));
    assert_eq!(retried.header("user-agent"), Some("opencode/1.2"));
    assert_eq!(retried.body, br#"{"m":3,"keep":"payload"}"#);

    // 显式 provider.refresh → 强制重签 pat_3
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"accessToken": "pat_3"}}),
    ));
    let refreshed = f
        .provider(
            "refresh",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect("refresh");
    assert_eq!(refreshed, json!({"refreshed": true, "mode": "oauth_pat"}));
    assert_eq!(
        f.storage.read_json("pat-glm-bigmodel-coding-1").unwrap()["token"],
        "pat_3"
    );

    // quota 遇到过期 PAT 返回 HTTP 200 code:1000 → 自动重签 pat_4 并重试成功
    f.http.push(Reply::json(
        200,
        &json!({"code": 1000, "msg": "身份验证失败。", "success": false}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"accessToken": "pat_4"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"level": "max", "limits": []}}),
    ));
    f.http
        .push(Reply::json(200, &json!({"code": 200, "data": []})));
    let q = f
        .provider(
            "quota",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect("quota after pat refresh");
    assert_eq!(q["tier"], "GLM Coding Max");
    assert_eq!(f.health(BM_CODING), [Health::Healthy]);

    // refresh 时若后端关闭 PAT（enable: false → needs-reauth），必须回报 KeyPool 标为 Invalid
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"enable": false}}),
    ));
    let refresh_err = f
        .provider(
            "refresh",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect_err("refresh disabled pat");
    assert_eq!(refresh_err.code, ErrorCode::NeedsReauth);
    assert_eq!(f.health(BM_CODING), [Health::Invalid]);
}

#[tokio::test]
async fn oauth_zai_cn_and_team_seat_flow() {
    let f = Fixture::new(&[]);

    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "flow_id": "flow_team",
                "authorize_url": "https://zchat.z.ai/api/oauth/authorize?client_id=cn&redirect_uri=old"
            }
        }),
    ));
    let start = f
        .provider(
            "authorize",
            json!({"provider-id": BM_CODING, "method": "zai_cn_team"}),
        )
        .await
        .expect("authorize zai_cn_team");
    assert_eq!(start["login"], "zai_cn");
    assert!(
        start["verification_uri"]
            .as_str()
            .unwrap()
            .contains("provider%3Dzai_cn")
    );

    // poll ready → getCustomerInfo（仅团队项目 projectType=2）→ querySubscribeDetail → api_keys → copy
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "status": "ready",
                "bigmodel": {"access_token": "team_bm_tok"},
                "user": {"email": "member@corp.cn"}
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "organizations": [{
                    "organizationId": "org_team",
                    "projects": [{"projectId": "proj_team", "projectType": 2}]
                }]
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "hasSubscription": true,
                "status": "EFFECTIVE",
                "memberGrantStatus": "VALID",
                "productName": "GLM Coding Team Enterprise"
            }
        }),
    ));
    f.http
        .push(Reply::json(200, &json!({"code": 200, "data": []})));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"apiKey": "team_kid"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"secretKey": "team_sec"}}),
    ));

    let cred = f
        .provider(
            "finish",
            json!({"provider-id": BM_CODING, "auth-id": "flow_team"}),
        )
        .await
        .expect("team finish");
    assert_eq!(cred["auth_type"], "oauth");
    assert_eq!(cred["site"], "bigmodel");
    assert_eq!(cred["team"], true);
    assert_eq!(cred["api_key"], "team_kid.team_sec");
    assert_eq!(cred["plan"], "GLM Coding Team Enterprise");

    let sent = f.http.sent();
    let sub_req = sent
        .iter()
        .find(|s| {
            s.url
                .ends_with("/api/biz/team/subscribe/product/querySubscribeDetail")
        })
        .expect("querySubscribeDetail");
    assert_eq!(sub_req.header("bigmodel-organization"), Some("org_team"));
    assert_eq!(sub_req.header("bigmodel-project"), Some("proj_team"));
    let create_req = sent
        .iter()
        .find(|s| s.method == "POST" && s.url.ends_with("/api_keys"))
        .expect("create team key");
    let create_body: Value = serde_json::from_slice(&create_req.body).unwrap();
    assert_eq!(create_body["name"], "zcode-team-api-key");
    assert_eq!(create_body["keyType"], 2);
}

#[tokio::test]
async fn oauth_error_paths_and_cross_site_cred_isolation() {
    let f = Fixture::new(&[]);

    // PAYG 不支持 OAuth
    let payg_err = f
        .provider("authorize", json!({"provider-id": BM_PAYG}))
        .await
        .expect_err("payg authorize");
    assert_eq!(payg_err.code, ErrorCode::Unsupported);

    // 未知 auth-id → StateMismatch
    let miss = f
        .provider(
            "finish",
            json!({"provider-id": ZAI_CODING, "auth-id": "nonexistent"}),
        )
        .await
        .expect_err("missing flow");
    assert_eq!(miss.code, ErrorCode::StateMismatch);

    // ready 但缺 OAuth access_token → 报错且清理存储
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"flow_id": "f_notok", "authorize_url": "https://chat.z.ai/oauth"}}),
    ));
    f.provider("authorize", json!({"provider-id": ZAI_CODING}))
        .await
        .expect("init");
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"status": "ready", "token": "jwt_only"}}),
    ));
    let err = f
        .provider(
            "finish",
            json!({"provider-id": ZAI_CODING, "auth-id": "f_notok"}),
        )
        .await
        .expect_err("missing access_token");
    assert_eq!(err.code, ErrorCode::NeedsReauth);
    assert!(f.storage.read_json("oauth-flow-f_notok").is_none());

    // failed / expired 分别返回 NeedsReauth / AuthExpired 且清理存储
    for (flow_id, status, expected_code) in [
        ("f_dec", "failed", ErrorCode::NeedsReauth),
        ("f_exp", "expired", ErrorCode::AuthExpired),
    ] {
        f.http.push(Reply::json(
            200,
            &json!({"code": 200, "data": {"flow_id": flow_id, "authorize_url": "https://chat.z.ai/oauth"}}),
        ));
        f.provider("authorize", json!({"provider-id": ZAI_CODING}))
            .await
            .expect("init");
        f.http.push(Reply::json(
            200,
            &json!({"code": 200, "data": {"status": status}}),
        ));
        let e = f
            .provider(
                "finish",
                json!({"provider-id": ZAI_CODING, "auth-id": flow_id}),
            )
            .await
            .expect_err(status);
        assert_eq!(e.code, expected_code);
        assert!(
            f.storage
                .read_json(&format!("oauth-flow-{flow_id}"))
                .is_none()
        );
    }

    // 跨站点串用 OAuth 凭据（国内凭据放进国际池）在出站前被拒绝并标 Invalid
    let bm_oauth = json!({
        "auth_type": "oauth",
        "site": "bigmodel",
        "api_key": "bm.sec"
    })
    .to_string();
    f.set_pool(ZAI_CODING, &[&bm_oauth]);
    let before = f.http.sent().len();
    let cross_err = f
        .inference(
            ZAI_CODING,
            json!({"pool": ZAI_CODING}),
            "/v1/chat/completions",
            &[],
            b"{}",
        )
        .await
        .expect_err("cross-site rejected");
    assert_eq!(cross_err.code, ErrorCode::Unauthorized);
    assert_eq!(f.http.sent().len(), before);
    assert_eq!(f.health(ZAI_CODING), [Health::Invalid]);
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

    // 4. 未配置 KeyPool → ErrorCode::InvalidInput 并附带明确提示（供网关映射为 unconfigured）
    let unconf = f
        .provider(
            "quota",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect_err("unconfigured");
    assert_eq!(unconf.code, ErrorCode::InvalidInput);
    assert!(unconf.message.contains("尚未配置"));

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
