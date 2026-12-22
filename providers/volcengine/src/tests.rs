//! `provider-volcengine` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};

use crate::{
    AGENT, CHAT_PATH, CODING, EMBEDDINGS_PATH, MESSAGES_PATH, MediaRoute, PAYG, RESPONSES_PATH,
    ark_plan_seed_models, auth_headers, build_ark_image_request, build_ark_video_request,
    catalog_models, check_key, describe, media_upstream_url, normalize_ark_video_status,
    parse_media_route, resolve_provider, translate_ark_image_response,
    translate_ark_video_create_response, translate_ark_video_status_response, upstream_url,
};

#[test]
fn routing_and_headers() {
    assert_eq!(
        upstream_url(&CODING, CHAT_PATH).as_deref(),
        Some("https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions")
    );
    assert_eq!(
        upstream_url(&CODING, RESPONSES_PATH).as_deref(),
        Some("https://ark.cn-beijing.volces.com/api/coding/v3/responses")
    );
    assert_eq!(
        upstream_url(&CODING, MESSAGES_PATH).as_deref(),
        Some("https://ark.cn-beijing.volces.com/api/coding/v1/messages")
    );
    assert_eq!(
        upstream_url(&AGENT, MESSAGES_PATH).as_deref(),
        Some("https://ark.cn-beijing.volces.com/api/plan/v1/messages")
    );
    assert_eq!(
        upstream_url(&PAYG, CHAT_PATH).as_deref(),
        Some("https://ark.cn-beijing.volces.com/api/v3/chat/completions")
    );
    assert_eq!(
        upstream_url(&PAYG, RESPONSES_PATH).as_deref(),
        Some("https://ark.cn-beijing.volces.com/api/v3/responses")
    );
    assert_eq!(
        upstream_url(&PAYG, EMBEDDINGS_PATH).as_deref(),
        Some("https://ark.cn-beijing.volces.com/api/v3/embeddings")
    );
    assert_eq!(upstream_url(&PAYG, MESSAGES_PATH), None);
    assert_eq!(upstream_url(&CODING, EMBEDDINGS_PATH), None);

    assert!(check_key("ark-key-1").is_ok());
    assert!(check_key("bad key").is_err());
    assert!(resolve_provider("unknown").is_err());

    let h = json!([{"name": "authorization", "value": "eA=="}]);
    let ant = auth_headers(&h, "k1", MESSAGES_PATH);
    assert!(ant.iter().any(|x| x["name"] == "x-api-key"));
    assert!(ant.iter().any(|x| x["name"] == "anthropic-version"));
    assert!(!ant.iter().any(|x| x["name"] == "authorization"));
}

#[test]
fn models_seed_and_web_search_quirk() {
    let seeds = ark_plan_seed_models(&CODING, None);
    assert!(seeds.iter().any(|m| m["id"] == "ark-code-latest"));
    assert!(seeds.iter().any(|m| m["id"] == "doubao-seed-2.0-pro"));
    let seedream = seeds
        .iter()
        .find(|m| m["id"] == "doubao-seedream-5-0-260128")
        .expect("seedream");
    assert_eq!(seedream["protocols"], json!(["images"]));
    assert_eq!(seedream["supported_apis"], json!(["images"]));
    assert_eq!(seedream["preferred_api"], json!("images"));
    assert_eq!(seedream["preferred_protocol"], json!("images"));
    assert_eq!(
        seedream["capabilities"]["output_modalities"],
        json!(["image"])
    );
    assert_eq!(
        seedream["capabilities"]["output"],
        json!({"text": false, "image": true, "video": false})
    );
    assert_eq!(
        seedream["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );

    let seedance = seeds
        .iter()
        .find(|m| m["id"] == "doubao-seedance-1-0-pro-250528")
        .expect("seedance");
    assert_eq!(seedance["protocols"], json!(["videos"]));
    assert_eq!(seedance["supported_apis"], json!(["videos"]));
    assert_eq!(seedance["preferred_api"], json!("videos"));
    assert_eq!(seedance["preferred_protocol"], json!("videos"));
    assert_eq!(
        seedance["capabilities"]["output_modalities"],
        json!(["video"])
    );
    assert_eq!(
        seedance["capabilities"]["output"],
        json!({"text": false, "image": false, "video": true})
    );
    assert!(
        seeds
            .iter()
            .any(|m| m["id"] == "doubao-seedance-1-0-lite-t2v-250428")
    );
    let chat_seed = seeds
        .iter()
        .find(|m| m["id"] == "ark-code-latest")
        .expect("ark-code-latest");
    assert_eq!(
        chat_seed["web_search"],
        json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": ["ark_minimal_tool"],
        })
    );

    let payg = catalog_models(
        &PAYG,
        &json!({
            "data": [
                {"id": "doubao-seed-2.0-pro"},
                {"id": "doubao-embedding-text-240715"},
                {"id": "custom-seedream-4-0"},
                {"id": "custom-seedance-2-0"}
            ]
        }),
        None,
    );
    assert_eq!(payg.len(), 4);
    assert_eq!(payg[0]["web_search"]["quirks"], json!(["ark_minimal_tool"]));
    assert_eq!(payg[1]["protocols"], json!(["embeddings"]));
    assert!(payg[1].get("web_search").is_none());
    assert_eq!(payg[2]["protocols"], json!(["images"]));
    assert_eq!(
        payg[2]["capabilities"]["output_modalities"],
        json!(["image"])
    );
    assert_eq!(payg[3]["protocols"], json!(["videos"]));
    assert_eq!(
        payg[3]["capabilities"]["output_modalities"],
        json!(["video"])
    );
}

