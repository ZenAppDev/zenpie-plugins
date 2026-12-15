//! `provider-kimi` 单元测试。

use serde_json::json;
use zenpie_decl::{
    PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
};
use zenpie_plugins_kit::header_value;

use crate::{
    CHAT_PATH, CODE_CN, CODE_GLOBAL, DEFAULT_OAUTH_CLIENT_ID, DeviceTokenPoll, MESSAGES_PATH,
    OAuthCredential, PAYG_CN, PAYG_GLOBAL, StoredCredential, auth_headers, build_device_auth_body,
    build_device_token_body, build_refresh_token_body, catalog_models, check_key, describe,
    device_authorization_url, interpret_device_auth_start, interpret_device_token_poll,
    interpret_refresh_response, oauth_auth_headers, oauth_token_url, parse_coding_usages,
    parse_credential, parse_moonshot_balance, resolve_oauth_client_id, resolve_oauth_host,
    resolve_provider, seed_models, upstream_url, validate_oauth_authorize,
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

    let oa_hdrs = serde_json::Value::Array(oauth_auth_headers(
        &h,
        "oa_tok_1",
        "dev-uuid-1",
        MESSAGES_PATH,
    ));
    assert_eq!(
        header_value(&oa_hdrs, "authorization").as_deref(),
        Some("Bearer oa_tok_1")
    );
    assert_eq!(
        header_value(&oa_hdrs, "x-msh-platform").as_deref(),
        Some("kimi_cli")
    );
    assert_eq!(
        header_value(&oa_hdrs, "x-msh-device-id").as_deref(),
        Some("dev-uuid-1")
    );
    assert_eq!(
        header_value(&oa_hdrs, "anthropic-version").as_deref(),
        Some("2023-06-01")
    );
}

#[test]
fn oauth_device_flow_and_dual_credentials() {
    assert_eq!(CODE_CN.auth_methods(), &["device_code", "api_key"]);
    assert_eq!(CODE_GLOBAL.auth_methods(), &["device_code", "api_key"]);
    assert_eq!(PAYG_CN.auth_methods(), &["api_key"]);

    assert!(validate_oauth_authorize(&CODE_CN, "").is_ok());
    assert!(validate_oauth_authorize(&CODE_CN, "device_code").is_ok());
    assert!(validate_oauth_authorize(&CODE_GLOBAL, "oauth").is_ok());
    assert_eq!(
        validate_oauth_authorize(&PAYG_CN, "device_code")
            .expect_err("payg unsupported")
            .code,
        "unsupported"
    );

    assert_eq!(
        resolve_oauth_host(&json!({}), &CODE_CN),
        "https://auth.kimi.com"
    );
    assert_eq!(
        resolve_oauth_host(&json!({}), &CODE_GLOBAL),
        "https://auth.kimi.ai"
    );
    assert_eq!(
        resolve_oauth_host(
            &json!({"oauth_host": "https://auth.kimi.com/"}),
            &CODE_GLOBAL
        ),
        "https://auth.kimi.com"
    );
    assert_eq!(
        resolve_oauth_client_id(&json!({}), &CODE_CN),
        DEFAULT_OAUTH_CLIENT_ID
    );
    assert_eq!(
        device_authorization_url("https://auth.kimi.com/"),
        "https://auth.kimi.com/api/oauth/device_authorization"
    );
    assert_eq!(
        oauth_token_url("https://auth.kimi.ai/"),
        "https://auth.kimi.ai/api/oauth/token"
    );
    assert!(build_device_auth_body("cid").contains("client_id=cid"));
    assert!(build_device_token_body("cid", "dc").contains("device_code=dc"));
    assert!(build_refresh_token_body("cid", "rt").contains("refresh_token=rt"));

    let start = interpret_device_auth_start(
        200,
        &json!({
            "device_code": "dc_1",
            "user_code": "KIMI-1234",
            "verification_uri": "https://auth.kimi.com/device",
            "verification_uri_complete": "https://auth.kimi.com/device?user_code=KIMI-1234",
            "interval": 5,
            "expires_in": 600
        }),
    )
    .expect("device start");
    assert_eq!(start.device_code, "dc_1");
    assert_eq!(start.public_payload["auth_id"], "dc_1");
    assert_eq!(start.public_payload["user_code"], "KIMI-1234");

    assert_eq!(
        interpret_device_token_poll(
            400,
            &json!({"error": "authorization_pending"}),
            "dev-1",
            "https://auth.kimi.com"
        ),
        DeviceTokenPoll::Pending
    );
    let approved = interpret_device_token_poll(
        200,
        &json!({
            "access_token": "kimi_at_1",
            "refresh_token": "kimi_rt_1",
            "scope": "kimi-code"
        }),
        "dev-1",
        "https://auth.kimi.com",
    );
    let DeviceTokenPoll::Approved(cred) = approved else {
        panic!("expected Approved");
    };
    assert_eq!(cred.access_token, "kimi_at_1");
    assert_eq!(cred.refresh_token.as_deref(), Some("kimi_rt_1"));

    // Dual credential parsing: plain API key vs OAuth JSON
    assert_eq!(
        parse_credential("sk-kimi-plain").expect("api key"),
        StoredCredential::ApiKey("sk-kimi-plain".into())
    );
    let roundtrip = parse_credential(&cred.to_json().to_string()).expect("oauth json");
    assert_eq!(roundtrip, StoredCredential::OAuth(cred.clone()));

    let refreshed = interpret_refresh_response(
        200,
        &json!({"access_token": "kimi_at_2", "refresh_token": "kimi_rt_2"}),
        &cred,
    )
    .expect("refresh");
    assert_eq!(refreshed.access_token, "kimi_at_2");
    assert_eq!(refreshed.refresh_token.as_deref(), Some("kimi_rt_2"));
    assert_eq!(refreshed.device_id.as_deref(), Some("dev-1"));

    let expired_err = interpret_refresh_response(
        400,
        &json!({"error": "invalid_grant"}),
        &OAuthCredential {
            access_token: "a".into(),
            refresh_token: Some("r".into()),
            device_id: None,
            oauth_host: None,
            scope: None,
        },
    )
    .expect_err("needs-reauth");
    assert_eq!(expired_err.code, "needs-reauth");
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
        &json!({"data": [{"id": "kimi-for-coding", "display_name": "K2.8 Preview"}, {"id": "kimi-k2.5", "name": " "}]}),
        None,
    );
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["name"], "K2.8 Preview");
    assert_eq!(models[1]["name"], "kimi-k2.5");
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
