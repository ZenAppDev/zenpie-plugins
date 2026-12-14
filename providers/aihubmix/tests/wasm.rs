//! `provider-aihubmix` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_routes_openai_responses_anthropic_gemini_and_models() {
    let fx = Fixture::with_settings(&[("aihubmix", "sk-ahm-1")], json!({}));
    let listed = fx
        .provider("list-providers", json!({}))
        .await
        .expect("list-providers");
    assert_eq!(listed[0]["id"], "aihubmix");
    assert_eq!(
        listed[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic", "gemini"])
    );

    // 1. Anthropic Messages
    fx.http.push(Reply::json(200, &json!({"id": "msg_1"})));
    let m = fx
        .inference("aihubmix", json!({}), "/v1/messages", &[], br#"{}"#)
        .await
        .expect("messages");
    assert_eq!(m.status, 200);

    // 2. OpenAI Responses
    fx.http.push(Reply::json(200, &json!({"id": "resp_1"})));
    let r = fx
        .inference("aihubmix", json!({}), "/v1/responses", &[], br#"{}"#)
        .await
        .expect("responses");
    assert_eq!(r.status, 200);

    // 3. Google Gemini Native (:generateContent + :streamGenerateContent?alt=sse)
    fx.http
        .push(Reply::json(200, &json!({"candidates": [{"index": 0}]})));
    let gm = fx
        .inference(
            "aihubmix",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:generateContent",
            &[
                ("authorization", "Bearer zpk_gateway_must_strip"),
                ("user-agent", "gemini-cli/0.1.0"),
            ],
            br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
        )
        .await
        .expect("gemini generateContent");
    assert_eq!(gm.status, 200);

    fx.http.push(Reply::sse(&[
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]}}]}\n\n",
    ]));
    let gm_sse = fx
        .inference(
            "aihubmix",
            json!({}),
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse",
            &[],
            br#"{"contents":[]}"#,
        )
        .await
        .expect("gemini streamGenerateContent");
    assert_eq!(gm_sse.status, 200);

    let sent = fx.http.sent();
    assert_eq!(sent[0].url, "https://aihubmix.com/v1/messages");
    assert_eq!(sent[0].header("x-api-key"), Some("sk-ahm-1"));

    assert_eq!(sent[1].url, "https://aihubmix.com/v1/responses");
    assert_eq!(sent[1].header("authorization"), Some("Bearer sk-ahm-1"));

    assert_eq!(
        sent[2].url,
        "https://aihubmix.com/gemini/v1beta/models/gemini-2.5-pro:generateContent"
    );
    assert_eq!(sent[2].header("x-goog-api-key"), Some("sk-ahm-1"));
    assert_eq!(sent[2].header("authorization"), None);
    assert_eq!(sent[2].header("user-agent"), Some("gemini-cli/0.1.0"));

    assert_eq!(
        sent[3].url,
        "https://aihubmix.com/gemini/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(sent[3].header("x-goog-api-key"), Some("sk-ahm-1"));

    // 4. Models catalog & test_connection
    fx.http.push(Reply::json(
        200,
        &json!({"data": [{"id": "gemini-2.5-pro"}]}),
    ));
    let catalog = fx
        .provider("models", json!({"provider-id": "aihubmix", "cred": {}}))
        .await
        .expect("models");
    assert_eq!(
        catalog[0]["protocols"],
        json!(["openai", "openai_responses", "anthropic", "gemini"])
    );

    fx.http
        .push(Reply::json(200, &json!({"data": [{"id": "gpt-5"}]})));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({ "call": { "action": "test_connection" } }),
        )
        .await
        .expect("test_connection");
    assert_eq!(tested["models_count"], 1);
}
