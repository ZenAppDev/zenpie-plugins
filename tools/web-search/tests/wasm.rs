//! `tools-web-search` 真实 `wasmi` Stage 4 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_tools_contract_search_cache_fetch_and_ui_decl() {
    let fx = Fixture::with_settings(
        &[],
        json!({
            "anysearch_enabled": true
        }),
    );

    // 1. discover-tools
    let disc = fx
        .call("tools", "discover-tools", json!({"ctx": {}}))
        .await
        .expect("discover-tools");
    let tools = disc["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["name"], "web_search");
    assert_eq!(tools[1]["name"], "fetch");

    // 2. load-tool-schema
    let schema = fx
        .call(
            "tools",
            "load-tool-schema",
            json!({"tool": "web_search", "ctx": {}}),
        )
        .await
        .expect("load-tool-schema");
    assert_eq!(schema["name"], "web_search");
    assert_eq!(schema["input_schema"]["required"], json!(["query"]));

    // 3. call-tool web_search + DirStorage cache hit
    fx.http.push(Reply::json(
        200,
        &json!({
            "code": 0,
            "data": {"results": [{"title": "Rust", "url": "https://rust-lang.org", "content": "sys"}]}
        }),
    ));
    let res = fx
        .call(
            "tools",
            "call-tool",
            json!({
                "tool": "web_search",
                "arguments": {"query": "rust wasm"},
                "ctx": {"now_unix_secs": 1000}
            }),
        )
        .await
        .expect("call web_search");
    assert_eq!(res["isError"], false);
    let text = res["content"][0]["text"].as_str().expect("text");
    let parsed: serde_json::Value = serde_json::from_str(text).expect("json text");
    assert_eq!(parsed["source"], "anysearch");
    assert_eq!(parsed["results"][0]["url"], "https://rust-lang.org");
    assert_eq!(fx.http.sent().len(), 1);

    let cached = fx
        .call(
            "tools",
            "call-tool",
            json!({
                "tool": "web_search",
                "arguments": {"query": "  RUST wasm  "},
                "ctx": {"now_unix_secs": 1200}
            }),
        )
        .await
        .expect("cached call");
    assert_eq!(cached["content"][0]["text"], res["content"][0]["text"]);
    assert_eq!(fx.http.sent().len(), 1);

    // 4. call-tool fetch (with extract)
    fx.http.push(Reply::json(
        200,
        &json!({
            "code": 0,
            "data": {"title": "Docs", "url": "https://docs.rs/serde", "content": "Serde framework"}
        }),
    ));
    let fetched = fx
        .call(
            "tools",
            "call-tool",
            json!({
                "tool": "fetch",
                "arguments": {"url": "https://docs.rs/serde"},
                "ctx": {}
            }),
        )
        .await
        .expect("call fetch");
    assert_eq!(fetched["isError"], false);
    assert!(
        fetched["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Serde framework")
    );

    // 5. ui-decl describe & source-specs action
    let ui = fx
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("ui describe");
    assert_eq!(ui["layout"], "form_settings");
    assert!(ui["config_schema"]["fields"].as_array().is_some());
    assert_eq!(ui["actions"].as_array().map(Vec::len), Some(1));
    assert!(
        ui["config_schema"].get("actions").is_none()
            || ui["config_schema"]["actions"]
                .as_array()
                .is_some_and(Vec::is_empty)
    );
    let specs = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "source-specs"}),
        )
        .await
        .expect("source-specs");
    assert_eq!(specs["sources"].as_array().map(Vec::len), Some(14));

    // 6. Empty `sources: []` does not shadow flat ui-decl toggle
    let fx_flat = Fixture::with_settings(
        &[("tavily", "tv-secret")],
        json!({
            "sources": [],
            "tavily_enabled": true
        }),
    );
    fx_flat.http.push(Reply::json(
        200,
        &json!({
            "results": [{"title": "Tavily Hit", "url": "https://tavily.com/docs", "content": "ok"}]
        }),
    ));
    let tv_res = fx_flat
        .call(
            "tools",
            "call-tool",
            json!({
                "tool": "web_search",
                "arguments": {"query": "zenpie"},
                "ctx": {}
            }),
        )
        .await
        .expect("tavily call with empty sources array");
    assert_eq!(tv_res["isError"], false);
    assert!(
        tv_res["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("Tavily Hit")
    );
}
