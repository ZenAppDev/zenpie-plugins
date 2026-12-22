use serde_json::{Value, json};
use zenpie_decl::{
    DeclNode, PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    validate_tree,
};
use zenpie_plugins_kit::{EMBEDDINGS_PATH, header, header_value};

use super::*;

#[test]
fn routing_and_method_validation_for_native_openai_and_media() {
    // Gemini 原生路径：POST / GET 原样保留路径与查询参数
    assert_eq!(
        upstream_url("POST", "/v1beta/models/gemini-2.5-pro:generateContent").as_deref(),
        Some(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
        )
    );
    assert_eq!(
        upstream_url(
            "POST",
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        )
        .as_deref(),
        Some(
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        )
    );
    assert_eq!(
        upstream_url("POST", "/v1beta/models/gemini-2.5-pro:countTokens").as_deref(),
        Some("https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:countTokens")
    );
    assert_eq!(
        upstream_url("GET", "/v1beta/models").as_deref(),
        Some("https://generativelanguage.googleapis.com/v1beta/models")
    );
    assert_eq!(
        upstream_url("GET", "/v1beta/models?pageSize=50").as_deref(),
        Some("https://generativelanguage.googleapis.com/v1beta/models?pageSize=50")
    );
    assert_eq!(
        upstream_url("POST", "/v1/models/gemini-2.5-pro:generateContent").as_deref(),
        Some("https://generativelanguage.googleapis.com/v1/models/gemini-2.5-pro:generateContent")
    );

    // OpenAI 兼容路径：仅允许 POST
    assert_eq!(
        upstream_url("POST", "/v1/chat/completions").as_deref(),
        Some(CHAT_URL)
    );
    assert_eq!(
        upstream_url("POST", EMBEDDINGS_PATH).as_deref(),
        Some(EMBEDDINGS_URL)
    );
    assert_eq!(upstream_url("GET", "/v1/chat/completions"), None);
    assert_eq!(upstream_url("GET", EMBEDDINGS_PATH), None);
    assert_eq!(
        upstream_url("DELETE", "/v1beta/models/gemini-2.5-pro"),
        None
    );

    // 非法路径、路径穿越、未支持路径一律拒绝
    assert_eq!(upstream_url("POST", "/v1/responses"), None);
    assert_eq!(upstream_url("POST", "/v1/messages"), None);
    assert_eq!(upstream_url("POST", "/v1/unknown"), None);
    assert_eq!(
        upstream_url("POST", "/v1beta/models/../../etc/passwd"),
        None
    );
    assert_eq!(
        upstream_url("POST", "/v1beta/models/gemini-2.5-pro#frag"),
        None
    );
    assert_eq!(upstream_url("POST", "v1beta/models/gemini-2.5-pro"), None);

    // 规范媒体方法校验
    assert!(is_allowed_inference_method(
        "POST",
        "/v1/images/generations"
    ));
    assert!(is_allowed_inference_method("POST", "/v1/images/edits"));
    assert!(is_allowed_inference_method("POST", "/v1/videos"));
    assert!(is_allowed_inference_method("GET", "/v1/videos/op1"));
    assert!(is_allowed_inference_method("GET", "/v1/videos/op1/content"));
    assert!(!is_allowed_inference_method(
        "GET",
        "/v1/images/generations"
    ));
    assert!(!is_allowed_inference_method("GET", "/v1/images/edits"));
    assert!(!is_allowed_inference_method("GET", "/v1/videos"));
    assert!(!is_allowed_inference_method("POST", "/v1/videos/op1"));
    assert!(!is_allowed_inference_method("DELETE", "/v1/videos/op1"));
}

