//! `provider-kimi` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};

use crate::{
    CHAT_PATH, CODE_CN, CODE_GLOBAL, MESSAGES_PATH, PAYG_CN, PAYG_GLOBAL, auth_headers,
    catalog_models, check_key, describe, parse_coding_usages, parse_moonshot_balance,
    resolve_provider, seed_models, upstream_url,
};

#[test]
fn routing_and_headers() {
    assert_eq!(
        upstream_url(&CODE_CN, CHAT_PATH).as_deref(),
        Some("https://api.kimi.com/coding/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(&CODE_CN, MESSAGES_PATH).as_deref(),
        Some("https://api.kimi.com/coding/v1/messages")
    );
    assert_eq!(
        upstream_url(&CODE_GLOBAL, MESSAGES_PATH).as_deref(),
        Some("https://api.kimi.ai/coding/v1/messages")
    );
    assert_eq!(
        upstream_url(&PAYG_CN, CHAT_PATH).as_deref(),
        Some("https://api.moonshot.cn/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(&PAYG_GLOBAL, MESSAGES_PATH).as_deref(),
        Some("https://api.moonshot.ai/anthropic/v1/messages")
    );
    assert!(check_key("sk-kimi-1").is_ok());
    assert!(check_key("").is_err());
    assert!(resolve_provider("unknown").is_err());

    let h = json!([{"name": "authorization", "value": "eA=="}]);
    let ant = auth_headers(&h, "k1", MESSAGES_PATH);
    assert!(ant.iter().any(|x| x["name"] == "x-api-key"));
    assert!(ant.iter().any(|x| x["name"] == "anthropic-version"));
    assert!(!ant.iter().any(|x| x["name"] == "authorization"));
}

#[test]
fn models_and_quota_parsing() {
    let seeds = seed_models(None);
    assert!(!seeds.is_empty());
    assert_eq!(
        seeds[0]["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );
    let models = catalog_models(
        &json!({"data": [{"id": "kimi-for-coding"}, {"id": "kimi-k2.5"}]}),
        None,
    );
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["reasoning_efforts"], json!(["none", "high"]));
    assert_eq!(
        models[0]["web_search"],
        json!({"protocols": [], "with_function_tools": false, "quirks": []})
    );

    let coding_q = parse_coding_usages(
        &CODE_CN,
        &json!({
            "usages": {
                "limit_5h": {"used": 10, "limit": 100, "reset_at": "2026-12-11T17:00:00Z"},
                "limit_7d": {"used": 20, "limit": 500},
                "limit_month_total": {"used": 50, "limit": 1000},
                "limit_month_code": {"used": 40, "limit": 800}
            },
            "limits": [
                {
                    "window": {"duration": 300, "timeUnit": "TIME_UNIT_MINUTE"},
                    "detail": {"limit": "200", "used": "50", "remaining": "150", "resetTime": "2026-12-11T16:00:00Z"}
                }
            ],
            "usage": {"limit": "100", "used": "25", "remaining": "75", "resetTime": "2026-12-18T00:00:00Z"},
            "booster_wallet": {"balance": 15.0, "currency": "CNY"}
        }),
    )
    .expect("coding usages");
    assert_eq!(coding_q["healthy"], true);
    assert_eq!(coding_q["balance"], 15.0);
    let wins = coding_q["windows"].as_array().expect("windows");
    assert!(wins.iter().any(|w| w["name"] == "5 小时"));
    assert!(wins.iter().any(|w| w["name"] == "7 天"));
    assert!(wins.iter().any(|w| w["name"] == "本月总额"));
    assert!(wins.iter().any(|w| w["name"] == "本月编程"));
    assert!(
        wins.iter()
            .any(|w| w["name"] == "Booster 加油包" && w["aside"] == true)
    );

    let bal_cn = parse_moonshot_balance(
        &PAYG_CN,
        &json!({
            "code": 0,
            "status": true,
            "data": {"available_balance": 45.67, "cash_balance": 40.67, "voucher_balance": 5.0}
        }),
    )
    .expect("cn bal");
    assert_eq!(bal_cn["balance"], 45.67);
    assert_eq!(bal_cn["currency"], "CNY");
    assert_eq!(bal_cn["display"], "¥45.67");
    assert_eq!(bal_cn["top_up"], 40.67);
    assert_eq!(bal_cn["bonus"], 5.0);

    let bal_global = parse_moonshot_balance(
        &PAYG_GLOBAL,
        &json!({
            "data": {"available_balance": 12.5, "cash_balance": 12.5, "voucher_balance": 0.0}
        }),
    )
    .expect("global bal");
    assert_eq!(bal_global["currency"], "USD");
    assert_eq!(bal_global["display"], "$12.5000");
}

#[test]
fn ui_decl_validates() {
    let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
    validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
    validate_actions(&ui.actions).expect("actions");
    validate_status_view(ui.status.as_ref().expect("status")).expect("status");
}
