//! `provider-xai` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_all_protocols_and_populates_web_search_quirk() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "xai");
    assert_eq!(listed[0]["quota_supported"], false);

    let fx = Fixture::new(&[("xai", "xai-test-key-1")]);

    // OpenAI Responses
    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let r = fx
        .inference(
            "xai",
            json!({}),
            "/v1/responses",
            &[("authorization", "Bearer local")],
            br#"{"model":"grok-4","input":"hi"}"#,
        )
        .await
        .expect("responses");
    assert_eq!(r.status, 200);
    assert_eq!(fx.http.sent()[0].url, "https://api.x.ai/v1/responses");
    assert_eq!(
        fx.http.sent()[0].header("authorization"),
        Some("Bearer xai-test-key-1")
    );

    // Anthropic Messages
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let m = fx
        .inference("xai", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("messages");
    assert_eq!(m.status, 200);
    assert_eq!(fx.http.sent()[1].url, "https://api.x.ai/v1/messages");
    assert_eq!(
        fx.http.sent()[1].header("x-api-key"),
        Some("xai-test-key-1")
    );

    // Models with web_search metadata + Grok Imagine media models
    fx.http.push(Reply::json(
        200,
        &json!({"data": [
            {"id": "grok-4"},
            {"id": "grok-imagine-image"},
            {"id": "grok-imagine-video"}
        ]}),
    ));
    let models = fx
        .provider("models", json!({"provider-id": "xai", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(
        models[0]["web_search"]["quirks"],
        json!(["omit_include_sources"])
    );
    assert_eq!(models[1]["protocols"], json!(["images"]));
    assert_eq!(models[2]["protocols"], json!(["videos"]));

    // Grok Imagine image generation & video create/poll/content
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"b64_json": "iVBORw0KGgo="}]}),
    ));
    let img = fx
        .inference(
            "xai",
            json!({}),
            "/v1/images/generations",
            &[],
            br#"{"model":"grok-imagine-image","prompt":"starship"}"#,
        )
        .await
        .expect("xai image");
    assert_eq!(img.status, 200);
    let img_v: serde_json::Value = serde_json::from_slice(&img.body).expect("json");
    assert_eq!(img_v["data"][0]["mime_type"], "image/png");

    fx.http
        .push(Reply::json(200, &json!({"request_id": "xv-1"})));
    let vc = fx
        .inference(
            "xai",
            json!({}),
            "/v1/videos",
            &[],
            br#"{"model":"grok-imagine-video","prompt":"orbit"}"#,
        )
        .await
        .expect("xai video create");
    let vc_v: serde_json::Value = serde_json::from_slice(&vc.body).expect("json");
    assert_eq!(vc_v["id"], "xv-1");
    assert_eq!(vc_v["status"], "queued");

    fx.http.push(Reply::json(
        200,
        &json!({"status": "done", "video": {"url": "https://vidgen.x.ai/v.mp4", "duration": 5}}),
    ));
    fx.http.push(Reply::ok(b"XAIMP4".to_vec()));
    let content = fx
        .inference_with_method("GET", "xai", json!({}), "/v1/videos/xv-1/content", &[], b"")
        .await
        .expect("xai video content");
    assert_eq!(content.status, 200);
    assert_eq!(content.body, b"XAIMP4");
}
