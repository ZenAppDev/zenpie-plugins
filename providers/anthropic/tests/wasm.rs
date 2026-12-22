//! `provider-anthropic` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_core::Health;
use zenpie_host::bus::{ErrorCode, PluginError};
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_list_providers_unsupported_and_ui_describe() {
    let fx = Fixture::new(&[]);
    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    let arr = listed.as_array().expect("providers array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], "anthropic");
    assert_eq!(arr[0]["name"], "Anthropic");
    assert_eq!(arr[0]["kind"], "anthropic");
    assert_eq!(arr[0]["protocols"], json!(["anthropic"]));
    assert_eq!(arr[0]["auth"], json!(["api_key"]));
    assert_eq!(arr[0]["quota_supported"], false);
    assert_eq!(arr[0]["default_base_url"], "https://api.anthropic.com");
    assert!(arr[0].get("endpoint").is_none());
    assert_eq!(arr[0]["brand_label"], "Anthropic");
    assert_eq!(arr[0]["short_label"], "Claude");
    assert_eq!(arr[0]["key_prefixes"], json!(["sk-ant-"]));

    for func in ["authorize", "finish", "refresh", "quota"] {
        let err = fx
            .provider(func, json!({"provider-id": "anthropic", "cred": {}}))
            .await
            .expect_err(func);
        assert_eq!(
            err.code,
            ErrorCode::Unsupported,
            "{func} 应返回 unsupported"
        );
    }

    let described = fx
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("describe");
    assert_eq!(described["layout"], "form_settings");
    assert_eq!(
        described["config_schema"]["fields"][0]["kind"]["pool"],
        "anthropic"
    );
    let rendered = fx
        .call("ui-decl", "render-view", json!({}))
        .await
        .expect("render-view");
    assert_eq!(rendered, described);
}

#[tokio::test]
async fn stage4_routes_messages_count_tokens_headers_and_rejections() {
    let fx = Fixture::new(&[("anthropic", "sk-ant-live-1")]);

    // 1. POST /v1/messages：剥离客户端鉴权头，注入 x-api-key 与默认 anthropic-version，保留 anthropic-beta / User-Agent
    fx.http.push(Reply::json(
        200,
        &json!({"id": "msg_1", "type": "message", "content": [{"type": "text", "text": "hello"}]}),
    ));
    let body_bytes = br#"{"model":"claude-sonnet-4-6","max_tokens":64,"messages":[]}"#;
    let resp = fx
        .inference(
            "anthropic",
            json!({}),
            "/v1/messages",
            &[
                ("authorization", "Bearer gateway-secret"),
                ("x-api-key", "sk-client-fake"),
                ("anthropic-beta", "prompt-caching-2024-07-31"),
                ("user-agent", "claude-code/2.0"),
                ("content-type", "application/json"),
            ],
            body_bytes,
        )
        .await
        .expect("messages");
    assert_eq!(resp.status, 200);
    assert!(String::from_utf8_lossy(&resp.body).contains("msg_1"));

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method, "POST");
    assert_eq!(sent[0].url, "https://api.anthropic.com/v1/messages");
    assert_eq!(sent[0].header("x-api-key"), Some("sk-ant-live-1"));
    assert_eq!(sent[0].header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        sent[0].header("anthropic-beta"),
        Some("prompt-caching-2024-07-31")
    );
    assert_eq!(sent[0].header("user-agent"), Some("claude-code/2.0"));
    assert_eq!(sent[0].header("authorization"), None);
    assert_eq!(sent[0].body, body_bytes);

    // 2. 客户端显式传入 anthropic-version 时原样透传
    fx.http.push(Reply::json(200, &json!({"id": "msg_2"})));
    let resp2 = fx
        .inference(
            "anthropic",
            json!({}),
            "/v1/messages",
            &[("anthropic-version", "2024-10-22")],
            br#"{}"#,
        )
        .await
        .expect("custom anthropic-version");
    assert_eq!(resp2.status, 200);
    let sent2 = &fx.http.sent()[1];
    assert_eq!(sent2.header("anthropic-version"), Some("2024-10-22"));
    let version_count = sent2
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("anthropic-version"))
        .count();
    assert_eq!(version_count, 1);

    // 3. POST /v1/messages/count_tokens 零拷贝直通
    fx.http.push(Reply::json(200, &json!({"input_tokens": 42})));
    let cresp = fx
        .inference(
            "anthropic",
            json!({}),
            "/v1/messages/count_tokens",
            &[("anthropic-beta", "token-counting-2024-11-01")],
            br#"{"model":"claude-sonnet-4-6","messages":[]}"#,
        )
        .await
        .expect("count_tokens");
    assert_eq!(cresp.status, 200);
    assert!(String::from_utf8_lossy(&cresp.body).contains("42"));
    let sent3 = &fx.http.sent()[2];
    assert_eq!(
        sent3.url,
        "https://api.anthropic.com/v1/messages/count_tokens"
    );
    assert_eq!(sent3.header("x-api-key"), Some("sk-ant-live-1"));
    assert_eq!(sent3.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        sent3.header("anthropic-beta"),
        Some("token-counting-2024-11-01")
    );

    // 4. 非 POST 方法与白名单外路径必须拒绝且不发出任何 HTTP 请求
    let sent_before = fx.http.sent().len();
    let get_err = fx
        .inference_with_method("GET", "anthropic", json!({}), "/v1/messages", &[], b"")
        .await
        .expect_err("GET must fail");
    assert_eq!(get_err.code, ErrorCode::InvalidInput);

    for bad_path in [
        "/v1/chat/completions",
        "/v1/responses",
        "/v1/models",
        "/v1/messages/../models",
    ] {
        let err = fx
            .inference("anthropic", json!({}), bad_path, &[], br#"{}"#)
            .await
            .expect_err(bad_path);
        assert_eq!(err.code, ErrorCode::InvalidInput, "{bad_path} 应被拒绝");
    }
    assert_eq!(fx.http.sent().len(), sent_before);
}

