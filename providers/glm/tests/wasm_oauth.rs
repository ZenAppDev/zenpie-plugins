//! `provider-glm` 的真实 `wasmi` 端到端测试（ZCode OAuth / 403 PAT 降级与自动刷新 / 团队席位 / 隔离错误路径）。

use serde_json::{Value, json};
use zenpie_core::Health;
use zenpie_host::bus::ErrorCode;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

const BM_CODING: &str = "glm-bigmodel-coding";
const BM_PAYG: &str = "glm-bigmodel";
const ZAI_CODING: &str = "glm-zai-coding";

fn flow_key(flow_id: &str) -> String {
    format!(
        "oauth-flow-{}",
        zenpie_plugins_kit::sha256_hex_prefix(flow_id)
    )
}

fn pat_key(pool: &str, key_id: &str) -> String {
    format!(
        "oauth-token-{}",
        zenpie_plugins_kit::sha256_hex_prefix(&format!("{pool}\0{key_id}"))
    )
}

#[tokio::test]
async fn oauth_zai_personal_flow_end_to_end_into_inference() {
    let f = Fixture::new(&[]);

    // 1. authorize → POST https://zcode.z.ai/api/v1/oauth/cli/init
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "flow_id": "flow_zai_1",
                "authorize_url": "https://chat.z.ai/api/oauth/authorize?client_id=zc&redirect_uri=https%3A%2F%2Fold.example",
                "poll_interval_sec": 2,
                "expires_at": 1_800_000_000u64
            }
        }),
    ));
    let start = f
        .provider(
            "authorize",
            json!({"provider-id": ZAI_CODING, "method": "zai"}),
        )
        .await
        .expect("authorize");
    assert_eq!(start["auth_id"], "flow_zai_1");
    assert_eq!(start["login"], "zai");
    let uri = start["verification_uri"].as_str().unwrap();
    assert!(uri.starts_with("https://chat.z.ai/api/oauth/authorize?"));
    assert!(uri.contains("redirect_uri=https%3A%2F%2Fzcode.z.ai%2Fapp%2Foauth%2Flogin"));
    assert!(!uri.contains("old.example"));
    assert!(f.storage.read_json(&flow_key("flow_zai_1")).is_some());

    let init_req = &f.http.sent()[0];
    assert_eq!(init_req.url, "https://zcode.z.ai/api/v1/oauth/cli/init");
    assert!(
        init_req
            .header("authorization")
            .unwrap()
            .starts_with("Bearer ")
    );
    assert_eq!(init_req.header("x-device-mid").unwrap().len(), 36);

    // 2. 首次 finish 轮询仍 pending → ErrorCode::Refused("authorization_pending")，流程保留
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"status": "pending"}}),
    ));
    let pending = f
        .provider(
            "finish",
            json!({"provider-id": ZAI_CODING, "auth-id": "flow_zai_1"}),
        )
        .await
        .expect_err("pending");
    assert_eq!(pending.code, ErrorCode::Refused);
    assert_eq!(pending.message, "authorization_pending");
    assert!(f.storage.read_json(&flow_key("flow_zai_1")).is_some());

    // 3. 再次 finish 轮询 ready → /api/auth/z/login → getCustomerInfo → api_keys 列表/创建/copy → subscription/list
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "status": "ready",
                "zai": {"access_token": "zai_oauth_tok"},
                "user": {"email": "dev@z.ai"}
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"access_token": "zai_biz_tok"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "organizations": [{
                    "organizationId": "org_z",
                    "organizationName": "Default Org",
                    "projects": [{"projectId": "proj_z", "projectName": "Default", "projectType": 1}]
                }]
            }
        }),
    ));
    f.http
        .push(Reply::json(200, &json!({"code": 200, "data": []})));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"apiKey": "kid_z"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"secretKey": "sec_z"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": [{"status": "VALID", "productName": "GLM Coding Pro"}]}),
    ));

    let cred = f
        .provider(
            "finish",
            json!({"provider-id": ZAI_CODING, "auth-id": "flow_zai_1"}),
        )
        .await
        .expect("finish ready");
    assert_eq!(cred["auth_type"], "oauth");
    assert_eq!(cred["site"], "zai");
    assert_eq!(cred["api_key"], "kid_z.sec_z");
    assert_eq!(cred["account"], "dev@z.ai");
    assert_eq!(cred["plan"], "GLM Coding Pro");
    assert!(
        f.storage.read_json(&flow_key("flow_zai_1")).is_none(),
        "完成后必须清理临时流程"
    );

    // 4. 模拟宿主把 finish 返回的凭据写入 KeyPool，直接走推理 call
    let cred_str = cred.to_string();
    f.set_pool(ZAI_CODING, &[&cred_str]);
    f.http
        .push(Reply::json(200, &json!({"id": "chat_oauth_ok"})));
    let resp = f
        .inference(
            ZAI_CODING,
            json!({"pool": ZAI_CODING}),
            "/v1/chat/completions",
            &[("user-agent", "codex-cli/0.50")],
            br#"{"model":"glm-5.3"}"#,
        )
        .await
        .expect("oauth call");
    assert_eq!(resp.status, 200);
    let last = f.http.sent().pop().unwrap();
    assert_eq!(
        last.url,
        "https://api.z.ai/api/coding/paas/v4/chat/completions"
    );
    assert_eq!(last.header("authorization"), Some("Bearer kid_z.sec_z"));
    assert_eq!(last.header("user-agent"), Some("codex-cli/0.50"));
}

