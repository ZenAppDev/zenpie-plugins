//! `provider-siliconflow` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_core::Health;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_cn_global_rerank_and_quota_retired_gracefully() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().expect("arr").len(), 2);
    assert_eq!(listed[0]["id"], "siliconflow-cn");
    assert_eq!(listed[1]["id"], "siliconflow-global");

    let fx = Fixture::new(&[
        ("siliconflow-cn", "sk-sf-cn-1"),
        ("siliconflow-global", "sk-sf-gl-1"),
    ]);

    // CN rerank
    fx.http.push(Reply::json(200, &json!({"results": []})));
    let r = fx
        .inference(
            "siliconflow-cn",
            json!({}),
            "/v1/rerank",
            &[("authorization", "Bearer local")],
            br#"{"model":"BAAI/bge-reranker-v2-m3","query":"q","documents":[]}"#,
        )
        .await
        .expect("rerank");
    assert_eq!(r.status, 200);
    assert_eq!(
        fx.http.sent()[0].url,
        "https://api.siliconflow.cn/v1/rerank"
    );
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer sk-sf-cn-1")
    );

    // Global embeddings
    fx.http.push(Reply::json(200, &json!({"data": []})));
    let e = fx
        .inference(
            "siliconflow-global",
            json!({}),
            "/v1/embeddings",
            &[],
            br#"{"model":"BAAI/bge-m3","input":"hi"}"#,
        )
        .await
        .expect("embeddings");
    assert_eq!(e.status, 200);
    assert_eq!(
        fx.http.sent()[1].url,
        "https://api.siliconflow.com/v1/embeddings"
    );

    // Live quota (CN)
    fx.http.push(Reply::json(
        200,
        &json!({"code": 20000, "status": true, "data": {"totalBalance": "88.40"}}),
    ));
    let q = fx
        .provider(
            "quota",
            json!({"provider-id": "siliconflow-cn", "cred": {}}),
        )
        .await
        .expect("quota");
    assert_eq!(q["currency"], "CNY");
    assert_eq!(q["balance"], 88.4);
    assert_eq!(q["display"], "¥88.40");

    // Retired endpoint (HTTP 410 / code 20092) keeps key healthy and returns unsupported
    fx.http.push(Reply::json(
        410,
        &json!({"code": 20092, "message": "deprecated"}),
    ));
    let retired = fx
        .provider(
            "quota",
            json!({"provider-id": "siliconflow-global", "cred": {}}),
        )
        .await
        .expect("retired should return unsupported");
    assert_eq!(retired["status"], "unsupported");
    assert!(
        retired["message"]
            .as_str()
            .is_some_and(|m| m.contains("cloud.siliconflow.com"))
    );
    let gl_snap = fx
        .pools
        .snapshot("provider-siliconflow", "siliconflow-global");
    assert_eq!(gl_snap[0].health(), Health::Healthy);
}
