//! `mcp-hub` 真实 `wasmi` 端到端测试。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[tokio::test]
async fn stage4_from_inference_and_now_unix_secs_caching() {
    let settings = json!({
        "search": {
            "sources": [{"id": "anysearch", "kind": "anysearch", "pool": null}]
        }
    });
    let fx = Fixture::with_settings(&[], settings);

    // Without from_inference and without web_search assignment -> denied
    let denied = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"agent": "claude"},
                "tool-id": "web_search",
                "args": {"query": "rust wasm"}
            }),
        )
        .await
        .expect_err("unassigned web_search must fail outside inference");
    assert_eq!(denied.code.as_wit(), "invalid-input");

    // With from_inference: true -> allowed even without assignment; caches via now_unix_secs
    fx.http.push(Reply::json(
        200,
        &json!({
            "code": 0,
            "data": {"results": [{"title": "Rust", "url": "https://rust-lang.org", "content": "sys"}]}
        }),
    ));
    let first = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"agent": "claude", "from_inference": true, "now_unix_secs": 1000},
                "tool-id": "web_search",
                "args": {"query": "rust wasm"}
            }),
        )
        .await
        .expect("from_inference search");
    assert_eq!(first["source"], "anysearch");
    assert_eq!(first["results"][0]["url"], "https://rust-lang.org");
    assert_eq!(fx.http.sent().len(), 1);

    // Within 600s TTL -> served from DirStorage cache, 0 extra HTTP requests
    let cached = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"from_inference": true, "now_unix_secs": 1200},
                "tool-id": "web_search",
                "args": {"query": "  RUST  wasm "}
            }),
        )
        .await
        .expect("cached search");
    assert_eq!(cached["results"], first["results"]);
    assert_eq!(fx.http.sent().len(), 1);

    // Beyond 600s TTL -> cache miss, issues 2nd HTTP request
    fx.http.push(Reply::json(
        200,
        &json!({
            "code": 0,
            "data": {"results": [{"title": "Rust2", "url": "https://docs.rs", "content": "docs"}]}
        }),
    ));
    let refreshed = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"from_inference": true, "now_unix_secs": 1601},
                "tool-id": "web_search",
                "args": {"query": "rust wasm"}
            }),
        )
        .await
        .expect("refreshed search");
    assert_eq!(refreshed["results"][0]["url"], "https://docs.rs");
    assert_eq!(fx.http.sent().len(), 2);

    // Explicit enabled: false blocks even when from_inference: true
    fx.set_settings(
        "default",
        json!({
            "search": {"sources": [{"id": "anysearch", "kind": "anysearch", "pool": null}]},
            "assignments": [{"id": "web_search", "enabled": false}]
        }),
    );
    let blocked = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"from_inference": true, "now_unix_secs": 2000},
                "tool-id": "web_search",
                "args": {"query": "rust"}
            }),
        )
        .await
        .expect_err("explicitly disabled assignment must block inference");
    assert_eq!(blocked.code.as_wit(), "invalid-input");
}

#[tokio::test]
async fn stage4_search_mcp_tool_delegates_directly_and_as_fallback() {
    // 1. Direct delegation when sources is empty
    let fx = Fixture::with_settings(
        &[("mcp-tavily", "tv-secret")],
        json!({
            "servers": [{
                "id": "tavily-mcp",
                "url": "https://mcp.example.com/mcp",
                "auth_pool": "mcp-tavily"
            }],
            "search": {
                "sources": [],
                "mcp_tool": "tavily-mcp::tavily_search"
            },
            "assignments": [{
                "id": "web_search",
                "enabled": true,
                "targets": {"mode": "specific", "agents": ["claude"]},
                "load_mode": "dynamic"
            }]
        }),
    );
    fx.grant_hosts(&["mcp.example.com"]);

    // initialize -> notifications/initialized -> tools/call
    fx.http.push(
        Reply::json(200, &json!({"jsonrpc": "2.0", "id": 0, "result": {}}))
            .with_header("mcp-session-id", "sess-1"),
    );
    fx.http.push(Reply::ok(Vec::new()));
    fx.http.push(Reply::json(
        200,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {"results": [{"title": "MCP Hit", "url": "https://mcp.example.com/1", "snippet": "ok"}]}
        }),
    ));

    let direct = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"agent": "claude", "from_inference": true},
                "tool-id": "web_search",
                "args": {"query": "zenpie"}
            }),
        )
        .await
        .expect("direct mcp_tool delegation");
    assert_eq!(direct["results"][0]["title"], "MCP Hit");

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].url, "https://mcp.example.com/mcp");
    assert_eq!(sent[2].header("authorization"), Some("Bearer tv-secret"));
    assert_eq!(sent[2].header("mcp-session-id"), Some("sess-1"));
    let rpc_req = sent[2].json();
    assert_eq!(rpc_req["method"], "tools/call");
    assert_eq!(rpc_req["params"]["name"], "tavily_search");
    assert_eq!(rpc_req["params"]["arguments"]["query"], "zenpie");

    // Specific assignment still blocks other agents even with from_inference: true
    let wrong_agent = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"agent": "codex", "from_inference": true},
                "tool-id": "web_search",
                "args": {"query": "zenpie"}
            }),
        )
        .await
        .expect_err("wrong agent must be denied");
    assert_eq!(wrong_agent.code.as_wit(), "invalid-input");

    // 2. Fallback to mcp_tool when configured sources all fail
    fx.set_settings(
        "default",
        json!({
            "servers": [{
                "id": "tavily-mcp",
                "url": "https://mcp.example.com/mcp",
                "auth_pool": "mcp-tavily"
            }],
            "search": {
                "sources": [{"id": "anysearch", "kind": "anysearch", "pool": null}],
                "mcp_tool": "tavily-mcp::tavily_search"
            }
        }),
    );
    // Source fails with 500 -> fallback RPC succeeds
    fx.http.push(Reply::json(500, &json!({"error": "down"})));
    fx.http.push(Reply::json(
        200,
        &json!({"jsonrpc": "2.0", "id": 0, "result": {}}),
    ));
    fx.http.push(Reply::ok(Vec::new()));
    fx.http.push(Reply::json(
        200,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {"results": [{"title": "Fallback Hit", "url": "https://fallback.example", "snippet": "ok"}]}
        }),
    ));

    let fb = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"from_inference": true},
                "tool-id": "web_search",
                "args": {"query": "fallback"}
            }),
        )
        .await
        .expect("mcp_tool fallback");
    assert_eq!(fb["results"][0]["title"], "Fallback Hit");
    assert_eq!(fx.http.sent()[3].url, "https://api.anysearch.com/v1/search");
    assert_eq!(fx.http.sent()[6].url, "https://mcp.example.com/mcp");
}