#[tokio::test]
async fn oauth_bigmodel_403_copy_refused_pat_cache_auto_refresh_and_explicit_refresh() {
    let f = Fixture::new(&[]);

    // 1. authorize(bigmodel)
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "flow_id": "flow_bm_pat",
                "authorize_url": "https://bigmodel.cn/login?client_id=bm&redirect=https%3A%2F%2Fold.example"
            }
        }),
    ));
    let start = f
        .provider(
            "authorize",
            json!({"provider-id": BM_CODING, "method": "bigmodel"}),
        )
        .await
        .expect("authorize bm");
    assert!(
        start["verification_uri"]
            .as_str()
            .unwrap()
            .contains("redirect=https%3A%2F%2Fzcode.z.ai")
    );

    // 2. finish: ready → getCustomerInfo → api_keys 命中已有 zcode-api-key → copy 返回 403 → 降级 PAT
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "status": "ready",
                "bigmodel": {"accessToken": "bm_biz_jwt"},
                "user": {"phone": "138****0000"}
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "organizations": [{
                    "organizationId": "org_bm",
                    "organizationName": "默认机构",
                    "projects": [{"projectId": "proj_bm", "projectName": "默认项目", "projectType": 1}]
                }]
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": [{"name": "zcode-api-key", "apiKey": "bm_key_id", "usageScene": 1}]
        }),
    ));
    // copy 返回 HTTP 403「请求地址不允许访问」
    f.http.push(Reply::json(
        403,
        &json!({"code": 403, "msg": "请求地址不允许访问"}),
    ));
    // 降级 POST .../access_tokens 签发短期 PAT
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"accessToken": "pat_finish_probe"}}),
    ));
    // 查询订阅套餐
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": [{"status": "VALID", "productName": "GLM Coding Max"}]}),
    ));

    let cred = f
        .provider(
            "finish",
            json!({"provider-id": BM_CODING, "auth-id": "flow_bm_pat"}),
        )
        .await
        .expect("finish pat");
    assert_eq!(cred["auth_type"], "oauth_pat");
    assert_eq!(cred["site"], "bigmodel");
    assert_eq!(cred["api_key_id"], "bm_key_id");
    assert_eq!(cred["plan"], "GLM Coding Max");
    assert!(
        !cred.to_string().contains("pat_finish_probe"),
        "返回的持久凭据不得夹带短期 PAT 明文"
    );

    // 3. 写入 KeyPool 后首次 call：签发并缓存 pat_1；第二次 call 直接复用 pat_1
    let cred_str = cred.to_string();
    f.set_pool(BM_CODING, &[&cred_str]);

    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"enable": true, "accessToken": "pat_1"}}),
    ));
    f.http.push(Reply::json(200, &json!({"id": "c1"})));
    let r1 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            br#"{"m":1}"#,
        )
        .await
        .expect("first pat call");
    assert_eq!(r1.status, 200);
    assert_eq!(
        f.http.sent().last().unwrap().header("authorization"),
        Some("Bearer pat_1")
    );
    assert_eq!(
        f.storage.read_json(&pat_key(BM_CODING, "1")).unwrap()["token"],
        "pat_1"
    );

    // 第二次复用缓存，不额外调 access_tokens
    let before = f.http.sent().len();
    f.http.push(Reply::json(200, &json!({"id": "c2"})));
    let r2 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[],
            br#"{"m":2}"#,
        )
        .await
        .expect("cached pat call");
    assert_eq!(r2.status, 200);
    assert_eq!(f.http.sent().len(), before + 1);
    assert_eq!(
        f.http.sent().last().unwrap().header("authorization"),
        Some("Bearer pat_1")
    );

    // 第三次：上游对 pat_1 返回 401 → 自动重签 pat_2 并携带原请求体自动重试一次成功
    f.http
        .push(Reply::json(401, &json!({"error": {"code": "1001"}})));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"accessToken": "pat_2"}}),
    ));
    f.http.push(Reply::json(200, &json!({"id": "c3_retried"})));
    let r3 = f
        .inference(
            BM_CODING,
            json!({"pool": BM_CODING}),
            "/v1/chat/completions",
            &[("user-agent", "opencode/1.2")],
            br#"{"m":3,"keep":"payload"}"#,
        )
        .await
        .expect("pat auto refresh retry");
    assert_eq!(r3.status, 200);
    assert_eq!(f.health(BM_CODING), [Health::Healthy]);
    let retried = f.http.sent().last().unwrap().clone();
    assert_eq!(retried.header("authorization"), Some("Bearer pat_2"));
    assert_eq!(retried.header("user-agent"), Some("opencode/1.2"));
    assert_eq!(retried.body, br#"{"m":3,"keep":"payload"}"#);

    // 显式 provider.refresh → 强制重签 pat_3
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"accessToken": "pat_3"}}),
    ));
    let refreshed = f
        .provider(
            "refresh",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect("refresh");
    assert_eq!(refreshed, json!({"refreshed": true, "mode": "oauth_pat"}));
    assert_eq!(
        f.storage.read_json(&pat_key(BM_CODING, "1")).unwrap()["token"],
        "pat_3"
    );

    // quota 遇到过期 PAT 返回 HTTP 200 code:1000 → 自动重签 pat_4 并重试成功
    f.http.push(Reply::json(
        200,
        &json!({"code": 1000, "msg": "身份验证失败。", "success": false}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"accessToken": "pat_4"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"level": "max", "limits": []}}),
    ));
    f.http
        .push(Reply::json(200, &json!({"code": 200, "data": []})));
    let q = f
        .provider(
            "quota",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect("quota after pat refresh");
    assert_eq!(q["tier"], "GLM Coding Max");
    assert_eq!(f.health(BM_CODING), [Health::Healthy]);

    // refresh 时若后端关闭 PAT（enable: false → needs-reauth），必须回报 KeyPool 标为 Invalid
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"enable": false}}),
    ));
    let refresh_err = f
        .provider(
            "refresh",
            json!({"provider-id": BM_CODING, "cred": {"pool": BM_CODING}}),
        )
        .await
        .expect_err("refresh disabled pat");
    assert_eq!(refresh_err.code, ErrorCode::NeedsReauth);
    assert_eq!(f.health(BM_CODING), [Health::Invalid]);
}

