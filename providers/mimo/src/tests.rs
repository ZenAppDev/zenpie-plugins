//! `provider-mimo` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};

use crate::{
    CHAT_PATH, COUNT_TOKENS_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, PAYG, PLAN_AMS, PLAN_CN,
    PLAN_SGP, RESPONSES_PATH, auth_headers, catalog_models, check_key, describe, key_outcome,
    parse_daily_usage_summary, parse_payg_balance, parse_token_plan_quota, parse_utc_timestamp,
    resolve_provider, seed_models, upstream_url,
};

#[test]
fn routing_and_key_prefix_validation() {
    assert_eq!(
        upstream_url(&PLAN_CN, CHAT_PATH).as_deref(),
        Some("https://token-plan-cn.xiaomimimo.com/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(&PLAN_SGP, RESPONSES_PATH).as_deref(),
        Some("https://token-plan-sgp.xiaomimimo.com/v1/responses")
    );
    assert_eq!(
        upstream_url(&PLAN_AMS, MESSAGES_PATH).as_deref(),
        Some("https://token-plan-ams.xiaomimimo.com/anthropic/v1/messages")
    );
    assert_eq!(
        upstream_url(&PAYG, COUNT_TOKENS_PATH).as_deref(),
        Some("https://api.xiaomimimo.com/anthropic/v1/messages/count_tokens")
    );
    assert_eq!(
        upstream_url(&PAYG, EMBEDDINGS_PATH).as_deref(),
        Some("https://api.xiaomimimo.com/v1/embeddings")
    );
    assert_eq!(upstream_url(&PLAN_CN, EMBEDDINGS_PATH), None);
    assert_eq!(upstream_url(&PAYG, "/v1/chat/completions?a=1"), None);

    assert!(check_key(&PLAN_CN, "tp-123").is_ok());
    assert!(check_key(&PLAN_SGP, "ttp-456").is_ok());
    assert!(check_key(&PAYG, "sk-789").is_ok());

    let err_sk_in_plan = check_key(&PLAN_CN, "sk-wrong").expect_err("sk in plan");
    assert_eq!(err_sk_in_plan.code, "unauthorized");
    assert!(err_sk_in_plan.message.contains("Token Plan"));

    let err_tp_in_payg = check_key(&PAYG, "tp-wrong").expect_err("tp in payg");
    assert_eq!(err_tp_in_payg.code, "unauthorized");
    assert!(err_tp_in_payg.message.contains("Token Plan"));

    let headers = json!([
        {"name": "authorization", "value": "QmVhcmVyIGdhdGV3YXk="},
        {"name": "user-agent", "value": "Y2xhdWRlLWNsaS8yLjE="}
    ]);
    let ant = auth_headers(&headers, "tp-1", MESSAGES_PATH);
    assert!(ant.iter().any(|h| h["name"] == "x-api-key"));
    assert!(ant.iter().any(|h| h["name"] == "anthropic-version"));
    assert!(ant.iter().any(|h| h["name"] == "user-agent"));
    assert!(!ant.iter().any(|h| h["name"] == "authorization"));

    let oai = auth_headers(&headers, "sk-1", CHAT_PATH);
    assert!(oai.iter().any(|h| h["name"] == "authorization"));
    assert!(!oai.iter().any(|h| h["name"] == "x-api-key"));
    assert_eq!(key_outcome(429, None), ("rate-limited", Some(5_000)));
    assert!(resolve_provider("unknown").is_err());
}

#[test]
fn models_enrichment_and_seed_fallback() {
    let seeded = seed_models(None);
    assert_eq!(seeded.len(), 3);
    assert_eq!(seeded[0]["id"], "mimo-v2.6-pro");
    assert_eq!(
        seeded[0]["limit"],
        json!({"context": 1_048_576, "output": 232_000})
    );
    assert_eq!(seeded[0]["capabilities"]["reasoning"], true);
    assert_eq!(seeded[0]["capabilities"]["supports_images"], true);

    let merged = catalog_models(
        &PAYG,
        Some(&json!({"data": [{"id": "mimo-v2.6-pro"}, {"id": "text-embedding-mimo"}]})),
        None,
    );
    assert!(merged.iter().any(|m| m["id"] == "mimo-v2.6-pro"));
    assert!(merged.iter().any(|m| m["id"] == "mimo-v2.6-flash"));
    assert!(merged.iter().any(|m| m["id"] == "mimo-v2.6-pro-ultraspeed"));
    let emb = merged
        .iter()
        .find(|m| m["id"] == "text-embedding-mimo")
        .expect("embedding");
    assert_eq!(emb["protocols"], json!(["embeddings"]));
}

#[test]
fn quota_and_daily_usage_parsing() {
    assert_eq!(
        parse_utc_timestamp("2026-12-31 23:59:59").as_deref(),
        Some("2026-12-31T23:59:59Z")
    );

    let plan = parse_token_plan_quota(
        &PLAN_CN,
        &json!({
            "plan_code": "Pro",
            "period": {
                "start_at": "2026-12-01 00:00:00",
                "end_at": "2026-12-31 23:59:59"
            },
            "quota": {
                "total_credits": 1000.0,
                "used_credits": 250.0,
                "remaining_credits": 750.0
            }
        }),
    )
    .expect("plan quota");
    assert_eq!(plan["tier"], "Pro");
    assert_eq!(plan["windows"][0]["name"], "Credits");
    assert_eq!(plan["windows"][0]["used"], 250.0);
    assert_eq!(plan["windows"][0]["limit"], 1000.0);
    assert_eq!(plan["windows"][0]["usage_percent"], 25.0);
    assert_eq!(plan["windows"][0]["resets_at"], "2026-12-31T23:59:59Z");
    assert_eq!(plan["windows"][0]["unit"], "credits");

    let payg = parse_payg_balance(
        &PAYG,
        &json!({
            "is_available": true,
            "balance_infos": [{
                "currency": "CNY",
                "total_available": 88.5,
                "cash_balance": 80.0,
                "gift_balance": 8.5
            }]
        }),
    )
    .expect("payg quota");
    assert_eq!(payg["balance"], 88.5);
    assert_eq!(payg["top_up"], 80.0);
    assert_eq!(payg["bonus"], 8.5);
    assert_eq!(payg["currency"], "CNY");
    assert_eq!(payg["display"], "¥88.50");
    assert_eq!(payg["healthy"], true);

    let summary = parse_daily_usage_summary(
        Some(
            &json!({"data": [{"request_count": 12, "input_tokens": 1000, "output_tokens": 500, "cached_tokens": 200}]}),
        ),
        Some(&json!({"data": [{"amount": 1.25, "currency": "CNY"}]})),
        Some("2026-12-01"),
        Some("2026-12-10"),
    );
    assert_eq!(summary["total_requests"], 12);
    assert_eq!(summary["total_tokens"], 1500);
    assert_eq!(summary["total_cost"], 1.25);
    assert!(
        summary["message"]
            .as_str()
            .is_some_and(|m| m.contains("¥1.25"))
    );
}

#[test]
fn ui_decl_validates() {
    let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
    validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&ui.actions).expect("actions");
    validate_status_view(ui.status.as_ref().expect("status")).expect("status");
}
