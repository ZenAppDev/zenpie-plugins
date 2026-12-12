//! `mcp-hub` 真实 `wasmi` 端到端测试（纯 MCP 聚合 + `ctx.plugin_tools` 反射 + 远程 MCP 调用）。

use serde_json::json;
use zenpie_plugins_test_support::Reply;

zenpie_plugins_test_support::define_fixture!();

#[test]
fn stdio_fixture() {
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let req: serde_json::Value =
            serde_json::from_str(&line.expect("fixture stdin")).expect("fixture JSON");
        let Some(id) = req.get("id").cloned() else {
            continue;
        };
        let method = req["method"].as_str().unwrap_or_default();
        let result = match method {
            "initialize" => json!({"protocolVersion":"2025-06-18","capabilities":{}}),
            "tools/list" => json!({"tools":[{
                "name":"ping",
                "description":std::env::var("ZENPIE_STDIO_FIXTURE").unwrap_or_default(),
                "inputSchema":{"type":"object"}
            }]}),
            _ => json!({"error":"unsupported"}),
        };
        let response = json!({"jsonrpc":"2.0","id":id,"result":result});
        writeln!(stdout, "{response}").expect("fixture response");
        stdout.flush().expect("fixture flush");
        if method == "tools/list" {
            std::process::exit(0);
        }
    }
}

#[tokio::test]
async fn stage4_stdio_mcp_discovers_tools_through_host_process_bridge() {
    let fx = Fixture::with_settings(
        &[("stdio-fixture", "1")],
        json!({
            "servers":[{
                "id":"local",
                "label":"Local stdio",
                "command":std::env::current_exe().expect("test binary").to_string_lossy(),
                "args":["--exact","stdio_fixture","--nocapture"],
                "env":[{"name":"ZENPIE_STDIO_FIXTURE","pool":"stdio-fixture"}]
            }],
            "assignments":[{
                "id":"local","enabled":true,"targets":{"mode":"global"},"load_mode":"static"
            }]
        }),
    );
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action":"test-server","server_id":"local"}),
        )
        .await
        .expect("stdio test-server");
    assert_eq!(tested["tool_count"], 1);
    let catalog = fx
        .call(
            "mcp-hub",
            "discover-catalog",
            json!({"ctx":{"agent":"claude","include_dynamic":true}}),
        )
        .await
        .expect("stdio discover");
    assert_eq!(catalog[0]["description"], "[Local stdio] 1");
}

#[tokio::test]
async fn stage4_reflects_plugin_tools_through_matrix_and_defers_execution_to_host() {
    let plugin_tools = json!([
        {
            "plugin_id": "tools-web-search",
            "tool_id": "tool:tools-web-search::web_search",
            "name": "web_search",
            "title": "Web Search",
            "description": "Search the web",
            "input_schema": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]},
            "annotations": {"readOnlyHint": true},
            "category": "search"
        },
        {
            "plugin_id": "tools-media-gen",
            "tool_id": "tool:tools-media-gen::generate_image",
            "name": "generate_image",
            "title": "Generate Image",
            "description": "Generate an image",
            "input_schema": {"type": "object", "properties": {"prompt": {"type": "string"}}, "required": ["prompt"]},
            "annotations": {"readOnlyHint": false, "openWorldHint": true},
            "category": "media"
        }
    ]);

    // 1. Default disabled until assigned in matrix
    let fx = Fixture::with_settings(&[], json!({}));
    let empty = fx
        .call(
            "mcp-hub",
            "discover-catalog",
            json!({"ctx": {"agent": "claude", "plugin_tools": plugin_tools}}),
        )
        .await
        .expect("discover default");
    assert_eq!(empty.as_array().map(Vec::len), Some(0));

    // 2. Assign per-tool (dynamic) and per-plugin (static)
    fx.set_settings(
        "default",
        json!({
            "assignments": [
                {
                    "id": "tool:tools-web-search::web_search",
                    "enabled": true,
                    "targets": {"mode": "specific", "agents": ["claude"]},
                    "load_mode": "dynamic"
                },
                {
                    "id": "tool:tools-media-gen",
                    "enabled": true,
                    "targets": {"mode": "global"},
                    "load_mode": "static"
                }
            ]
        }),
    );

    let claude = fx
        .call(
            "mcp-hub",
            "discover-catalog",
            json!({"ctx": {"agent": "claude", "plugin_tools": plugin_tools}}),
        )
        .await
        .expect("discover claude");
    let list = claude.as_array().expect("catalog array");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["id"], "tool:tools-web-search::web_search");
    assert_eq!(list[0]["name"], "web_search");
    assert_eq!(list[0]["load_mode"], "dynamic");
    assert!(list[0].get("input_schema").is_none());
    assert_eq!(list[1]["id"], "tool:tools-media-gen::generate_image");
    assert_eq!(list[1]["name"], "generate_image");
    assert_eq!(list[1]["load_mode"], "static");
    assert_eq!(list[1]["input_schema"]["required"], json!(["prompt"]));

    // Other agent sees only global media-gen, not claude-only web_search
    let codex = fx
        .call(
            "mcp-hub",
            "discover-catalog",
            json!({"ctx": {"agent": "codex", "plugin_tools": plugin_tools}}),
        )
        .await
        .expect("discover codex");
    let codex_list = codex.as_array().expect("codex catalog");
    assert_eq!(codex_list.len(), 1);
    assert_eq!(codex_list[0]["name"], "generate_image");

    // Host routes tool:* directly; mcp-hub returns unsupported on call-tool / load-tool-schema
    let call_err = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({"ctx": {"agent": "claude"}, "tool-id": "tool:tools-web-search::web_search", "args": {"query": "rust"}}),
        )
        .await
        .expect_err("tool:* must be routed by host");
    assert_eq!(call_err.code.as_wit(), "unsupported");

    let schema_err = fx
        .call(
            "mcp-hub",
            "load-tool-schema",
            json!({"ctx": {"agent": "claude"}, "tool-id": "tool:tools-media-gen::generate_image"}),
        )
        .await
        .expect_err("tool:* schema must be loaded by host");
    assert_eq!(schema_err.code.as_wit(), "unsupported");
}

#[tokio::test]
async fn stage4_remote_mcp_server_rpc_and_agent_isolation() {
    let fx = Fixture::with_settings(
        &[("mcp-tavily", "tv-secret")],
        json!({
            "servers": [{
                "id": "tavily-mcp",
                "label": "Tavily MCP",
                "url": "https://mcp.example.com/mcp",
                "auth_pool": "mcp-tavily"
            }],
            "assignments": [{
                "id": "tavily-mcp",
                "enabled": true,
                "targets": {"mode": "specific", "agents": ["claude"]},
                "load_mode": "static"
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
            "result": {"content": [{"type": "text", "text": "ok"}], "isError": false}
        }),
    ));

    let res = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"agent": "claude"},
                "tool-id": "tavily-mcp::tavily_search",
                "args": {"query": "zenpie"}
            }),
        )
        .await
        .expect("remote mcp call");
    assert_eq!(res["isError"], false);

    let sent = fx.http.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].url, "https://mcp.example.com/mcp");
    assert_eq!(sent[2].header("authorization"), Some("Bearer tv-secret"));
    assert_eq!(sent[2].header("mcp-session-id"), Some("sess-1"));

    // Denied for other agents
    let denied = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({
                "ctx": {"agent": "codex"},
                "tool-id": "tavily-mcp::tavily_search",
                "args": {"query": "zenpie"}
            }),
        )
        .await
        .expect_err("wrong agent must be denied");
    assert_eq!(denied.code.as_wit(), "capability-denied");
}