#[tokio::test]
async fn stage4_models_reasoning_web_search_allowlist_and_test_connection() {
    let fx = Fixture::with_settings(&[("anthropic", "sk-ant-live-1")], json!({}));

    let upstream_models = json!({
        "data": [
            {"id": "claude-opus-4-7", "display_name": "Claude Opus 4.7", "type": "model"},
            {"id": "claude-sonnet-4-6", "display_name": "Claude Sonnet 4.6", "type": "model"},
            {"id": "claude-3-5-haiku-20241022", "display_name": "Claude 3.5 Haiku", "type": "model"}
        ]
    });
    fx.http.push(Reply::json(200, &upstream_models));
    let models = fx
        .provider("models", json!({"provider-id": "anthropic", "cred": {}}))
        .await
        .expect("models");
    let arr = models.as_array().expect("array");
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["id"], "claude-opus-4-7");
    assert_eq!(arr[0]["name"], "Claude Opus 4.7");
    assert_eq!(arr[0]["protocols"], json!(["anthropic"]));
    assert_eq!(arr[0]["capabilities"]["reasoning"], true);
    assert_eq!(
        arr[0]["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    assert_eq!(
        arr[0]["web_search"],
        json!({
            "protocols": ["anthropic"],
            "with_function_tools": true,
            "quirks": [],
        })
    );
    assert_eq!(arr[1]["capabilities"]["reasoning"], true);
    assert_eq!(
        arr[1]["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );
    assert_eq!(arr[2]["capabilities"]["reasoning"], false);

    let req = &fx.http.sent()[0];
    assert_eq!(req.method, "GET");
    assert_eq!(req.url, "https://api.anthropic.com/v1/models?limit=1000");
    assert_eq!(req.header("x-api-key"), Some("sk-ant-live-1"));
    assert_eq!(req.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(req.header("accept"), Some("application/json"));

    // 白名单过滤 + test_connection 动作
    fx.set_settings("default", json!({"models": ["claude-sonnet-4-6"]}));
    fx.http.push(Reply::json(200, &upstream_models));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {"action": "test_connection"}}),
        )
        .await
        .expect("test_connection");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["provider_id"], "anthropic");
    assert_eq!(tested["models_count"], 1);

    // 未知动作返回 unsupported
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
async fn stage4_keypool_reporting_on_errors_and_blank_key() {
    // 1. 401 标记失效并摘除，随后切换到第二把健康 Key
    let fx = Fixture::new(&[("anthropic", "sk-ant-bad"), ("anthropic", "sk-ant-good")]);
    fx.http.push(Reply::json(
        401,
        &json!({"type": "error", "error": {"type": "authentication_error"}}),
    ));
    let r1 = fx
        .inference("anthropic", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("401 passthrough");
    assert_eq!(r1.status, 401);
    assert_eq!(
        fx.health("anthropic"),
        vec![Health::Invalid, Health::Healthy]
    );

    fx.http.push(Reply::json(200, &json!({"id": "msg_ok"})));
    let r2 = fx
        .inference("anthropic", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("failover key");
    assert_eq!(r2.status, 200);
    assert_eq!(fx.http.sent()[1].header("x-api-key"), Some("sk-ant-good"));

    // 2. 传输层超时上报 transient-error，不拉黑 Key
    fx.http
        .push_error(PluginError::new(ErrorCode::Timeout, "upstream timeout"));
    let err = fx
        .inference("anthropic", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect_err("timeout");
    assert_eq!(err.code, ErrorCode::Timeout);
    assert_eq!(
        fx.health("anthropic"),
        vec![Health::Invalid, Health::Healthy]
    );

    // 3. 429 限流在 models 上返回 quota-exhausted 且保留 Retry-After
    fx.http
        .push(Reply::json(429, &json!({"type": "error"})).with_header("retry-after", "30"));
    let rl = fx
        .provider("models", json!({"provider-id": "anthropic", "cred": {}}))
        .await
        .expect_err("rate limited");
    assert_eq!(rl.code, ErrorCode::QuotaExhausted);

    // 4. 空白 Key 在发出 HTTP 前就被拦截并标记 Dead
    let blank_fx = Fixture::new(&[("anthropic", "   ")]);
    let blank_err = blank_fx
        .inference("anthropic", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect_err("blank key");
    assert_eq!(blank_err.code, ErrorCode::Unauthorized);
    assert!(blank_fx.http.sent().is_empty());
    assert_eq!(blank_fx.health("anthropic"), vec![Health::Invalid]);
}
