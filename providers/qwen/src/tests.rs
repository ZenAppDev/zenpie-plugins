//! `provider-qwen` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};

use crate::{
    ALIBABA_PLAN, BAILIAN_PLAN, CHAT_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, MediaRoute, QWEN_CN,
    QWEN_GLOBAL, QWEN_PLAN, RERANK_PATH, SYSTEMONE_PATH, alibaba_plan_models, auth_headers,
    build_dashscope_image_request, build_dashscope_video_request, catalog_models, check_key,
    dashscope_size, dashscope_task_url, describe, normalize_dashscope_status, parse_media_route,
    resolve_provider, translate_dashscope_image_response, translate_dashscope_task_status_response,
    translate_dashscope_video_create_response, upstream_url,
};

#[test]
fn routing_and_headers() {
    assert_eq!(
        upstream_url(&QWEN_CN, CHAT_PATH).as_deref(),
        Some("https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(&QWEN_CN, EMBEDDINGS_PATH).as_deref(),
        Some("https://dashscope.aliyuncs.com/compatible-mode/v1/embeddings")
    );
    assert_eq!(
        upstream_url(&QWEN_CN, RERANK_PATH).as_deref(),
        Some("https://dashscope.aliyuncs.com/compatible-mode/v1/rerank")
    );
    assert_eq!(
        upstream_url(&QWEN_GLOBAL, MESSAGES_PATH).as_deref(),
        Some("https://dashscope-intl.aliyuncs.com/apps/anthropic/v1/messages")
    );
    assert_eq!(
        upstream_url(&BAILIAN_PLAN, SYSTEMONE_PATH).as_deref(),
        Some("https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1/systemone")
    );
    assert_eq!(
        upstream_url(&QWEN_PLAN, CHAT_PATH).as_deref(),
        Some("https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(&ALIBABA_PLAN, MESSAGES_PATH).as_deref(),
        Some("https://token-plan.ap-southeast-1.maas.aliyuncs.com/apps/anthropic/v1/messages")
    );
    assert_eq!(upstream_url(&QWEN_GLOBAL, RERANK_PATH), None);
    assert_eq!(upstream_url(&QWEN_CN, SYSTEMONE_PATH), None);

    assert!(check_key("sk-qwen-1").is_ok());
    assert!(check_key("bad key").is_err());
    assert!(resolve_provider("unknown").is_err());

    let h = json!([{"name": "authorization", "value": "eA=="}]);
    let ant = auth_headers(&h, "k1", MESSAGES_PATH);
    assert!(ant.iter().any(|x| x["name"] == "x-api-key"));
    assert!(ant.iter().any(|x| x["name"] == "anthropic-version"));
    assert!(!ant.iter().any(|x| x["name"] == "authorization"));
}

#[test]
fn models_and_seed_fallback() {
    let seed = alibaba_plan_models(None);
    assert!(seed.iter().any(|m| m["id"] == "qwen3.5-plus"));
    assert!(seed.iter().any(|m| m["id"] == "qwen3-coder-plus"));
    assert_eq!(
        seed[0]["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );

    let models = catalog_models(
        &json!({
            "data": [
                {"id": "qwen3-max"},
                {"id": "text-embedding-v3"},
                {"id": "gte-rerank-v2"}
            ]
        }),
        None,
    );
    assert_eq!(models.len(), 9);
    assert_eq!(
        models[0]["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );
    assert_eq!(models[1]["protocols"], json!(["embeddings"]));
    assert_eq!(models[2]["protocols"], json!(["rerank"]));

    for img_id in ["wanx2.1-t2i-turbo", "wanx2.1-t2i-plus", "qwen-image"] {
        let m = models.iter().find(|m| m["id"] == img_id).expect(img_id);
        assert_eq!(m["protocols"], json!(["images"]));
        assert_eq!(m["supported_apis"], json!(["images"]));
        assert_eq!(m["preferred_api"], json!("images"));
        assert_eq!(m["preferred_protocol"], json!("images"));
        assert_eq!(m["capabilities"]["output_modalities"], json!(["image"]));
        assert_eq!(
            m["capabilities"]["output"],
            json!({"text": false, "image": true, "video": false})
        );
        assert_eq!(
            m["web_search"],
            json!({"protocols": [], "with_function_tools": false, "quirks": []})
        );
    }
    for vid_id in ["wan2.1-t2v-turbo", "wan2.1-t2v-plus", "wan2.1-i2v-turbo"] {
        let m = models.iter().find(|m| m["id"] == vid_id).expect(vid_id);
        assert_eq!(m["protocols"], json!(["videos"]));
        assert_eq!(m["supported_apis"], json!(["videos"]));
        assert_eq!(m["preferred_api"], json!("videos"));
        assert_eq!(m["preferred_protocol"], json!("videos"));
        assert_eq!(m["capabilities"]["output_modalities"], json!(["video"]));
        assert_eq!(
            m["capabilities"]["output"],
            json!({"text": false, "image": false, "video": true})
        );
    }
}

#[test]
fn dashscope_media_routing_and_translations() {
    assert_eq!(
        parse_media_route("POST", "/v1/images/generations"),
        Some(MediaRoute::ImageGenerations)
    );
    assert_eq!(
        parse_media_route("POST", "/v1/images/edits"),
        Some(MediaRoute::ImageEdits)
    );
    assert_eq!(
        parse_media_route("POST", "/v1/videos"),
        Some(MediaRoute::VideoCreate)
    );
    assert_eq!(
        parse_media_route("GET", "/v1/videos/task-1"),
        Some(MediaRoute::VideoStatus("task-1".into()))
    );
    assert_eq!(
        parse_media_route("GET", "/v1/videos/task-1/content"),
        Some(MediaRoute::VideoContent("task-1".into()))
    );
    assert_eq!(dashscope_size("1024x1024").as_deref(), Some("1024*1024"));
    assert_eq!(
        dashscope_task_url(&QWEN_CN, "t-1"),
        "https://dashscope.aliyuncs.com/api/v1/tasks/t-1"
    );

    let (wanx_url, wanx_body, is_async) = build_dashscope_image_request(
        &QWEN_CN,
        &json!({"model": "wanx2.1-t2i-turbo", "prompt": "bamboo forest", "size": "1024x1024", "n": 2}),
        false,
    )
    .expect("wanx");
    assert!(is_async);
    assert_eq!(
        wanx_url,
        "https://dashscope.aliyuncs.com/api/v1/services/aigc/text2image/image-synthesis"
    );
    assert_eq!(wanx_body["input"]["prompt"], "bamboo forest");
    assert_eq!(wanx_body["parameters"]["size"], "1024*1024");
    assert_eq!(wanx_body["parameters"]["n"], 2);

    let (qimg_url, qimg_body, qimg_async) = build_dashscope_image_request(
        &QWEN_CN,
        &json!({"model": "qwen-image", "prompt": "tea cup", "size": "1328x1328"}),
        false,
    )
    .expect("qwen-image");
    assert!(!qimg_async);
    assert_eq!(
        qimg_url,
        "https://dashscope.aliyuncs.com/api/v1/services/aigc/multimodal-generation/generation"
    );
    assert_eq!(
        qimg_body["input"]["messages"][0]["content"][0]["text"],
        "tea cup"
    );

    let img_out = translate_dashscope_image_response(
        "wanx2.1-t2i-turbo",
        &json!({"output": {"results": [{"url": "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/1.png", "actual_prompt": "detailed"}]}}),
    )
    .expect("img out");
    assert_eq!(img_out["model"], "wanx2.1-t2i-turbo");
    assert_eq!(img_out["data"][0]["mime_type"], "image/png");
    assert_eq!(img_out["data"][0]["revised_prompt"], "detailed");

    let (vurl, vbody) = build_dashscope_video_request(
        &QWEN_CN,
        &json!({
            "model": "wan2.1-i2v-turbo",
            "prompt": "camera pans right",
            "seconds": 5,
            "size": "1280x720",
            "input_reference": {"image_url": "https://example.com/start.png"}
        }),
    )
    .expect("video req");
    assert_eq!(
        vurl,
        "https://dashscope.aliyuncs.com/api/v1/services/aigc/video-generation/video-synthesis"
    );
    assert_eq!(vbody["input"]["img_url"], "https://example.com/start.png");
    assert_eq!(vbody["parameters"]["size"], "1280*720");
    assert_eq!(vbody["parameters"]["duration"], 5);

    let vcreated = translate_dashscope_video_create_response(
        "wan2.1-t2v-turbo",
        &json!({"output": {"task_id": "ds-task-1", "task_status": "PENDING"}}),
    )
    .expect("vcreated");
    assert_eq!(vcreated["id"], "ds-task-1");
    assert_eq!(vcreated["status"], "queued");

    assert_eq!(normalize_dashscope_status("PENDING"), "queued");
    assert_eq!(normalize_dashscope_status("RUNNING"), "in_progress");
    assert_eq!(normalize_dashscope_status("SUCCEEDED"), "completed");
    assert_eq!(normalize_dashscope_status("FAILED"), "failed");

    let vpolled = translate_dashscope_task_status_response(
        "ds-task-1",
        &json!({
            "output": {
                "task_id": "ds-task-1",
                "task_status": "SUCCEEDED",
                "video_url": "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/v.mp4"
            },
            "usage": {"video_duration": 5}
        }),
    );
    assert_eq!(vpolled["status"], "completed");
    assert_eq!(vpolled["seconds"], "5");
    assert_eq!(
        vpolled["video_url"],
        "https://dashscope-result-bj.oss-cn-beijing.aliyuncs.com/v.mp4"
    );
}

#[test]
fn ui_decl_validates() {
    let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
    validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&ui.actions).expect("actions");
    validate_status_view(ui.status.as_ref().expect("status")).expect("status");
}
