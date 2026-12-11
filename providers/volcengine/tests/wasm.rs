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
    assert!(arr.iter().any(|m| m["id"] == "doubao-seedream-5-0-260128" && m["protocols"] == json!(["images"])));
    assert!(arr.iter().any(
        |m| m["id"] == "doubao-seedance-1-0-pro-250528" && m["protocols"] == json!(["videos"])
    ));

    // 规范媒体路由：生图、创建视频、查询状态与视频流直通
    fx.http.push(Reply::json(
        200,
        &json!({"model": "doubao-seedream-5-0-260128", "data": [{"b64_json": "iVBORw0KGgo="}]}),
    ));
    let img = fx
        .inference(
            "volcengine",
            json!({}),
            "/v1/images/generations",
            &[],
            br#"{"model":"doubao-seedream-5-0-260128","prompt":"cat"}"#,
        )
        .await
        .expect("images");
    assert_eq!(img.status, 200);
    let img_v: serde_json::Value = serde_json::from_slice(&img.body).expect("json");
    assert_eq!(img_v["data"][0]["mime_type"], "image/png");

    fx.http.push(Reply::json(200, &json!({"id": "cgt-vid-1"})));
    let vcreate = fx
        .inference(
            "volcengine",
            json!({}),
            "/v1/videos",
            &[],
            br#"{"model":"doubao-seedance-1-0-pro-250528","prompt":"waves","seconds":5}"#,
        )
        .await
        .expect("videos create");
    let vc_v: serde_json::Value = serde_json::from_slice(&vcreate.body).expect("json");
    assert_eq!(vc_v["id"], "cgt-vid-1");
    assert_eq!(vc_v["status"], "queued");

    fx.http.push(Reply::json(
        200,
        &json!({
            "id": "cgt-vid-1",
            "status": "succeeded",
            "content": {"video_url": "https://ark-content-generation-cn-beijing.tos-cn-beijing.volces.com/out.mp4"}
        }),
    ));
    let vpoll = fx
        .inference_with_method(
            "GET",
            "volcengine",
            json!({}),
            "/v1/videos/cgt-vid-1",
            &[],
            b"",
        )
        .await
        .expect("videos poll");
    let vp_v: serde_json::Value = serde_json::from_slice(&vpoll.body).expect("json");
    assert_eq!(vp_v["status"], "completed");

    fx.http.push(Reply::json(
        200,
        &json!({
            "id": "cgt-vid-1",
            "status": "succeeded",
            "content": {"video_url": "https://ark-content-generation-cn-beijing.tos-cn-beijing.volces.com/out.mp4"}
        }),
    ));
    fx.http.push(Reply::ok(b"MP4BYTES".to_vec()));
    let vcontent = fx
        .inference_with_method(
            "GET",
            "volcengine",
            json!({}),
            "/v1/videos/cgt-vid-1/content",
            &[],
            b"",
        )
        .await
        .expect("videos content");
    assert_eq!(vcontent.status, 200);
    assert_eq!(vcontent.body, b"MP4BYTES");

    // 不支持 quota
    let q_err = fx
        .provider("quota", json!({"provider-id": "volcengine"}))
        .await
        .expect_err("unsupported quota");
    assert_eq!(q_err.code, ErrorCode::Unsupported);
}