#[test]
fn auth_headers_switch_between_native_and_openai_compat_and_strip_client_creds() {
    let client = json!([
        header("Authorization", "Bearer zpk_gateway_key"),
        header("x-goog-api-key", "zpk_gateway_key"),
        header("x-api-key", "zpk_gateway_key"),
        header("content-type", "application/json"),
        header("User-Agent", "gemini-cli/0.1.0"),
        header("x-goog-api-client", "genai-js/0.24.0")
    ]);

    // Gemini 原生路径：x-goog-api-key，保留 User-Agent 与 x-goog-api-client
    let native = Value::Array(auth_headers(
        &client,
        "AIza-upstream",
        "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
    ));
    assert_eq!(
        header_value(&native, "x-goog-api-key").as_deref(),
        Some("AIza-upstream")
    );
    assert!(header_value(&native, "authorization").is_none());
    assert!(header_value(&native, "x-api-key").is_none());
    assert_eq!(
        header_value(&native, "user-agent").as_deref(),
        Some("gemini-cli/0.1.0")
    );
    assert_eq!(
        header_value(&native, "x-goog-api-client").as_deref(),
        Some("genai-js/0.24.0")
    );
    assert_eq!(
        header_value(&native, "content-type").as_deref(),
        Some("application/json")
    );

    // OpenAI 兼容路径：Authorization: Bearer
    let compat = Value::Array(auth_headers(
        &client,
        "AIza-upstream",
        "/v1/chat/completions",
    ));
    assert_eq!(
        header_value(&compat, "authorization").as_deref(),
        Some("Bearer AIza-upstream")
    );
    assert!(header_value(&compat, "x-goog-api-key").is_none());
    assert_eq!(
        header_value(&compat, "user-agent").as_deref(),
        Some("gemini-cli/0.1.0")
    );
    assert_eq!(
        header_value(&compat, "x-goog-api-client").as_deref(),
        Some("genai-js/0.24.0")
    );
}

#[test]
fn check_key_and_list_providers_contract() {
    assert_eq!(
        check_key("  AIzaSyTestKey123  ").unwrap(),
        "AIzaSyTestKey123"
    );
    assert!(check_key("   ").is_err());
    assert!(check_key("AIza bad key").is_err());

    let listed =
        zenpie_plugin::unwrap_result(list_providers(json!({})).expect("result")).expect("ok list");
    assert_eq!(listed[0]["id"], "gemini");
    assert_eq!(listed[0]["name"], "Google Gemini");
    assert_eq!(listed[0]["kind"], "gemini");
    assert_eq!(listed[0]["brand_label"], "Google Gemini");
    assert_eq!(listed[0]["short_label"], "Gemini");
    assert_eq!(listed[0]["protocols"], json!(["gemini", "openai"]));
    assert_eq!(listed[0]["auth"], json!(["api_key"]));
    assert_eq!(listed[0]["quota_supported"], false);
    assert_eq!(
        listed[0]["default_base_url"],
        "https://generativelanguage.googleapis.com"
    );
    assert_eq!(listed[0]["key_prefixes"], json!(["AIza"]));
    assert_eq!(listed[0]["console_url"], CONSOLE_URL);

    let oauth_err = zenpie_plugin::unwrap_result(__zp_api_key_only(json!({})).expect("result"))
        .expect_err("unsupported");
    assert_eq!(oauth_err.code, "unsupported");
    let quota_err =
        zenpie_plugin::unwrap_result(__zp_quota_unsupported(json!({})).expect("result"))
            .expect_err("unsupported");
    assert_eq!(quota_err.code, "unsupported");
}

