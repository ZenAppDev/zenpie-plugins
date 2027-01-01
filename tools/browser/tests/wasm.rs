//! 装入真实 Wasm，核对宿主看到的权限、请求及 MCP 多模态响应。
use serde_json::json;
use zenpie_plugins_test_support::Reply;
zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn contract_and_authenticated_transport() {
    let fx = Fixture::with_settings(&[("browser", "only-a-test")], json!({"port":4627}));
    let d = fx
        .call("tools", "discover-tools", json!({"ctx":{}}))
        .await
        .unwrap();
    let tool = fx
        .call("tools", "load-tool-schema", json!({"tool":"browser"}))
        .await
        .unwrap();
    assert_eq!(d["tools"], json!([tool]));
    assert_eq!(
        tool["input_schema"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .len(),
        28
    );
    assert!(
        tool["keywords"]
            .as_array()
            .unwrap()
            .contains(&json!("edge"))
    );
    assert!(
        tool["description"]
            .as_str()
            .unwrap()
            .contains("Microsoft Edge")
    );
    let ui = fx.call("ui-decl", "describe", json!({})).await.unwrap();
    assert_eq!(ui["layout"], "form_settings");
    assert!(ui.to_string().contains("secret"));
    assert!(!ui.to_string().contains("only-a-test"));
    let res = json!({"content":[{"type":"image","data":"AQID","mimeType":"image/png"},{"type":"text","text":"Tab t1"}],"isError":false});
    fx.http.push(Reply::json(200, &res));
    let ctx = json!({"agent":"test","caller_key_id":"k1"});
    let args = json!({"action":"screenshot","tab":"t1","width":390,"png":true});
    let reply = fx
        .call(
            "tools",
            "call-tool",
            json!({"ctx":ctx,"tool":"browser","arguments":args}),
        )
        .await
        .unwrap();
    assert_eq!(reply, res);
    let sent = fx.http.sent();
    assert_eq!(sent.len(), 1);
    let req = &sent[0];
    assert_eq!(req.method, "POST");
    assert_eq!(req.url, "http://127.0.0.1:4627/v1/browser");
    let auth = format!("Bearer {}", tools_browser::http_token("only-a-test"));
    assert_eq!(req.header("authorization"), Some(auth.as_str()));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&req.body).unwrap(),
        json!({
            "session":tools_browser::session_id(&ctx,&args),"args":args
        })
    );
    fx.http.push(Reply::json(
        200,
        &json!({"content":[{"type":"text","text":"b1 Chrome\nb2 Edge"}],"isError":false}),
    ));
    let status = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call":{"action":"test-connection"}}),
        )
        .await
        .unwrap();
    assert_eq!(status, json!({"ok":true,"message":"b1 Chrome\nb2 Edge"}));
}

#[tokio::test]
async fn fails_closed_without_retry() {
    let fx = Fixture::with_settings(&[], json!({}));
    for args in [
        json!({"action":"tabs"}),
        json!({"action":"click","ref":"e1","width":-1}),
    ] {
        let out = fx
            .call(
                "tools",
                "call-tool",
                json!({"tool":"browser","arguments":args}),
            )
            .await
            .unwrap();
        assert_eq!(out["isError"], true);
    }
    assert!(fx.http.sent().is_empty());
    let fx = Fixture::with_settings(&[("browser", "fake-key")], json!({}));
    fx.http
        .push(Reply::json(401, &json!({"detail":"fake-key"})));
    let out = fx
        .call(
            "tools",
            "call-tool",
            json!({"tool":"browser","arguments":{"action":"click","ref":"e3"}}),
        )
        .await
        .unwrap();
    assert_eq!(out["isError"], true);
    assert!(!out.to_string().contains("fake-key"));
    assert_eq!(fx.http.sent().len(), 1);
}
