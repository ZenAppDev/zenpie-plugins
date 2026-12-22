//! `mcp-hub` 真实 `wasmi` 端到端测试（HTTP/stdio 双传输、安全边界、插件工具反射与 Agent 隔离）。

use std::path::Path;

use serde_json::{Value, json};
use zenpie_host::Manifest;
use zenpie_host::wasm::WasmRuntime;
use zenpie_plugins_test_support::{FixtureOptions, Reply, WasmFixture, compile_plugin_wasm};

zenpie_plugins_test_support::define_fixture!();

fn load_with_options(
    keys: &[(&str, &str)],
    module_settings: Value,
    options: FixtureOptions,
) -> WasmFixture {
    WasmFixture::load_with_options(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        env!("CARGO_PKG_NAME"),
        keys,
        module_settings,
        options,
    )
}

fn stdio_server_settings(extra_env: Value, targets: Value) -> Value {
    json!({
        "servers": [{
            "id": "local",
            "label": "Local stdio",
            "command": std::env::current_exe().expect("test binary").to_string_lossy(),
            "args": ["--exact", "stdio_fixture", "--nocapture"],
            "env": extra_env,
        }],
        "assignments": [{
            "id": "local",
            "enabled": true,
            "targets": targets,
            "load_mode": "static",
        }],
    })
}

#[test]
fn stdio_fixture() {
    let Ok(mode) = std::env::var("ZENPIE_STDIO_FIXTURE_MODE") else {
        return;
    };
    if mode == "premature_exit" {
        std::process::exit(0);
    }
    if mode == "hang" {
        std::thread::sleep(std::time::Duration::from_secs(60));
        std::process::exit(0);
    }
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let req: Value = serde_json::from_str(&line.expect("fixture stdin")).expect("fixture JSON");
        let Some(id) = req.get("id").cloned() else {
            continue;
        };
        let method = req["method"].as_str().unwrap_or_default();
        if mode == "exit_after_init" && method != "initialize" {
            std::process::exit(1);
        }
        let response = match (mode.as_str(), method) {
            ("init_error", "initialize") => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32002, "message": "fixture init rejected"}
            }),
            (_, "initialize") => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"protocolVersion": "2025-06-18", "capabilities": {}}
            }),
            ("rpc_error", _) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32000, "message": "fixture rpc boom"}
            }),
            ("secret_in_error", _) => {
                let secret = std::env::var("ZENPIE_STDIO_SECRET").unwrap_or_default();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32001, "message": format!("upstream leaked {secret}")}
                })
            }
            (_, "tools/list") => {
                let has_secret = std::env::var("ZENPIE_STDIO_SECRET").is_ok();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [
                            {
                                "name": "echo",
                                "description": if has_secret { "env-ok" } else { "env-missing" },
                                "inputSchema": {
                                    "type": "object",
                                    "properties": {"text": {"type": "string"}},
                                    "required": ["text"]
                                }
                            },
                            {
                                "name": "ping_no_schema",
                                "description": "zero-arg tool without inputSchema"
                            },
                            {
                                "name": "   ",
                                "description": "blank name should be ignored"
                            }
                        ]
                    }
                })
            }
            (_, "tools/call") => {
                let tool = req["params"]["name"].as_str().unwrap_or_default();
                let args = &req["params"]["arguments"];
                let secret_len = std::env::var("ZENPIE_STDIO_SECRET")
                    .map(|s| s.len())
                    .unwrap_or(0);
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{"type": "text", "text": format!("{tool}:{args}:{secret_len}")}],
                        "isError": false
                    }
                })
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": "unsupported"}
            }),
        };
        writeln!(stdout, "{response}").expect("fixture response");
        stdout.flush().expect("fixture flush");
        if method != "initialize" {
            std::process::exit(0);
        }
    }
}

