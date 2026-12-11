//! `provider-qwen` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};

use crate::{
    ALIBABA_PLAN, BAILIAN_PLAN, CHAT_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, QWEN_CN, QWEN_GLOBAL,
    QWEN_PLAN, RERANK_PATH, SYSTEMONE_PATH, alibaba_plan_models, auth_headers, catalog_models,
    check_key, describe, resolve_provider, upstream_url,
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
    assert_eq!(models.len(), 3);
    assert_eq!(models[1]["protocols"], json!(["embeddings"]));
    assert_eq!(models[2]["protocols"], json!(["rerank"]));
}

#[test]
fn ui_decl_validates() {
    let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
    validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&ui.actions).expect("actions");
    validate_status_view(ui.status.as_ref().expect("status")).expect("status");
}
