use serde_json::{Value, json};

use crate::*;

fn multi_provider_fixture() -> (Value, Value) {
    let models = json!({
        "data": [{
            "id": "anthropic/claude-sonnet-4.5",
            "display_name": "Anthropic: Claude Sonnet 4.5",
            "output_modalities": ["text"],
            "context_length": 200000
        }]
    });
    let details = json!({
        "success": true,
        "data": [{
            "slug": "anthropic/claude-sonnet-4.5",
            "name": "Claude Sonnet 4.5",
            "output_modalities": ["text"],
            "endpoints": [
                {
                    "provider_slug": "anthropic",
                    "provider": "Anthropic",
                    "suitable_api": "messages,responses",
                    "pricing_prompt": "3",
                    "pricing_completion": "15"
                },
                {
                    "provider_slug": "google-vertex",
                    "provider": "Google Vertex",
                    "suitable_api": "messages",
                    "pricing_prompt": "2.5",
                    "pricing_completion": "12"
                }
            ]
        }]
    });
    (models, details)
}

#[test]
fn model_spec_parses_and_validates_provider_slug_suffix() {
    let plain = ModelSpec::parse(" anthropic/claude-sonnet-4.5 ").expect("plain");
    assert_eq!(plain.id, "anthropic/claude-sonnet-4.5");
    assert_eq!(plain.base_id, "anthropic/claude-sonnet-4.5");
    assert_eq!(plain.provider_slug, None);

    let pinned = ModelSpec::parse("anthropic/claude-sonnet-4.5:amazon-bedrock").expect("pinned");
    assert_eq!(pinned.id, "anthropic/claude-sonnet-4.5:amazon-bedrock");
    assert_eq!(pinned.base_id, "anthropic/claude-sonnet-4.5");
    assert_eq!(pinned.provider_slug.as_deref(), Some("amazon-bedrock"));

    let combined = plain
        .clone()
        .with_provider_slug(Some("google-vertex"))
        .expect("combine");
    assert_eq!(combined.id, "anthropic/claude-sonnet-4.5:google-vertex");
    assert!(
        pinned
            .clone()
            .with_provider_slug(Some("google-vertex"))
            .is_err()
    );
    assert!(
        pinned
            .clone()
            .with_provider_slug(Some("amazon-bedrock"))
            .is_ok()
    );

    for bad in [
        "",
        "no-vendor",
        "anthropic/claude bad",
        "anthropic/claude-sonnet:",
        "anthropic/claude-sonnet:bad/slug",
        "anthropic/claude-sonnet:bad slug",
    ] {
        assert!(ModelSpec::parse(bad).is_err(), "{bad:?}");
    }
    assert!(!is_provider_slug("has space"));
    assert!(is_provider_slug("google-vertex"));
}

#[test]
fn custom_models_parse_from_text_array_and_section() {
    let settings = json!({
        "custom_models": "acme/new-model, anthropic/claude-sonnet-4.5:google-vertex",
        "builder": {"custom_models": ["builder/only-model"]}
    });
    let builder = parse_custom_models(&settings, "builder").expect("builder");
    let ids: Vec<&str> = builder.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "acme/new-model",
            "anthropic/claude-sonnet-4.5:google-vertex",
            "builder/only-model"
        ]
    );
    let payg = parse_custom_models(&settings, "payg").expect("payg");
    assert_eq!(payg.len(), 2);
    let arr = parse_custom_models(&json!({"custom_models": ["a/b"]}), "payg").expect("array");
    assert_eq!(arr[0].id, "a/b");
    assert!(parse_custom_models(&json!({"custom_models": ["bad"]}), "payg").is_err());
    assert!(parse_custom_models(&json!({"custom_models": ["a/b:bad/slug"]}), "payg").is_err());
}

#[test]
fn catalog_auto_generates_provider_slug_variants_from_endpoint_details() {
    let (models, details) = multi_provider_fixture();
    let out = catalog_models(&models, Some(&details), &PAYG, None);
    let ids: Vec<&str> = out.iter().map(|m| m["id"].as_str().expect("id")).collect();
    assert_eq!(
        ids,
        [
            "anthropic/claude-sonnet-4.5",
            "anthropic/claude-sonnet-4.5:anthropic",
            "anthropic/claude-sonnet-4.5:google-vertex",
        ],
        "默认条目不变，多供应商模型按 endpoints[].provider_slug 自动追加 :slug 变体"
    );
    let base = &out[0];
    assert_eq!(base["display_name"], "Anthropic: Claude Sonnet 4.5");
    assert_eq!(base["protocols"], json!(["openai_responses", "anthropic"]));

    let anthropic = &out[1];
    assert_eq!(
        anthropic["display_name"],
        "Anthropic: Claude Sonnet 4.5 · Anthropic"
    );
    assert_eq!(anthropic["preferred_protocol"], "anthropic");
    assert_eq!(
        anthropic["cost"],
        json!({"input": 3.0, "output": 15.0, "cache": {}})
    );

    let vertex = &out[2];
    assert_eq!(
        vertex["display_name"],
        "Anthropic: Claude Sonnet 4.5 · Google Vertex"
    );
    assert_eq!(vertex["preferred_api"], "messages");
    assert_eq!(vertex["preferred_protocol"], "anthropic");
    assert_eq!(vertex["protocols"], json!(["anthropic"]));
    assert_eq!(vertex["supported_apis"], json!(["messages"]));
    assert_eq!(
        vertex["cost"],
        json!({"input": 2.5, "output": 12.0, "cache": {}}),
        "变体单价按该供应商端点计算"
    );

    // 白名单可精确选择基础模型或某个 :slug 变体
    let base_only = catalog_models(
        &models,
        Some(&details),
        &BUILDER,
        Some(&["anthropic/claude-sonnet-4.5".to_string()]),
    );
    assert_eq!(base_only.len(), 1);
    let variant_only = catalog_models(
        &models,
        Some(&details),
        &BUILDER,
        Some(&["anthropic/claude-sonnet-4.5:google-vertex".to_string()]),
    );
    assert_eq!(variant_only.len(), 1);
    assert_eq!(
        variant_only[0]["id"],
        "anthropic/claude-sonnet-4.5:google-vertex"
    );
}

