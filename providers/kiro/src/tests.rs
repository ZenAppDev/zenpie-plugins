//! `provider-kiro` 单元测试：认证解析、模型目录、配额、AWS EventStream 二进制帧与 Anthropic 协议转译。

use serde_json::{Map, Value, json};

use crate::translate::{
    AnthropicStreamConverter, aggregate_eventstream_to_anthropic_json, build_kiro_request,
    strip_billing_header,
};
use crate::{
    AuthKind, BUILDER_ID_PROFILE_ARN, DEFAULT_START_URL, DevicePollOutcome, EventStreamDecoder,
    KIRO_PKCE_PORT, OidcClient, Settings, build_kiro_portal_pkce, build_local_import_descriptor,
    catalog_models, describe, encode_event_frame, extract_region_from_profile_arn,
    interpret_device_poll, interpret_device_start, interpret_idc_token, interpret_oidc_register,
    interpret_social_refresh, interpret_social_token_exchange, list_providers, parse_credential,
    parse_import_input, parse_kiro_portal_callback, parse_usage_response, seed_models,
};

#[test]
fn parses_all_three_credential_paths() {
    let api_key = parse_credential("ksk_live_abc123").expect("api key");
    assert_eq!(api_key.auth_kind, AuthKind::ApiKey);
    assert!(!api_key.can_refresh());

    let social_json = json!({
        "accessToken": "tok_social_1",
        "refreshToken": "rt_social_1",
        "profileArn": "arn:aws:codewhisperer:eu-central-1:123456789012:profile/XYZ",
        "authMethod": "social"
    })
    .to_string();
    let social = parse_credential(&social_json).expect("social");
    assert_eq!(social.auth_kind, AuthKind::Social);
    assert!(social.can_refresh());
    assert_eq!(
        extract_region_from_profile_arn(social.profile_arn.as_deref().unwrap()),
        Some("eu-central-1")
    );

    let cfg = Settings::from_value(&json!({}));
    assert_eq!(cfg.effective_region(Some(&social)), "eu-central-1");

    let oidc_json = json!({
        "auth_type": "sso_oidc",
        "access_token": "tok_idc",
        "refresh_token": "rt_idc",
        "client_id": "cid_1",
        "client_secret": "csec_1",
        "start_url": DEFAULT_START_URL
    })
    .to_string();
    let oidc = parse_credential(&oidc_json).expect("oidc");
    assert_eq!(oidc.auth_kind, AuthKind::SsoOidc);
    assert!(oidc.can_refresh());
    assert_eq!(
        cfg.effective_profile_arn(&oidc).as_deref(),
        Some(BUILDER_ID_PROFILE_ARN)
    );
    let custom_arn = "arn:aws:codewhisperer:us-east-1:123456789012:profile/CUSTOM";
    let overridden = Settings::from_value(&json!({"profile_arn": custom_arn}));
    assert_eq!(
        overridden.effective_profile_arn(&oidc).as_deref(),
        Some(BUILDER_ID_PROFILE_ARN),
        "号池中凭据自带的 ARN 不得被全局设置覆盖"
    );
    let mut without_arn = oidc.clone();
    without_arn.profile_arn = None;
    assert_eq!(
        overridden.effective_profile_arn(&without_arn).as_deref(),
        Some(custom_arn),
        "凭据缺少 ARN 时继续使用设置项"
    );
}

#[test]
fn refresh_expiry_is_absolute_and_supports_both_wire_formats() {
    let mut cred = parse_credential(
        &json!({
            "auth_type":"sso_oidc", "access_token":"old", "refresh_token":"rt",
            "client_id":"cid", "client_secret":"sec", "expires_at":1
        })
        .to_string(),
    )
    .expect("credential");
    crate::oauth::apply_refresh_expiry(&mut cred, &json!({"expiresIn":3600}), 1_000);
    assert_eq!(cred.expires_at, Some(4_600));
    crate::oauth::apply_refresh_expiry(&mut cred, &json!({"expires_in":"120"}), 2_000);
    assert_eq!(cred.expires_at, Some(2_120));
    crate::oauth::apply_refresh_expiry(&mut cred, &json!({}), 2_000);
    assert_eq!(cred.expires_at, None);
}

