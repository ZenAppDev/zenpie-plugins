//! `provider-gemini` 真实 `wasmi` 端到端测试。

use std::time::Duration;

use serde_json::{Value, json};
use zenpie_core::Health;
use zenpie_host::bus::ErrorCode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_list_providers_unsupported_ops_and_native_openai_routing() {
    let empty = Fixture::new(&[]);
    let listed = empty
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    let arr = listed.as_array().expect("providers array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], "gemini");
    assert_eq!(arr[0]["name"], "Google Gemini");
    assert_eq!(arr[0]["kind"], "gemini");
    assert_eq!(arr[0]["protocols"], json!(["gemini", "openai"]));
    assert_eq!(arr[0]["auth"], json!(["api_key"]));
    assert_eq!(arr[0]["quota_supported"], false);
    assert_eq!(
        arr[0]["default_base_url"],
        "https://generativelanguage.googleapis.com"
    );
    assert!(arr[0].get("endpoint").is_none());
    assert_eq!(arr[0]["brand_label"], "Google Gemini");
    assert_eq!(arr[0]["short_label"], "Gemini");
    assert_eq!(arr[0]["key_prefixes"], json!(["AIza"]));

    for op in ["authorize", "finish", "refresh", "quota"] {
        let err = empty
            .provider(op, json!({"provider-id": "gemini", "cred": {}}))
            .await
            .expect_err("unsupported");
        assert_eq!(err.code, ErrorCode::Unsupported, "{op} 应返回 unsupported");
    }

    let ui = empty
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("ui-decl describe");
    assert_eq!(ui["layout"], "form_settings");

    let fx = Fixture::with_settings(&[("gemini", "AIza-live-1")], json!({}));

    // 1. Gemini 原生 :generateContent / :streamGenerateContent?alt=sse / :countTokens
    fx.http
        .push(Reply::json(200, &json!({"candidates": [{"index": 0}]})));
    let native_resp = fx
        .inference(
            "gemini",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:generateContent",
            &[
                ("authorization", "Bearer zpk_gateway"),
                ("x-goog-api-key", "zpk_gateway"),
                ("user-agent", "gemini-cli/0.1.0"),
                ("x-goog-api-client", "genai-js/0.24.0"),
            ],
            br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
        )
        .await
        .expect("native generateContent");
    assert_eq!(native_resp.status, 200);

    fx.http.push(Reply::sse(&[
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]}}]}\n\n",
    ]));
    let sse_resp = fx
        .inference(
            "gemini",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
            &[("user-agent", "gemini-cli/0.1.0")],
            br#"{"contents":[]}"#,
        )
        .await
        .expect("native streamGenerateContent");
    assert_eq!(sse_resp.status, 200);
    assert!(String::from_utf8_lossy(&sse_resp.body).contains("candidates"));

    fx.http.push(Reply::json(200, &json!({"totalTokens": 42})));
    let count_resp = fx
        .inference(
            "gemini",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:countTokens",
            &[],
            br#"{"contents":[]}"#,
        )
        .await
        .expect("native countTokens");
    assert_eq!(count_resp.status, 200);

    // 2. OpenAI 兼容 /v1/chat/completions 与 /v1/embeddings
    fx.http.push(Reply::json(
        200,
        &json!({"choices": [{"message": {"content": "hello"}}]}),
    ));
    let chat_resp = fx
        .inference(
            "gemini",
            json!({}),
            "/v1/chat/completions",
            &[
                ("authorization", "Bearer zpk_gateway"),
                ("user-agent", "openai-sdk/1.0"),
            ],
            br#"{"model":"gemini-2.5-pro","messages":[]}"#,
        )
        .await
        .expect("openai chat");
    assert_eq!(chat_resp.status, 200);

    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"embedding": [0.1, 0.2]}]}),
    ));
    let emb_resp = fx
        .inference(
            "gemini",
            json!({}),
            "/v1/embeddings",
            &[],
            br#"{"model":"text-embedding-004","input":"hello"}"#,
        )
        .await
        .expect("openai embeddings");
    assert_eq!(emb_resp.status, 200);

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 5);

    assert_eq!(
        sent[0].url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
    );
    assert_eq!(sent[0].header("x-goog-api-key"), Some("AIza-live-1"));
    assert_eq!(sent[0].header("authorization"), None);
    assert_eq!(sent[0].header("user-agent"), Some("gemini-cli/0.1.0"));
    assert_eq!(sent[0].header("x-goog-api-client"), Some("genai-js/0.24.0"));

    assert_eq!(
        sent[1].url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(sent[1].header("x-goog-api-key"), Some("AIza-live-1"));

    assert_eq!(
        sent[2].url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:countTokens"
    );
    assert_eq!(sent[2].header("x-goog-api-key"), Some("AIza-live-1"));

    assert_eq!(
        sent[3].url,
        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
    );
    assert_eq!(sent[3].header("authorization"), Some("Bearer AIza-live-1"));
    assert_eq!(sent[3].header("x-goog-api-key"), None);
    assert_eq!(sent[3].header("user-agent"), Some("openai-sdk/1.0"));

    assert_eq!(
        sent[4].url,
        "https://generativelanguage.googleapis.com/v1beta/openai/embeddings"
    );
    assert_eq!(sent[4].header("authorization"), Some("Bearer AIza-live-1"));

    // 3. 拒绝非法方法与未支持路径
    for (method, path) in [
        ("GET", "/v1/chat/completions"),
        ("POST", "/v1/responses"),
        ("POST", "/v1/videos/op1"),
        ("GET", "/v1/videos/../evil"),
        ("DELETE", "/v1beta/models/gemini-2.5-pro"),
    ] {
        let err = fx
            .inference_with_method(method, "gemini", json!({}), path, &[], b"{}")
            .await
            .expect_err("应拒绝非法方法或路径");
        assert_eq!(err.code, ErrorCode::InvalidInput, "{method} {path}");
    }
    assert_eq!(fx.http.sent().len(), 5, "非法请求不应发往上游");
}