#[test]
fn ark_media_routing_and_request_response_translations() {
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
        parse_media_route("GET", "/v1/videos/cgt-123"),
        Some(MediaRoute::VideoStatus("cgt-123".into()))
    );
    assert_eq!(
        parse_media_route("GET", "/v1/videos/cgt-123/content"),
        Some(MediaRoute::VideoContent("cgt-123".into()))
    );
    assert_eq!(
        media_upstream_url(&PAYG, &MediaRoute::ImageGenerations),
        "https://ark.cn-beijing.volces.com/api/v3/images/generations"
    );
    assert_eq!(
        media_upstream_url(&PAYG, &MediaRoute::VideoCreate),
        "https://ark.cn-beijing.volces.com/api/v3/contents/generations/tasks"
    );
    assert_eq!(
        media_upstream_url(&PAYG, &MediaRoute::VideoStatus("cgt-123".into())),
        "https://ark.cn-beijing.volces.com/api/v3/contents/generations/tasks/cgt-123"
    );

    let edit_req = build_ark_image_request(
        &json!({
            "model": "doubao-seedream-5-0-260128",
            "prompt": "add sunglasses",
            "size": "2K",
            "images": [{"image_url": "https://example.com/a.png"}]
        }),
        true,
    )
    .expect("edit req");
    assert_eq!(edit_req["image"], json!(["https://example.com/a.png"]));
    assert_eq!(edit_req["size"], "2K");
    assert_eq!(edit_req["response_format"], "b64_json");

    let img_resp = translate_ark_image_response(
        "doubao-seedream-5-0-260128",
        &json!({"data": [{"b64_json": "iVBORw0KGgo="}]}),
    )
    .expect("img resp");
    assert_eq!(img_resp["model"], "doubao-seedream-5-0-260128");
    assert_eq!(img_resp["data"][0]["mime_type"], "image/png");

    let vid_req = build_ark_video_request(&json!({
        "model": "doubao-seedance-1-0-pro-250528",
        "prompt": "a drone shot",
        "seconds": 5,
        "size": "1280x720",
        "input_reference": {"image_url": "https://example.com/first.png"}
    }))
    .expect("vid req");
    assert_eq!(vid_req["model"], "doubao-seedance-1-0-pro-250528");
    assert_eq!(vid_req["duration"], 5);
    assert_eq!(vid_req["ratio"], "16:9");
    assert_eq!(vid_req["content"][0]["type"], "text");
    assert_eq!(vid_req["content"][1]["type"], "image_url");
    assert_eq!(
        vid_req["content"][1]["image_url"]["url"],
        "https://example.com/first.png"
    );

    let created = translate_ark_video_create_response(
        "doubao-seedance-1-0-pro-250528",
        &json!({"id": "cgt-999"}),
    )
    .expect("create");
    assert_eq!(created["id"], "cgt-999");
    assert_eq!(created["status"], "queued");

    assert_eq!(normalize_ark_video_status("queued"), "in_progress");
    assert_eq!(normalize_ark_video_status("running"), "in_progress");
    assert_eq!(normalize_ark_video_status("succeeded"), "completed");
    assert_eq!(normalize_ark_video_status("failed"), "failed");

    let polled = translate_ark_video_status_response(
        "cgt-999",
        &json!({
            "id": "cgt-999",
            "status": "succeeded",
            "model": "doubao-seedance-1-0-pro-250528",
            "duration": 5,
            "content": {"video_url": "https://ark-content-generation-cn-beijing.tos-cn-beijing.volces.com/v.mp4"}
        }),
    );
    assert_eq!(polled["status"], "completed");
    assert_eq!(polled["seconds"], "5");
    assert_eq!(
        polled["video_url"],
        "https://ark-content-generation-cn-beijing.tos-cn-beijing.volces.com/v.mp4"
    );
}

#[test]
fn ui_decl_validates() {
    let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
    validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&ui.actions).expect("actions");
    validate_status_view(ui.status.as_ref().expect("status")).expect("status");
}
