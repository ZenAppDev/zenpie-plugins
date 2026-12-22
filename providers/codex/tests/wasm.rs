//! `provider-codex` 真实 `wasmi` 端到端测试。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use zenpie_core::Health;
use zenpie_plugins_kit::{b64url_encode, sha256_hex_prefix};
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs()
}

fn fake_jwt_with_exp(account_id: &str, email: &str, plan_type: &str, exp: Option<u64>) -> String {
    let header = b64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let mut payload_obj = json!({
        "https://api.openai.com/auth": {
            "chatgpt_account_id": account_id,
            "chatgpt_plan_type": plan_type
        },
        "https://api.openai.com/profile": {
            "email": email
        }
    });
    if let Some(ts) = exp {
        payload_obj["exp"] = json!(ts);
    }
    let payload = b64url_encode(&serde_json::to_vec(&payload_obj).expect("jwt json"));
    format!("{header}.{payload}.signature")
}

fn fake_jwt(account_id: &str, email: &str, plan_type: &str) -> String {
    fake_jwt_with_exp(account_id, email, plan_type, Some(now_secs() + 3_600))
}

fn oauth_cache_key(pool: &str, key_id: &str) -> String {
    format!(
        "oauth-token-{}",
        sha256_hex_prefix(&format!("{pool}\0{key_id}"))
    )
}

#[tokio::test]
async fn stage4_device_code_and_pkce_oauth_flows() {
    let fx = Fixture::new(&[]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "codex");
    assert_eq!(listed[0]["protocols"], json!(["openai_responses"]));
    assert_eq!(listed[0]["auth"], json!(["device_code", "oauth"]));

    // 1. Device-code authorize -> pending -> approved -> token exchange
    fx.http.push(Reply::json(
        200,
        &json!({
            "device_auth_id": "da_100",
            "user_code": "CODX-2026",
            "interval": "5"
        }),
    ));
    let auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "codex", "method": "device_code"}),
        )
        .await
        .expect("authorize device");
    assert_eq!(auth["auth_id"], "da_100");
    assert_eq!(auth["user_code"], "CODX-2026");
    assert_eq!(
        auth["verification_uri"],
        "https://auth.openai.com/codex/device"
    );

    fx.http.push(Reply::json(403, &json!({"error": "pending"})));
    let pending_err = fx
        .provider(
            "finish",
            json!({"provider-id": "codex", "auth-id": "da_100", "input": ""}),
        )
        .await
        .expect_err("pending");
    assert_eq!(pending_err.code.as_wit(), "refused");

    let jwt = fake_jwt("acct-device-1", "alice@example.com", "plus");
    fx.http.push(Reply::json(
        200,
        &json!({
            "authorization_code": "ac_dev_1",
            "code_verifier": "cv_dev_1"
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": jwt,
            "refresh_token": "rt_dev_1",
            "id_token": jwt
        }),
    ));
    let cred = fx
        .provider(
            "finish",
            json!({"provider-id": "codex", "auth-id": "da_100", "input": ""}),
        )
        .await
        .expect("finish device");
    assert_eq!(cred["auth_type"], "oauth");
    assert_eq!(cred["account_id"], "acct-device-1");
    assert_eq!(cred["refresh_token"], "rt_dev_1");
    assert_eq!(cred["email"], "alice@example.com");

    // 2. PKCE browser OAuth flow with state check and callback URL paste
    let pkce_auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "codex", "method": "oauth"}),
        )
        .await
        .expect("authorize pkce");
    assert_eq!(
        pkce_auth["redirect_uri"],
        "http://localhost:1455/auth/callback"
    );
    assert!(
        pkce_auth["host_pkce"]["authorization_url"]
            .as_str()
            .expect("uri")
            .starts_with("https://auth.openai.com/oauth/authorize?")
    );
    let state = "st_host_pkce_test";

    let pkce_jwt = fake_jwt("acct-pkce-2", "bob@example.com", "pro");
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": pkce_jwt,
            "refresh_token": "rt_pkce_2"
        }),
    ));
    let cb = format!("http://localhost:1455/auth/callback?code=code_ok&state={state}");
    let input = json!({
        "callback_url": cb,
        "code_verifier": "host_verifier_123",
    })
    .to_string();
    let pkce_cred = fx
        .provider(
            "finish",
            json!({"provider-id": "codex", "auth-id": state, "input": input}),
        )
        .await
        .expect("finish pkce");
    assert_eq!(pkce_cred["account_id"], "acct-pkce-2");
    assert_eq!(pkce_cred["plan_type"], "pro");
}