#[tokio::test]
async fn stage4_stdio_mcp_full_lifecycle_agent_isolation_and_no_secret_persistence() {
    let secret = "super-secret-stdio-token-98765";
    let fx = Fixture::with_settings(
        &[("stdio-mode", "ok"), ("stdio-secret", secret)],
        stdio_server_settings(
            json!([
                {"name": "ZENPIE_STDIO_FIXTURE_MODE", "pool": "stdio-mode"},
                {"name": "ZENPIE_STDIO_SECRET", "pool": "stdio-secret"}
            ]),
            json!({"mode": "specific", "agents": ["claude"]}),
        ),
    );

    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "local"}),
        )
        .await
        .expect("stdio test-server");
    assert_eq!(tested["tool_count"], 3);
    let tested_tools = tested["tools"].as_array().expect("tested tools array");
    assert_eq!(
        tested_tools.len(),
        2,
        "test-server 返回的 tools 应过滤空白名称"
    );
    assert_eq!(tested_tools[0]["name"], "echo");
    assert_eq!(tested_tools[0]["description"], "env-ok");
    assert_eq!(tested_tools[1]["name"], "ping_no_schema");

    let catalog = fx
        .call(
            "mcp-hub",
            "discover-catalog",
            json!({"ctx": {"agent": "claude", "include_dynamic": true}}),
        )
        .await
        .expect("stdio discover");
    let items = catalog.as_array().expect("catalog array");
    assert_eq!(items.len(), 2, "空白工具名条目应被过滤");
    assert_eq!(items[0]["id"], "local::echo");
    assert_eq!(items[0]["description"], "[Local stdio] env-ok");
    assert_eq!(items[1]["id"], "local::ping_no_schema");
    assert_eq!(items[1]["input_schema"], json!({"type": "object"}));

    let schema = fx
        .call(
            "mcp-hub",
            "load-tool-schema",
            json!({"ctx": {"agent": "claude"}, "tool-id": "local::echo"}),
        )
        .await
        .expect("stdio load schema");
    assert_eq!(schema["required"], json!(["text"]));

    let no_schema = fx
        .call(
            "mcp-hub",
            "load-tool-schema",
            json!({"ctx": {"agent": "claude"}, "tool-id": "local::ping_no_schema"}),
        )
        .await
        .expect("tool without inputSchema must fall back to object schema");
    assert_eq!(no_schema, json!({"type": "object"}));

    let call_res = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({"ctx": {"agent": "claude"}, "tool-id": "local::echo", "args": {"text": "hi"}}),
        )
        .await
        .expect("stdio call-tool");
    assert_eq!(call_res["isError"], false);
    assert_eq!(
        call_res["content"][0]["text"],
        format!("echo:{{\"text\":\"hi\"}}:{}", secret.len())
    );

    let null_args_res = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({"ctx": {"agent": "claude"}, "tool-id": "local::ping_no_schema"}),
        )
        .await
        .expect("missing args defaults to empty object");
    assert_eq!(
        null_args_res["content"][0]["text"],
        format!("ping_no_schema:{{}}:{}", secret.len())
    );

    // Agent isolation
    let denied = fx
        .call(
            "mcp-hub",
            "call-tool",
            json!({"ctx": {"agent": "codex"}, "tool-id": "local::echo", "args": {}}),
        )
        .await
        .expect_err("non-target agent must be denied");
    assert_eq!(denied.code.as_wit(), "capability-denied");

    // Secrets never persisted in plugin storage or rendered in UI describe
    assert!(
        fx.storage.is_empty(),
        "stdio env 凭据不得明文持久化到插件 storage"
    );
    let ui = fx
        .call("ui-decl", "describe", json!({}))
        .await
        .expect("ui describe");
    let ui_text = ui.to_string();
    assert!(!ui_text.contains(secret));
    assert!(!ui_text.contains("ZENPIE_STDIO_SECRET"));
    assert!(!ui_text.contains("stdio-secret"));
}