#[test]
fn only_expired_credentials_refresh_on_forbidden_response() {
    use crate::is_expired_auth_response;
    assert!(is_expired_auth_response(401, None, 1_000));
    assert!(is_expired_auth_response(403, Some(1_000), 1_000));
    assert!(!is_expired_auth_response(403, Some(1_001), 1_000));
    assert!(!is_expired_auth_response(403, None, 1_000));
    assert!(!is_expired_auth_response(429, Some(1), 1_000));
}

#[test]
fn oidc_device_flow_and_refresh_interpreters() {
    let client = interpret_oidc_register(
        200,
        &json!({ "clientId": "cid_9", "clientSecret": "sec_9" }),
    )
    .expect("register");
    assert_eq!(client.client_id, "cid_9");

    let start = interpret_device_start(
        200,
        &json!({
            "deviceCode": "dev_99",
            "userCode": "ABCD-EFGH",
            "verificationUriComplete": "https://device.sso.us-east-1.amazonaws.com/?user_code=ABCD-EFGH",
            "interval": 5,
            "expiresIn": 600
        }),
    )
    .expect("device start");
    assert_eq!(start.device_code, "dev_99");
    assert_eq!(start.public_payload["user_code"], "ABCD-EFGH");

    let pending = interpret_device_poll(
        400,
        &json!({ "error": "authorization_pending" }),
        &client,
        "us-east-1",
        DEFAULT_START_URL,
    );
    assert_eq!(pending, DevicePollOutcome::Pending);

    let authed = interpret_device_poll(
        200,
        &json!({ "accessToken": "at_new", "refreshToken": "rt_new" }),
        &client,
        "us-east-1",
        DEFAULT_START_URL,
    );
    let cred = match authed {
        DevicePollOutcome::Authorized(c) => c,
        other => panic!("expected Authorized, got {other:?}"),
    };
    assert_eq!(cred.profile_arn.as_deref(), Some(BUILDER_ID_PROFILE_ARN));

    let refreshed = interpret_idc_token(
        200,
        &json!({ "accessToken": "at_rot", "refreshToken": "rt_rot" }),
        &cred,
    )
    .expect("refresh idc");
    assert_eq!(refreshed.access_token, "at_rot");
    assert_eq!(refreshed.client_id.as_deref(), Some("cid_9"));

    let social_prev = parse_credential(
        &json!({
            "accessToken": "old",
            "refreshToken": "rt_old",
            "authMethod": "social"
        })
        .to_string(),
    )
    .expect("social prev");
    let social_fresh = interpret_social_refresh(
        200,
        &json!({
            "accessToken": "new_soc",
            "refreshToken": "rt_soc_2",
            "profileArn": "arn:aws:codewhisperer:eu-central-1:999:profile/EU1"
        }),
        &social_prev,
    )
    .expect("social refresh");
    assert_eq!(social_fresh.region.as_deref(), Some("eu-central-1"));
    assert_eq!(social_fresh.access_token, "new_soc");

    let expired = interpret_device_poll(
        400,
        &json!({ "error": "expired_token" }),
        &OidcClient {
            client_id: "c".into(),
            client_secret: "s".into(),
        },
        "us-east-1",
        DEFAULT_START_URL,
    );
    assert!(matches!(expired, DevicePollOutcome::Expired(_)));
}

