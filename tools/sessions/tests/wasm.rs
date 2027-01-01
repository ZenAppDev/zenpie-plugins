//! 使用真实 wasmi 宿主检查工具反射、参数门禁、配对和响应验证。
use serde_json::{Value, json};
use tools_sessions::{POOL, TOOLS, signature};
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

const KEY: &str = "abcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcdabcd";
const NONCE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn signed(purpose: &str, data: &str) -> Reply {
    Reply::json(
        200,
        &json!({"data":data,"proof":signature(KEY,purpose,data.as_bytes())}),
    )
}

fn call() -> Value {
    json!({"ctx":{"agent":"codex","caller_key_id":"test-id","local_mcp_agent":"codex"},"tool":"search_sessions","arguments":{"query":"回归"}})
}

#[tokio::test]
async fn reflection_and_authenticated_requests() {
    let fx = Fixture::with_settings(&[(POOL, KEY)], json!({"port":"4627"}));
    let tools = fx.call("tools", "discover-tools", json!({})).await.unwrap();
    assert_eq!(tools["tools"].as_array().unwrap().len(), 2);
    for (i, name) in TOOLS.iter().enumerate() {
        let d = fx
            .call("tools", "load-tool-schema", json!({"tool":name}))
            .await
            .unwrap();
        assert_eq!(d, tools["tools"][i]);
        assert_eq!(d["annotations"]["readOnlyHint"], true);
    }
    assert!(
        fx.call("tools", "load-tool-schema", json!({"tool":"files"}))
            .await
            .is_err()
    );
    let ui = fx.call("ui-decl", "describe", json!({})).await.unwrap();
    assert_eq!(ui["layout"], "form_settings");
    let pairing = ui["config_schema"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["key"] == "sessions_key")
        .unwrap();
    assert_eq!(pairing["kind"]["type"], "secret");
    assert_eq!(pairing["kind"]["pool"], POOL);
    assert_eq!(pairing["advanced"], false);
    assert!(!ui.to_string().contains(KEY));

    let data = json!({"results":[{"session":format!("claude:{NONCE}"),"snippet":"回归"}]});
    fx.http.push(signed("challenge", NONCE));
    fx.http
        .push(signed(&format!("result/{NONCE}"), &data.to_string()));
    let result = fx.call("tools", "call-tool", call()).await.unwrap();
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(
        serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(),
        data
    );
    let sent = fx.http.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].url, "http://127.0.0.1:4627/v1/challenge");
    assert_eq!(sent[0].body, b"{}");
    assert_eq!(sent[0].header("authorization"), None);
    let req = &sent[1];
    assert_eq!(req.url, "http://127.0.0.1:4627/v1/query");
    let proof = format!("Session {}", signature(KEY, "query", &req.body));
    assert_eq!(req.header("authorization"), Some(proof.as_str()));
    let posted: Value = serde_json::from_slice(&req.body).unwrap();
    assert_eq!(posted["nonce"], NONCE);
    assert_eq!(posted["agent"], "codex");
    assert_eq!(posted["local_mcp_agent"], "codex");
    assert_eq!(posted["caller"], zenpie_plugins_kit::sha256_hex(b"test-id"));
    assert_eq!(posted["args"], call()["arguments"]);
    assert!(!posted.to_string().contains("test-id"));
    assert!(!posted.to_string().contains(KEY));

    fx.http.push(signed("challenge", NONCE));
    let status = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call":{"action":"test-connection"}}),
        )
        .await
        .unwrap();
    assert_eq!(status["ok"], true);
    assert_eq!(fx.http.sent().len(), 3);
}

#[tokio::test]
async fn rejects_invalid_or_unauthorized_input_before_http() {
    let fx = Fixture::with_settings(&[(POOL, KEY)], json!({}));
    let mut unbound = call();
    unbound["ctx"]["local_mcp_agent"] = Value::Null;
    let mut mismatched = call();
    mismatched["ctx"]["local_mcp_agent"] = json!("claude");
    for payload in [
        unbound,
        mismatched,
        json!({"tool":"search_sessions","ctx":call()["ctx"],"arguments":{"query":"x","local_mcp_agent":"codex"}}),
        json!({"tool":"search_sessions","arguments":{"query":"x"}}),
        json!({"tool":"search_sessions","ctx":{"agent":"codex"},"arguments":{"query":"x"}}),
        json!({"tool":"search_sessions","ctx":call()["ctx"],"arguments":{"query":"x","caller_key_id":"another"}}),
        json!({"tool":"read_session","ctx":call()["ctx"],"arguments":{"session":"../other"}}),
        json!({"tool":"search_sessions","ctx":call()["ctx"],"arguments":{"query":"x","project":"other"}}),
    ] {
        let out = fx.call("tools", "call-tool", payload).await.unwrap();
        assert_eq!(out["isError"], true);
    }
    assert!(fx.http.sent().is_empty());
    let fx = Fixture::with_settings(&[], json!({}));
    assert_eq!(
        fx.call("tools", "call-tool", call()).await.unwrap()["isError"],
        true
    );
    assert!(fx.http.sent().is_empty());
}

#[tokio::test]
async fn never_returns_unverified_bodies_or_forwards_queries_to_the_wrong_port() {
    let fx = Fixture::with_settings(&[(POOL, KEY)], json!({}));
    fx.http
        .push(Reply::json(200, &json!({"data":NONCE,"proof":"wrong"})));
    assert_eq!(
        fx.call("tools", "call-tool", call()).await.unwrap()["isError"],
        true
    );
    assert_eq!(fx.http.sent().len(), 1);
    for reply in [
        signed("result/other", "{\"leaked\":true}"),
        Reply::json(403, &json!({"leaked":true})),
        Reply::json(404, &json!({"leaked":true})),
    ] {
        fx.http.push(signed("challenge", NONCE));
        fx.http.push(reply);
        let out = fx.call("tools", "call-tool", call()).await.unwrap();
        assert_eq!(out["isError"], true);
        assert!(!out.to_string().contains("leaked"));
    }
}