#[tokio::test]
async fn stage4_call_refresh_models_and_quota_end_to_end() {
    let old_jwt = fake_jwt("acct-live-1", "live@example.com", "plus");
    let new_jwt = fake_jwt("acct-live-1", "live@example.com", "plus");
    let stored = json!({
        "auth_type": "oauth",
        "access_token": old_jwt,
        "refresh_token": "rt_initial",
        "account_id": "acct-live-1"
    })
    .to_string();

    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 1. Non-stream call hits 401 -> refreshes token -> retries -> aggregates SSE to JSON
    fx.http.push(Reply::json(401, &json!({"error": "expired"})));
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": new_jwt,
            "refresh_token": "rt_rotated"
        }),
    ));
    let sse_body = concat!(
        "event: response.output_item.done\n",
        "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ok\",\"status\":\"completed\",\"output\":[]}}\n\n"
    );
    fx.http.push(Reply::sse(&[sse_body]));

    let req_body = serde_json::to_vec(&json!({
        "model": "gpt-5.4",
        "stream": false,
        "store": true,
        "max_output_tokens": 1000,
        "service_tier": "fast",
        "input": "hello"
    }))
    .expect("req json");
    let resp = fx
        .inference("codex", json!({}), "/v1/responses", &[], &req_body)
        .await
        .expect("call ok");
    assert_eq!(resp.status, 200);
    let parsed_resp: serde_json::Value = serde_json::from_slice(&resp.body).expect("json body");
    assert_eq!(parsed_resp["id"], "resp_ok");
    assert_eq!(parsed_resp["output"][0]["content"][0]["text"], "done");

    // 2. Subsequent models call reuses cached refreshed token directly (no extra refresh)
    fx.http.push(Reply::json(
        200,
        &json!({
            "models": [
                {
                    "slug": "gpt-5.4",
                    "display_name": "GPT-5.4",
                    "context_window": 1050000,
                    "default_reasoning_level": "high",
                    "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]
                }
            ]
        }),
    ));
    let models = fx
        .provider("models", json!({"provider-id": "codex", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(models.as_array().expect("arr").len(), 1);
    assert_eq!(models[0]["id"], "gpt-5.4");

    // 3. Quota call reads /backend-api/wham/usage
    fx.http.push(Reply::json(
        200,
        &json!({
            "plan_type": "plus",
            "rate_limit": {
                "allowed": true,
                "limit_reached": false,
                "primary_window": {"used_percent": 30, "limit_window_seconds": 18000, "reset_at": 1784530149}
            }
        }),
    ));
    let quota = fx
        .provider("quota", json!({"provider-id": "codex", "cred": {}}))
        .await
        .expect("quota");
    assert_eq!(quota["tier"], "ChatGPT Plus");
    assert_eq!(quota["windows"][0]["used"], 30.0);

    let sent = fx.http.sent();
    assert_eq!(
        sent[0].url,
        "https://chatgpt.com/backend-api/codex/responses"
    );
    assert_eq!(sent[0].header("chatgpt-account-id"), Some("acct-live-1"));
    assert_eq!(sent[1].url, "https://auth.openai.com/oauth/token");
    assert_eq!(sent[1].header("content-type"), Some("application/json"));
    assert_eq!(sent[1].header("originator"), Some("codex_cli_rs"));
    assert_eq!(sent[1].header("version"), Some("0.179.0"));
    assert!(
        sent[1]
            .header("user-agent")
            .unwrap()
            .starts_with("codex_cli_rs/0.179.0")
    );
    let refresh_body = sent[1].json();
    assert_eq!(refresh_body["grant_type"], "refresh_token");
    assert_eq!(refresh_body["refresh_token"], "rt_initial");
    assert_eq!(refresh_body["refresh_reason"], "unauthorized_recovery");
    assert!(refresh_body.get("scope").is_none());
    assert_eq!(
        sent[2].url,
        "https://chatgpt.com/backend-api/codex/responses"
    );
    assert_eq!(
        sent[2].header("authorization"),
        Some(format!("Bearer {new_jwt}").as_str())
    );
    assert_eq!(sent[2].header("version"), Some("0.179.0"));
    assert!(
        sent[2]
            .header("user-agent")
            .unwrap()
            .starts_with("codex_cli_rs/0.179.0")
    );
    assert!(sent[2].header("session-id").is_some());
    assert_eq!(sent[2].header("session-id"), sent[2].header("thread-id"));
    assert_eq!(
        sent[2].header("x-codex-routing-hint"),
        Some("model=gpt-5.4;tier=priority")
    );
    let sent_payload = sent[2].json();
    assert_eq!(sent_payload["stream"], true);
    assert_eq!(sent_payload["store"], false);
    assert_eq!(sent_payload["service_tier"], "priority");
    assert_eq!(sent_payload["tool_choice"], "auto");
    assert!(sent_payload.get("max_output_tokens").is_none());
    assert_eq!(
        sent[3].url,
        "https://chatgpt.com/backend-api/codex/models?client_version=0.179.0"
    );
    assert_eq!(
        sent[3].header("authorization"),
        Some(format!("Bearer {new_jwt}").as_str())
    );
    assert_eq!(sent[4].url, "https://chatgpt.com/backend-api/wham/usage");
}

#[tokio::test]
async fn stage4_proactive_refresh_at_5min_lead_with_json_and_codex_headers() {
    let now = now_secs();
    let expiring_jwt = fake_jwt_with_exp("acct-pro-1", "pro@example.com", "plus", Some(now + 120));
    let fresh_jwt = fake_jwt_with_exp("acct-pro-1", "pro@example.com", "plus", Some(now + 3_600));
    let stored = json!({
        "auth_type": "oauth",
        "access_token": expiring_jwt,
        "refresh_token": "rt_pro_1",
        "account_id": "acct-pro-1"
    })
    .to_string();

    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 即将过期（exp <= now + 300）：在发往 /models 之前主动刷新
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": fresh_jwt,
            "refresh_token": "rt_pro_2"
        }),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({
            "models": [{"slug": "gpt-5.4", "display_name": "GPT-5.4"}]
        }),
    ));

    let models = fx
        .provider(
            "models",
            json!({"provider-id": "codex", "cred": {}, "now-unix-secs": now}),
        )
        .await
        .expect("models ok");
    assert_eq!(models[0]["id"], "gpt-5.4");

    // 刷新后再次调用 quota：新令牌 exp > now + 300，不应再次触发主动刷新
    fx.http.push(Reply::json(
        200,
        &json!({
            "plan_type": "plus",
            "rate_limit": {
                "allowed": true,
                "limit_reached": false,
                "primary_window": {"used_percent": 10, "limit_window_seconds": 18000}
            }
        }),
    ));
    let _quota = fx
        .provider(
            "quota",
            json!({"provider-id": "codex", "cred": {}, "now-unix-secs": now}),
        )
        .await
        .expect("quota ok");

    // 推理入口 call 遇到 exp <= now + 300 同样先主动刷新再发往 /codex/responses
    let expiring_call_jwt = fake_jwt_with_exp("acct-pro-2", "call@example.com", "pro", Some(1_100));
    let fresh_call_jwt =
        fake_jwt_with_exp("acct-pro-2", "call@example.com", "pro", Some(now + 3_600));
    let call_stored = json!({
        "auth_type": "oauth",
        "access_token": expiring_call_jwt,
        "refresh_token": "rt_call_1",
        "account_id": "acct-pro-2"
    })
    .to_string();
    let fx_call = Fixture::new(&[("codex", call_stored.as_str())]);
    fx_call.http.push(Reply::json(
        200,
        &json!({
            "access_token": fresh_call_jwt,
            "refresh_token": "rt_call_2"
        }),
    ));
    fx_call.http.push(Reply::sse(&[
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_pro\",\"status\":\"completed\",\"output\":[]}}\n\n",
    ]));
    let call_resp = fx_call
        .inference(
            "codex",
            json!({}),
            "/v1/responses",
            &[],
            br#"{"model":"gpt-5.4","stream":false,"input":"hi"}"#,
        )
        .await
        .expect("proactive call ok");
    assert_eq!(call_resp.status, 200);
    let call_sent = fx_call.http.sent();
    assert_eq!(call_sent.len(), 2);
    assert_eq!(call_sent[0].url, "https://auth.openai.com/oauth/token");
    assert_eq!(call_sent[0].json()["refresh_reason"], "proactive_expiry");
    assert_eq!(
        call_sent[1].header("authorization"),
        Some(format!("Bearer {fresh_call_jwt}").as_str())
    );

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].url, "https://auth.openai.com/oauth/token");
    assert_eq!(sent[0].header("content-type"), Some("application/json"));
    assert_eq!(sent[0].header("originator"), Some("codex_cli_rs"));
    assert_eq!(sent[0].header("version"), Some("0.179.0"));
    assert!(
        sent[0]
            .header("user-agent")
            .unwrap()
            .starts_with("codex_cli_rs/0.179.0")
    );
    let body = sent[0].json();
    assert_eq!(body["grant_type"], "refresh_token");
    assert_eq!(body["refresh_token"], "rt_pro_1");
    assert_eq!(body["refresh_reason"], "proactive_expiry");
    assert!(body.get("scope").is_none());

    assert_eq!(
        sent[1].header("authorization"),
        Some(format!("Bearer {fresh_jwt}").as_str())
    );
    assert_eq!(
        sent[2].header("authorization"),
        Some(format!("Bearer {fresh_jwt}").as_str())
    );
}