#[tokio::test]
async fn stage4_media_routes_cover_imagen_nano_banana_and_veo_lifecycle() {
    let fx = Fixture::with_settings(&[("gemini", "AIza-media-1")], json!({}));

    // 1. Imagen :predict
    fx.http.push(Reply::json(
        200,
        &json!({
            "predictions": [{
                "bytesBase64Encoded": "iVBORw0KGgo=",
                "mimeType": "image/png",
                "prompt": "revised red panda"
            }]
        }),
    ));
    let img_resp = fx
        .inference(
            "gemini",
            json!({}),
            "/v1/images/generations",
            &[],
            br#"{"model":"imagen-3.0-generate-002","prompt":"red panda","size":"1280x720","n":1}"#,
        )
        .await
        .expect("imagen generations");
    assert_eq!(img_resp.status, 200);
    let img_json: Value = serde_json::from_slice(&img_resp.body).expect("json");
    assert_eq!(img_json["model"], "imagen-3.0-generate-002");
    assert_eq!(img_json["data"][0]["b64_json"], "iVBORw0KGgo=");
    assert_eq!(img_json["data"][0]["revised_prompt"], "revised red panda");

    // 2. Nano Banana :generateContent (image edit)
    fx.http.push(Reply::json(
        200,
        &json!({
            "candidates": [{
                "content": {
                    "parts": [
                        {"inlineData": {"mimeType": "image/png", "data": "QUFB"}},
                        {"text": "edited golden banana"}
                    ]
                }
            }]
        }),
    ));
    let nb_resp = fx
        .inference(
            "gemini",
            json!({}),
            "/v1/images/edits",
            &[],
            br#"{"model":"google/gemini-nano-banana-3","prompt":"make it golden","resolution":"2K","images":[{"image_url":"data:image/png;base64,BBBB"}]}"#,
        )
        .await
        .expect("nano banana edit");
    assert_eq!(nb_resp.status, 200);
    let nb_json: Value = serde_json::from_slice(&nb_resp.body).expect("json");
    assert_eq!(nb_json["data"][0]["b64_json"], "QUFB");
    assert_eq!(nb_json["data"][0]["revised_prompt"], "edited golden banana");

    // 3. Veo create (:predictLongRunning) -> status -> zero-copy content download
    fx.http.push(Reply::json(
        200,
        &json!({"name": "models/veo-2.0-generate-001/operations/op-99"}),
    ));
    let create_resp = fx
        .inference(
            "gemini",
            json!({}),
            "/v1/videos",
            &[],
            br#"{"model":"veo-2.0-generate-001","prompt":"sunset waves","seconds":5,"size":"1280x720"}"#,
        )
        .await
        .expect("veo create");
    assert_eq!(create_resp.status, 200);
    let create_json: Value = serde_json::from_slice(&create_resp.body).expect("json");
    assert_eq!(
        create_json["id"],
        "models/veo-2.0-generate-001/operations/op-99"
    );
    assert_eq!(create_json["status"], "queued");

    let op_encoded = "models%2Fveo-2.0-generate-001%2Foperations%2Fop-99";
    fx.http.push(Reply::json(
        200,
        &json!({
            "name": "models/veo-2.0-generate-001/operations/op-99",
            "done": true,
            "response": {
                "generateVideoResponse": {
                    "generatedSamples": [{
                        "video": {"uri": "https://generativelanguage.googleapis.com/v1beta/files/vid99:download"}
                    }]
                }
            }
        }),
    ));
    let status_resp = fx
        .inference_with_method(
            "GET",
            "gemini",
            json!({}),
            &format!("/v1/videos/{op_encoded}"),
            &[],
            b"",
        )
        .await
        .expect("veo status");
    assert_eq!(status_resp.status, 200);
    let status_json: Value = serde_json::from_slice(&status_resp.body).expect("json");
    assert_eq!(status_json["status"], "completed");

    // content download: poll + binary stream with alt=media, Range, x-goog-api-key
    fx.http.push(Reply::json(
        200,
        &json!({
            "name": "models/veo-2.0-generate-001/operations/op-99",
            "done": true,
            "response": {
                "generateVideoResponse": {
                    "generatedSamples": [{
                        "video": {"uri": "https://generativelanguage.googleapis.com/v1beta/files/vid99:download"}
                    }]
                }
            }
        }),
    ));
    fx.http
        .push(Reply::raw(206, &[b"MP4BYTES"]).with_header("content-type", "video/mp4"));
    let content_resp = fx
        .inference_with_method(
            "GET",
            "gemini",
            json!({}),
            &format!("/v1/videos/{op_encoded}/content"),
            &[("range", "bytes=0-7")],
            b"",
        )
        .await
        .expect("veo content");
    assert_eq!(content_resp.status, 206);
    assert_eq!(content_resp.body, b"MP4BYTES");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 6);
    assert_eq!(
        sent[0].url,
        "https://generativelanguage.googleapis.com/v1beta/models/imagen-3.0-generate-002:predict"
    );
    assert_eq!(sent[0].header("x-goog-api-key"), Some("AIza-media-1"));
    assert_eq!(
        sent[1].url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-nano-banana-3:generateContent"
    );
    assert_eq!(sent[1].header("x-goog-api-key"), Some("AIza-media-1"));
    assert_eq!(
        sent[2].url,
        "https://generativelanguage.googleapis.com/v1beta/models/veo-2.0-generate-001:predictLongRunning"
    );
    assert_eq!(
        sent[3].url,
        "https://generativelanguage.googleapis.com/v1beta/models/veo-2.0-generate-001/operations/op-99"
    );
    assert_eq!(
        sent[5].url,
        "https://generativelanguage.googleapis.com/v1beta/files/vid99:download?alt=media"
    );
    assert_eq!(sent[5].header("range"), Some("bytes=0-7"));
    assert_eq!(sent[5].header("x-goog-api-key"), Some("AIza-media-1"));
}

