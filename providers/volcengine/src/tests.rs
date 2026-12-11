//! `provider-volcengine` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};

use crate::{
    AGENT, CHAT_PATH, CODING, EMBEDDINGS_PATH, MESSAGES_PATH, PAYG, RESPONSES_PATH,
    ark_plan_seed_models, auth_headers, catalog_models, check_key, describe, resolve_provider,
    upstream_url,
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
    assert!(
        seeds.iter().any(|m| m["id"] == "doubao-seedream-5-0-260128"
            && m["capabilities"]["output"]["image"] == true)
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
                {"id": "doubao-embedding-text-240715"}
            ]
        }),
        None,
    );
    assert_eq!(payg.len(), 2);
    assert_eq!(payg[0]["web_search"]["quirks"], json!(["ark_minimal_tool"]));
    assert_eq!(payg[1]["protocols"], json!(["embeddings"]));
    assert!(payg[1].get("web_search").is_none());
}

#[test]
fn ui_decl_validates() {
    let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
    validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&ui.actions).expect("actions");
    validate_status_view(ui.status.as_ref().expect("status")).expect("status");
}