#[tokio::test]
async fn stage4_cas_lock_deduplicates_concurrent_refreshes() {
    let now = now_secs();
    let expiring_jwt = fake_jwt_with_exp("acct-cas-1", "cas@example.com", "plus", Some(now + 60));
    let fresh_jwt = fake_jwt_with_exp("acct-cas-1", "cas@example.com", "plus", Some(now + 3_600));
    let stored = json!({
        "auth_type": "oauth",
        "access_token": expiring_jwt,
        "refresh_token": "rt_cas_1",
        "account_id": "acct-cas-1"
    })
    .to_string();

    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 只放 1 个带延迟的 /oauth/token 响应 + 2 个 /models 响应；若并发双刷则会缺少响应而失败
    fx.http.push(
        Reply::json(
            200,
            &json!({
                "access_token": fresh_jwt,
                "refresh_token": "rt_cas_2"
            }),
        )
        .with_delay(Duration::from_millis(90)),
    );
    fx.http.push(Reply::json(
        200,
        &json!({"models": [{"slug": "gpt-5.4", "display_name": "GPT-5.4"}]}),
    ));
    fx.http.push(Reply::json(
        200,
        &json!({"models": [{"slug": "gpt-5.4", "display_name": "GPT-5.4"}]}),
    ));

    let (r1, r2) = tokio::join!(
        fx.provider(
            "models",
            json!({"provider-id": "codex", "cred": {}, "now-unix-secs": now})
        ),
        fx.provider(
            "models",
            json!({"provider-id": "codex", "cred": {}, "now-unix-secs": now})
        ),
    );
    assert!(r1.is_ok(), "call 1 ok: {r1:?}");
    assert!(r2.is_ok(), "call 2 ok: {r2:?}");

    let sent = fx.http.sent();
    let refresh_calls: Vec<_> = sent
        .iter()
        .filter(|s| s.url == "https://auth.openai.com/oauth/token")
        .collect();
    assert_eq!(refresh_calls.len(), 1, "并发场景只应发起一次 /oauth/token");
    let model_calls: Vec<_> = sent
        .iter()
        .filter(|s| s.url.contains("/codex/models"))
        .collect();
    assert_eq!(model_calls.len(), 2);
    for call in model_calls {
        assert_eq!(
            call.header("authorization"),
            Some(format!("Bearer {fresh_jwt}").as_str())
        );
    }
    assert_eq!(fx.health("codex"), vec![Health::Healthy]);
}