#[test]
fn parse_models_handles_native_models_reasoning_media_web_search_and_allowlist() {
    let native = parse_models(
        &json!({
            "models": [
                {
                    "name": "models/gemini-3-pro",
                    "displayName": "Gemini 3 Pro",
                    "inputTokenLimit": 1048576,
                    "outputTokenLimit": 65536,
                    "supportedGenerationMethods": ["generateContent", "streamGenerateContent"]
                },
                {
                    "name": "models/gemini-2.5-pro",
                    "displayName": "Gemini 2.5 Pro",
                    "thinking": true,
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.0-flash",
                    "displayName": "Gemini 2.0 Flash",
                    "thinking": false,
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-2.5-flash-image",
                    "displayName": "Gemini 2.5 Flash Image",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/gemini-nano-banana-3",
                    "displayName": "Gemini Nano Banana 3",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/imagen-3.0-generate-002",
                    "displayName": "Imagen 3",
                    "supportedGenerationMethods": ["predict"]
                },
                {
                    "name": "models/imagen-4.0-fast-generate-001",
                    "displayName": "Imagen 4 Fast",
                    "supportedGenerationMethods": ["generateImages"]
                },
                {
                    "name": "models/veo-2.0-generate-001",
                    "displayName": "Veo 2",
                    "supportedGenerationMethods": ["predictLongRunning"]
                },
                {
                    "name": "models/gemini-2.5-flash-tts",
                    "supportedGenerationMethods": ["generateContent"]
                },
                {
                    "name": "models/embedding-001",
                    "supportedGenerationMethods": ["embedContent"]
                }
            ]
        }),
        None,
    )
    .expect("native models");

    let ids: Vec<&str> = native.iter().filter_map(|m| m["id"].as_str()).collect();
    assert_eq!(
        ids,
        [
            "gemini-3-pro",
            "gemini-2.5-pro",
            "gemini-2.0-flash",
            "gemini-2.5-flash-image",
            "gemini-nano-banana-3",
            "imagen-3.0-generate-002",
            "imagen-4.0-fast-generate-001",
            "veo-2.0-generate-001",
            "embedding-001",
        ]
    );

    // 限制与协议
    assert_eq!(native[0]["name"], "Gemini 3 Pro");
    assert_eq!(native[0]["protocols"], json!(["gemini", "openai"]));
    assert_eq!(
        native[0]["limit"],
        json!({"context": 1048576, "output": 65536})
    );

    // 推理档位与原生联网搜索能力
    assert_eq!(
        native[1]["reasoning_efforts"],
        json!(["low", "medium", "high", "max"])
    );
    assert_eq!(native[1]["capabilities"]["reasoning"], json!(true));
    assert_eq!(native[1]["web_search"]["protocols"], json!(["gemini"]));
    assert_eq!(native[1]["web_search"]["with_function_tools"], json!(false));
    assert!(native[2].get("reasoning_efforts").is_none());

    // 多模态生图模型（gemini-*-image / Nano Banana）
    assert_eq!(native[3]["web_search"]["protocols"], json!([]));
    assert_eq!(
        native[3]["capabilities"]["output_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(
        native[4]["capabilities"]["output_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(native[4]["capabilities"]["output"]["image"], json!(true));

    // Imagen & Veo 专用媒体模型（与对话协议隔离）
    assert_eq!(native[5]["protocols"], json!(["images"]));
    assert_eq!(native[5]["supported_apis"], json!(["images"]));
    assert_eq!(native[5]["preferred_api"], json!("images"));
    assert_eq!(native[6]["protocols"], json!(["images"]));
    assert_eq!(native[7]["protocols"], json!(["videos"]));
    assert_eq!(
        native[7]["capabilities"]["output_modalities"],
        json!(["video"])
    );

    // 白名单过滤（支持带或不带 models/ 前缀）
    let filtered = parse_models(
        &json!({
            "models": [
                {"name": "models/gemini-2.5-pro", "supportedGenerationMethods": ["generateContent"]},
                {"name": "models/gemini-2.5-flash", "supportedGenerationMethods": ["generateContent"]}
            ]
        }),
        Some(&["models/gemini-2.5-pro".to_string()]),
    )
    .expect("filtered");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["id"], "gemini-2.5-pro");
}

#[test]
fn parse_models_falls_back_to_openai_compatible_data_array() {
    let compat = parse_models(
        &json!({
            "data": [
                {"id": "models/gemini-2.5-pro"},
                {"id": "models/text-embedding-004"}
            ]
        }),
        None,
    )
    .expect("openai-compat fallback");
    assert_eq!(compat.len(), 2);
    assert_eq!(compat[0]["id"], "gemini-2.5-pro");
    assert_eq!(compat[0]["protocols"], json!(["gemini", "openai"]));
    assert_eq!(compat[0]["web_search"]["protocols"], json!(["gemini"]));
    assert_eq!(compat[1]["id"], "text-embedding-004");
    assert_eq!(compat[1]["protocols"], json!(["embeddings"]));

    assert!(parse_models(&json!({"unexpected": true}), None).is_err());
}

#[test]
fn canonical_media_routes_and_imagen_nano_banana_veo_translations() {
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
        parse_media_route(
            "GET",
            "/v1/videos/models%2Fveo-2.0-generate-001%2Foperations%2Fop1"
        ),
        Some(MediaRoute::VideoStatus(
            "models/veo-2.0-generate-001/operations/op1".into()
        ))
    );
    assert_eq!(
        parse_media_route(
            "GET",
            "/v1/videos/models%2Fveo-2.0-generate-001%2Foperations%2Fop1/content"
        ),
        Some(MediaRoute::VideoContent(
            "models/veo-2.0-generate-001/operations/op1".into()
        ))
    );
    assert_eq!(parse_media_route("GET", "/v1/videos/../evil"), None);

    // Imagen :predict 请求/响应翻译
    let (img_url, img_body, is_gc) = build_gemini_image_request(
        API_BASE,
        &json!({
            "model": "imagen-3.0-generate-002",
            "prompt": "a red panda on a skateboard",
            "size": "1280x720",
            "n": 2,
            "resolution": "2K"
        }),
        false,
    )
    .expect("imagen req");
    assert!(!is_gc);
    assert_eq!(
        img_url,
        "https://generativelanguage.googleapis.com/v1beta/models/imagen-3.0-generate-002:predict"
    );
    assert_eq!(
        img_body["instances"][0]["prompt"],
        "a red panda on a skateboard"
    );
    assert_eq!(img_body["parameters"]["sampleCount"], 2);
    assert_eq!(img_body["parameters"]["aspectRatio"], "16:9");
    assert_eq!(img_body["parameters"]["imageSize"], "2K");

    let img_resp = translate_gemini_image_response(
        "imagen-3.0-generate-002",
        &json!({
            "predictions": [
                {"bytesBase64Encoded": "iVBORw0KGgo=", "mimeType": "image/png", "prompt": "revised"}
            ]
        }),
        false,
    )
    .expect("imagen resp");
    assert_eq!(img_resp["model"], "imagen-3.0-generate-002");
    assert_eq!(img_resp["data"][0]["b64_json"], "iVBORw0KGgo=");
    assert_eq!(img_resp["data"][0]["mime_type"], "image/png");
    assert_eq!(img_resp["data"][0]["revised_prompt"], "revised");

    // Nano Banana / Gemini 多模态 :generateContent 生图与编辑
    let (nb_url, nb_body, is_gc) = build_gemini_image_request(
        API_BASE,
        &json!({
            "model": "google/gemini-nano-banana-3",
            "prompt": "a golden banana",
            "resolution": "2k",
            "size": "16:9",
            "images": [{"image_url": "https://cdn.example.com/ref.png"}]
        }),
        true,
    )
    .expect("nano banana req");
    assert!(is_gc);
    assert_eq!(
        nb_url,
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-nano-banana-3:generateContent"
    );
    assert_eq!(
        nb_body["generationConfig"]["imageConfig"]["imageSize"],
        "2K"
    );
    assert_eq!(
        nb_body["contents"][0]["parts"][1]["fileData"]["fileUri"],
        "https://cdn.example.com/ref.png"
    );

    let nb_resp = translate_gemini_image_response(
        "gemini-nano-banana-3",
        &json!({
            "candidates": [{
                "content": {
                    "parts": [
                        {"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo="}},
                        {"text": "a shimmering golden banana"}
                    ]
                }
            }]
        }),
        true,
    )
    .expect("nano banana resp");
    assert_eq!(nb_resp["model"], "gemini-nano-banana-3");
    assert_eq!(nb_resp["data"][0]["b64_json"], "iVBORw0KGgo=");
    assert_eq!(
        nb_resp["data"][0]["revised_prompt"],
        "a shimmering golden banana"
    );

    // Veo :predictLongRunning / 轮询 / 下载 URL
    let (veo_url, veo_body) = build_gemini_veo_create_request(
        API_BASE,
        &json!({
            "model": "veo-2.0-generate-001",
            "prompt": "ocean waves at sunset",
            "seconds": 6,
            "size": "1280x720",
            "input_reference": {"image_url": "data:image/png;base64,AAAA"}
        }),
    )
    .expect("veo req");
    assert_eq!(
        veo_url,
        "https://generativelanguage.googleapis.com/v1beta/models/veo-2.0-generate-001:predictLongRunning"
    );
    assert_eq!(veo_body["parameters"]["durationSeconds"], 6);
    assert_eq!(veo_body["parameters"]["aspectRatio"], "16:9");
    assert_eq!(
        veo_body["instances"][0]["image"]["bytesBase64Encoded"],
        "AAAA"
    );

    let created = translate_gemini_veo_create_response(
        "veo-2.0-generate-001",
        &json!({"name": "models/veo-2.0-generate-001/operations/op-42"}),
    )
    .expect("veo create");
    assert_eq!(
        created["id"],
        "models/veo-2.0-generate-001/operations/op-42"
    );
    assert_eq!(created["status"], "queued");
    assert_eq!(created["model"], "veo-2.0-generate-001");

    assert_eq!(
        gemini_veo_operation_url(API_BASE, "models/veo-2.0-generate-001/operations/op-42")
            .expect("url"),
        "https://generativelanguage.googleapis.com/v1beta/models/veo-2.0-generate-001/operations/op-42"
    );

    let done = translate_gemini_veo_status_response(
        "models/veo-2.0-generate-001/operations/op-42",
        &json!({
            "name": "models/veo-2.0-generate-001/operations/op-42",
            "done": true,
            "response": {
                "generateVideoResponse": {
                    "generatedSamples": [
                        {"video": {"uri": "https://generativelanguage.googleapis.com/v1beta/files/vid123:download"}}
                    ]
                }
            }
        }),
    );
    assert_eq!(done["status"], "completed");
    assert_eq!(done["model"], "veo-2.0-generate-001");
    assert_eq!(
        gemini_video_download_url(done["video_url"].as_str().unwrap()).expect("dl"),
        "https://generativelanguage.googleapis.com/v1beta/files/vid123:download?alt=media"
    );

    let failed = translate_gemini_veo_status_response(
        "models/veo-2.0-generate-001/operations/op-43",
        &json!({"done": true, "error": {"message": "safety filter"}}),
    );
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["message"], "safety filter");
}

#[test]
fn ui_decl_validates_schema_actions_status_and_nodes() {
    let raw = describe(&json!({"models": ["gemini-2.5-pro", "gemini-2.5-flash"]}));
    assert_eq!(raw["layout"], "form_settings");
    assert!(
        raw["status"]["summary"]
            .as_str()
            .unwrap()
            .contains("白名单 2 个模型")
    );
    for node_val in raw["nodes"].as_array().expect("nodes") {
        let node: DeclNode = serde_json::from_value(node_val.clone()).expect("decl node");
        validate_tree(&node).expect("valid decl node");
    }
    let ui: PluginUiDescribe = serde_json::from_value(raw).expect("zenpie-decl 1.1 envelope");
    validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("valid schema");
    validate_actions(&ui.actions).expect("valid actions");
    validate_status_view(ui.status.as_ref().expect("status")).expect("valid status");
}