#[test]
fn strips_billing_header_and_builds_kiro_conversation_state() {
    assert_eq!(
        strip_billing_header("x-anthropic-billing-header: cc_version=2.1\nYou are helpful."),
        "You are helpful."
    );

    let req = json!({
        "model": "claude-sonnet-4.5",
        "stream": true,
        "system": [
            { "type": "text", "text": "x-anthropic-billing-header: cc_version=2.1\nBe concise." }
        ],
        "tools": [
            {
                "name": "get_weather",
                "description": "Fetch weather",
                "input_schema": {
                    "type": "object",
                    "properties": { "city": { "type": "string" } }
                }
            }
        ],
        "messages": [
            { "role": "user", "content": "Weather in Tokyo?" },
            {
                "role": "assistant",
                "content": [
                    { "type": "thinking", "thinking": "Need tool" },
                    { "type": "tool_use", "id": "tu_1", "name": "get_weather", "input": { "city": "Tokyo" } }
                ]
            },
            {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "tu_1", "content": "Sunny 22C" }
                ]
            }
        ]
    });
    let prepared = build_kiro_request(
        &serde_json::to_vec(&req).unwrap(),
        Some(BUILDER_ID_PROFILE_ARN),
        "conv_1",
        &Map::new(),
    )
    .expect("build kiro req");
    assert!(prepared.client_wants_stream);
    let body: Value = serde_json::from_slice(&prepared.body).unwrap();
    assert_eq!(body["profileArn"], BUILDER_ID_PROFILE_ARN);
    let history = body["conversationState"]["history"].as_array().unwrap();
    // 2 turns for system pair + 1 user + 1 assistant = 4
    assert_eq!(history.len(), 4);
    assert_eq!(history[0]["userInputMessage"]["content"], "Be concise.");
    assert_eq!(
        history[3]["assistantResponseMessage"]["toolUses"][0]["toolUseId"],
        "tu_1"
    );
    let cur = &body["conversationState"]["currentMessage"]["userInputMessage"];
    assert_eq!(
        cur["userInputMessageContext"]["tools"][0]["toolSpecification"]["name"],
        "get_weather"
    );
    assert_eq!(
        cur["userInputMessageContext"]["toolResults"][0]["toolUseId"],
        "tu_1"
    );
}

/// 构造带一个 assistant 历史回合的请求，返回该回合发往 Kiro 的 `assistantResponseMessage`。
fn kiro_assistant_history(assistant_content: Value) -> Value {
    let req = json!({
        "model": "claude-opus-5.5",
        "messages": [
            { "role": "user", "content": "Weather in Tokyo?" },
            { "role": "assistant", "content": assistant_content },
            { "role": "user", "content": "continue" }
        ]
    });
    let prepared = build_kiro_request(
        &serde_json::to_vec(&req).unwrap(),
        None,
        "conv_reasoning",
        &Map::new(),
    )
    .expect("build kiro req");
    let body: Value = serde_json::from_slice(&prepared.body).unwrap();
    body["conversationState"]["history"][1]["assistantResponseMessage"].clone()
}

#[test]
fn replays_signed_thinking_with_its_signature() {
    let msg = kiro_assistant_history(json!([
        { "type": "thinking", "thinking": "Need tool", "signature": "sig_abc" },
        { "type": "text", "text": "ready" }
    ]));
    assert_eq!(
        msg["reasoningContent"],
        json!({ "reasoningText": { "text": "Need tool", "signature": "sig_abc" } })
    );
    assert_eq!(msg["content"], "ready");
}

#[test]
fn keeps_signature_only_thinking_block() {
    let msg = kiro_assistant_history(json!([
        { "type": "thinking", "thinking": "", "signature": "sig_abc" },
        { "type": "text", "text": "ready" }
    ]));
    assert_eq!(
        msg["reasoningContent"]["reasoningText"]["signature"],
        "sig_abc"
    );
}

#[test]
fn drops_unsigned_thinking_from_kiro_history() {
    for content in [
        json!([{ "type": "thinking", "thinking": "Need tool" }]),
        json!([{ "type": "thinking", "thinking": "Need tool", "signature": "" }]),
    ] {
        let msg = kiro_assistant_history(json!([
            content[0].clone(),
            { "type": "text", "text": "ready" }
        ]));
        assert_eq!(msg, json!({ "content": "ready" }), "content={content}");
    }
}

