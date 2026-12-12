use serde_json::json;
use zenpie_plugins_kit::{b64url_encode, header, header_value};

use crate::*;

fn make_jwt(payload: &serde_json::Value) -> String {
    let h = b64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let p = b64url_encode(&serde_json::to_vec(payload).expect("payload json"));
    format!("{h}.{p}.sig")
}

#[test]
fn settings_and_ui_schema_validate() {
    let d = Settings::from_value(&json!({}));
    assert_eq!(d.client_id, DEFAULT_CLIENT_ID);
    assert_eq!(d.auth_base, DEFAULT_AUTH_BASE);
    assert_eq!(d.codex_base, DEFAULT_CODEX_BASE);
    assert_eq!(
        d.resolved_usage_url(),
        "https://chatgpt.com/backend-api/wham/usage"
    );
    assert_eq!(
        d.models_url(),
        "https://chatgpt.com/backend-api/codex/models?client_version=0.101.0"
    );

    let custom = Settings::from_value(&json!({
        "auth_base": "http://127.0.0.1:9001/",
        "codex_base": "http://127.0.0.1:9002/backend-api/codex/",
        "client_version": "0.105.0",
    }));
    assert_eq!(
        custom.resolved_usage_url(),
        "http://127.0.0.1:9002/backend-api/wham/usage"
    );

    let ui: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(describe(&json!({}))).expect("zenpie-decl 1.1 envelope");
    zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("schema"))
        .expect("valid schema");
    zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
    zenpie_decl::validate_status_view(ui.status.as_ref().expect("status")).expect("valid status");
}

#[test]
fn jwt_and_credential_parsing_cover_oauth_and_codex_cli_auth_json() {
    let jwt = make_jwt(&json!({
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acct-xyz-123",
            "chatgpt_plan_type": "plus"
        },
        "https://api.openai.com/profile": {
            "email": "dev@example.com"
        }
    }));
    let claims = decode_jwt_claims(&jwt);
    assert_eq!(claims.account_id.as_deref(), Some("acct-xyz-123"));
    assert_eq!(claims.email.as_deref(), Some("dev@example.com"));
    assert_eq!(claims.plan_type.as_deref(), Some("plus"));

    // Codex CLI ~/.codex/auth.json nested tokens shape
    let auth_json = json!({
        "tokens": {
            "access_token": jwt,
            "refresh_token": "rt_12345",
            "id_token": jwt
        }
    })
    .to_string();
    let parsed = parse_credential(&auth_json).expect("parse auth.json");
    assert_eq!(parsed.refresh_token.as_deref(), Some("rt_12345"));
    assert_eq!(parsed.account_id.as_deref(), Some("acct-xyz-123"));
    assert_eq!(parsed.email.as_deref(), Some("dev@example.com"));
    assert_eq!(parsed.plan_type.as_deref(), Some("plus"));

    // Raw JWT token paste
    let raw = parse_credential(&jwt).expect("parse raw jwt");
    assert_eq!(raw.account_id.as_deref(), Some("acct-xyz-123"));
    assert!(raw.refresh_token.is_none());
}

#[test]
fn device_and_pkce_oauth_helpers() {
    assert_eq!(
        resolve_oauth_method("").expect("default"),
        OAuthMethod::DeviceCode
    );
    assert_eq!(
        resolve_oauth_method("device_code").expect("device"),
        OAuthMethod::DeviceCode
    );
    assert_eq!(
        resolve_oauth_method("oauth").expect("oauth"),
        OAuthMethod::Pkce
    );
    assert!(resolve_oauth_method("password").is_err());

    let started = interpret_device_start(
        DEFAULT_AUTH_BASE,
        200,
        &json!({
            "device_auth_id": "da_001",
            "user_code": "ABCD-1234",
            "interval": "7"
        }),
    )
    .expect("device start");
    assert_eq!(started.device_auth_id, "da_001");
    assert_eq!(started.user_code, "ABCD-1234");
    assert_eq!(started.interval, 7);
    assert_eq!(
        started.public_payload["verification_uri"],
        "https://auth.openai.com/codex/device"
    );

    assert_eq!(
        interpret_device_poll(403, &json!({})),
        DeviceTokenPoll::Pending
    );
    assert_eq!(
        interpret_device_poll(404, &json!({})),
        DeviceTokenPoll::Pending
    );
    assert_eq!(
        interpret_device_poll(
            200,
            &json!({
                "authorization_code": "ac_99",
                "code_verifier": "cv_99"
            })
        ),
        DeviceTokenPoll::Authorized {
            authorization_code: "ac_99".into(),
            code_verifier: "cv_99".into(),
        }
    );

    let pkce =
        build_pkce_authorize_url(DEFAULT_AUTH_BASE, DEFAULT_CLIENT_ID, &[7u8; 32], &[9u8; 16]);
    assert!(
        pkce.authorize_url
            .starts_with("https://auth.openai.com/oauth/authorize?")
    );
    assert!(pkce.authorize_url.contains("code_challenge_method=S256"));
    assert!(
        pkce.authorize_url
            .contains("codex_cli_simplified_flow=true")
    );

    let callback = format!(
        "http://localhost:1455/auth/callback?code=auth_code_1&state={}",
        pkce.state
    );
    assert_eq!(
        parse_pkce_callback_input(&callback, &pkce.state).expect("callback ok"),
        "auth_code_1"
    );
    assert_eq!(
        parse_pkce_callback_input("raw_code_2", &pkce.state).expect("raw code ok"),
        "raw_code_2"
    );
    assert_eq!(
        parse_pkce_callback_input("", &pkce.state)
            .expect_err("empty waits")
            .code,
        "refused"
    );
    assert_eq!(
        parse_pkce_callback_input(
            "http://localhost:1455/auth/callback?code=x&state=wrong",
            &pkce.state
        )
        .expect_err("mismatch")
        .code,
        "state-mismatch"
    );
}

