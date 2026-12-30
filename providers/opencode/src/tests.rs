use serde_json::json;

use crate::*;

#[test]
fn channel_ids_and_urls_match_zen_and_go() {
    let go = Channel::Go;
    let payg = Channel::Payg;
    assert_eq!(go.inference_root(), "https://opencode.ai/zen/go");
    assert_eq!(payg.inference_root(), "https://opencode.ai/zen");
    assert_eq!(go.models_url(), "https://opencode.ai/zen/go/v1/models");
    assert_eq!(
        go.quota_url().as_deref(),
        Some("https://opencode.ai/zen/go/v1/usage")
    );
    assert_eq!(payg.quota_url(), None);
    assert_eq!(Channel::resolve("opencode-go").unwrap(), Channel::Go);
    assert_eq!(Channel::resolve("opencode").unwrap(), Channel::Payg);
    assert!(Channel::resolve("unknown").is_err());

    assert_eq!(
        upstream_url(go, "/v1/chat/completions").as_deref(),
        Some("https://opencode.ai/zen/go/v1/chat/completions")
    );
    assert_eq!(
        upstream_url(payg, "/v1/messages").as_deref(),
        Some("https://opencode.ai/zen/v1/messages")
    );
    assert_eq!(
        upstream_url(go, "/v1/responses").as_deref(),
        Some("https://opencode.ai/zen/go/v1/responses")
    );
    assert_eq!(
        upstream_url(go, EMBEDDINGS_PATH).as_deref(),
        Some("https://opencode.ai/inference/go/openai/v1/embeddings")
    );
    assert_eq!(
        upstream_url(go, COUNT_TOKENS_PATH).as_deref(),
        Some("https://opencode.ai/inference/go/anthropic/v1/messages/count_tokens")
    );
    assert_eq!(
        upstream_url(go, SYSTEMONE_PATH).as_deref(),
        Some("https://opencode.ai/inference/go/systemone/v1/systemone")
    );
    assert_eq!(
        upstream_url(
            payg,
            "/v1beta/models/gemini-4-argon:generateContent?alt=sse"
        )
        .as_deref(),
        Some(
            "https://opencode.ai/inference/google/v1beta/models/gemini-4-argon:generateContent?alt=sse"
        )
    );
    assert!(upstream_url(go, "/v1/../evil").is_none());
}

#[test]
fn identity_headers_follow_official_third_party_rules() {
    let client = json!([
        zenpie_plugins_kit::header("authorization", "Bearer gateway-key"),
        zenpie_plugins_kit::header("user-agent", "OpenAI/JS 4.0"),
        zenpie_plugins_kit::header("content-type", "application/json")
    ]);
    let sid = session_id_for(&client, None, "opencode", "k1");
    let h = auth_headers_with_identity(
        &client,
        "oc_sk_test",
        "/v1/chat/completions",
        None,
        &sid,
        None,
    );
    let get = |name: &str| {
        h.iter().find(|v| v["name"] == name).map(|v| {
            String::from_utf8(zenpie_plugins_kit::b64_decode(v["value"].as_str().unwrap()).unwrap())
                .unwrap()
        })
    };
    assert_eq!(get("authorization").as_deref(), Some("Bearer oc_sk_test"));
    assert_eq!(get("user-agent").as_deref(), Some(DEFAULT_USER_AGENT));
    assert!(
        get("x-opencode-client").is_none(),
        "must not spoof x-opencode-client"
    );
    assert_eq!(get("x-opencode-session").as_deref(), Some(sid.as_str()));

    let codex_client = json!([
        zenpie_plugins_kit::header("user-agent", "codex_cli_rs/0.179.0"),
        zenpie_plugins_kit::header("x-opencode-session", "my-own-session-123")
    ]);
    let sid2 = session_id_for(&codex_client, None, "opencode-go", "k1");
    assert_eq!(sid2, "my-own-session-123");
    let h2 = auth_headers_with_identity(
        &codex_client,
        "tok",
        MESSAGES_PATH,
        Some("org_1"),
        &sid2,
        None,
    );
    let get2 = |name: &str| {
        h2.iter().find(|v| v["name"] == name).map(|v| {
            String::from_utf8(zenpie_plugins_kit::b64_decode(v["value"].as_str().unwrap()).unwrap())
                .unwrap()
        })
    };
    assert_eq!(get2("user-agent").as_deref(), Some("codex_cli_rs/0.179.0"));
    assert_eq!(get2("x-api-key").as_deref(), Some("tok"));
    assert_eq!(get2("x-org-id").as_deref(), Some("org_1"));
    assert_eq!(
        get2("anthropic-version").as_deref(),
        Some(ANTHROPIC_VERSION)
    );
}

