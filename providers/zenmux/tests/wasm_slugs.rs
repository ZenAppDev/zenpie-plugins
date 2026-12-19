use serde_json::{Value, json};
use zenpie_host::bus::ErrorCode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

const PAYG: &str = "zenmux-payg";
const PAYG_KEY: &str = "sk-payg-1";

fn args(provider: &str) -> Value {
    json!({ "provider-id": provider })
}

#[tokio::test]
async fn provider_slug_variants_custom_models_and_test_model_action_work_end_to_end() {
    let fx = Fixture::with_settings(
        &[(PAYG, PAYG_KEY)],
        json!({"custom_models": "acme/future-model:partner"}),
    );
    let models_reply = || {
        Reply::json(
            200,
            &json!({"data": [{
                "id": "anthropic/claude-sonnet-4.5",
                "display_name": "Anthropic: Claude Sonnet 4.5",
                "output_modalities": ["text"]
            }]}),
        )
    };
    let details_reply = || {
        Reply::json(
            200,
            &json!({
                "success": true,
                "data": [{
                    "slug": "anthropic/claude-sonnet-4.5",
                    "name": "Claude Sonnet 4.5",
                    "output_modalities": ["text"],
                    "endpoints": [
                        {"provider_slug": "anthropic", "provider": "Anthropic", "suitable_api": "messages"},
                        {"provider_slug": "google-vertex", "provider": "Google Vertex", "suitable_api": "messages"}
                    ]
                }]
            }),
        )
    };
    fx.http.push(models_reply());
    fx.http.push(details_reply());
    let catalog = fx.provider("models", args(PAYG)).await.expect("models");
    assert_eq!(
        catalog
            .as_array()
            .expect("array")
            .iter()
            .map(|m| m["id"].as_str().expect("id"))
            .collect::<Vec<_>>(),
        [
            "acme/future-model:partner",
            "anthropic/claude-sonnet-4.5",
            "anthropic/claude-sonnet-4.5:anthropic",
            "anthropic/claude-sonnet-4.5:google-vertex",
        ]
    );

    fx.http.push(models_reply());
    fx.http.push(details_reply());
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {
                "action": "test_model",
                "inputs": {
                    "model_id": "anthropic/claude-sonnet-4.5",
                    "provider_slug": "google-vertex"
                }
            }}),
        )
        .await
        .expect("test_model");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["provider_listed"], true);
    assert_eq!(tested["provider_name"], "Google Vertex");
    assert_eq!(tested["provider_id"], PAYG);
    assert_eq!(
        tested["model_id"],
        "anthropic/claude-sonnet-4.5:google-vertex"
    );

    fx.http.push(models_reply());
    fx.http.push(details_reply());
    let default_route = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {
                "action": "test_model",
                "inputs": {"model_id": "anthropic/claude-sonnet-4.5"}
            }}),
        )
        .await
        .expect("test_model default");
    assert_eq!(default_route["ok"], true);
    assert_eq!(default_route["provider_listed"], Value::Null);
    assert!(
        default_route["message"]
            .as_str()
            .expect("message")
            .contains("原厂")
    );

    fx.http.push(models_reply());
    fx.http.push(details_reply());
    let err = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {
                "action": "test_model",
                "inputs": {
                    "model_id": "anthropic/claude-sonnet-4.5",
                    "provider_slug": "amazon-bedrock"
                }
            }}),
        )
        .await
        .expect_err("unlisted provider");
    assert_eq!(err.code, ErrorCode::InvalidInput);
    assert!(err.message.contains("google-vertex"));
}
