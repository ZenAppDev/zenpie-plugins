//! 真实 `plugin.wasm` 在 `zenpie-host` 的 wasmi 运行时里的端到端测试。
//!
//! 覆盖 OAuth 设备码完整流程（`authorize` → 轮询 `finish` → 隔离存储暂存与清理 → `refresh` 核验）、
//! API Key 模式、OpenAI Chat / Responses 与 Anthropic Messages / `count_tokens` 转发、原生 `User-Agent`
//! 透传、零拷贝句柄直通、Anthropic Messages `redacted_thinking` 流式 SSE 修复、KeyPool 健康状态机、
//! 实时模型目录合并与 Design Plan 额度查询。

use std::time::Duration;

use serde_json::json;
use zenpie_core::Health;
use zenpie_host::bus::{ErrorCode, PluginError};
use zenpie_plugins_test_support::{Reply, Sent};

zenpie_plugins_test_support::define_fixture!();

const PROVIDER: &str = "opendesign";
const CHAT_PATH: &str = "/v1/chat/completions";
const RESPONSES_PATH: &str = "/v1/responses";
const MESSAGES_PATH: &str = "/v1/messages";
const COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";
const AGENT_UA: &str = "claude-cli/1.0.42 (external, cli)";
const API_KEY: &str = "sk-amr-live-1";
const OAUTH_CRED_JSON: &str = r#"{"auth_type":"oauth","runtime_key":"sk-amr-oauth-1","control_key":"vela_ctrl_oauth_1","email":"ada@example.com","account_id":"ada@example.com","uid":"u1"}"#;
const CHAT_BODY: &[u8] =
    br#"{"model":"deepseek-v4.1-flash","messages":[{"role":"user","content":"hi"}],"stream":true}"#;

const CLIENT_HEADERS: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("accept", "text/event-stream"),
    ("user-agent", AGENT_UA),
    ("authorization", "Bearer zpk_gateway_key"),
    ("x-api-key", "zpk_gateway_key"),
    ("x-goog-api-key", "zpk_gateway_key"),
    ("host", "amr-link.open-design.ai"),
    ("content-length", "12"),
    ("cookie", "sid=1"),
];

