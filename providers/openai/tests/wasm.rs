//! `provider-openai` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_core::Health;
use zenpie_host::bus::{ErrorCode, PluginError};
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_list_providers_ui_decl_and_unsupported_methods() {
    let fx = Fixture::with_settings(
        &[],
        json!({
            "organization": "org-demo",
            "project": "proj_demo",
            "models": ["gpt-5.4"]
        }),
    );

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    let arr = listed.as_array().expect("providers array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], "openai");
    assert_eq!(arr[0]["name"], "OpenAI");
    assert_eq!(arr[0]["kind"], "openai");
    assert_eq!(arr[0]["protocols"], json!(["openai", "openai_responses"]));
    assert_eq!(arr[0]["auth"], json!(["api_key"]));
    assert_eq!(arr[0]["quota_supported"], false);
    assert_eq!(arr[0]["default_base_url"], "https://api.openai.com");
    assert!(arr[0].get("endpoint").is_none());
    assert_eq!(arr[0]["brand_label"], "OpenAI");
    assert_eq!(arr[0]["short_label"], "OpenAI");
    assert_eq!(arr[0]["key_prefixes"], json!(["sk-proj-", "sk-"]));

    for (func, args) in [
        (
            "authorize",
            json!({"provider-id": "openai", "method": "oauth"}),
        ),
        (
            "finish",
            json!({"provider-id": "openai", "auth-id": "a1", "input": {}}),
        ),
        ("refresh", json!({"provider-id": "openai", "cred": {}})),
        ("quota", json!({"provider-id": "openai", "cred": {}})),
    ] {
        let err = fx
            .provider(func, args)
            .await
            .expect_err("should be unsupported");
        assert_eq!(
            err.code,
            ErrorCode::Unsupported,
            "{func} 应返回 unsupported"
        );
    }

    let ui = fx
        .call("ui-decl", "describe", json!({"module": "default"}))
        .await
        .expect("describe");
    assert_eq!(ui["layout"], "form_settings");
    assert!(
        ui["status"]["summary"]
            .as_str()
            .unwrap()
            .contains("白名单 1 个")
    );
    assert!(ui.to_string().contains("org-demo"));
    assert!(ui.to_string().contains("proj_demo"));
    assert!(
        ui.to_string()
            .contains("https://platform.openai.com/api-keys")
    );

    let rendered = fx
        .call("ui-decl", "render-view", json!({"module": "default"}))
        .await
        .expect("render-view");
    assert_eq!(rendered, ui);

    let bad_action = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {"action": "unknown_action"}}),
        )
        .await
        .expect_err("unknown action");
    assert_eq!(bad_action.code, ErrorCode::Unsupported);
}