#[tokio::test]
async fn stage4_stdio_security_boundaries_and_error_paths() {
    // 1. Stage 4 static validation rejects undeclared `capabilities.mcp_stdio`
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(crate_dir.join("plugin.toml")).expect("read plugin.toml");
    let mut manifest = Manifest::parse(&text).expect("parse plugin.toml");
    manifest.capabilities.mcp_stdio = false;
    let wasm_bytes = compile_plugin_wasm(crate_dir, env!("CARGO_PKG_NAME"));
    let compile_err = WasmRuntime::default()
        .compile(&wasm_bytes, &manifest)
        .expect_err("undeclared mcp_stdio must fail Stage 4 validation");
    assert_eq!(compile_err.code(), "abi_import_unknown");

    // 2. Host headless policy (`allow_stdio_mcp = false`) rejects stdio execution
    let headless = load_with_options(
        &[("stdio-mode", "ok")],
        stdio_server_settings(
            json!([{"name": "ZENPIE_STDIO_FIXTURE_MODE", "pool": "stdio-mode"}]),
            json!({"mode": "global"}),
        ),
        FixtureOptions {
            allow_stdio_mcp: false,
            ..FixtureOptions::default()
        },
    );
    let headless_err = headless
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "local"}),
        )
        .await
        .expect_err("headless allow_stdio_mcp=false must reject stdio");
    assert_eq!(headless_err.code.as_wit(), "unsupported");

    // 3. Missing KeyPool returns invalid-input before launching process
    let missing_pool = Fixture::with_settings(
        &[],
        stdio_server_settings(
            json!([{"name": "ZENPIE_STDIO_SECRET", "pool": "missing-pool"}]),
            json!({"mode": "global"}),
        ),
    );
    let pool_err = missing_pool
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "local"}),
        )
        .await
        .expect_err("missing KeyPool must fail");
    assert_eq!(pool_err.code.as_wit(), "invalid-input");

    // 4. Child JSON-RPC error path (initialize & method call)
    let init_err_fx = Fixture::with_settings(
        &[("stdio-mode", "init_error")],
        stdio_server_settings(
            json!([{"name": "ZENPIE_STDIO_FIXTURE_MODE", "pool": "stdio-mode"}]),
            json!({"mode": "global"}),
        ),
    );
    let init_err = init_err_fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "local"}),
        )
        .await
        .expect_err("stdio initialize error must propagate");
    assert_eq!(init_err.code.as_wit(), "internal");
    assert!(init_err.message.contains("fixture init rejected"));

    let rpc_err_fx = Fixture::with_settings(
        &[("stdio-mode", "rpc_error")],
        stdio_server_settings(
            json!([{"name": "ZENPIE_STDIO_FIXTURE_MODE", "pool": "stdio-mode"}]),
            json!({"mode": "global"}),
        ),
    );
    let rpc_err = rpc_err_fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "local"}),
        )
        .await
        .expect_err("stdio JSON-RPC error must propagate");
    assert_eq!(rpc_err.code.as_wit(), "internal");
    assert!(rpc_err.message.contains("fixture rpc boom"));

    // 5. Child premature exit error path
    let exit_fx = Fixture::with_settings(
        &[("stdio-mode", "exit_after_init")],
        stdio_server_settings(
            json!([{"name": "ZENPIE_STDIO_FIXTURE_MODE", "pool": "stdio-mode"}]),
            json!({"mode": "global"}),
        ),
    );
    let exit_err = exit_fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "local"}),
        )
        .await
        .expect_err("premature child exit must fail");
    assert_eq!(exit_err.code.as_wit(), "internal");

    // 6. Secret echoed in upstream error is redacted by host log sink during discover-catalog
    let secret = "stdio-secret-must-be-redacted-xyz";
    let leak_fx = Fixture::with_settings(
        &[("stdio-mode", "secret_in_error"), ("stdio-secret", secret)],
        stdio_server_settings(
            json!([
                {"name": "ZENPIE_STDIO_FIXTURE_MODE", "pool": "stdio-mode"},
                {"name": "ZENPIE_STDIO_SECRET", "pool": "stdio-secret"}
            ]),
            json!({"mode": "global"}),
        ),
    );
    let catalog = leak_fx
        .call(
            "mcp-hub",
            "discover-catalog",
            json!({"ctx": {"agent": "claude", "include_dynamic": true}}),
        )
        .await
        .expect("single broken stdio server must not fail discover-catalog");
    assert_eq!(catalog.as_array().map(Vec::len), Some(0));
    let logs = leak_fx.logs.logs();
    assert!(!logs.is_empty(), "故障服务应记录告警日志");
    assert!(
        logs.iter().all(|rec| !rec.message.contains(secret)),
        "宿主日志不得泄露 stdio env KeyPool 明文"
    );
    assert!(leak_fx.storage.is_empty());

    // 7. Stdio timeout path: hanging child is terminated at configured timeout_ms
    let timeout_fx = Fixture::with_settings(
        &[("stdio-mode", "hang")],
        json!({
            "servers": [{
                "id": "hang-local",
                "label": "Hanging stdio",
                "command": std::env::current_exe().expect("test binary").to_string_lossy(),
                "args": ["--exact", "stdio_fixture", "--nocapture"],
                "env": [{"name": "ZENPIE_STDIO_FIXTURE_MODE", "pool": "stdio-mode"}],
                "timeout_ms": 200
            }]
        }),
    );
    let started = std::time::Instant::now();
    let timeout_err = timeout_fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "hang-local"}),
        )
        .await
        .expect_err("hanging stdio process must time out");
    assert_eq!(timeout_err.code.as_wit(), "timeout");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "stdio 超时应由 timeout_ms 快速生效并终止子进程"
    );

    // 8. Host rejects path-traversal command (`..`)
    let traversal_fx = Fixture::with_settings(
        &[],
        json!({
            "servers": [{
                "id": "bad-cmd",
                "command": "../evil-mcp"
            }]
        }),
    );
    let traversal_err = traversal_fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "bad-cmd"}),
        )
        .await
        .expect_err("path traversal command must be rejected");
    assert_eq!(traversal_err.code.as_wit(), "invalid-input");
}