#[tokio::test]
async fn stage4_accepts_manifest_lists_provider_and_serves_ui_decl() {
    let fx = Fixture::new(&[]);
    let abi = fx.plugin.module().abi();
    assert_eq!(abi.abi, "1.0");
    assert!(abi.worlds.iter().any(|w| w == "provider-plugin"));

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    let arr = listed.as_array().expect("providers array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], "opendesign");
    assert_eq!(arr[0]["name"], "Open Design");
    assert_eq!(arr[0]["kind"], "opendesign");
    assert_eq!(
        arr[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(arr[0]["auth"], json!(["device_code", "api_key"]));
    assert_eq!(arr[0]["quota_supported"], true);
    assert_eq!(
        arr[0]["default_base_url"],
        "https://amr-link.open-design.ai/v1"
    );
    assert!(arr[0].get("endpoint").is_none());
    assert_eq!(arr[0]["brand_label"], "Open Design");
    assert_eq!(arr[0]["plan"], "design_plan");

    let described = fx
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("describe");
    assert_eq!(described, provider_opendesign::describe());
    let rendered = fx
        .call("ui-decl", "render-view", json!({}))
        .await
        .expect("render-view");
    assert_eq!(rendered, described);

    let err = fx
        .call("ui-decl", "invoke-action", json!({}))
        .await
        .expect_err("invoke-action");
    assert_eq!(err.code, ErrorCode::Unsupported);
    assert!(fx.http.sent().is_empty());
}

#[tokio::test]
async fn oauth_device_flow_start_pending_approve_and_storage_cleanup() {
    let fx = Fixture::with_settings(&[], json!({"device_host": "devbox-win"}));
    fx.http.push(Reply::json(
        200,
        &json!({
            "deviceId": "dev/abc-1",
            "deviceSecret": "secret-xyz",
            "userCode": "4HYFNA",
            "activationUrl": "https://open-design.ai/cloud/cli/activate?code=4HYFNA",
            "pollIntervalSeconds": 3,
            "expiresAt": "2026-12-09T12:00:00Z"
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({"status": "pending", "controlKey": null, "runtimeKey": null, "user": null}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "status": "approved",
            "controlKey": "vela_ctrl_a1",
            "runtimeKey": "sk-amr-b2",
            "user": {"id": "u42", "email": "ada@example.com"}
        }),
    ));

    let started = fx
        .provider(
            "authorize",
            json!({"provider-id": PROVIDER, "method": "device_code"}),
        )
        .await
        .expect("authorize");
    assert_eq!(started["auth_id"], "dev/abc-1");
    assert_eq!(started["user_code"], "4HYFNA");
    assert_eq!(
        started["verification_uri"],
        "https://open-design.ai/cloud/cli/activate?code=4HYFNA"
    );
    assert_eq!(started["interval"], 3);
    assert!(
        !started.to_string().contains("secret-xyz"),
        "deviceSecret 不得暴露在公开返回载荷中"
    );
    assert_eq!(fx.storage.len(), 1, "deviceSecret 应已暂存在插件隔离存储中");

    // 第一次轮询：用户尚未点击批准 → refused(authorization_pending)，保留暂存
    let pending = fx
        .provider(
            "finish",
            json!({"provider-id": PROVIDER, "auth-id": "dev/abc-1", "input": ""}),
        )
        .await
        .expect_err("pending");
    assert_eq!(pending.code, ErrorCode::Refused);
    assert_eq!(pending.message, "authorization_pending");
    assert_eq!(fx.storage.len(), 1, "pending 期间保留暂存会话");

    // 第二次轮询：审批通过 → 返回双 Key 凭据 JSON，并清理暂存
    let cred = fx
        .provider(
            "finish",
            json!({"provider-id": PROVIDER, "auth-id": "dev/abc-1", "input": ""}),
        )
        .await
        .expect("approved");
    assert_eq!(
        cred,
        json!({
            "auth_type": "oauth",
            "runtime_key": "sk-amr-b2",
            "control_key": "vela_ctrl_a1",
            "email": "ada@example.com",
            "account_id": "ada@example.com",
            "uid": "u42",
        })
    );
    assert_eq!(fx.storage.len(), 0, "授权完成后必须清理临时存储");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent[0].url,
        "https://amr-api.open-design.ai/api/v1/cli/device-authorizations"
    );
    assert_eq!(
        sent[0].json(),
        json!({"cliVersion": "0.1.4", "host": "devbox-win", "profile": "prod"})
    );
    assert_eq!(
        sent[0].header("user-agent"),
        None,
        "控制面也不得私自注入伪造 User-Agent"
    );
    assert_eq!(
        sent[1].url,
        "https://amr-api.open-design.ai/api/v1/cli/device-authorizations/dev%2Fabc-1/token"
    );
    assert_eq!(sent[1].json(), json!({"deviceSecret": "secret-xyz"}));
    assert_eq!(sent[2].json(), json!({"deviceSecret": "secret-xyz"}));
}

#[tokio::test]
async fn oauth_device_flow_handles_expiry_401_input_fallback_and_bad_method() {
    let fx = Fixture::new(&[]);
    let bad_method = fx
        .provider(
            "authorize",
            json!({"provider-id": PROVIDER, "method": "pkce"}),
        )
        .await
        .expect_err("bad method");
    assert_eq!(bad_method.code, ErrorCode::InvalidInput);
    assert!(fx.http.sent().is_empty());

    // 启动后再遇到 expired：返回 needs-reauth 并清理暂存
    fx.http.push(Reply::json(
        200,
        &json!({
            "deviceId": "dev-exp",
            "deviceSecret": "sec-exp",
            "userCode": "EXP123",
            "activationUrl": "https://open-design.ai/cloud/cli/activate?code=EXP123"
        }),
    ));
    fx.http
        .push(Reply::json(200, &json!({"status": "expired"})));
    fx.provider("authorize", json!({"provider-id": PROVIDER}))
        .await
        .expect("authorize");
    assert_eq!(fx.storage.len(), 1);
    let err = fx
        .provider(
            "finish",
            json!({"provider-id": PROVIDER, "auth-id": "dev-exp", "input": ""}),
        )
        .await
        .expect_err("expired");
    assert_eq!(err.code, ErrorCode::NeedsReauth);
    assert_eq!(fx.storage.len(), 0, "终态失败必须清理临时存储");

    // 再次调用同一 auth-id（无存储且无 input）→ 直接 needs-reauth，不发网络请求
    let before = fx.http.sent().len();
    let missing = fx
        .provider(
            "finish",
            json!({"provider-id": PROVIDER, "auth-id": "dev-exp", "input": ""}),
        )
        .await
        .expect_err("missing session");
    assert_eq!(missing.code, ErrorCode::NeedsReauth);
    assert_eq!(fx.http.sent().len(), before);

    // 通过 input 手动回填 deviceSecret（例如无暂存场景）
    fx.http
        .push(Reply::json(401, &json!({"error": "invalid_device_secret"})));
    let invalid = fx
        .provider(
            "finish",
            json!({"provider-id": PROVIDER, "auth-id": "dev-manual", "input": "sec-wrong"}),
        )
        .await
        .expect_err("401");
    assert_eq!(invalid.code, ErrorCode::NeedsReauth);
    assert_eq!(
        fx.http.sent().last().expect("last").json(),
        json!({"deviceSecret": "sec-wrong"})
    );
}

#[tokio::test]
async fn refresh_verifies_oauth_credentials_and_rejects_api_key_without_penalizing_pool() {
    // 1. OAuth 凭据有效：控制面 200 → 原样返回规范化凭据
    let fx = Fixture::new(&[(PROVIDER, OAUTH_CRED_JSON)]);
    fx.http.push(Reply::json(
        200,
        &json!({"activeWorkspaceId": "ws-1", "personalMembershipTier": "pro"}),
    ));
    let refreshed = fx
        .provider("refresh", json!({"provider-id": PROVIDER, "cred": {}}))
        .await
        .expect("refresh ok");
    assert_eq!(refreshed["auth_type"], "oauth");
    assert_eq!(refreshed["runtime_key"], "sk-amr-oauth-1");
    assert_eq!(refreshed["control_key"], "vela_ctrl_oauth_1");
    assert_eq!(
        fx.http.sent()[0].url,
        "https://amr-api.open-design.ai/api/v1/workspaces/current"
    );
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer vela_ctrl_oauth_1")
    );
    assert_eq!(fx.health(PROVIDER), vec![Health::Healthy]);

    // 2. OAuth 凭据被控制面吊销（401）→ needs-reauth 并摘除池中槽位
    fx.http
        .push(Reply::json(401, &json!({"error": "unauthenticated"})));
    let expired = fx
        .provider("refresh", json!({"provider-id": PROVIDER, "cred": {}}))
        .await
        .expect_err("revoked");
    assert_eq!(expired.code, ErrorCode::NeedsReauth);
    assert_eq!(fx.health(PROVIDER), vec![Health::Invalid]);

    // 3. API Key 放入池中 → refresh 返回 Unsupported，且不把健康 API Key 标为失效
    let fx_api = Fixture::new(&[(PROVIDER, API_KEY)]);
    let err = fx_api
        .provider("refresh", json!({"provider-id": PROVIDER, "cred": {}}))
        .await
        .expect_err("api key refresh");
    assert_eq!(err.code, ErrorCode::Unsupported);
    assert!(fx_api.http.sent().is_empty());
    assert_eq!(fx_api.health(PROVIDER), vec![Health::Healthy]);
}

#[tokio::test]
async fn inference_supports_api_key_and_oauth_across_openai_and_anthropic_with_ua_passthrough() {
    // 1. API Key → /v1/chat/completions（Bearer + 原生 UA 透传 + SSE 直通）
    let fx = Fixture::new(&[(PROVIDER, API_KEY)]);
    let events = [
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"你\"}}]}\n\n",
        "data: [DONE]\n\n",
    ];
    fx.http.push(Reply::sse(&events));
    let resp = fx
        .inference(PROVIDER, json!({}), CHAT_PATH, CLIENT_HEADERS, CHAT_BODY)
        .await
        .expect("chat");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, events.concat().into_bytes());
    assert_eq!(
        fx.http.sent(),
        vec![Sent {
            method: "POST".into(),
            url: "https://amr-link.open-design.ai/v1/chat/completions".into(),
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("accept".into(), "text/event-stream".into()),
                ("user-agent".into(), AGENT_UA.into()),
                ("authorization".into(), format!("Bearer {API_KEY}")),
            ],
            body: CHAT_BODY.to_vec(),
        }]
    );
    assert_eq!(fx.health(PROVIDER), vec![Health::Healthy]);

    // 2. OAuth JSON 凭据 → /v1/responses + /v1/messages/count_tokens（确保只发 runtime_key，不发 control_key）
    let fx_oauth = Fixture::new(&[(PROVIDER, OAUTH_CRED_JSON)]);
    let responses_body = br#"{"model":"deepseek-v4-pro","input":"hi"}"#;
    fx_oauth
        .http
        .push(Reply::json(200, &json!({"id": "resp_1", "output": []})));
    fx_oauth
        .http
        .push(Reply::json(200, &json!({"input_tokens": 12})));

    let r1 = fx_oauth
        .inference(
            PROVIDER,
            json!({}),
            RESPONSES_PATH,
            &[
                ("content-type", "application/json"),
                ("user-agent", "codex-cli/0.9.0"),
                ("authorization", "Bearer zpk_gw"),
            ],
            responses_body,
        )
        .await
        .expect("responses");
    assert_eq!(r1.status, 200);

    let r2 = fx_oauth
        .inference(
            PROVIDER,
            json!({}),
            COUNT_TOKENS_PATH,
            &[
                ("content-type", "application/json"),
                ("anthropic-beta", "token-counting-2024-11-01"),
            ],
            br#"{"model":"glm-5.3-flash","messages":[]}"#,
        )
        .await
        .expect("count_tokens");
    assert_eq!(r2.status, 200);

    let sent = fx_oauth.http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].url, "https://amr-link.open-design.ai/v1/responses");
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer sk-amr-oauth-1")
    );
    assert_eq!(sent[0].header("x-api-key"), None);
    assert_eq!(sent[0].header("user-agent"), Some("codex-cli/0.9.0"));

    assert_eq!(
        sent[1].url,
        "https://amr-link.open-design.ai/v1/messages/count_tokens"
    );
    assert_eq!(sent[1].header("x-api-key"), Some("sk-amr-oauth-1"));
    assert_eq!(sent[1].header("authorization"), None);
    assert_eq!(sent[1].header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        sent[1].header("anthropic-beta"),
        Some("token-counting-2024-11-01")
    );
    assert_eq!(sent[1].header("user-agent"), None, "客户端未带 UA 不得注入");
}