#[test]
fn normalize_responses_body_and_sse_aggregation() {
    let raw = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "stream": false,
        "store": true,
        "temperature": 0.7,
        "max_output_tokens": 2048,
        "previous_response_id": "resp_old",
        "input": [
            {"role": "system", "content": "Be concise."},
            {"role": "user", "content": [{"type": "input_text", "text": "hi"}]}
        ]
    }))
    .expect("json");
    let prep = normalize_responses_body(&raw).expect("normalize");
    assert!(!prep.client_wants_stream);
    let out: serde_json::Value = serde_json::from_slice(&prep.body).expect("out json");
    assert_eq!(out["stream"], true);
    assert_eq!(out["store"], false);
    assert_eq!(out["instructions"], "Be concise.");
    assert_eq!(out["input"].as_array().expect("arr").len(), 1);
    assert!(out.get("temperature").is_none());
    assert!(out.get("max_output_tokens").is_none());
    assert!(out.get("previous_response_id").is_none());

    let headers = auth_headers(
        &json!([
            header("authorization", "Bearer gw-secret"),
            header("x-custom", "1")
        ]),
        "at_live",
        Some("acct-1"),
        true,
    );
    let hval = serde_json::Value::Array(headers);
    assert_eq!(
        header_value(&hval, "authorization").as_deref(),
        Some("Bearer at_live")
    );
    assert_eq!(
        header_value(&hval, "chatgpt-account-id").as_deref(),
        Some("acct-1")
    );
    assert_eq!(
        header_value(&hval, "originator").as_deref(),
        Some("codex_cli_rs")
    );
    assert_eq!(header_value(&hval, "x-custom").as_deref(), Some("1"));

    let sse = concat!(
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hel\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[]}}\n\n",
        "data: [DONE]\n\n"
    );
    let completed = extract_completed_response_from_sse(sse.as_bytes()).expect("completed");
    assert_eq!(completed["id"], "resp_1");
    assert_eq!(completed["status"], "completed");
}

#[test]
fn catalog_and_quota_parsing() {
    let models = catalog_models(
        &json!({
            "models": [
                {
                    "slug": "gpt-5.4",
                    "display_name": "GPT-5.4",
                    "context_window": 1050000,
                    "default_reasoning_level": "high",
                    "supported_reasoning_levels": [
                        {"effort": "low"},
                        {"effort": "medium"},
                        {"effort": "high"},
                        {"effort": "xhigh"}
                    ],
                    "input_modalities": ["text", "image"],
                    "visibility": "list"
                },
                {
                    "slug": "internal-hidden",
                    "visibility": "hide"
                }
            ]
        }),
        None,
    );
    assert_eq!(models.len(), 1);
    assert_eq!(models[0]["id"], "gpt-5.4");
    assert_eq!(models[0]["protocols"], json!(["openai_responses"]));
    assert_eq!(models[0]["preferred_api"], "responses");
    assert_eq!(models[0]["default_reasoning_effort"], "high");
    assert_eq!(
        models[0]["reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh"])
    );
    assert_eq!(models[0]["limit"]["context"], 1_050_000);

    let quota = parse_usage_response(&json!({
        "plan_type": "plus",
        "rate_limit": {
            "allowed": true,
            "limit_reached": false,
            "primary_window": {
                "used_percent": 25,
                "limit_window_seconds": 18000,
                "reset_at": 1784530149
            },
            "secondary_window": {
                "used_percent": 40,
                "limit_window_seconds": 604800,
                "reset_at": 1785130149
            }
        },
        "code_review_rate_limit": {
            "primary_window": {
                "used_percent": 10,
                "limit_window_seconds": 86400
            }
        }
    }))
    .expect("quota");
    assert_eq!(quota["tier"], "ChatGPT Plus");
    assert_eq!(quota["healthy"], true);
    assert_eq!(quota["windows"].as_array().expect("arr").len(), 3);
    assert_eq!(quota["windows"][0]["name"], "5 小时");
    assert_eq!(quota["windows"][1]["name"], "7 天");
    assert_eq!(quota["windows"][2]["aside"], true);
}