#[test]
fn replays_redacted_thinking_as_redacted_content() {
    let msg = kiro_assistant_history(json!([
        { "type": "redacted_thinking", "data": "sealed_blob" },
        { "type": "text", "text": "ready" }
    ]));
    assert_eq!(
        msg["reasoningContent"],
        json!({ "redactedContent": "sealed_blob" })
    );
}

#[test]
fn decodes_chunked_binary_eventstream_to_anthropic_sse_and_json() {
    let mut stream_bytes = Vec::new();
    stream_bytes.extend_from_slice(&encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "reasoningContentEvent"),
        ],
        br#"{"text":"Thinking step 1"}"#,
    ));
    stream_bytes.extend_from_slice(&encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "reasoningContentEvent"),
        ],
        br#"{"signature":"sig_abc"}"#,
    ));
    stream_bytes.extend_from_slice(&encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "assistantResponseEvent"),
        ],
        br#"{"content":"Hello "}"#,
    ));
    stream_bytes.extend_from_slice(&encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "assistantResponseEvent"),
        ],
        br#"{"content":"world!"}"#,
    ));
    stream_bytes.extend_from_slice(&encode_event_frame(
        &[(":message-type", "event"), (":event-type", "toolUseEvent")],
        br#"{"toolUseId":"toolu_1","name":"search","input":"{\"q\":\"rust\"}"}"#,
    ));
    stream_bytes.extend_from_slice(&encode_event_frame(
        &[(":message-type", "event"), (":event-type", "toolUseEvent")],
        br#"{"toolUseId":"toolu_1","stop":true}"#,
    ));
    stream_bytes.extend_from_slice(&encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "metadataEvent"),
        ],
        br#"{"stopReason":"tool_use","tokenUsage":{"inputTokens":120,"outputTokens":45,"cacheReadInputTokens":80}}"#,
    ));

    // Feed 7 bytes at a time to verify incremental framing across arbitrary boundaries
    let mut decoder = EventStreamDecoder::new();
    let mut conv = AnthropicStreamConverter::new("msg_1", "claude-sonnet-4.5");
    let mut sse_out = Vec::new();
    for chunk in stream_bytes.chunks(7) {
        for frame in decoder.push(chunk).expect("decode chunk") {
            sse_out.extend_from_slice(&conv.push_frame(&frame).expect("convert frame"));
        }
    }
    assert!(!decoder.has_pending_bytes());
    sse_out.extend_from_slice(&conv.finish());

    let sse_text = String::from_utf8(sse_out).expect("utf8 sse");
    assert!(sse_text.contains("event: message_start"));
    assert!(sse_text.contains("\"type\":\"thinking_delta\""));
    assert!(sse_text.contains("\"thinking\":\"Thinking step 1\""));
    assert!(sse_text.contains("\"type\":\"signature_delta\""));
    assert!(sse_text.contains("\"signature\":\"sig_abc\""));
    assert!(sse_text.contains("\"type\":\"text_delta\""));
    assert!(sse_text.contains("\"text\":\"Hello \""));
    assert!(sse_text.contains("\"type\":\"input_json_delta\""));
    assert!(sse_text.contains("\"stop_reason\":\"tool_use\""));
    assert!(sse_text.contains("event: message_stop"));

    // Verify non-streaming JSON aggregation
    let msg =
        aggregate_eventstream_to_anthropic_json(&stream_bytes, "msg_2", "claude-sonnet-4.5", false)
            .expect("aggregate");
    assert_eq!(msg["id"], "msg_2");
    assert_eq!(msg["stop_reason"], "tool_use");
    assert_eq!(msg["usage"]["input_tokens"], 120);
    assert_eq!(msg["usage"]["output_tokens"], 45);
    assert_eq!(msg["usage"]["cache_read_input_tokens"], 80);
    let content = msg["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    assert_eq!(content[0]["type"], "thinking");
    assert_eq!(content[0]["signature"], "sig_abc");
    assert_eq!(content[1]["text"], "Hello world!");
    assert_eq!(content[2]["type"], "tool_use");
    assert_eq!(content[2]["input"]["q"], "rust");
}

