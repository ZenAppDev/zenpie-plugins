//! `provider-zenmux` 生图 / 视频模型分类与 Nano Banana 调用真实 `wasmi` 端到端测试。

use serde_json::{Value, json};
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

const BUILDER: &str = "zenmux-builder";
const BUILDER_KEY: &str = "sk-subs-1";

fn args(id: &str) -> Value {
    json!({"provider-id": id, "cred": {"pool": id}})
}

#[tokio::test]
async fn zenmux_classifies_nano_banana_and_media_models_and_translates_vertex_image_calls() {
    let fx = Fixture::new(&[(BUILDER, BUILDER_KEY)]);

    fx.http.push(Reply::json(
        200,
        &json!({
            "data": [
                {
                    "id": "google/gemini-nano-banana-3",
                    "architecture": {"output_modalities": ["text", "image"]},
                    "context_length": 65536
                },
                {
                    "id": "openai/gpt-image-1",
                    "output_modalities": ["image"]
                },
                {
                    "id": "kuaishou/kling-v2",
                    "output_modalities": ["video"]
                }
            ]
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "success": true,
            "data": [
                {
                    "slug": "google/gemini-nano-banana-3",
                    "name": "Google: Gemini Nano Banana 3",
                    "endpoints": [{"suitable_api": "gemini"}]
                }
            ]
        }),
    ));

    let models = fx.provider("models", args(BUILDER)).await.expect("models");
    let arr = models.as_array().expect("models array");
    assert_eq!(arr.len(), 3);

    let banana = arr
        .iter()
        .find(|m| m["id"] == "google/gemini-nano-banana-3")
        .expect("nano banana");
    assert_eq!(banana["protocols"], json!(["gemini"]));
    assert_eq!(
        banana["capabilities"]["output_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(banana["capabilities"]["output"]["image"], true);

    let gpt_img = arr
        .iter()
        .find(|m| m["id"] == "openai/gpt-image-1")
        .expect("gpt-image-1");
    assert_eq!(gpt_img["protocols"], json!(["images"]));
    assert_eq!(
        gpt_img["capabilities"]["output_modalities"],
        json!(["image"])
    );
    assert_eq!(gpt_img["capabilities"]["output"]["image"], true);

    let kling = arr
        .iter()
        .find(|m| m["id"] == "kuaishou/kling-v2")
        .expect("kling-v2");
    assert_eq!(kling["protocols"], json!(["videos"]));
    assert_eq!(kling["capabilities"]["output_modalities"], json!(["video"]));
    assert_eq!(kling["capabilities"]["output"]["video"], true);

    // 2. Calling /v1/images/generations with google/gemini-nano-banana-3 translates to Vertex :generateContent
    fx.http.push(Reply::json(
        200,
        &json!({
            "candidates": [{
                "content": {
                    "parts": [
                        {"text": "A cute banana"},
                        {"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo="}}
                    ]
                }
            }]
        }),
    ));
    let req_bytes = serde_json::to_vec(&json!({
        "model": "google/gemini-nano-banana-3",
        "prompt": "Draw a banana",
        "size": "1024x1024",
        "response_format": "b64_json"
    }))
    .unwrap();
    let resp = fx
        .inference(
            BUILDER,
            json!({}),
            "/v1/images/generations",
            &[("content-type", "application/json")],
            &req_bytes,
        )
        .await
        .expect("image call");
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(&resp.body).expect("json resp");
    assert_eq!(body["model"], "google/gemini-nano-banana-3");
    assert_eq!(body["data"][0]["b64_json"], "iVBORw0KGgo=");
    assert_eq!(body["data"][0]["mime_type"], "image/png");
    assert_eq!(body["data"][0]["revised_prompt"], "A cute banana");

    let sent = fx.http.sent();
    let last_req = sent.last().expect("vertex request");
    assert_eq!(
        last_req.url,
        "https://zenmux.ai/api/vertex-ai/v1/publishers/google/models/gemini-nano-banana-3:generateContent"
    );
    assert_eq!(
        last_req
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .count(),
        1,
        "content-type must not be duplicated"
    );
    let sent_body: Value = serde_json::from_slice(&last_req.body).expect("sent json");
    assert_eq!(
        sent_body["generationConfig"]["responseModalities"],
        json!(["TEXT", "IMAGE"])
    );
}