#[tokio::test]
async fn oauth_zai_cn_and_team_seat_flow() {
    let f = Fixture::new(&[]);

    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "flow_id": "flow_team",
                "authorize_url": "https://zchat.z.ai/api/oauth/authorize?client_id=cn&redirect_uri=old"
            }
        }),
    ));
    let start = f
        .provider(
            "authorize",
            json!({"provider-id": BM_CODING, "method": "zai_cn_team"}),
        )
        .await
        .expect("authorize zai_cn_team");
    assert_eq!(start["login"], "zai_cn");
    assert!(
        start["verification_uri"]
            .as_str()
            .unwrap()
            .contains("provider%3Dzai_cn")
    );

    // poll ready → getCustomerInfo（仅团队项目 projectType=2）→ querySubscribeDetail → api_keys → copy
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "status": "ready",
                "bigmodel": {"access_token": "team_bm_tok"},
                "user": {"email": "member@corp.cn"}
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "organizations": [{
                    "organizationId": "org_team",
                    "projects": [{"projectId": "proj_team", "projectType": 2}]
                }]
            }
        }),
    ));
    f.http.push(Reply::json(
        200,
        &json!({
            "code": 200,
            "data": {
                "hasSubscription": true,
                "status": "EFFECTIVE",
                "memberGrantStatus": "VALID",
                "productName": "GLM Coding Team Enterprise"
            }
        }),
    ));
    f.http
        .push(Reply::json(200, &json!({"code": 200, "data": []})));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"apiKey": "team_kid"}}),
    ));
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"secretKey": "team_sec"}}),
    ));

    let cred = f
        .provider(
            "finish",
            json!({"provider-id": BM_CODING, "auth-id": "flow_team"}),
        )
        .await
        .expect("team finish");
    assert_eq!(cred["auth_type"], "oauth");
    assert_eq!(cred["site"], "bigmodel");
    assert_eq!(cred["team"], true);
    assert_eq!(cred["api_key"], "team_kid.team_sec");
    assert_eq!(cred["plan"], "GLM Coding Team Enterprise");

    let sent = f.http.sent();
    let sub_req = sent
        .iter()
        .find(|s| {
            s.url
                .ends_with("/api/biz/team/subscribe/product/querySubscribeDetail")
        })
        .expect("querySubscribeDetail");
    assert_eq!(sub_req.header("bigmodel-organization"), Some("org_team"));
    assert_eq!(sub_req.header("bigmodel-project"), Some("proj_team"));
    let create_req = sent
        .iter()
        .find(|s| s.method == "POST" && s.url.ends_with("/api_keys"))
        .expect("create team key");
    let create_body: Value = serde_json::from_slice(&create_req.body).unwrap();
    assert_eq!(create_body["name"], "zcode-team-api-key");
    assert_eq!(create_body["keyType"], 2);
}