#[tokio::test]
async fn stage4_routes_chat_responses_embeddings_images_videos_and_headers() {
    let fx = Fixture::with_settings(
        &[("openai", "sk-openai-live-1")],
        json!({
            "organization": "org-default",
            "project": "proj_default"
        }),
    );

    // 1. POST /v1/chat/completions（流式 SSE 零拷贝直通 + 头剥离 + 默认 org/project 注入）
    fx.http.push(Reply::sse(&[
        "data: {\"id\":\"chatcmpl-1\"}\n\n",
        "data: [DONE]\n\n",
    ]));
    let chat_resp = fx
        .inference(
            "openai",
            json!({}),
            "/v1/chat/completions",
            &[
                ("authorization", "Bearer gateway-token"),
                ("x-api-key", "client-secret"),
                ("cookie", "session=xyz"),
                ("user-agent", "codex/2.0"),
                ("openai-beta", "assistants=v2"),
            ],
            br#"{"model":"gpt-5.4","stream":true,"messages":[]}"#,
        )
        .await
        .expect("chat");
    assert_eq!(chat_resp.status, 200);
    assert_eq!(
        String::from_utf8_lossy(&chat_resp.body),
        "data: {\"id\":\"chatcmpl-1\"}\n\ndata: [DONE]\n\n"
    );
    let sent0 = &fx.http.sent()[0];
    assert_eq!(sent0.method, "POST");
    assert_eq!(sent0.url, "https://api.openai.com/v1/chat/completions");
    assert_eq!(
        sent0.header("authorization"),
        Some("Bearer sk-openai-live-1")
    );
    assert_eq!(sent0.header("x-api-key"), None);
    assert_eq!(sent0.header("cookie"), None);
    assert_eq!(sent0.header("user-agent"), Some("codex/2.0"));
    assert_eq!(sent0.header("openai-beta"), Some("assistants=v2"));
    assert_eq!(sent0.header("openai-organization"), Some("org-default"));
    assert_eq!(sent0.header("openai-project"), Some("proj_default"));

    // 2. POST /v1/responses（客户端显式传入 org/project 覆盖设置默认值，且不重复）
    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let resp_out = fx
        .inference(
            "openai",
            json!({}),
            "/v1/responses",
            &[
                ("openai-organization", "org-override"),
                ("openai-project", "proj_override"),
            ],
            br#"{"model":"gpt-5.4","input":"hi"}"#,
        )
        .await
        .expect("responses");
    assert_eq!(resp_out.status, 200);
    let sent1 = &fx.http.sent()[1];
    assert_eq!(sent1.url, "https://api.openai.com/v1/responses");
    assert_eq!(sent1.header("openai-organization"), Some("org-override"));
    assert_eq!(sent1.header("openai-project"), Some("proj_override"));
    assert_eq!(
        sent1
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("openai-organization"))
            .count(),
        1
    );

    // 3. POST /v1/embeddings
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"embedding": [0.1, 0.2]}]}),
    ));
    let emb = fx
        .inference(
            "openai",
            json!({}),
            "/v1/embeddings",
            &[],
            br#"{"model":"text-embedding-3-large","input":"hello"}"#,
        )
        .await
        .expect("embeddings");
    assert_eq!(emb.status, 200);
    assert_eq!(
        fx.http.sent()[2].url,
        "https://api.openai.com/v1/embeddings"
    );

    // 4. POST /v1/images/generations & /v1/images/edits
    fx.http
        .push(Reply::json(200, &json!({"data": [{"b64_json": "AAAA"}]})));
    let img_gen = fx
        .inference(
            "openai",
            json!({}),
            "/v1/images/generations",
            &[],
            br#"{"model":"gpt-image-1","prompt":"a cat"}"#,
        )
        .await
        .expect("images/generations");
    assert_eq!(img_gen.status, 200);
    assert_eq!(
        fx.http.sent()[3].url,
        "https://api.openai.com/v1/images/generations"
    );

    fx.http
        .push(Reply::json(200, &json!({"data": [{"b64_json": "BBBB"}]})));
    let img_edit = fx
        .inference(
            "openai",
            json!({}),
            "/v1/images/edits",
            &[],
            br#"{"model":"gpt-image-1","prompt":"add hat"}"#,
        )
        .await
        .expect("images/edits");
    assert_eq!(img_edit.status, 200);
    assert_eq!(
        fx.http.sent()[4].url,
        "https://api.openai.com/v1/images/edits"
    );

    // 5. POST /v1/videos + GET /v1/videos/{id} + GET /v1/videos/{id}/content
    fx.http.push(Reply::json(
        200,
        &json!({"id": "video_99", "status": "queued"}),
    ));
    let vid_create = fx
        .inference(
            "openai",
            json!({}),
            "/v1/videos",
            &[],
            br#"{"model":"sora-2","prompt":"ocean waves"}"#,
        )
        .await
        .expect("videos create");
    assert_eq!(vid_create.status, 200);
    assert_eq!(fx.http.sent()[5].url, "https://api.openai.com/v1/videos");

    fx.http.push(Reply::json(
        200,
        &json!({"id": "video_99", "status": "completed"}),
    ));
    let vid_status = fx
        .inference_with_method("GET", "openai", json!({}), "/v1/videos/video_99", &[], b"")
        .await
        .expect("videos status");
    assert_eq!(vid_status.status, 200);
    let sent6 = &fx.http.sent()[6];
    assert_eq!(sent6.method, "GET");
    assert_eq!(sent6.url, "https://api.openai.com/v1/videos/video_99");
    assert!(sent6.body.is_empty());

    let mp4_bytes = b"\x00\x00\x00\x18ftypmp42video-payload";
    fx.http
        .push(Reply::ok(mp4_bytes.to_vec()).with_header("content-type", "video/mp4"));
    let vid_content = fx
        .inference_with_method(
            "GET",
            "openai",
            json!({}),
            "/v1/videos/video_99/content",
            &[("range", "bytes=0-1023")],
            b"",
        )
        .await
        .expect("videos content");
    assert_eq!(vid_content.status, 200);
    assert_eq!(vid_content.header("content-type"), Some("video/mp4"));
    assert_eq!(vid_content.body, mp4_bytes);
    let sent7 = &fx.http.sent()[7];
    assert_eq!(sent7.method, "GET");
    assert_eq!(
        sent7.url,
        "https://api.openai.com/v1/videos/video_99/content"
    );
    assert_eq!(sent7.header("range"), Some("bytes=0-1023"));
    assert_eq!(
        sent7.header("authorization"),
        Some("Bearer sk-openai-live-1")
    );

    // 6. 非法路径、方法与错误 provider-id 均被拒绝且不发起上游 HTTP 请求
    let sent_before = fx.http.sent().len();
    for (method, pid, path) in [
        ("GET", "openai", "/v1/videos/../models"),
        ("POST", "openai", "/v1/messages"),
        ("GET", "openai", "/v1/chat/completions"),
        ("POST", "openai", "/v1/videos/video_99"),
        ("POST", "other", "/v1/chat/completions"),
    ] {
        let err = fx
            .inference_with_method(method, pid, json!({}), path, &[], b"{}")
            .await
            .expect_err("should reject invalid route/method/provider");
        assert_eq!(err.code, ErrorCode::InvalidInput);
    }
    assert_eq!(fx.http.sent().len(), sent_before);
}