#[test]
fn rejects_headers_len_overflow_and_truncated_trailing_eventstream() {
    // Finding #1: headers_len near u32::MAX must not wrap headers_len + MIN_FRAME_LEN on wasm32
    let mut overflow_frame = Vec::with_capacity(32);
    overflow_frame.extend_from_slice(&32u32.to_be_bytes());
    overflow_frame.extend_from_slice(&0xFFFF_FFF4u32.to_be_bytes());
    overflow_frame.extend_from_slice(&0u32.to_be_bytes());
    overflow_frame.resize(32, 0);
    let mut decoder = EventStreamDecoder::new();
    let err = decoder
        .push(&overflow_frame)
        .expect_err("overflow headers_len must fail");
    assert!(err.message.contains("头部长度"));

    // Finding #2: truncated trailing bytes must fail non-streaming aggregation cleanly
    let valid = encode_event_frame(
        &[
            (":message-type", "event"),
            (":event-type", "assistantResponseEvent"),
        ],
        br#"{"content":"partial"}"#,
    );
    let mut truncated = valid.clone();
    truncated.extend_from_slice(&valid[..valid.len() - 3]);
    let err = aggregate_eventstream_to_anthropic_json(
        &truncated,
        "msg_trunc",
        "claude-sonnet-4.5",
        false,
    )
    .expect_err("truncated trailing bytes must fail");
    assert!(err.message.contains("截断"));
}

#[test]
fn parses_models_quota_and_validates_decl_ui() {
    let dynamic = catalog_models(
        &json!({
            "models": [
                {
                    "modelId": "claude-sonnet-4.5",
                    "modelName": "Claude Sonnet 4.5",
                    "tokenLimits": { "maxInputTokens": 200000, "maxOutputTokens": 64000 },
                    "supportedInputTypes": ["TEXT", "IMAGE"],
                    "rateMultiplier": 1.3
                }
            ]
        }),
        None,
    );
    assert_eq!(dynamic.len(), 1);
    assert_eq!(dynamic[0]["protocols"], json!(["anthropic"]));
    assert_eq!(dynamic[0]["limit"]["context"], 200000);
    assert!(!seed_models(None).is_empty());

    let quota = parse_usage_response(&json!({
        "subscriptionInfo": { "subscriptionTitle": "KIRO PRO" },
        "nextDateReset": 1785000000,
        "usageBreakdownList": [
            {
                "displayName": "Credits",
                "unit": "credits",
                "currentUsageWithPrecision": 120.5,
                "usageLimitWithPrecision": 1000.0,
                "freeTrialInfo": {
                    "freeTrialStatus": "ACTIVE",
                    "currentUsageWithPrecision": 10.0,
                    "usageLimitWithPrecision": 50.0,
                    "freeTrialExpiry": 1784000000
                }
            }
        ]
    }))
    .expect("quota");
    assert_eq!(quota["tier"], "KIRO PRO");
    assert_eq!(quota["windows"].as_array().unwrap().len(), 2);

    let listed = list_providers(json!({})).expect("list_providers");
    assert_eq!(listed["ok"][0]["id"], "kiro");

    let ui: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(describe(&json!({ "region": "eu-central-1" })))
            .expect("zenpie-decl 1.1 envelope");
    zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("schema"))
        .expect("valid config_schema");
    zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
    zenpie_decl::validate_status_view(ui.status.as_ref().expect("status"))
        .expect("valid status_view");
}