#[tokio::test]
async fn stage4_refresh_token_reused_preserves_newer_cache_and_health() {
    let now = now_secs();
    let stale_jwt = fake_jwt_with_exp("acct-race-1", "race@example.com", "plus", Some(now + 60));
    let newer_jwt = fake_jwt_with_exp("acct-race-1", "race@example.com", "plus", Some(now + 3_600));
    let stored = json!({
        "auth_type": "oauth",
        "access_token": stale_jwt,
        "refresh_token": "rt_old",
        "account_id": "acct-race-1"
    })
    .to_string();
    let seed_hash = sha256_hex_prefix("rt_old");
    let cache_key = oauth_cache_key("codex", "1");

    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 模拟请求发出 /oauth/token 后返回 refresh_token_reused，期间另一并发请求已写入新 rt_new
    fx.http.push(
        Reply::json(
            401,
            &json!({"error": {"code": "refresh_token_reused", "message": "already rotated"}}),
        )
        .with_delay(Duration::from_millis(80)),
    );
    fx.http.push(Reply::json(
        200,
        &json!({"models": [{"slug": "gpt-5.4", "display_name": "GPT-5.4"}]}),
    ));

    let storage = fx.storage.clone();
    let cache_key_writer = cache_key.clone();
    let newer_jwt_writer = newer_jwt.clone();
    let writer = async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let payload = serde_json::to_vec(&json!({
            "auth_type": "oauth",
            "access_token": newer_jwt_writer,
            "refresh_token": "rt_new",
            "account_id": "acct-race-1",
            "expires_at": now + 3_600,
            "seed_hash": seed_hash,
        }))
        .expect("cache json");
        storage.write_raw(&cache_key_writer, &payload);
    };

    let (models_res, ()) = tokio::join!(
        fx.provider(
            "models",
            json!({"provider-id": "codex", "cred": {}, "now-unix-secs": now})
        ),
        writer,
    );
    let models = models_res.expect("应复用并发轮换后的新缓存而不失败");
    assert_eq!(models[0]["id"], "gpt-5.4");
    assert_eq!(
        fx.health("codex"),
        vec![Health::Healthy],
        "发现更新后的缓存时不得向 KeyPool 回报 unauthorized"
    );
    let cached = fx.storage.read_json(&cache_key).expect("新缓存不得被误删");
    assert_eq!(cached["refresh_token"], "rt_new");
    let sent = fx.http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].url, "https://auth.openai.com/oauth/token");
    assert!(sent[1].url.contains("/codex/models"));
    assert_eq!(
        sent[1].header("authorization"),
        Some(format!("Bearer {newer_jwt}").as_str())
    );
}