#[test]
fn session_id_stays_stable_for_same_conversation_signal() {
    let a = session_id_for(
        &json!([zenpie_plugins_kit::header("x-session-affinity", "conv-42")]),
        None,
        "opencode-go",
        "k1",
    );
    let b = session_id_for(
        &json!([zenpie_plugins_kit::header("x-session-affinity", "conv-42")]),
        None,
        "opencode-go",
        "k2",
    );
    assert_eq!(a, b);
}

#[test]
fn catalog_parses_chat_embedding_and_decision_models() {
    let body = json!({
        "object": "list",
        "data": [
            {
                "id": "deepseek-v4.1-flash",
                "name": "DeepSeek V4.1 Flash",
                "type": "chat",
                "recommended_api": "chat-completions",
                "modalities": {"input": ["text", "image/png"], "output": ["text"]},
                "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": true, "effort": ["high", "low", "low"]}},
                "limit": {"context": 1000000, "output": 384000},
                "cost": {"text": {"input": {"price": 0.15, "cache": {"read": 0.003}}, "output": {"price": 0.6}}},
                "api": {"chat-completions": {"base_url": "https://opencode.ai/inference/go/openai/v1"}}
            },
            {
                "id": "claude-haiku-5-5",
                "name": "Claude Haiku 5.5",
                "type": "chat",
                "recommended_api": "messages",
                "capabilities": {"tools": {"supported": true}, "reasoning": {"supported": true}},
                "limit": {"context": 200000, "output": 64000},
                "api": {"messages": {"base_url": "https://opencode.ai/inference/anthropic/v1"}}
            },
            {
                "id": "big-pickle",
                "name": "Big Pickle",
                "type": "chat",
                "recommended_api": "chat-completions",
                "cost": {"text": {"input": {"price": 0}, "output": {"price": 0}}},
                "api": {"chat-completions": {}}
            },
            {
                "id": "text-embedding-3-small",
                "name": "text-embedding-3-small",
                "type": "embedding",
                "recommended_api": "embeddings",
                "limit": {"context": 8192},
                "api": {"embeddings": {"base_url": "https://opencode.ai/inference/go/openai/v1"}}
            },
            {
                "id": "jev-1.16",
                "name": "Jev 1.16",
                "type": "decision",
                "recommended_api": "systemone",
                "api": {"systemone": {"base_url": "https://opencode.ai/inference/go/systemone/v1"}}
            },
            {
                "id": "gpt-image-2.5",
                "type": "image",
                "api": {}
            }
        ]
    });
    let list = catalog_models(&body, None, false).unwrap();
    assert_eq!(list.len(), 4);
    assert_eq!(list[0]["preferred_protocol"], "openai");
    assert_eq!(list[0]["reasoning_efforts"], json!(["low", "high"]));
    assert_eq!(list[0]["cost"]["input"], 0.15);
    assert_eq!(list[1]["preferred_protocol"], "anthropic");
    assert_eq!(list[2]["preferred_protocol"], "embeddings");
    assert_eq!(list[3]["preferred_protocol"], "systemone");

    let filtered = catalog_models(&body, Some(&["jev-1.16".to_string()]), false).unwrap();
    assert_eq!(filtered.len(), 1);
    let with_free = catalog_models(&body, None, true).unwrap();
    assert_eq!(with_free.len(), 5);
}

