//! `provider-ollama` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_host::bus::ErrorCode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_zero_auth_lan_cloud_and_loopback_guard_work() {
    // 1. 局域网 RFC1918 无 Key 零认证推理与 /api/tags 模型发现
    let fx = Fixture::with_settings(&[], json!({ "base_url": "http://192.168.1.50:11434" }));
    fx.grant_hosts(&["192.168.1.50"]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "ollama");
    assert_eq!(listed[0]["auth"], json!(["none", "api_key"]));

    fx.http.push(Reply::json(
        200,
        &json!({"choices": [{"message": {"content": "lan hi"}}]}),
    ));
    let resp = fx
        .inference(
            "ollama",
            json!({}),
            "/v1/chat/completions",
            &[("authorization", "Bearer client-token-must-strip")],
            br#"{"model":"llama3.2:latest","messages":[]}"#,
        )
        .await
        .expect("lan chat");
    assert_eq!(resp.status, 200);
    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "http://192.168.1.50:11434/v1/chat/completions");
    assert_eq!(sent[0].header("authorization"), None);

    // /api/tags via test_connection action
    fx.http.push(Reply::json(
        200,
        &json!({"models": [{"name": "llama3.2:latest"}, {"name": "deepseek-r1:14b"}]}),
    ));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_connection" } }),
        )
        .await
        .expect("test_connection");
    assert_eq!(tested["models_count"], 2);
    assert_eq!(fx.http.sent()[1].url, "http://192.168.1.50:11434/api/tags");

    // 2. 默认 Ollama Cloud（无需额外 grant_hosts）+ 可选 API Key
    let cloud = Fixture::new(&[("ollama", "ollama-cloud-key-1")]);
    cloud
        .http
        .push(Reply::json(200, &json!({"id": "msg_cloud"})));
    let cloud_resp = cloud
        .inference("ollama", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("cloud messages");
    assert_eq!(cloud_resp.status, 200);
    let cloud_sent = cloud.http.sent();
    assert_eq!(cloud_sent[0].url, "https://ollama.com/v1/messages");
    assert_eq!(
        cloud_sent[0].header("x-api-key"),
        Some("ollama-cloud-key-1")
    );
    assert_eq!(
        cloud_sent[0].header("anthropic-version"),
        Some("2023-06-01")
    );

    // 3. 显式授权后的 127.0.0.1 回环可正常免密访问，未授权时拒绝；云元数据危险地址即使授权仍被宿主 SSRF 拦截
    let loopback = Fixture::with_settings(&[], json!({ "base_url": "http://127.0.0.1:11434" }));
    let ungranted = loopback
        .inference("ollama", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect_err("ungranted loopback must be denied");
    assert_eq!(ungranted.code, ErrorCode::CapabilityDenied);

    loopback.grant_hosts(&["127.0.0.1"]);
    loopback.http.push(Reply::json(
        200,
        &json!({"choices": [{"message": {"content": "loopback hi"}}]}),
    ));
    let lb_resp = loopback
        .inference("ollama", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect("granted loopback should succeed");
    assert_eq!(lb_resp.status, 200);
    assert_eq!(
        loopback.http.sent()[0].url,
        "http://127.0.0.1:11434/v1/chat/completions"
    );
    let ui = loopback
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("describe");
    assert_eq!(ui["status"]["tone"], "ok");

    let metadata =
        Fixture::with_settings(&[], json!({ "base_url": "http://169.254.169.254:11434" }));
    metadata.grant_hosts(&["169.254.169.254"]);
    let err = metadata
        .inference("ollama", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect_err("cloud metadata address must be denied by host SSRF guard");
    assert_eq!(err.code, ErrorCode::CapabilityDenied);
}