#[tokio::test]
async fn stage4_http_loopback_and_unauthorized_host_boundaries() {
    // 1. Unauthorized remote HTTPS host is rejected without hitting FakeHttp
    let fx = Fixture::with_settings(
        &[("mcp-key", "k-1")],
        json!({
            "servers": [
                {"id": "ungranted", "url": "https://ungranted.example/mcp", "auth_pool": "mcp-key"},
                {"id": "loopback", "url": "http://127.0.0.1:8787/mcp"},
                {"id": "lan", "url": "http://192.168.1.10:8080/mcp"},
                {"id": "meta", "url": "http://169.254.169.254/latest/meta-data"},
                {"id": "plain-remote", "url": "http://mcp.corp.internal/mcp"}
            ]
        }),
    );
    for server_id in ["ungranted", "loopback"] {
        let err = fx
            .call(
                "ui-decl",
                "invoke-action",
                json!({"action": "test-server", "server_id": server_id}),
            )
            .await
            .expect_err("ungranted host must be rejected");
        assert_eq!(err.code.as_wit(), "capability-denied");
    }
    // Even if granted, link-local cloud metadata (`169.254.0.0/16`) must be rejected before transport
    fx.grant_hosts(&["169.254.169.254"]);
    let meta_err = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "meta"}),
        )
        .await
        .expect_err("cloud metadata endpoint must be rejected");
    assert!(
        matches!(
            meta_err.code.as_wit(),
            "capability-denied" | "invalid-input"
        ),
        "unexpected error code: {}",
        meta_err.code.as_wit()
    );
    assert!(
        fx.http.sent().is_empty(),
        "被策略拦截的请求不得进入出站传输层"
    );

    // 2. Granted loopback HTTP succeeds when `allow_local_http = true`, and handles `"error": null`
    fx.grant_hosts(&["127.0.0.1"]);
    fx.http.push(Reply::json(
        200,
        &json!({"jsonrpc": "2.0", "id": 0, "result": {}, "error": null}),
    ));
    fx.http.push(Reply::ok(Vec::new()));
    fx.http.push(Reply::json(
        200,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": null,
            "result": {"tools": [{"name": "health", "description": "ok"}]}
        }),
    ));
    let tested = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "loopback"}),
        )
        .await
        .expect("granted loopback HTTP should succeed");
    assert_eq!(tested["tool_count"], 1);

    // 3. HTTP 401 maps to `unauthorized` and initialize JSON-RPC error is propagated
    fx.http.push(Reply::json(401, &json!({"error": "denied"})));
    let unauth = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "loopback"}),
        )
        .await
        .expect_err("401 should fail");
    assert_eq!(unauth.code.as_wit(), "unauthorized");

    fx.http.push(Reply::json(
        200,
        &json!({"jsonrpc": "2.0", "id": 0, "error": {"code": -32000, "message": "init denied"}}),
    ));
    let init_err = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"action": "test-server", "server_id": "loopback"}),
        )
        .await
        .expect_err("initialize JSON-RPC error must fail");
    assert_eq!(init_err.code.as_wit(), "internal");
    assert!(init_err.message.contains("init denied"));

    // 4. Granted RFC1918 LAN & corporate plain-HTTP MCP servers succeed under unified HTTP policy
    fx.grant_hosts(&["192.168.1.10", "mcp.corp.internal"]);
    for server_id in ["lan", "plain-remote"] {
        fx.http.push(Reply::json(
            200,
            &json!({"jsonrpc": "2.0", "id": 0, "result": {}, "error": null}),
        ));
        fx.http.push(Reply::ok(Vec::new()));
        fx.http.push(Reply::json(
            200,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "error": null,
                "result": {"tools": [{"name": "intranet_ping", "description": "ok"}]}
            }),
        ));
        let ok = fx
            .call(
                "ui-decl",
                "invoke-action",
                json!({"action": "test-server", "server_id": server_id}),
            )
            .await
            .expect("granted intranet/plain-HTTP MCP server should succeed");
        assert_eq!(ok["tool_count"], 1);
    }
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