#[tokio::test]
async fn stage4_models_test_connection_and_keypool_reporting() {
    let fx = Fixture::with_settings(
        &[("gemini", "AIza-models-1")],
        json!({"models": ["gemini-2.5-pro", "imagen-3.0-generate-002"]}),
    );

    fx.http.push(Reply::json(
        200,
        &json!({
            "models": [
                {
                    "name": "models/gemini-2.5-pro",
                    "displayName": "Gemini 2.5 Pro",
                    "inputTokenLimit": 1048576,
                    "outputTokenLimit": 65536,
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.0-flash",
                    "displayName": "Gemini 2.0 Flash",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/imagen-3.0-generate-002",
                    "displayName": "Imagen 3",
                    "supportedGenerationMethods": ["predict"]
                }
            ]
        }),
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
    assert_eq!(tested["provider_id"], "gemini");
    assert_eq!(tested["models_count"], 2);

    let sent = fx.http.sent();
    assert_eq!(
        sent[0].url,
        "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000"
    );
    assert_eq!(sent[0].header("x-goog-api-key"), Some("AIza-models-1"));

    // models 兼容回退 data[]（自动剥离 models/ 前缀并应用白名单）
    fx.http.push(Reply::json(
        200,
        &json!({
            "data": [
                {"id": "models/gemini-2.5-pro"},
                {"id": "models/gemini-2.0-flash"}
            ]
        }),
    ));
    let fallback_models = fx
        .provider("models", json!({"provider-id": "gemini", "cred": {}}))
        .await
        .expect("models data[] fallback");
    assert_eq!(fallback_models.as_array().expect("array").len(), 1);
    assert_eq!(fallback_models[0]["id"], "gemini-2.5-pro");

    // 瞬态 429 报 rate-limited，不将单把 Key 拉黑进冷却
    fx.http.push(
        Reply::json(429, &json!({"error": {"message": "rate limit"}}))
            .with_header("retry-after", "30"),
    );
    let limited = fx
        .inference(
            "gemini",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:generateContent",
            &[],
            br#"{"contents":[]}"#,
        )
        .await
        .expect("429 passthrough");
    assert_eq!(limited.status, 429);
    assert_eq!(fx.health("gemini"), vec![Health::Healthy]);

    // 402 报 quota-exhausted，进入 30s 冷却
    fx.http.push(
        Reply::json(402, &json!({"error": {"message": "quota exhausted"}}))
            .with_header("retry-after", "30"),
    );
    let exhausted = fx
        .inference(
            "gemini",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:generateContent",
            &[],
            br#"{"contents":[]}"#,
        )
        .await
        .expect("402 passthrough");
    assert_eq!(exhausted.status, 402);
    assert_eq!(fx.health("gemini"), vec![Health::Cooldown]);
    assert_eq!(fx.cooldown_left("gemini"), Some(Duration::from_secs(30)));

    // 冷却结束后 401 摘除 Key
    fx.clock.advance(Duration::from_secs(31));
    fx.http.push(Reply::json(
        401,
        &json!({"error": {"message": "invalid key"}}),
    ));
    let unauth = fx
        .inference("gemini", json!({}), "/v1/chat/completions", &[], br#"{}"#)
        .await
        .expect("401 passthrough");
    assert_eq!(unauth.status, 401);
    assert_eq!(fx.health("gemini"), vec![Health::Invalid]);

    // 未知动作返回 unsupported
    let err = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {"action": "unknown_action"}}),
        )
        .await
        .expect_err("unknown action");
    assert_eq!(err.code, ErrorCode::Unsupported);
}
