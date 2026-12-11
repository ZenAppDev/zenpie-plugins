//! `provider-qwen` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_host::bus::ErrorCode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_all_five_qwen_providers_and_seed_fallback() {
    let fx = Fixture::new(&[
        ("qwen-cn", "sk-qwen-cn"),
        ("qwen-global", "sk-qwen-global"),
        ("bailian-token-plan", "sk-bailian-plan"),
        ("qwen-token-plan", "sk-qwen-plan"),
        ("alibaba-token-plan", "sk-alibaba-plan"),
    ]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed.as_array().expect("arr").len(), 5);
    assert_eq!(listed[0]["quota_supported"], false);

    fx.http.push(Reply::json(200, &json!({"data": []})));
    fx.http.push(Reply::json(200, &json!({"results": []})));
    fx.http.push(Reply::json(200, &json!({"ok": true})));
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));

    fx.inference("qwen-cn", json!({}), "/v1/embeddings", &[], b"{}")
        .await
        .expect("cn embeddings");
    fx.inference("qwen-cn", json!({}), "/v1/rerank", &[], b"{}")
        .await
        .expect("cn rerank");
    fx.inference("bailian-token-plan", json!({}), "/v1/systemone", &[], b"{}")
        .await
        .expect("bailian systemone");
    fx.inference("alibaba-token-plan", json!({}), "/v1/messages", &[], b"{}")
        .await
        .expect("alibaba messages");

    let sent = fx.http.sent();
    assert_eq!(
        sent[0].url,
        "https://dashscope.aliyuncs.com/compatible-mode/v1/embeddings"
    );
    assert_eq!(
        sent[1].url,
        "https://dashscope.aliyuncs.com/compatible-mode/v1/rerank"
    );
    assert_eq!(
        sent[2].url,
        "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1/systemone"
    );
    assert_eq!(
        sent[3].url,
        "https://token-plan.ap-southeast-1.maas.aliyuncs.com/apps/anthropic/v1/messages"
    );
    assert_eq!(sent[3].header("x-api-key"), Some("sk-alibaba-plan"));

    // Token Plan 404 回退到 alibabaPlanModels 种子目录
    fx.http.push(Reply::raw(404, &[b"not found"]));
    let models = fx
        .provider("models", json!({"provider-id": "alibaba-token-plan"}))
        .await
        .expect("plan seed");
    assert!(!models.as_array().expect("arr").is_empty());

    // DashScope 视频任务创建、轮询与视频流直通
    fx.http.push(Reply::json(
        200,
        &json!({"output": {"task_id": "ds-1", "task_status": "PENDING"}}),
    ));
    let vc = fx
        .inference(
            "qwen-cn",
            json!({}),
            "/v1/videos",
            &[],
            br#"{"model":"wan2.1-t2v-turbo","prompt":"clouds","seconds":5}"#,
        )
        .await
        .expect("video create");
    let vc_v: serde_json::Value = serde_json::from_slice(&vc.body).expect("json");
    assert_eq!(vc_v["id"], "ds-1");
    assert_eq!(vc_v["status"], "queued");
    assert_eq!(
        fx.http
            .sent()
            .last()
            .expect("last")
            .header("x-dashscope-async"),
        Some("enable")
    );

    fx.http.push(Reply::json(
        200,
        &json!({
            "output": {
                "task_id": "ds-1",
                "task_status": "SUCCEEDED",
                "video_url": "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/a.mp4"
            }
        }),
    ));
    fx.http.push(Reply::ok(b"QWENMP4".to_vec()));
    let content = fx
        .inference_with_method(
            "GET",
            "qwen-cn",
            json!({}),
            "/v1/videos/ds-1/content",
            &[],
            b"",
        )
        .await
        .expect("video content");
    assert_eq!(content.status, 200);
    assert_eq!(content.body, b"QWENMP4");

    // 不支持 quota
    let q_err = fx
        .provider("quota", json!({"provider-id": "qwen-cn"}))
        .await
        .expect_err("unsupported quota");
    assert_eq!(q_err.code, ErrorCode::Unsupported);
}