#[tokio::test]
async fn stage4_ui_decl_describe_and_import_actions_work_end_to_end() {
    let fx = Fixture::with_settings(
        &[],
        json!({
            "servers": [
                {"id": "ctx7", "url": "https://mcp.context7.com/mcp"},
                {"id": "gh", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"]}
            ]
        }),
    );

    let desc_raw = fx
        .call("ui-decl", "describe", json!({"module": "default"}))
        .await
        .expect("ui-decl describe");
    let desc: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(desc_raw).expect("valid PluginUiDescribe");
    zenpie_decl::validate_actions(&desc.actions).expect("valid actions");
    zenpie_decl::validate_status_view(desc.status.as_ref().expect("status")).expect("valid status");

    // Test both nested `{"module":"default","call":{...}}` (AdminClient) and direct shapes
    let parsed = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "parse_mcp_import",
                    "input": {
                        "raw": "claude mcp add -e GH_TOKEN=ghp_abc123 github -- npx -y @modelcontextprotocol/server-github"
                    }
                }
            }),
        )
        .await
        .expect("parse_mcp_import action");
    assert_eq!(parsed["had_inline_secrets"], true);
    assert!(
        !parsed["scrubbed_text"]
            .as_str()
            .unwrap()
            .contains("ghp_abc123")
    );
    assert_eq!(parsed["servers"][0]["id"], "github");
    assert_eq!(parsed["servers"][0]["transport"], "stdio");
    assert_eq!(parsed["servers"][0]["secrets"][0]["value"], "ghp_abc123");

    let prepared = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "prepare_mcp_server",
                    "input": {
                        "mode": "add",
                        "values": {
                            "transport": "http",
                            "url": "http://127.0.0.1:8787/mcp",
                            "label": ""
                        },
                        "secrets": [
                            {"kind": "header", "name": "Authorization", "bearer": true, "has_value": true, "keep_existing": false}
                        ]
                    }
                }
            }),
        )
        .await
        .expect("prepare_mcp_server action");
    assert_eq!(prepared["label"], "Local MCP (8787)");
    assert_eq!(prepared["url"], "http://127.0.0.1:8787/mcp");

    for ok_url in [
        "http://localhost:8787/mcp",
        "http://mcp.corp.internal:8080/mcp",
    ] {
        let ok_prepare = fx
            .call(
                "ui-decl",
                "invoke-action",
                json!({
                    "module": "default",
                    "call": {
                        "action": "prepare_mcp_server",
                        "input": {
                            "mode": "add",
                            "values": {"transport": "http", "url": ok_url},
                            "secrets": []
                        }
                    }
                }),
            )
            .await
            .unwrap_or_else(|e| panic!("should accept {ok_url}: {e}"));
        assert_eq!(ok_prepare["url"], ok_url);
    }

    let bad_prepare = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "module": "default",
                "call": {
                    "action": "prepare_mcp_server",
                    "input": {
                        "mode": "add",
                        "values": {"transport": "http", "url": "http://169.254.169.254/latest/meta-data"},
                        "secrets": []
                    }
                }
            }),
        )
        .await
        .expect_err("cloud metadata IP must be rejected");
    assert_eq!(bad_prepare.code.as_wit(), "invalid-input");
}