#[tokio::test]
async fn stage4_403_and_bare_401_do_not_poison_keypool() {
    let now = now_secs();
    let fresh_jwt = fake_jwt_with_exp("acct-safe-1", "safe@example.com", "plus", Some(now + 3_600));
    let stored = json!({
        "auth_type": "oauth",
        "access_token": fresh_jwt,
        "refresh_token": "rt_safe_1",
        "account_id": "acct-safe-1"
    })
    .to_string();

    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 1. 上游 403 WAF 页面不标记 KeyPool Invalid
    fx.http
        .push(Reply::raw(403, &[b"<html>Cloudflare challenge</html>"]));
    let err403 = fx
        .provider(
            "models",
            json!({"provider-id": "codex", "cred": {}, "now-unix-secs": now}),
        )
        .await
        .expect_err("403 returns err");
    assert_eq!(err403.code.as_wit(), "internal");
    assert_eq!(
        fx.health("codex"),
        vec![Health::Healthy],
        "上游 403 不应永久标记 KeyPool Invalid"
    );

    // 2. 令牌端点返回无错误码的代理裸 401 页面不触发 needs-reauth，也不清空缓存或毒化 KeyPool
    let cache_key = oauth_cache_key("codex", "1");
    fx.storage.write_raw(
        &cache_key,
        &serde_json::to_vec(&json!({
            "auth_type": "oauth",
            "access_token": fresh_jwt,
            "refresh_token": "rt_safe_1",
            "seed_hash": sha256_hex_prefix("rt_safe_1"),
        }))
        .expect("json"),
    );
    fx.http
        .push(Reply::raw(401, &[b"<html>Proxy Auth Required</html>"]));
    let err401 = fx
        .provider(
            "refresh",
            json!({"provider-id": "codex", "cred": {"pool": "codex"}, "now-unix-secs": now}),
        )
        .await
        .expect_err("bare 401 fails transiently");
    assert_eq!(err401.code.as_wit(), "internal");
    assert_eq!(fx.health("codex"), vec![Health::Healthy]);
    assert!(
        fx.storage.read_json(&cache_key).is_some(),
        "代理裸 401 不得清空有效缓存"
    );
}

