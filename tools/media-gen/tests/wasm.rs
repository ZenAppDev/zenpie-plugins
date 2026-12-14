//! `tools-media-gen` 真实 `wasmi` Stage 4 校验与元数据导出测试。

use serde_json::json;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_discover_load_schema_ui_decl_and_validation() {
    let fx = Fixture::with_settings(
        &[],
        json!({
            "default_image_model": "openai/gpt-image-1",
            "default_video_model": "volcengine/doubao-seedance-1-0-pro-250528"
        }),
    );

    let ctx = json!({
        "available_media_models": [
            {
                "id": "openai/gpt-image-1",
                "provider_plugin_id": "provider-openai",
                "output_modalities": ["image"]
            },
            {
                "id": "volcengine/doubao-seedance-1-0-pro-250528",
                "provider_plugin_id": "provider-volcengine",
                "output_modalities": ["video"]
            }
        ]
    });

    let disc = fx
        .call("tools", "discover-tools", json!({"ctx": ctx}))
        .await
        .expect("discover-tools");
    let tools = disc["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[0]["name"], "generate_image");
    assert_eq!(tools[1]["name"], "generate_video");
    assert_eq!(tools[2]["name"], "generation_result");

    let img_schema = fx
        .call(
            "tools",
            "load-tool-schema",
            json!({"tool": "generate_image", "ctx": ctx}),
        )
        .await
        .expect("load generate_image schema");
    assert_eq!(
        img_schema["input_schema"]["properties"]["model"]["enum"],
        json!(["openai/gpt-image-1"])
    );

    // Calling generate_image with empty prompt returns isError: true MCP tool error without bus call
    let bad = fx
        .call(
            "tools",
            "call-tool",
            json!({"tool": "generate_image", "arguments": {"prompt": "   "}, "ctx": ctx}),
        )
        .await
        .expect("mcp error result");
    assert_eq!(bad["isError"], true);

    let ui = fx
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("ui describe");
    assert_eq!(ui["layout"], "form_settings");
    assert!(ui["config_schema"]["fields"].as_array().is_some());
}
