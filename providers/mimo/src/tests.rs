//! `provider-mimo` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};

use crate::{
    CHAT_PATH, COUNT_TOKENS_PATH, EMBEDDINGS_PATH, MAX_V26_OUTPUT_LIMIT, MESSAGES_PATH, PAYG,
    PLAN_AMS, PLAN_CN, PLAN_SGP, RESPONSES_PATH, auth_headers, catalog_models, check_key, describe,
    key_outcome, model_max_output, parse_daily_usage_summary, parse_payg_balance,
    parse_token_plan_quota, parse_utc_timestamp, resolve_provider, sanitize_inference_body,
    seed_models, upstream_url,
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
        json!({"context": 1_048_576, "output": 131_072})
    );
    assert_eq!(seeded[0]["capabilities"]["reasoning"], true);
    assert_eq!(seeded[0]["capabilities"]["supports_images"], true);
    assert_eq!(seeded[0]["reasoning_efforts"], json!(["none", "high"]));
    assert_eq!(
        seeded[0]["web_search"],
        json!({
            "protocols": [],
            "with_function_tools": false,
            "quirks": [],
        })
    );
    for m in &seeded {
        assert_eq!(m["limit"]["output"], json!(MAX_V26_OUTPUT_LIMIT));
        assert_eq!(m["reasoning_efforts"], json!(["none", "high"]));
    }

    // 上游返回过大的 max_completion_tokens / max_tokens 时按「谁小为准」裁剪至 131_072，
    // 返回更小的真实上限（如 32_768）时保持更小值不被放大。
    let merged = catalog_models(
        &PAYG,
        Some(&json!({"data": [
            {"id": "mimo-v2.6-pro", "context_length": 1_048_576, "max_completion_tokens": 232_000},
            {"id": "mimo-v2.6-flash", "context_length": 262_144, "max_tokens": 32_768},
            {"id": "text-embedding-mimo"}
        ]})),
        None,
    );
    let pro = merged
        .iter()
        .find(|m| m["id"] == "mimo-v2.6-pro")
        .expect("pro");
    assert_eq!(
        pro["limit"],
        json!({"context": 1_048_576, "output": 131_072})
    );
    let flash = merged
        .iter()
        .find(|m| m["id"] == "mimo-v2.6-flash")
        .expect("flash");
    assert_eq!(
        flash["limit"],
        json!({"context": 262_144, "output": 32_768})
    );
    assert!(merged.iter().any(|m| m["id"] == "mimo-v2.6-pro-ultraspeed"));
    let emb = merged
        .iter()
        .find(|m| m["id"] == "text-embedding-mimo")
        .expect("embedding");
    assert_eq!(emb["protocols"], json!(["embeddings"]));
    assert!(emb.get("web_search").is_none());
    assert!(emb.get("reasoning_efforts").is_none());
}

#[test]
fn clamps_oversized_completion_and_thinking_tokens_and_maps_reasoning_effort() {
    assert_eq!(model_max_output("mimo-v2.6-pro"), 131_072);
    assert_eq!(model_max_output("mimo/mimo-v2.6-flash"), 131_072);
    assert_eq!(model_max_output("mimo-v2.6-pro-ultraspeed"), 131_072);

    // 1. OpenAI Chat Completions: max_completion_tokens 232000 -> 131072, max_tokens 232000 -> 131072,
    //    reasoning_effort "high" -> thinking: {"type": "enabled"}
    let chat_raw = serde_json::to_vec(&json!({
        "model": "mimo-v2.6-pro",
        "max_completion_tokens": 232_000,
        "max_tokens": 232_000,
        "reasoning_effort": "high",
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .expect("json");
    let chat_out: serde_json::Value =
        serde_json::from_slice(&sanitize_inference_body(CHAT_PATH, &chat_raw).expect("rewritten"))
            .expect("parsed");
    assert_eq!(chat_out["max_completion_tokens"], 131_072);
    assert_eq!(chat_out["max_tokens"], 131_072);
    assert!(chat_out.get("reasoning_effort").is_none());
    assert_eq!(chat_out["thinking"], json!({"type": "enabled"}));

    // 2. OpenAI Chat Completions: reasoning_effort "none" -> thinking: {"type": "disabled"}
    let off_raw = serde_json::to_vec(&json!({
        "model": "mimo-v2.6-flash",
        "max_completion_tokens": 8_192,
        "reasoning_effort": "none",
    }))
    .expect("json");
    let off_out: serde_json::Value =
        serde_json::from_slice(&sanitize_inference_body(CHAT_PATH, &off_raw).expect("rewritten"))
            .expect("parsed");
    assert_eq!(off_out["max_completion_tokens"], 8_192);
    assert_eq!(off_out["thinking"], json!({"type": "disabled"}));

    // 3. Smaller requested limit within cap and no reasoning_effort: untouched (None)
    let small_raw = serde_json::to_vec(&json!({
        "model": "mimo-v2.6-pro",
        "max_completion_tokens": 16_384,
        "max_tokens": 4_096,
    }))
    .expect("json");
    assert!(sanitize_inference_body(CHAT_PATH, &small_raw).is_none());

    // 4. Anthropic Messages: max_tokens 232000 -> 131072, thinking.budget_tokens 200000 -> 131071
    let ant_raw = serde_json::to_vec(&json!({
        "model": "mimo-v2.6-pro",
        "max_tokens": 232_000,
        "thinking": {"type": "enabled", "budget_tokens": 200_000},
    }))
    .expect("json");
    let ant_out: serde_json::Value = serde_json::from_slice(
        &sanitize_inference_body(MESSAGES_PATH, &ant_raw).expect("rewritten"),
    )
    .expect("parsed");
    assert_eq!(ant_out["max_tokens"], 131_072);
    assert_eq!(ant_out["thinking"]["budget_tokens"], 131_071);

    // 5. OpenAI Responses: max_output_tokens 232000 -> 131072, reasoning.effort "off" -> "none"
    let resp_raw = serde_json::to_vec(&json!({
        "model": "mimo-v2.6-pro-ultraspeed",
        "max_output_tokens": 232_000,
        "reasoning": {"effort": "off"},
    }))
    .expect("json");
    let resp_out: serde_json::Value = serde_json::from_slice(
        &sanitize_inference_body(RESPONSES_PATH, &resp_raw).expect("rewritten"),
    )
    .expect("parsed");
    assert_eq!(resp_out["max_output_tokens"], 131_072);
    assert_eq!(resp_out["reasoning"]["effort"], "none");

    // 6. Embeddings path is never rewritten
    assert!(sanitize_inference_body(EMBEDDINGS_PATH, &chat_raw).is_none());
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