#[tokio::test]
async fn stage5_progressive_crud_tool_groups_and_curated_meta_actions_work_in_wasm() {
    let fx = Fixture::with_settings(&[], json!({}));

    let meta = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-progressive-meta",
                    "entries": [
                        {
                            "id": "tool:tools-media::generate_image",
                            "name": "generate_image",
                            "description": "Generate an image from prompt",
                            "load_mode": "dynamic",
                            "plugin_id": "tools-media",
                            "group_label": "AI 图像生成"
                        }
                    ]
                }
            }),
        )
        .await
        .expect("mcp-progressive-meta");
    assert!(
        meta["meta_tools"]
            .as_array()
            .expect("meta_tools")
            .iter()
            .any(|t| t["name"] == "zenpie_find_tools")
    );

    let find = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-progressive-find",
                    "query": "生图",
                    "entries": [
                        {
                            "id": "tool:tools-media::generate_image",
                            "name": "generate_image",
                            "description": "Generate an image from prompt",
                            "load_mode": "dynamic"
                        }
                    ]
                }
            }),
        )
        .await
        .expect("mcp-progressive-find");
    assert_eq!(find["hits"][0]["id"], "tool:tools-media::generate_image");

    let resolved = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-progressive-resolve",
                    "requested": "generate_image",
                    "entries": [
                        {
                            "id": "tool:tools-media::generate_image",
                            "name": "generate_image",
                            "load_mode": "dynamic"
                        }
                    ]
                }
            }),
        )
        .await
        .expect("mcp-progressive-resolve");
    assert_eq!(resolved["matched"], true);
    assert_eq!(resolved["id"], "tool:tools-media::generate_image");

    let groups = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-tool-groups-normalize",
                    "settings": {"assignments": [{"id": "web_search", "label": "web_search", "enabled": true}]},
                    "reflected_tools": [
                        {"plugin_id": "custom-search", "name": "web_search", "description": "Search"},
                        {"plugin_id": "custom-search", "name": "fetch", "description": "Fetch"}
                    ]
                }
            }),
        )
        .await
        .expect("mcp-tool-groups-normalize");
    assert_eq!(groups["groups"][0]["id"], "tool:custom-search");
    assert_eq!(groups["groups"][0]["assignment"]["enabled"], true);

    let add = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-server-prepare-upsert",
                    "mode": "add",
                    "settings": {},
                    "id": "context7",
                    "label": "Context7",
                    "url": "https://mcp.context7.com/mcp",
                    "auth_headers": [{"name": "Authorization", "bearer": true, "has_value": true}]
                }
            }),
        )
        .await
        .expect("mcp-server-prepare-upsert");
    assert_eq!(add["ok"], true);
    assert_eq!(add["secret_ops"][0]["pool"], "context7");

    let dup = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-server-check-duplicate",
                    "settings": add["settings"],
                    "url": "HTTPS://MCP.CONTEXT7.COM/mcp/"
                }
            }),
        )
        .await
        .expect("mcp-server-check-duplicate");
    assert_eq!(dup["duplicate"], true);

    let listed = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-server-list-normalized",
                    "plugin_id": "mcp-alt",
                    "settings": add["settings"]
                }
            }),
        )
        .await
        .expect("mcp-server-list-normalized");
    assert_eq!(listed["servers"][0]["id"], "context7");
    assert_eq!(listed["servers"][0]["plugin_id"], "mcp-alt");

    let del = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({
                "call": {
                    "action": "mcp-server-prepare-delete",
                    "settings": add["settings"],
                    "id": "context7"
                }
            }),
        )
        .await
        .expect("mcp-server-prepare-delete");
    assert_eq!(del["orphan_pools"], json!(["context7"]));

    let curated = fx
        .call(
            "ui-decl",
            "invoke-action",
            json!({"call": {"action": "mcp-curated-meta"}}),
        )
        .await
        .expect("mcp-curated-meta");
    assert_eq!(curated["sources"].as_array().expect("sources").len(), 5);
    assert_eq!(
        curated["categories"].as_array().expect("categories").len(),
        7
    );
    assert!(curated["entries"].as_array().expect("entries").len() >= 18);
}