#[test]
fn parses_local_import_from_kiro_cli_ide_and_multi_json_formats() {
    let desc = build_local_import_descriptor("kiro_imp_1");
    assert_eq!(desc["auth_id"], "kiro_imp_1");
    let sources = desc["local_import"]["sources"].as_array().expect("sources");
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0]["id"], "kiro_cli");
    assert_eq!(sources[0]["kind"], "sqlite_kv");
    assert_eq!(sources[1]["id"], "kiro_ide");
    assert_eq!(sources[1]["kind"], "json_file");

    // 1. Kiro CLI SQLite OIDC + device-registration merge
    let cli_payload = json!({
        "local_import": {
            "source_id": "kiro_cli",
            "kind": "sqlite_kv",
            "kv": {
                "kirocli:odic:token": json!({
                    "access_token": "sample_cli_access",
                    "refresh_token": "sample_cli_refresh",
                    "region": "us-east-1",
                    "start_url": DEFAULT_START_URL,
                    "scopes": ["codewhisperer:completions"]
                }).to_string(),
                "kirocli:odic:device-registration": json!({
                    "client_id": "cli_cid",
                    "client_secret": "cli_csec"
                }).to_string()
            }
        }
    })
    .to_string();
    let cli_cred = parse_import_input(&cli_payload).expect("cli idc");
    assert_eq!(cli_cred.auth_kind, AuthKind::SsoOidc);
    assert_eq!(cli_cred.client_id.as_deref(), Some("cli_cid"));
    assert_eq!(cli_cred.client_secret.as_deref(), Some("cli_csec"));
    assert_eq!(cli_cred.login_provider.as_deref(), Some("BuilderId"));
    assert_eq!(
        cli_cred.profile_arn.as_deref(),
        Some(BUILDER_ID_PROFILE_ARN)
    );
    assert!(cli_cred.can_refresh());

    // 1b. Kiro CLI OIDC without start_url/scopes still merges device-registration and infers IdC
    let cli_minimal = json!({
        "local_import": {
            "source_id": "kiro_cli",
            "kind": "sqlite_kv",
            "kv": {
                "kirocli:odic:token": json!({
                    "access_token": "minimal_at",
                    "refresh_token": "minimal_rt",
                    "region": "us-east-1"
                }).to_string(),
                "kirocli:odic:device-registration": json!({
                    "client_id": "minimal_cid",
                    "client_secret": "minimal_csec"
                }).to_string()
            }
        }
    })
    .to_string();
    let minimal_cred = parse_import_input(&cli_minimal).expect("minimal cli idc");
    assert_eq!(minimal_cred.auth_kind, AuthKind::SsoOidc);
    assert_eq!(minimal_cred.client_id.as_deref(), Some("minimal_cid"));
    assert_eq!(minimal_cred.client_secret.as_deref(), Some("minimal_csec"));
    assert_eq!(minimal_cred.login_provider.as_deref(), Some("BuilderId"));
    assert!(minimal_cred.can_refresh());

    // 2. Kiro CLI External IdP preserves its independent refresh endpoint and scopes
    let cli_ext = json!({
        "local_import": {
            "source_id": "kiro_cli",
            "kind": "sqlite_kv",
            "kv": {
                "kirocli:external-idp:token": json!({
                    "access_token": "ext_at",
                    "refresh_token": "ext_rt",
                    "client_id": "corp-client",
                    "issuer_url": "https://idp.corp.example",
                    "scopes": ["openid", "codewhisperer:conversations"]
                }).to_string()
            }
        }
    })
    .to_string();
    let ext = parse_import_input(&cli_ext).expect("external idp");
    assert_eq!(ext.auth_kind, AuthKind::ExternalIdp);
    assert_eq!(
        ext.token_endpoint.as_deref(),
        Some("https://idp.corp.example/v1/token")
    );
    assert_eq!(
        ext.scopes.as_deref(),
        Some("openid codewhisperer:conversations")
    );
    assert!(ext.can_refresh());
    assert_eq!(
        AuthKind::ExternalIdp.token_type_header(),
        Some("EXTERNAL_IDP")
    );
    assert_eq!(AuthKind::SsoOidc.token_type_header(), None);
    assert_eq!(AuthKind::Social.token_type_header(), None);

    // 3. Kiro IDE IdC with companion <clientIdHash>.json merges clientId/clientSecret
    let ide_payload = json!({
        "local_import": {
            "source_id": "kiro_ide",
            "kind": "json_file",
            "content": json!({
                "accessToken": "ide_at",
                "refreshToken": "ide_rt",
                "authMethod": "IdC",
                "provider": "Enterprise",
                "clientIdHash": "abc123",
                "region": "eu-central-1"
            }).to_string(),
            "companion": json!({
                "clientId": "ide_cid",
                "clientSecret": "ide_csec"
            }).to_string()
        }
    })
    .to_string();
    let ide_cred = parse_import_input(&ide_payload).expect("ide idc");
    assert_eq!(ide_cred.auth_kind, AuthKind::SsoOidc);
    assert_eq!(ide_cred.client_id.as_deref(), Some("ide_cid"));
    assert_eq!(ide_cred.region.as_deref(), Some("eu-central-1"));
    assert_eq!(ide_cred.login_provider.as_deref(), Some("Enterprise"));

    // 4. Kiro IDE IdC without companion fails explicitly instead of silently breaking refresh
    let ide_missing_client = json!({
        "local_import": {
            "source_id": "kiro_ide",
            "kind": "json_file",
            "content": json!({
                "accessToken": "ide_at",
                "refreshToken": "ide_rt",
                "authMethod": "IdC",
                "clientIdHash": "abc123"
            }).to_string(),
            "companion": null
        }
    })
    .to_string();
    let missing_err = parse_import_input(&ide_missing_client).expect_err("missing clientId");
    assert!(missing_err.message.contains("clientId"));

    // 5. Manual paste: two concatenated JSON blobs + Kiro Account Manager nested credentials
    let pasted_pair = format!(
        "{}\n{}",
        json!({ "refreshToken": "pair_rt", "authMethod": "IdC", "provider": "BuilderId" }),
        json!({ "clientId": "pair_cid", "clientSecret": "pair_csec" })
    );
    let paired = parse_import_input(&pasted_pair).expect("paired json");
    assert_eq!(paired.auth_kind, AuthKind::SsoOidc);
    assert_eq!(paired.client_id.as_deref(), Some("pair_cid"));
    assert!(paired.access_token.is_empty());

    let kam_export = json!({
        "version": "1.8",
        "accounts": [{
            "email": "kam@example.com",
            "provider": "Google",
            "credentials": { "refreshToken": "kam_rt", "authMethod": "social", "region": "us-east-1" }
        }]
    })
    .to_string();
    let kam = parse_import_input(&kam_export).expect("kam export");
    assert_eq!(kam.auth_kind, AuthKind::Social);
    assert_eq!(kam.email.as_deref(), Some("kam@example.com"));
    assert_eq!(
        kam.account_label().as_deref(),
        Some("kam@example.com (Google)")
    );

    // 6. Multi-provider auth store skips unrelated providers and rejects invalid AWS regions
    let store = json!({
        "openai": { "type": "oauth", "access": "OPENAI_TOK", "refresh": "OPENAI_RT" },
        "kiro": { "type": "oauth", "access": "KIRO_TOK", "refresh": "KIRO_RT", "method": "social", "loginProvider": "Github" }
    })
    .to_string();
    let from_store = parse_import_input(&store).expect("store");
    assert_eq!(from_store.access_token, "KIRO_TOK");
    assert_eq!(from_store.login_provider.as_deref(), Some("Github"));

    let bad_region = json!({
        "refreshToken": "r1",
        "clientId": "c1",
        "clientSecret": "s1",
        "provider": "Enterprise",
        "region": "moon"
    })
    .to_string();
    assert!(parse_import_input(&bad_region).is_err());

    let enterprise = parse_import_input(
        &json!({
            "accessToken": "west_at",
            "refreshToken": "west_rt",
            "clientId": "west_cid",
            "clientSecret": "west_sec",
            "provider": "Enterprise",
            "startUrl": "https://corp.awsapps.com/start",
            "region": "us-west-2",
            "profileArn": "arn:aws:codewhisperer:us-east-1:123456789012:profile/WEST"
        })
        .to_string(),
    )
    .expect("enterprise west");
    assert_eq!(enterprise.auth_region.as_deref(), Some("us-west-2"));
    assert_eq!(enterprise.region.as_deref(), Some("us-east-1"));
    assert_eq!(
        Settings::from_value(&json!({})).oidc_base(enterprise.auth_region.as_deref().unwrap()),
        "https://oidc.us-west-2.amazonaws.com"
    );
    assert!(enterprise.profile_arn.as_deref().unwrap().ends_with("WEST"));

    let multiple = json!({
        "accounts": [
            { "accessToken": "a1", "refreshToken": "r1", "provider": "Google" },
            { "accessToken": "a2", "refreshToken": "r2", "provider": "Github" }
        ]
    })
    .to_string();
    assert!(
        parse_import_input(&multiple)
            .expect_err("multiple accounts")
            .message
            .contains("每次只能导入一个")
    );
}