#[tokio::test]
async fn messages_sse_rewrites_amr_redacted_thinking_and_preserves_anthropic_redacted() {
    let fx = Fixture::new(&[(PROVIDER, OAUTH_CRED_JSON)]);
    let msg_body =
        br#"{"model":"deepseek-v4.1-flash","max_tokens":64,"stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let amr_sse = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\"}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"thinking\":\"\",\"signature\":\"\",\"data\":\"u-0\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"u-0\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    ];
    fx.http
        .push(Reply::sse(&amr_sse).with_header("content-length", "999"));

    let resp = fx
        .inference(
            PROVIDER,
            json!({}),
            MESSAGES_PATH,
            &[
                ("content-type", "application/json"),
                ("user-agent", AGENT_UA),
                ("anthropic-version", "2024-01-01"),
            ],
            msg_body,
        )
        .await
        .expect("messages sse");
    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.header("content-length"),
        None,
        "改写流需移除失效的 content-length"
    );
    let body_text = String::from_utf8(resp.body).expect("utf8");
    assert!(!body_text.contains("\"redacted_thinking\""), "{body_text}");
    assert!(body_text.contains("\"type\":\"thinking\""), "{body_text}");
    assert!(body_text.contains("\"signature\":\"u-0\""), "{body_text}");
    assert_eq!(
        fx.http.sent()[0].header("x-api-key"),
        Some("sk-amr-oauth-1")
    );
    assert_eq!(
        fx.http.sent()[0].header("anthropic-version"),
        Some("2024-01-01")
    );
    assert_eq!(fx.http.sent()[0].header("user-agent"), Some(AGENT_UA));

    // 真正的 Anthropic redacted_thinking（无 thinking 字段）逐字节保持不变
    let real_sse = [
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"EmwK...\"}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ];
    fx.http.push(Reply::sse(&real_sse));
    let resp2 = fx
        .inference(PROVIDER, json!({}), MESSAGES_PATH, &[], msg_body)
        .await
        .expect("real anthropic sse");
    assert_eq!(resp2.body, real_sse.concat().into_bytes());
}