#[test]
fn single_provider_models_do_not_duplicate_variants_and_custom_models_are_appended() {
    let models = json!({
        "data": [
            {"id": "acme/chat-one", "output_modalities": ["text"]},
            {"id": "openai/gpt-5", "output_modalities": ["text"]}
        ]
    });
    let details = json!({
        "success": true,
        "data": [
            {
                "slug": "acme/chat-one",
                "name": "Chat One",
                "output_modalities": ["text"],
                "endpoints": [{
                    "provider_slug": "acme",
                    "provider": "Acme",
                    "suitable_api": "chat.completions"
                }]
            },
            {
                "slug": "openai/gpt-5",
                "name": "GPT-5",
                "output_modalities": ["text"],
                "endpoints": [{
                    "provider_slug": "openai",
                    "provider": "OpenAI",
                    "suitable_api": "responses"
                }]
            }
        ]
    });
    let custom = vec![
        ModelSpec::parse("acme/chat-one").expect("existing"),
        ModelSpec::parse("acme/chat-one:partner").expect("known base variant"),
        ModelSpec::parse("newvendor/future-model:beta").expect("unknown"),
    ];
    let out = catalog_models_with_custom(&models, Some(&details), &BUILDER, None, &custom);
    let ids: Vec<&str> = out.iter().map(|m| m["id"].as_str().expect("id")).collect();
    assert_eq!(
        ids,
        [
            "acme/chat-one",
            "acme/chat-one:partner",
            "openai/gpt-5",
            "newvendor/future-model:beta",
        ]
    );
    let partner = &out[1];
    assert_eq!(partner["display_name"], "Chat One · partner");
    assert_eq!(partner["preferred_protocol"], "openai");
    assert_eq!(partner["provider_slug"], "partner");
    assert_eq!(partner["provider_name"], "partner");

    let future = &out[3];
    assert_eq!(future["display_name"], "newvendor/future-model · beta");
    assert_eq!(future["protocols"], json!(["openai"]));
    assert_eq!(future["limit"], json!({"context": 32768, "output": 4096}));
    assert_eq!(future["capabilities"]["output"]["text"], true);
}

#[test]
fn manual_model_test_checks_catalog_and_provider_slug() {
    let models = json!({"data": [{"id": "anthropic/claude-sonnet-4.5"}]});
    let details = json!({
        "success": true,
        "data": [{
            "slug": "anthropic/claude-sonnet-4.5",
            "endpoints": [
                {"provider_slug": "anthropic", "provider": "Anthropic"},
                {"provider_slug": "google-vertex", "provider": "Google Vertex"}
            ]
        }]
    });
    let default_route = test_model_in_catalog(
        &ModelSpec::parse("anthropic/claude-sonnet-4.5").expect("spec"),
        &models,
        Some(&details),
    )
    .expect("default route");
    assert_eq!(default_route["ok"], true);
    assert_eq!(default_route["provider_listed"], Value::Null);
    assert_eq!(
        default_route["available_providers"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );

    let pinned = test_model_in_catalog(
        &ModelSpec::parse("anthropic/claude-sonnet-4.5:google-vertex").expect("spec"),
        &models,
        Some(&details),
    )
    .expect("pinned provider");
    assert_eq!(pinned["provider_listed"], true);
    assert_eq!(pinned["provider_name"], "Google Vertex");
    assert!(
        pinned["message"]
            .as_str()
            .unwrap()
            .contains("Google Vertex")
    );

    let err = test_model_in_catalog(
        &ModelSpec::parse("anthropic/claude-sonnet-4.5:amazon-bedrock").expect("spec"),
        &models,
        Some(&details),
    )
    .expect_err("unknown provider");
    assert_eq!(err.code, "invalid-input");
    assert!(err.message.contains("google-vertex"));
    assert!(err.message.contains("anthropic"));

    let missing = test_model_in_catalog(
        &ModelSpec::parse("acme/nope").expect("spec"),
        &models,
        Some(&details),
    )
    .expect_err("missing model");
    assert_eq!(missing.code, "invalid-input");

    let no_details = test_model_in_catalog(
        &ModelSpec::parse("anthropic/claude-sonnet-4.5:google-vertex").expect("spec"),
        &models,
        None,
    )
    .expect("no provider metadata is still a warning result");
    assert_eq!(no_details["provider_listed"], Value::Null);
}