#[tokio::test]
async fn stage4_models_test_connection_and_keypool_reporting() {
    let fx = Fixture::with_settings(
        &[("openai", "sk-first-key"), ("openai", "sk-second-key")],
        json!({
            "organization": "org-models",
            "project": "proj_models"
        }),
    );

    // 1. models 解析与 org/project 请求头携带
    fx.http.push(Reply::json(
        200,
        &json!({
            "data": [
                {"id": "gpt-5.4"},
                {"id": "gpt-image-1"},
                {"id": "sora-2"},
                {"id": "text-embedding-3-small"},
                {"id": "whisper-1"}
            ]
        }),
    ));
    let listed = fx
        .provider("models", json!({"provider-id": "openai", "cred": {}}))
        .await
        .expect("models");
    let arr = listed.as_array().expect("models array");
    assert_eq!(arr.len(), 4);
    assert_eq!(arr[0]["id"], "gpt-5.4");
    assert_eq!(arr[0]["protocols"], json!(["openai", "openai_responses"]));
    assert_eq!(
        arr[0]["web_search"]["protocols"],
        json!(["openai_responses"])
    );
    assert_eq!(arr[1]["protocols"], json!(["images"]));
    assert_eq!(arr[2]["protocols"], json!(["videos"]));
    assert_eq!(arr[3]["protocols"], json!(["embeddings"]));

    let req0 = &fx.http.sent()[0];
    assert_eq!(req0.method, "GET");
    assert_eq!(req0.url, "https://api.openai.com/v1/models");
    assert_eq!(req0.header("authorization"), Some("Bearer sk-first-key"));
    assert_eq!(req0.header("openai-organization"), Some("org-models"));
    assert_eq!(req0.header("openai-project"), Some("proj_models"));

    // 2. test_connection 配合 models 白名单过滤
    fx.set_settings("default", json!({"models": ["gpt-5.4", "sora-2"]}));
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "gpt-5.4"}, {"id": "o3-mini"}, {"id": "sora-2"}]}),
    ));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {"action": "test_connection"}}),
        )
        .await
        .expect("test_connection");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["provider_id"], "openai");
    assert_eq!(tested["models_count"], 2);

    // 3. KeyPool 回报：401 摘除首把 Key，后续自动故障转移到第二把 Key
    fx.http.push(Reply::json(
        401,
        &json!({"error": {"message": "Incorrect API key"}}),
    ));
    let unauth = fx
        .inference("openai", json!({}), "/v1/chat/completions", &[], b"{}")
        .await
        .expect("401 passthrough");
    assert_eq!(unauth.status, 401);
    assert_eq!(fx.health("openai"), vec![Health::Invalid, Health::Healthy]);

    fx.http
        .push(Reply::json(200, &json!({"choices": [{"index": 0}]})));
    let failover = fx
        .inference("openai", json!({}), "/v1/chat/completions", &[], b"{}")
        .await
        .expect("failover to second key");
    assert_eq!(failover.status, 200);
    assert_eq!(
        fx.http.sent().last().unwrap().header("authorization"),
        Some("Bearer sk-second-key")
    );

    // 4. KeyPool 回报：429 insufficient_quota 在 models 接口触发冷却并返回 quota-exhausted
    let quota_fx = Fixture::new(&[("openai", "sk-quota-key")]);
    quota_fx.http.push(
        Reply::json(
            429,
            &json!({
                "error": {
                    "code": "insufficient_quota",
                    "message": "You exceeded your current quota"
                }
            }),
        )
        .with_header("retry-after", "30"),
    );
    let q_err = quota_fx
        .provider("models", json!({"provider-id": "openai", "cred": {}}))
        .await
        .expect_err("quota exhausted");
    assert_eq!(q_err.code, ErrorCode::QuotaExhausted);
    assert!(quota_fx.cooldown_left("openai").is_some());

    // 5. KeyPool 回报：空白 Key 立即回报 unauthorized 标记 Invalid；传输超时保持 Healthy 允许重试
    let blank_fx = Fixture::new(&[("openai", "   ")]);
    let blank_err = blank_fx
        .inference("openai", json!({}), "/v1/chat/completions", &[], b"{}")
        .await
        .expect_err("blank key rejected");
    assert_eq!(blank_err.code, ErrorCode::Unauthorized);
    assert_eq!(blank_fx.health("openai"), vec![Health::Invalid]);

    let timeout_fx = Fixture::new(&[("openai", "sk-timeout-key")]);
    timeout_fx
        .http
        .push_error(PluginError::new(ErrorCode::Timeout, "upstream timed out"));
    let timeout_err = timeout_fx
        .inference("openai", json!({}), "/v1/chat/completions", &[], b"{}")
        .await
        .expect_err("timeout error");
    assert_eq!(timeout_err.code, ErrorCode::Timeout);
    assert_eq!(timeout_fx.health("openai"), vec![Health::Healthy]);
}
