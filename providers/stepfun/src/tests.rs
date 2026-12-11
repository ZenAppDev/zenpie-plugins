//! `provider-stepfun` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};

use crate::{
    CHAT_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, PAYG_CN, PAYG_GLOBAL, PLAN_CN, PLAN_GLOBAL,
    auth_headers, catalog_models, check_key, describe, parse_accounts_balance, parse_plan_usage,
    resolve_provider, seed_models, upstream_url,
};

#[test]
fn routing_and_headers() {
    assert_eq!(
        upstream_url(&PLAN_CN, CHAT_PATH).as_deref(),
        Some("https://api.stepfun.com/step_plan/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(&PLAN_CN, MESSAGES_PATH).as_deref(),
        Some("https://api.stepfun.com/step_plan/v1/messages")
    );
    assert_eq!(
        upstream_url(&PAYG_CN, CHAT_PATH).as_deref(),
        Some("https://api.stepfun.com/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(&PAYG_CN, MESSAGES_PATH).as_deref(),
        Some("https://api.stepfun.com/v1/messages")
    );
    assert_eq!(
        upstream_url(&PAYG_GLOBAL, EMBEDDINGS_PATH).as_deref(),
        Some("https://api.stepfun.ai/v1/embeddings")
    );
    assert_eq!(upstream_url(&PLAN_GLOBAL, EMBEDDINGS_PATH), None);

    assert!(check_key("sk-step-1").is_ok());
    assert!(check_key("bad key").is_err());
    assert!(resolve_provider("unknown").is_err());

    let h = json!([{"name": "authorization", "value": "eA=="}]);
    let ant = auth_headers(&h, "k1", MESSAGES_PATH);
    assert!(ant.iter().any(|x| x["name"] == "x-api-key"));
    assert!(ant.iter().any(|x| x["name"] == "anthropic-version"));
    assert!(!ant.iter().any(|x| x["name"] == "authorization"));
}

#[test]
fn models_and_quota_parsing() {
    assert!(!seed_models(None).is_empty());
    let models = catalog_models(
        &json!({"data": [{"id": "step-3.7"}, {"id": "step-3.5-flash"}]}),
        None,
    );
    assert_eq!(models.len(), 2);
    assert_eq!(
        models[0]["reasoning_efforts"],
        json!(["low", "medium", "high"])
    );
    assert_eq!(models[1]["reasoning_efforts"], json!(["low", "high"]));

    let plan_q = parse_plan_usage(
        &PLAN_CN,
        &json!({
            "plan": {
                "name": "Step Plan Pro",
                "subscription": { "expires_at_ms": 1798675200000_i64 }
            },
            "quota": {
                "allowed": true,
                "windows": [
                    {
                        "name": "5 小时",
                        "used": 20.0,
                        "limit": 100.0,
                        "usage_percent": 20.0,
                        "resets_at_ms": 1798675200000_i64
                    }
                ],
                "credit_buckets": [
                    {"used": 10.0, "limit": 50.0, "resets_at_ms": 1798675200000_i64},
                    {"used": 5.0, "limit": 50.0, "resets_at_ms": 1798675200000_i64}
                ]
            }
        }),
    )
    .expect("plan quota");
    assert_eq!(plan_q["tier"], "Step Plan Pro");
    assert_eq!(plan_q["healthy"], true);
    assert_eq!(plan_q["windows"][0]["name"], "5 小时");
    assert_eq!(plan_q["windows"][1]["name"], "Credits");
    assert_eq!(plan_q["windows"][1]["used"], 15.0);
    assert_eq!(plan_q["windows"][1]["limit"], 100.0);
    assert_eq!(plan_q["windows"][1]["usage_percent"], 15.0);

    let cn_bal = parse_accounts_balance(
        &PAYG_CN,
        &json!({
            "total_cash_balance": 30.0,
            "total_voucher_balance": 12.5
        }),
    )
    .expect("cn balance");
    assert_eq!(cn_bal["balance"], 42.5);
    assert_eq!(cn_bal["top_up"], 30.0);
    assert_eq!(cn_bal["bonus"], 12.5);
    assert_eq!(cn_bal["currency"], "CNY");
    assert_eq!(cn_bal["display"], "¥42.50");

    let global_bal = parse_accounts_balance(
        &PAYG_GLOBAL,
        &json!({
            "total_cash_balance": 10.0,
            "total_voucher_balance": 2.5
        }),
    )
    .expect("global balance");
    assert_eq!(global_bal["currency"], "USD");
    assert_eq!(global_bal["display"], "$12.5000");
}

#[test]
fn ui_decl_validates() {
    let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
    validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&ui.actions).expect("actions");
    validate_status_view(ui.status.as_ref().expect("status")).expect("status");
}