#[test]
fn go_usage_parses_three_windows() {
    let body = json!({
        "usage": {
            "rolling": {"status": "ok", "percent": 30, "resetsAt": "2026-11-21T15:00:00.000Z"},
            "weekly": {"status": "rate-limited", "percent": 100, "resetsAt": "2026-11-23T00:00:00.000Z"},
            "monthly": {"status": "ok", "percent": 50, "resetsAt": "2026-12-01T00:00:00.000Z"}
        }
    });
    let q = go_quota_view(&body);
    assert_eq!(q["status"], "ok");
    assert_eq!(q["plan"], "subscription");
    assert_eq!(q["windows"].as_array().unwrap().len(), 3);
    assert_eq!(q["windows"][1]["usage_percent"], 100.0);
    assert_eq!(q["account_status"], "rate-limited");
}

#[test]
fn oauth_device_flow_and_refresh_payloads() {
    let start = interpret_device_auth_start(
        200,
        &json!({
            "device_code": "dc-secret",
            "user_code": "ABCD-EFGH",
            "verification_uri": "/console/device",
            "verification_uri_complete": "/console/device?user_code=ABCD-EFGH",
            "interval": 5,
            "expires_in": 600
        }),
    )
    .unwrap();
    assert_eq!(start.public_payload["user_code"], "ABCD-EFGH");
    assert_eq!(
        start.public_payload["verification_uri"],
        "https://opencode.ai/console/device?user_code=ABCD-EFGH"
    );
    assert!(!start.auth_id.contains("dc-secret"));

    let poll = interpret_device_token_poll(
        200,
        &json!({"access_token": "at_123", "refresh_token": "rt_123", "expires_in": 3600, "org_id": "org_9"}),
        1_700_000_000,
    )
    .unwrap();
    let DeviceTokenPoll::Approved(cred) = poll else {
        panic!("expected approved");
    };
    assert_eq!(cred.expires_at, Some(1_700_003_600));
    let roundtrip = parse_credential(&serde_json::to_string(&cred.to_json()).unwrap()).unwrap();
    assert_eq!(roundtrip, StoredCredential::OAuth(cred));

    let body = build_refresh_token_body("rt +/=");
    assert_eq!(body["grant_type"], "refresh_token");
    assert_eq!(body["client_id"], OAUTH_CLIENT_ID);
    let refreshed = interpret_refresh_response(
        200,
        &json!({"access_token": "at_new", "expires_in": 3600}),
        &roundtrip_cred(),
        1_700_000_000,
    )
    .unwrap();
    assert_eq!(refreshed.access_token, "at_new");
    assert_eq!(refreshed.refresh_token.as_deref(), Some("rt_123"));
    assert_eq!(refreshed.org_id.as_deref(), None);
}

fn roundtrip_cred() -> OAuthCredential {
    let DeviceTokenPoll::Approved(c) = interpret_device_token_poll(
        200,
        &json!({"access_token": "at_old", "refresh_token": "rt_123"}),
        1_700_000_000,
    )
    .unwrap() else {
        unreachable!()
    };
    c
}

#[test]
fn list_providers_descriptors_shape() {
    let listed = zenpie_plugin::unwrap_result(list_providers(json!({})).unwrap()).unwrap();
    let arr = listed.as_array().expect("array");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["id"], "opencode-go");
    assert_eq!(arr[0]["plan"], "subscription");
    assert_eq!(arr[0]["quota_supported"], true);
    assert_eq!(arr[1]["id"], "opencode");
    assert_eq!(arr[1]["plan"], "payg");
    assert_eq!(arr[1]["quota_supported"], false);
}