#[tokio::test]
async fn stage4_refresh_export_supports_host_secret_reason_and_cache_reuse() {
    let now = now_secs();
    let stale_jwt = fake_jwt_with_exp("acct-exp-2", "host@example.com", "pro", Some(now + 60));
    let rotated_jwt = fake_jwt_with_exp("acct-exp-2", "host@example.com", "pro", Some(now + 7_200));
    let secret = json!({
        "auth_type": "oauth",
        "access_token": stale_jwt,
        "refresh_token": "rt_host_1",
        "account_id": "acct-exp-2"
    })
    .to_string();

    let fx = Fixture::new(&[("codex", secret.as_str())]);

    // 1. 宿主传 cred.secret + pool + key_id + reason="scheduled"
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": rotated_jwt,
            "refresh_token": "rt_host_2"
        }),
    ));
    let refreshed = fx
        .provider(
            "refresh",
            json!({
                "provider-id": "codex",
                "cred": {
                    "secret": secret,
                    "pool": "codex",
                    "key_id": "1",
                    "reason": "scheduled"
                },
                "reason": "scheduled",
                "now-unix-secs": now
            }),
        )
        .await
        .expect("scheduled refresh ok");
    assert_eq!(refreshed["access_token"], rotated_jwt);
    assert_eq!(refreshed["refresh_token"], "rt_host_2");
    assert_eq!(refreshed["account_id"], "acct-exp-2");
    assert_eq!(refreshed["email"], "host@example.com");
    assert_eq!(refreshed["plan_type"], "pro");
    assert_eq!(refreshed["expires_at"], now + 7_200);
    assert!(refreshed["last_refresh"].as_u64().is_some_and(|t| t >= now));

    // 2. 缓存已有新鲜令牌时，reason="proactive_expiry" 直接复用缓存，不发额外 HTTP
    let reused = fx
        .provider(
            "refresh",
            json!({
                "provider-id": "codex",
                "cred": {
                    "secret": secret,
                    "pool": "codex",
                    "key_id": "1",
                    "reason": "proactive_expiry"
                },
                "now-unix-secs": now
            }),
        )
        .await
        .expect("proactive reuse ok");
    assert_eq!(reused["access_token"], rotated_jwt);
    assert_eq!(reused["refresh_token"], "rt_host_2");

    // 3. 未传 reason 时默认使用 "forced"
    let forced_jwt = fake_jwt_with_exp("acct-exp-2", "host@example.com", "pro", Some(now + 10_800));
    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": forced_jwt,
            "refresh_token": "rt_host_3"
        }),
    ));
    let forced = fx
        .provider(
            "refresh",
            json!({
                "provider-id": "codex",
                "cred": {
                    "secret": secret,
                    "pool": "codex",
                    "key_id": "1"
                },
                "now-unix-secs": now
            }),
        )
        .await
        .expect("forced refresh ok");
    assert_eq!(forced["refresh_token"], "rt_host_3");

    let sent = fx.http.sent();
    assert_eq!(
        sent.len(),
        2,
        "proactive_expiry 命中新鲜缓存不应发起 HTTP 请求"
    );
    assert_eq!(sent[0].json()["refresh_reason"], "scheduled");
    assert_eq!(sent[0].json()["refresh_token"], "rt_host_1");
    assert_eq!(sent[1].json()["refresh_reason"], "forced");
    // 第 3 次刷新应合并缓存里最新的 rt_host_2 而非陈旧的 rt_host_1
    assert_eq!(sent[1].json()["refresh_token"], "rt_host_2");

    // 4. cred.secret 模式下收到永久 invalid_grant -> 返回 needs-reauth，但不越权标记 KeyPool Invalid
    fx.http
        .push(Reply::json(400, &json!({"error": "invalid_grant"})));
    let err = fx
        .provider(
            "refresh",
            json!({
                "provider-id": "codex",
                "cred": {
                    "secret": secret,
                    "pool": "codex",
                    "key_id": "1"
                },
                "now-unix-secs": now
            }),
        )
        .await
        .expect_err("invalid_grant -> needs-reauth");
    assert_eq!(err.code.as_wit(), "needs-reauth");
    assert_eq!(
        fx.health("codex"),
        vec![Health::Healthy],
        "cred.secret 模式下由宿主决定是否标记 KeyPool Invalid"
    );
}

