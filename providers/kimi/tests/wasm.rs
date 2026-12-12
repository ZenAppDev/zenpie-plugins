//! `provider-kimi` 真实 `wasmi` 端到端测试（API Key 与 OAuth 设备码双模式）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_kimi_coding_and_moonshot_with_quota() {
    let fx = Fixture::new(&[
        ("kimi-code-cn", "sk-kimi-code-cn"),
        ("kimi-code-global", "sk-kimi-code-global"),
        ("kimi-cn", "sk-moonshot-cn"),
        ("kimi-global", "sk-moonshot-global"),
    ]);

    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    let arr = listed.as_array().expect("arr");
    assert_eq!(arr.len(), 4);
    assert_eq!(arr[0]["auth"], json!(["device_code", "api_key"]));
    assert_eq!(arr[1]["auth"], json!(["device_code", "api_key"]));
    assert_eq!(arr[2]["auth"], json!(["api_key"]));
    assert_eq!(arr[3]["auth"], json!(["api_key"]));

    fx.http.push(Reply::json(200, &json!({"id": "m1"})));
    fx.http.push(Reply::json(200, &json!({"id": "c1"})));
    fx.http.push(Reply::json(200, &json!({"id": "m2"})));

    fx.inference("kimi-code-cn", json!({}), "/v1/messages", &[], b"{}")
        .await
        .expect("code cn messages");
    fx.inference(
        "kimi-code-global",
        json!({}),
        "/v1/chat/completions",
        &[],
        b"{}",
    )
    .await
    .expect("code global chat");
    fx.inference("kimi-cn", json!({}), "/v1/messages", &[], b"{}")
        .await
        .expect("payg cn messages");

    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://api.kimi.com/coding/v1/messages");
    assert_eq!(sent[0].header("x-api-key"), Some("sk-kimi-code-cn"));
    assert_eq!(
        sent[1].url,
        "https://api.kimi.ai/coding/v1/chat/completions"
    );
    assert_eq!(sent[2].url, "https://api.moonshot.cn/anthropic/v1/messages");

    // Coding usages & Moonshot balance
    fx.http.push(Reply::json(
        200,
        &json!({
            "usages": {
                "limit_5h": {"used": 10, "limit": 100},
                "limit_7d": {"used": 40, "limit": 500}
            },
            "boosterWallet": {"used": 2, "limit": 20}
        }),
    ));
    let cq = fx
        .provider("quota", json!({"provider-id": "kimi-code-cn"}))
        .await
        .expect("coding quota");
    assert_eq!(cq["windows"][0]["name"], "5 小时");
    assert_eq!(cq["windows"][2]["aside"], true);

    fx.http.push(Reply::json(
        200,
        &json!({
            "status": true,
            "data": {"available_balance": 99.5, "cash_balance": 90.0, "voucher_balance": 9.5}
        }),
    ));
    let bq = fx
        .provider("quota", json!({"provider-id": "kimi-global"}))
        .await
        .expect("payg balance");
    assert_eq!(bq["balance"], 99.5);
    assert_eq!(bq["currency"], "USD");
}

#[tokio::test]
async fn stage4_kimi_code_oauth_device_flow_and_auto_refresh() {
    let fx = Fixture::new(&[]);

    // PAYG rejects OAuth cleanly
    let payg_err = fx
        .provider(
            "authorize",
            json!({"provider-id": "kimi-cn", "method": "device_code"}),
        )
        .await
        .expect_err("payg unsupported");
    assert_eq!(payg_err.code.as_wit(), "unsupported");

    // Coding CN device authorization -> pending -> approved
    fx.http.push(Reply::json(
        200,
        &json!({
            "device_code": "dc_kimi_1",
            "user_code": "KMCD-8888",
            "verification_uri": "https://auth.kimi.com/device",
            "verification_uri_complete": "https://auth.kimi.com/device?user_code=KMCD-8888",
            "interval": 5,
            "expires_in": 600
        }),
    ));
    let auth = fx
        .provider(
            "authorize",
            json!({"provider-id": "kimi-code-cn", "method": "device_code"}),
        )
        .await
        .expect("authorize");
    assert_eq!(auth["auth_id"], "dc_kimi_1");
    assert_eq!(auth["user_code"], "KMCD-8888");

    fx.http
        .push(Reply::json(400, &json!({"error": "authorization_pending"})));
    let pending = fx
        .provider(
            "finish",
            json!({"provider-id": "kimi-code-cn", "auth-id": "dc_kimi_1", "input": ""}),
        )
        .await
        .expect_err("pending");
    assert_eq!(pending.code.as_wit(), "refused");

    fx.http.push(Reply::json(
        200,
        &json!({
            "access_token": "kimi_oa_at_1",
            "refresh_token": "kimi_oa_rt_1",
            "scope": "kimi-code"
        }),
    ));
    let cred = fx
        .provider(
            "finish",
            json!({"provider-id": "kimi-code-cn", "auth-id": "dc_kimi_1", "input": ""}),
        )
        .await
        .expect("finish");
    assert_eq!(cred["auth_type"], "oauth");
    assert_eq!(cred["access_token"], "kimi_oa_at_1");
    assert_eq!(cred["refresh_token"], "kimi_oa_rt_1");
    assert_eq!(cred["oauth_host"], "https://auth.kimi.com");

    // OAuth call hits 401 -> refreshes token -> retries with X-Msh-* headers
    let oauth_secret = cred.to_string();
    let fx2 = Fixture::new(&[("kimi-code-cn", oauth_secret.as_str())]);
    fx2.http
        .push(Reply::json(401, &json!({"error": "token_expired"})));
    fx2.http.push(Reply::json(
        200,
        &json!({
            "access_token": "kimi_oa_at_2",
            "refresh_token": "kimi_oa_rt_2"
        }),
    ));
    fx2.http.push(Reply::json(200, &json!({"id": "resp_oa_1"})));

    let resp = fx2
        .inference(
            "kimi-code-cn",
            json!({}),
            "/v1/chat/completions",
            &[],
            br#"{"model":"kimi-for-coding","messages":[]}"#,
        )
        .await
        .expect("oauth call");
    assert_eq!(resp.status, 200);

    let sent = fx2.http.sent();
    assert_eq!(
        sent[0].url,
        "https://api.kimi.com/coding/v1/chat/completions"
    );
    assert_eq!(sent[0].header("authorization"), Some("Bearer kimi_oa_at_1"));
    assert_eq!(sent[0].header("x-msh-platform"), Some("kimi_cli"));
    assert_eq!(sent[1].url, "https://auth.kimi.com/api/oauth/token");
    assert_eq!(sent[2].header("authorization"), Some("Bearer kimi_oa_at_2"));
    assert_eq!(sent[2].header("x-msh-platform"), Some("kimi_cli"));
}
