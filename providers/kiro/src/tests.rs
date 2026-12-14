//! `provider-kiro` 单元测试：认证解析、模型目录、配额、AWS EventStream 二进制帧与 Anthropic 协议转译。

use serde_json::{Value, json};

use crate::translate::{
    AnthropicStreamConverter, aggregate_eventstream_to_anthropic_json, build_kiro_request,
    strip_billing_header,
};
use crate::{
    AuthKind, BUILDER_ID_PROFILE_ARN, DEFAULT_START_URL, DevicePollOutcome, EventStreamDecoder,
    OidcClient, Settings, catalog_models, describe, encode_event_frame,
    extract_region_from_profile_arn, interpret_device_poll, interpret_device_start,
    interpret_idc_token, interpret_oidc_register, interpret_social_refresh, list_providers,
    parse_credential, parse_usage_response, seed_models,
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
        "client_secret": "csec_1"
    })
    .to_string();
    let oidc = parse_credential(&oidc_json).expect("oidc");
    assert_eq!(oidc.auth_kind, AuthKind::SsoOidc);
    assert!(oidc.can_refresh());
    assert_eq!(
        cfg.effective_profile_arn(&oidc).as_deref(),
        Some(BUILDER_ID_PROFILE_ARN)
    );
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
    let msg = aggregate_eventstream_to_anthropic_json(&stream_bytes, "msg_2", "claude-sonnet-4.5")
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
    let err = aggregate_eventstream_to_anthropic_json(&truncated, "msg_trunc", "claude-sonnet-4.5")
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
