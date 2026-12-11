//! `provider-volcengine` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_host::bus::ErrorCode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_volcengine_coding_agent_and_payg() {
    let fx = Fixture::new(&[
        ("volcengine-coding", "sk-ark-coding"),
        ("volcengine-agent", "sk-ark-agent"),
        ("volcengine", "sk-ark-payg"),
    ]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().expect("arr").len(), 3);
    assert_eq!(listed[0]["quota_supported"], false);

    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    fx.http.push(Reply::json(200, &json!({"data": []})));

    fx.inference("volcengine-coding", json!({}), "/v1/responses", &[], b"{}")
        .await
        .expect("coding responses");
    fx.inference("volcengine-agent", json!({}), "/v1/messages", &[], b"{}")
        .await
        .expect("agent messages");
    fx.inference("volcengine", json!({}), "/v1/embeddings", &[], b"{}")
        .await
        .expect("payg embeddings");

    let sent = fx.http.sent();
    assert_eq!(
        sent[0].url,
        "https://ark.cn-beijing.volces.com/api/coding/v3/responses"
    );
    assert_eq!(
        sent[1].url,
        "https://ark.cn-beijing.volces.com/api/plan/v1/messages"
    );
    assert_eq!(sent[1].header("x-api-key"), Some("sk-ark-agent"));
    assert_eq!(
        sent[2].url,
        "https://ark.cn-beijing.volces.com/api/v3/embeddings"
    );

    // Coding Plan 404 回退到 arkPlanModels + arkPlanImages
    fx.http.push(Reply::raw(404, &[b"not found"]));
    let models = fx
        .provider("models", json!({"provider-id": "volcengine-coding"}))
        .await
        .expect("plan seed");
    let arr = models.as_array().expect("arr");
    assert!(arr.iter().any(|m| m["id"] == "ark-code-latest"));
    assert!(arr.iter().any(|m| m["id"] == "doubao-seedream-5-0-260128"));

    // 不支持 quota
    let q_err = fx
        .provider("quota", json!({"provider-id": "volcengine"}))
        .await
        .expect_err("unsupported quota");
    assert_eq!(q_err.code, ErrorCode::Unsupported);
}