#[tokio::test]
async fn passthrough_keeps_body_bytes_out_of_wasm_memory() {
    let fx = Fixture::new(&[(PROVIDER, API_KEY)]);
    let big = vec![b'x'; 1024 * 1024];
    let mut memory_after_warmup = 0;
    for round in 0..3 {
        fx.http.push(Reply::ok(big.clone()));
        assert_eq!(
            fx.inference(PROVIDER, json!({}), CHAT_PATH, CLIENT_HEADERS, CHAT_BODY)
                .await
                .expect("call")
                .body,
            big
        );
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
async fn rejects_bad_paths_methods_and_control_only_key_before_sending() {
    let fx = Fixture::new(&[(PROVIDER, API_KEY)]);
    for path in [
        "/v1/models",
        "/v1/chat/completions?foo=1",
        "/v1/messages#frag",
        "https://evil.example/v1/messages",
    ] {
        let err = fx
            .inference(PROVIDER, json!({}), path, &[], CHAT_BODY)
            .await
            .expect_err(path);
        assert_eq!(err.code, ErrorCode::InvalidInput, "{path}");
    }
    let err = fx
        .inference_with_method("GET", PROVIDER, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect_err("GET");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert!(fx.http.sent().is_empty());
    assert_eq!(fx.health(PROVIDER), vec![Health::Healthy]);

    // 空池调用 call 与 models：同时提示 OAuth 设备码登录与 API Key，且不提示额度限制
    let fx_empty = Fixture::new(&[]);
    let call_err = fx_empty
        .inference(PROVIDER, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect_err("empty pool call");
    assert_eq!(call_err.code, ErrorCode::InvalidInput);
    assert!(
        call_err.message.contains("设备码登录")
            && call_err.message.contains("sk-amr-")
            && call_err.message.contains("provider-opendesign/opendesign")
            && !call_err.message.contains("额度"),
        "{}",
        call_err.message
    );
    let models_err = fx_empty
        .provider("models", json!({"provider-id": PROVIDER}))
        .await
        .expect_err("empty pool models");
    assert_eq!(models_err.code, ErrorCode::InvalidInput);
    assert!(
        models_err.message.contains("设备码登录")
            && models_err.message.contains("sk-amr-")
            && !models_err.message.contains("额度"),
        "{}",
        models_err.message
    );
    assert!(fx_empty.http.sent().is_empty());

    // 把控制面 Key 单独放进池里用于推理：发出请求前即拒绝并标记 Invalid
    let fx_ctrl = Fixture::new(&[(PROVIDER, "vela_ctrl_wrong_plane")]);
    let err = fx_ctrl
        .inference(PROVIDER, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect_err("control key on inference");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert!(fx_ctrl.http.sent().is_empty());
    assert_eq!(fx_ctrl.health(PROVIDER), vec![Health::Invalid]);
}

#[tokio::test]
async fn upstream_statuses_and_failover_drive_keypool_health() {
    // 瞬态 429 不拉黑 Key；402 额度/余额耗尽按 Retry-After 冷却后顺延到池内下一把凭据
    let fx = Fixture::new(&[(PROVIDER, API_KEY), (PROVIDER, OAUTH_CRED_JSON)]);
    fx.http
        .push(Reply::raw(429, &[b""]).with_header("retry-after", "9"));
    fx.http
        .push(Reply::raw(402, &[b""]).with_header("retry-after", "9"));
    fx.http.push(Reply::ok(b"{}".to_vec()));

    let transient = fx
        .inference(PROVIDER, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect("transient 429");
    assert_eq!(transient.status, 429);
    assert_eq!(fx.cooldown_left(PROVIDER), None);
    assert_eq!(fx.health(PROVIDER), vec![Health::Healthy, Health::Healthy]);

    let first = fx
        .inference(PROVIDER, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect("first 402");
    assert_eq!(first.status, 402);
    assert_eq!(fx.cooldown_left(PROVIDER), Some(Duration::from_secs(9)));

    let second = fx
        .inference(PROVIDER, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect("second");
    assert_eq!(second.status, 200);
    assert_eq!(
        fx.http
            .sent()
            .iter()
            .map(|r| r.header("authorization").expect("auth"))
            .collect::<Vec<_>>(),
        [
            "Bearer sk-amr-live-1",
            "Bearer sk-amr-live-1",
            "Bearer sk-amr-oauth-1",
        ]
    );
    assert_eq!(fx.health(PROVIDER), vec![Health::Cooldown, Health::Healthy]);

    // 402 套餐额度耗尽冷却、401/403 标失效、500 与超时不拉黑 Key、400 不惩罚
    for (status, expected) in [
        (402, Health::Cooldown),
        (401, Health::Invalid),
        (403, Health::Invalid),
        (500, Health::Healthy),
        (400, Health::Healthy),
    ] {
        let fx_s = Fixture::new(&[(PROVIDER, API_KEY)]);
        fx_s.http.push(Reply::raw(status, &[b"{}"]));
        let r = fx_s
            .inference(PROVIDER, json!({}), CHAT_PATH, &[], CHAT_BODY)
            .await
            .expect("call");
        assert_eq!(r.status, status);
        assert_eq!(fx_s.health(PROVIDER), vec![expected], "status {status}");
    }

    let fx_t = Fixture::new(&[(PROVIDER, API_KEY)]);
    fx_t.http
        .push_error(PluginError::new(ErrorCode::Timeout, "timeout"));
    let err = fx_t
        .inference(PROVIDER, json!({}), CHAT_PATH, &[], CHAT_BODY)
        .await
        .expect_err("timeout");
    assert_eq!(err.code, ErrorCode::Timeout);
    assert_eq!(fx_t.health(PROVIDER), vec![Health::Healthy]);
}

#[tokio::test]
async fn models_fetches_live_catalog_applies_seed_caps_rates_and_allowlist() {
    let fx = Fixture::new(&[(PROVIDER, OAUTH_CRED_JSON)]);
    fx.http.push(Reply::json(
        200,
        &json!({
            "data": [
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
                    "id": "wan-2.7",
                    "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["video"]},
                    "metadata": {}
                }
            ]
        }),
    ));

    let list = fx
        .provider("models", json!({"provider-id": PROVIDER}))
        .await
        .expect("models");
    let arr = list.as_array().expect("array");
    assert_eq!(arr.len(), 3, "视频专用模型保留为纯 videos 媒体模型");
    assert_eq!(arr[0]["id"], "glm-5.3-flash");
    assert_eq!(arr[0]["limit"]["output"], 131_072);
    assert_eq!(arr[0]["preferred_api"], "messages");
    assert_eq!(
        arr[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(arr[0]["rate"], "x1");
    assert_eq!(arr[1]["id"], "deepseek-v4.1-flash-eco");
    assert_eq!(
        arr[1]["protocols"],
        json!(["openai", "openai_responses", "anthropic"])
    );
    assert_eq!(arr[1]["capabilities"]["input"]["image"], true);
    assert_eq!(arr[1]["rate"], "x0.27");
    assert_eq!(arr[2]["id"], "wan-2.7");
    assert_eq!(arr[2]["protocols"], json!(["videos"]));
    assert_eq!(arr[2]["preferred_protocol"], "videos");
    assert_eq!(
        arr[2]["capabilities"]["output_modalities"],
        json!(["video"])
    );

    // 规范媒体路由转发（生图 POST + 视频 GET 轮询 + 视频流直通）
    fx.http.push(Reply::json(
        200,
        &json!({"model": "seedream-5.0", "data": [{"b64_json": "AAAA"}]}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({"id": "od-v1", "status": "completed"}),
    ));
    fx.http.push(Reply::ok(b"ODMP4".to_vec()));
    let img = fx
        .inference(
            PROVIDER,
            json!({}),
            "/v1/images/generations",
            &[],
            br#"{"model":"seedream-5.0","prompt":"poster"}"#,
        )
        .await
        .expect("od images");
    assert_eq!(img.status, 200);
    let vstat = fx
        .inference_with_method("GET", PROVIDER, json!({}), "/v1/videos/od-v1", &[], b"")
        .await
        .expect("od video status");
    assert_eq!(vstat.status, 200);
    let vcont = fx
        .inference_with_method(
            "GET",
            PROVIDER,
            json!({}),
            "/v1/videos/od-v1/content",
            &[],
            b"",
        )
        .await
        .expect("od video content");
    assert_eq!(vcont.status, 200);
    assert_eq!(vcont.body, b"ODMP4");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].url, "https://amr-link.open-design.ai/v1/models");
    assert_eq!(
        sent[1].url,
        "https://amr-link.open-design.ai/v1/images/generations"
    );
    assert_eq!(sent[2].method, "GET");
    assert_eq!(
        sent[2].url,
        "https://amr-link.open-design.ai/v1/videos/od-v1"
    );
    assert_eq!(sent[3].method, "GET");
    assert_eq!(
        sent[3].url,
        "https://amr-link.open-design.ai/v1/videos/od-v1/content"
    );
    assert_eq!(
        sent[0].header("authorization"),
        Some("Bearer sk-amr-oauth-1")
    );
    assert_eq!(fx.health(PROVIDER), vec![Health::Healthy]);

    // 空白名单短路：不发请求
    let fx_empty = Fixture::with_settings(&[(PROVIDER, API_KEY)], json!({"models": []}));
    assert_eq!(
        fx_empty
            .provider("models", json!({"provider-id": PROVIDER}))
            .await
            .expect("empty"),
        json!([])
    );
    assert!(fx_empty.http.sent().is_empty());

    // 401 拒绝：标失效且对回显 Key 脱敏
    let fx_bad = Fixture::new(&[(PROVIDER, API_KEY)]);
    fx_bad.http.push(Reply::json(
        401,
        &json!({"error": {"message": "rejected sk-amr-live-1"}}),
    ));
    let err = fx_bad
        .provider("models", json!({"provider-id": PROVIDER}))
        .await
        .expect_err("401");
    assert_eq!(err.code, ErrorCode::Unauthorized);
    assert!(!err.message.contains("sk-amr-live-1"), "{}", err.message);
    assert_eq!(fx_bad.health(PROVIDER), vec![Health::Invalid]);
}

#[tokio::test]
async fn quota_reads_design_plan_with_oauth_and_warns_cleanly_on_api_key() {
    let fx = Fixture::new(&[(PROVIDER, OAUTH_CRED_JSON)]);
    fx.http.push(Reply::json(
        200,
        &json!({"activeWorkspaceId": "ws/1", "personalMembershipTier": "go"}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "balanceUsd": "2.5000",
            "codingPlan": {
                "eligible": true,
                "tier": "go",
                "windows": [
                    {"durationSeconds": 604800, "usedCredits": "16251", "limitCredits": "150000", "resetsAt": "2026-10-18T06:36:14.000Z"},
                    {"durationSeconds": 18000, "usedCredits": "16251", "limitCredits": "50000", "resetsAt": "2026-10-11T11:36:14.000Z"}
                ]
            }
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "membershipTier": "go",
            "subscriptionStatus": "active",
            "subscriptionCancelAtPeriodEnd": false,
            "subscriptionCurrentPeriodEnd": "2026-11-11T06:36:14.000Z",
            "balanceUsd": "2.5000"
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "items": [
                {"id": "card-1", "state": "available", "expiresAt": "2026-12-20T00:00:00Z"},
                {"id": "card-2", "state": "used", "expiresAt": "2026-12-01T00:00:00Z"}
            ]
        }),
    ));

    let q = fx
        .provider("quota", json!({"provider-id": PROVIDER}))
        .await
        .expect("quota");
    assert_eq!(q["plan"], "opendesign");
    assert_eq!(q["label"], "Design Plan Go");
    assert_eq!(q["tier"], "go");
    assert_eq!(q["unit"], "Credits");
    assert_eq!(q["account_status"], "active");
    assert_eq!(q["healthy"], true);
    assert_eq!(q["currency"], "usd");
    assert_eq!(q["balance"], 2.5);
    assert_eq!(q["display"], "$2.50");
    assert_eq!(q["renew"], "auto");
    assert_eq!(q["user"], "ada@example.com");
    assert_eq!(q["windows"][0]["name"], "5 小时");
    assert_eq!(q["windows"][0]["usage_percent"], 32.5);
    assert_eq!(q["windows"][0]["remaining_resets"], 1);
    assert_eq!(q["windows"][1]["name"], "7 天");
    assert_eq!(q["reset_cards"]["available"], 1);

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(
        sent.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
        [
            "https://amr-api.open-design.ai/api/v1/workspaces/current",
            "https://amr-api.open-design.ai/api/v1/workspaces/ws%2F1/billing/preflight",
            "https://amr-api.open-design.ai/api/v1/billing/summary",
            "https://amr-api.open-design.ai/api/v1/reset-cards?limit=100&tab=available",
        ]
    );
    for req in &sent {
        assert_eq!(
            req.header("authorization"),
            Some("Bearer vela_ctrl_oauth_1"),
            "控制面必须使用 control_key 而非 runtime_key"
        );
    }
    assert_eq!(fx.health(PROVIDER), vec![Health::Healthy]);

    // 空池未配置：返回规范 status: "unconfigured"，不发网络请求
    let fx_empty = Fixture::new(&[]);
    let empty_q = fx_empty
        .provider("quota", json!({"provider-id": PROVIDER}))
        .await
        .expect("empty pool quota");
    assert_eq!(empty_q["status"], "unconfigured");
    assert!(
        empty_q["message"]
            .as_str()
            .is_some_and(|m| m.contains("设备码登录")),
        "{empty_q}"
    );
    assert!(fx_empty.http.sent().is_empty());

    // API Key 模式：返回规范 status: "unsupported"、不发网络请求、不惩罚推理 Key
    let fx_api = Fixture::new(&[(PROVIDER, API_KEY)]);
    let api_q = fx_api
        .provider("quota", json!({"provider-id": PROVIDER}))
        .await
        .expect("api key quota");
    assert_eq!(api_q["status"], "unsupported");
    assert!(fx_api.http.sent().is_empty());
    assert_eq!(fx_api.health(PROVIDER), vec![Health::Healthy]);

    // OAuth 凭据在 preflight 返回 401：needs-reauth 并摘除槽位
    let fx_exp = Fixture::new(&[(PROVIDER, OAUTH_CRED_JSON)]);
    fx_exp
        .http
        .push(Reply::json(200, &json!({"activeWorkspaceId": "ws-1"})));
    fx_exp
        .http
        .push(Reply::json(401, &json!({"error": "unauthenticated"})));
    let err = fx_exp
        .provider("quota", json!({"provider-id": PROVIDER}))
        .await
        .expect_err("expired quota");
    assert_eq!(err.code, ErrorCode::NeedsReauth);
    assert_eq!(fx_exp.health(PROVIDER), vec![Health::Invalid]);
}