#[tokio::test]
async fn stage4_stale_seed_needs_reauth_preserves_superseded_cache_and_health() {
    let now = now_secs();
    let stale_jwt = fake_jwt_with_exp("acct-sup-1", "sup@example.com", "plus", Some(now + 60));
    let newer_jwt = fake_jwt_with_exp("acct-sup-1", "sup@example.com", "plus", Some(now + 3_600));
    let stored = json!({
        "auth_type": "oauth",
        "access_token": stale_jwt,
        "refresh_token": "rt_v0",
        "account_id": "acct-sup-1"
    })
    .to_string();
    let newer_seed_hash = sha256_hex_prefix("rt_v1");
    let cache_key = oauth_cache_key("codex", "1");

    let fx = Fixture::new(&[("codex", stored.as_str())]);

    // 模拟旧 seed_hash(rt_v0) 在刷新途中遭遇 refresh_token_reused，同时缓存已被新 seed_hash(rt_v1 -> rt_v2) 覆盖
    fx.http.push(
        Reply::json(
            401,
            &json!({"error": {"code": "refresh_token_reused", "message": "already rotated"}}),
        )
        .with_delay(Duration::from_millis(80)),
    );

    let storage = fx.storage.clone();
    let cache_key_writer = cache_key.clone();
    let newer_seed_writer = newer_seed_hash.clone();
    let writer = async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let payload = serde_json::to_vec(&json!({
            "auth_type": "oauth",
            "access_token": newer_jwt,
            "refresh_token": "rt_v2",
            "account_id": "acct-sup-1",
            "expires_at": now + 3_600,
            "seed_hash": newer_seed_writer,
        }))
        .expect("cache json");
        storage.write_raw(&cache_key_writer, &payload);
    };

    let (res, ()) = tokio::join!(
        fx.provider(
            "models",
            json!({"provider-id": "codex", "cred": {}, "now-unix-secs": now})
        ),
        writer,
    );
    let err = res.expect_err("stale seed should surface needs-reauth error");
    assert_eq!(err.code.as_wit(), "needs-reauth");
    assert_eq!(
        fx.health("codex"),
        vec![Health::Healthy],
        "缓存已被新 seed_hash 覆盖时不得将 KeyPool 标记为 Invalid"
    );
    let cached = fx
        .storage
        .read_json(&cache_key)
        .expect("新 seed_hash 对应的缓存不得被旧调用误删");
    assert_eq!(cached["seed_hash"], newer_seed_hash);
    assert_eq!(cached["refresh_token"], "rt_v2");
}
