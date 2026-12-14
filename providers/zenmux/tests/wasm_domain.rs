//! `provider-zenmux` 双域名（`zenmux.ai` + `zenmux.dev`）配置与自动故障切换 Stage 4 测试。

use serde_json::json;
use zenpie_host::bus::{ErrorCode, PluginError};
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

const PAYG: &str = "zenmux-payg";
const MGMT_POOL: &str = "zenmux-management";
const PAYG_KEY: &str = "sk-payg-dual-1";
const MGMT_KEY: &str = "sk-mg-v1-dual-1";

#[tokio::test]
async fn explicit_zenmux_dev_routes_all_endpoints_to_fallback_domain() {
    let fx = Fixture::with_settings(
        &[(PAYG, PAYG_KEY), (MGMT_POOL, MGMT_KEY)],
        json!({ "endpoint_domain": "zenmux.dev" }),
    );

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["default_base_url"], "https://zenmux.dev/api/v1");

    // models + details
    fx.http.push(Reply::json(
        200,
        &json!({ "data": [{ "id": "openai/gpt-5.4" }] }),
    ));
    fx.http.push(Reply::json(200, &json!({ "data": [] })));
    let models = fx
        .provider("models", json!({ "provider-id": PAYG }))
        .await
        .expect("models on zenmux.dev");
    assert_eq!(models.as_array().expect("arr").len(), 1);

    // chat + vertex gemini + quota
    fx.http.push(Reply::json(200, &json!({ "id": "chat-dev" })));
    fx.inference(
        PAYG,
        json!({}),
        "/v1/chat/completions",
        &[],
        br#"{"model":"openai/gpt-5.4","messages":[]}"#,
    )
    .await
    .expect("chat dev");

    fx.http.push(Reply::json(200, &json!({ "candidates": [] })));
    fx.inference(
        PAYG,
        json!({}),
        "/v1beta/models/google/gemini-2.5-pro:generateContent",
        &[],
        b"{}",
    )
    .await
    .expect("gemini dev");

    fx.http.push(Reply::json(
        200,
        &json!({
            "success": true,
            "data": { "currency": "usd", "total_credits": 12.5 }
        }),
    ));
    let q = fx
        .provider("quota", json!({ "provider-id": PAYG }))
        .await
        .expect("quota dev");
    assert_eq!(q["balance"], 12.5);

    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://zenmux.dev/api/v1/models");
    assert_eq!(
        sent[1].url,
        "https://zenmux.dev/api/frontend/model/available/list"
    );
    assert_eq!(sent[2].url, "https://zenmux.dev/api/v1/chat/completions");
    assert_eq!(
        sent[3].url,
        "https://zenmux.dev/api/vertex-ai/v1/publishers/google/models/gemini-2.5-pro:generateContent"
    );
    assert_eq!(
        sent[4].url,
        "https://zenmux.dev/api/v1/management/payg/balance"
    );
}

#[tokio::test]
async fn auto_mode_fails_over_from_zenmux_ai_to_zenmux_dev_and_caches_active_domain() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY), (MGMT_POOL, MGMT_KEY)]);

    // 1. models on zenmux.ai times out -> automatically retries zenmux.dev and caches mem.zenmux.active_domain
    fx.http
        .push_error(PluginError::new(ErrorCode::Timeout, "connect timeout"));
    fx.http.push(Reply::json(
        200,
        &json!({ "data": [{ "id": "openai/gpt-5.4" }] }),
    ));
    fx.http.push(Reply::json(200, &json!({ "data": [] })));
    let models = fx
        .provider("models", json!({ "provider-id": PAYG }))
        .await
        .expect("models auto failover");
    assert_eq!(models.as_array().expect("arr").len(), 1);

    // 2. Subsequent inference call goes straight to cached zenmux.dev (zero extra timeout)
    fx.http
        .push(Reply::json(200, &json!({ "id": "chat-after-failover" })));
    let resp = fx
        .inference(
            PAYG,
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{"model":"openai/gpt-5.4","messages":[]}"#,
        )
        .await
        .expect("chat straight to dev");
    assert_eq!(resp.status, 200);

    // 3. Quota also uses cached zenmux.dev
    fx.http.push(Reply::json(
        200,
        &json!({
            "success": true,
            "data": { "currency": "usd", "total_credits": 8.0 }
        }),
    ));
    let q = fx
        .provider("quota", json!({ "provider-id": PAYG }))
        .await
        .expect("quota on cached dev");
    assert_eq!(q["balance"], 8.0);

    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://zenmux.ai/api/v1/models");
    assert_eq!(sent[1].url, "https://zenmux.dev/api/v1/models");
    assert_eq!(
        sent[2].url,
        "https://zenmux.dev/api/frontend/model/available/list"
    );
    assert_eq!(sent[3].url, "https://zenmux.dev/api/v1/chat/completions");
    assert_eq!(
        sent[4].url,
        "https://zenmux.dev/api/v1/management/payg/balance"
    );
}

#[tokio::test]
async fn streaming_call_connect_error_flips_auto_domain_for_next_request() {
    let fx = Fixture::new(&[(PAYG, PAYG_KEY)]);

    fx.http.push_error(PluginError::new(
        ErrorCode::DeviceUnavailable,
        "connection refused",
    ));
    let first = fx
        .inference(
            PAYG,
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{"model":"openai/gpt-5.4","messages":[]}"#,
        )
        .await
        .expect_err("first stream send fails");
    assert_eq!(first.code, ErrorCode::DeviceUnavailable);

    // Next call routes immediately to zenmux.dev
    fx.http
        .push(Reply::json(200, &json!({ "id": "chat-recovered" })));
    let second = fx
        .inference(
            PAYG,
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{"model":"openai/gpt-5.4","messages":[]}"#,
        )
        .await
        .expect("second call uses zenmux.dev");
    assert_eq!(second.status, 200);

    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://zenmux.ai/api/v1/chat/completions");
    assert_eq!(sent[1].url, "https://zenmux.dev/api/v1/chat/completions");
}