#[test]
fn builds_and_parses_kiro_portal_pkce_flow() {
    let pkce = build_kiro_portal_pkce(&[11u8; 32], &[22u8; 16]);
    assert_eq!(
        pkce.redirect_origin,
        format!("http://localhost:{KIRO_PKCE_PORT}")
    );
    assert!(
        pkce.authorize_url
            .starts_with("https://app.kiro.dev/signin?")
    );
    assert!(pkce.authorize_url.contains("code_challenge_method=S256"));
    assert!(pkce.authorize_url.contains("redirect_from=KiroIDE"));

    let cb_url = format!(
        "http://localhost:{KIRO_PKCE_PORT}/oauth/callback?code=code_g1&state={}&login_option=google",
        pkce.state
    );
    let cb = parse_kiro_portal_callback(&cb_url, &pkce.state, &pkce.redirect_origin)
        .expect("google callback");
    assert_eq!(cb.code, "code_g1");
    assert_eq!(cb.login_provider, "Google");
    assert_eq!(
        cb.redirect_uri,
        format!("http://localhost:{KIRO_PKCE_PORT}/oauth/callback?login_option=google")
    );

    let bad_state = format!(
        "http://localhost:{KIRO_PKCE_PORT}/oauth/callback?code=c&state=wrong&login_option=google"
    );
    assert_eq!(
        parse_kiro_portal_callback(&bad_state, &pkce.state, &pkce.redirect_origin)
            .expect_err("state mismatch")
            .code,
        "state-mismatch"
    );

    let missing_state =
        format!("http://localhost:{KIRO_PKCE_PORT}/oauth/callback?code=EVIL&login_option=google");
    assert_eq!(
        parse_kiro_portal_callback(&missing_state, &pkce.state, &pkce.redirect_origin)
            .expect_err("missing state")
            .code,
        "state-mismatch"
    );

    let builder_cb = format!(
        "http://localhost:{KIRO_PKCE_PORT}/oauth/callback?state={}&login_option=builderid&issuer_url=https://view.awsapps.com/start",
        pkce.state
    );
    let builder_err = parse_kiro_portal_callback(&builder_cb, &pkce.state, &pkce.redirect_origin)
        .expect_err("builderid redirect");
    assert!(builder_err.message.contains("AWS 设备码"));

    let mut cred = interpret_social_token_exchange(
        200,
        &json!({
            "accessToken": "soc_at",
            "refreshToken": "soc_rt",
            "profileArn": "arn:aws:codewhisperer:us-east-1:111111111111:profile/TEST"
        }),
        "Google",
    )
    .expect("social exchange");
    cred.email = Some("dev@gmail.com".into());
    assert_eq!(cred.to_json()["account_label"], "dev@gmail.com (Google)");
}