#[tokio::test]
async fn oauth_error_paths_and_cross_site_cred_isolation() {
    let f = Fixture::new(&[]);

    // PAYG 不支持 OAuth
    let payg_err = f
        .provider("authorize", json!({"provider-id": BM_PAYG}))
        .await
        .expect_err("payg authorize");
    assert_eq!(payg_err.code, ErrorCode::Unsupported);

    // 未知 auth-id → StateMismatch
    let miss = f
        .provider(
            "finish",
            json!({"provider-id": ZAI_CODING, "auth-id": "nonexistent"}),
        )
        .await
        .expect_err("missing flow");
    assert_eq!(miss.code, ErrorCode::StateMismatch);

    // ready 但缺 OAuth access_token → 报错且清理存储
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"flow_id": "f_notok", "authorize_url": "https://chat.z.ai/oauth"}}),
    ));
    f.provider("authorize", json!({"provider-id": ZAI_CODING}))
        .await
        .expect("init");
    f.http.push(Reply::json(
        200,
        &json!({"code": 200, "data": {"status": "ready", "token": "jwt_only"}}),
    ));
    let err = f
        .provider(
            "finish",
            json!({"provider-id": ZAI_CODING, "auth-id": "f_notok"}),
        )
        .await
        .expect_err("missing access_token");
    assert_eq!(err.code, ErrorCode::NeedsReauth);
    assert!(f.storage.read_json(&flow_key("f_notok")).is_none());

    // failed / expired 分别返回 NeedsReauth / AuthExpired 且清理存储
    for (flow_id, status, expected_code) in [
        ("f_dec", "failed", ErrorCode::NeedsReauth),
        ("f_exp", "expired", ErrorCode::AuthExpired),
    ] {
        f.http.push(Reply::json(
            200,
            &json!({"code": 200, "data": {"flow_id": flow_id, "authorize_url": "https://chat.z.ai/oauth"}}),
        ));
        f.provider("authorize", json!({"provider-id": ZAI_CODING}))
            .await
            .expect("init");
        f.http.push(Reply::json(
            200,
            &json!({"code": 200, "data": {"status": status}}),
        ));
        let e = f
            .provider(
                "finish",
                json!({"provider-id": ZAI_CODING, "auth-id": flow_id}),
            )
            .await
            .expect_err(status);
        assert_eq!(e.code, expected_code);
        assert!(f.storage.read_json(&flow_key(flow_id)).is_none());
    }

    // 跨站点串用 OAuth 凭据（国内凭据放进国际池）在出站前被拒绝并标 Invalid
    let bm_oauth = json!({
        "auth_type": "oauth",
        "site": "bigmodel",
        "api_key": "bm.sec"
    })
    .to_string();
    f.set_pool(ZAI_CODING, &[&bm_oauth]);
    let before = f.http.sent().len();
    let cross_err = f
        .inference(
            ZAI_CODING,
            json!({"pool": ZAI_CODING}),
            "/v1/chat/completions",
            &[],
            b"{}",
        )
        .await
        .expect_err("cross-site rejected");
    assert_eq!(cross_err.code, ErrorCode::Unauthorized);
    assert_eq!(f.http.sent().len(), before);
    assert_eq!(f.health(ZAI_CODING), [Health::Invalid]);
}
