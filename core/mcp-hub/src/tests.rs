//! `mcp-hub` 原生单元测试。

use serde_json::json;

use super::*;

fn settings() -> Value {
    json!({
        "servers": [
            {"id": "ctx7", "label": "Context7", "url": "https://mcp.context7.com/mcp"},
            {"id": "gh", "url": "https://api.githubcopilot.com/mcp"},
            {"id": "off", "url": "https://x"},
            {"id": "tool:shadow", "url": "https://shadow"}
        ],
        "assignments": [
            {"id": "ctx7", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"},
            {"id": "off", "enabled": false}
        ]
    })
}

#[test]
fn visibility_and_modes() {
    let s = settings();
    let claude: Vec<(String, LoadMode)> = visible_servers(&s, Some("claude"))
        .into_iter()
        .map(|(sv, m)| (sv.id, m))
        .collect();
    assert_eq!(
        claude,
        [
            ("ctx7".to_string(), LoadMode::Dynamic),
            ("gh".to_string(), LoadMode::Static)
        ]
    );
    let codex: Vec<String> = visible_servers(&s, Some("codex"))
        .into_iter()
        .map(|(sv, _)| sv.id)
        .collect();
    assert_eq!(
        codex,
        ["gh"],
        "未勾选的 Agent 看不到 ctx7，停用的服务谁也看不到"
    );
    assert!(
        servers(&s).iter().all(|sv| !sv.id.starts_with(TOOL_PREFIX)),
        "上游服务不得冒用 tool: 前缀"
    );
    assert!(
        servers(&json!({})).is_empty(),
        "空设置下不得有任何预置/预装 MCP 服务"
    );
}

fn server_url(server: &Server) -> Option<&str> {
    match &server.transport {
        ServerTransport::Http { url, .. } => Some(url.as_str()),
        ServerTransport::Stdio { .. } => None,
    }
}

#[test]
fn naming_entries_and_sse_parsing() {
    assert_eq!(
        tool_name("ctx7", "resolve.library id"),
        "ctx7__resolve_library_id"
    );
    assert_eq!(split_id("ctx7::resolve"), Some(("ctx7", "resolve")));
    let sv = &servers(&settings())[0];
    let st = entry_with_schema(
        sv,
        LoadMode::Static,
        &json!({"name": "a", "description": "d", "inputSchema": {"type": "object"}}),
        true,
    );
    assert_eq!(st["input_schema"], json!({"type": "object"}));
    let dy = entry_with_schema(sv, LoadMode::Dynamic, &json!({"name": "a"}), false);
    assert!(dy.get("input_schema").is_none(), "动态条目不直出 Schema");
    let sse = b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[]}}\n\n";
    assert_eq!(
        parse_rpc_body_for_id(sse, None).expect("sse")["result"],
        json!({"tools": []})
    );
    assert_eq!(
        describe(&settings())["nodes"].as_array().map(Vec::len),
        Some(3)
    );
}

fn sample_plugin_tools() -> Vec<ReflectedPluginTool> {
    parse_plugin_tools(&json!({
        "plugin_tools": [
            {
                "plugin_id": "tools-web-search",
                "tool_id": "tool:tools-web-search::web_search",
                "name": "web_search",
                "title": "Web Search",
                "description": "Search the web",
                "input_schema": {"type": "object", "properties": {"query": {"type": "string"}}},
                "annotations": {"readOnlyHint": true},
                "category": "search"
            },
            {
                "plugin_id": "tools-web-search",
                "tool_id": "tool:tools-web-search::fetch",
                "name": "fetch",
                "title": "Fetch",
                "description": "Fetch web page",
                "input_schema": {"type": "object", "properties": {"url": {"type": "string"}}},
                "annotations": {"readOnlyHint": true},
                "category": "search"
            },
            {
                "plugin_id": "tools-media-gen",
                "tool_id": "tool:tools-media-gen::generate_image",
                "name": "generate_image",
                "title": "Generate Image",
                "description": "Draw an image",
                "input_schema": {"type": "object", "properties": {"prompt": {"type": "string"}}},
                "annotations": {"readOnlyHint": false, "openWorldHint": true},
                "category": "media"
            }
        ]
    }))
}

#[test]
fn plugin_tools_are_invisible_until_assigned() {
    let s = settings();
    let tools = sample_plugin_tools();
    assert!(plugin_tool_entries_with_schemas(&s, Some("claude"), &tools, false).is_empty());
    assert!(
        !find_plugin_tool_assignment_in(&assignments_of(&s), "tools-media-gen", "generate_image")
            .enabled
    );
}

#[test]
fn plugin_tools_support_per_tool_per_plugin_legacy_and_collision_disambiguation() {
    let mut s = settings();
    s["assignments"] = json!([
        {"id": "tool:tools-web-search::web_search", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"},
        {"id": "fetch", "enabled": true, "targets": {"mode": "global"}, "load_mode": "static"},
        {"id": "tool:tools-media-gen", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
        {"id": "tool:tools-alt", "enabled": true, "targets": {"mode": "global"}, "load_mode": "static"}
    ]);
    let mut tools = sample_plugin_tools();
    tools.push(ReflectedPluginTool {
        plugin_id: "tools-alt".into(),
        tool_id: "tool:tools-alt::generate_image".into(),
        name: "generate_image".into(),
        title: None,
        description: "Alt drawer".into(),
        input_schema: Some(json!({"type": "object"})),
        annotations: None,
        category: Some("media".into()),
        keywords: Vec::new(),
    });

    let claude = plugin_tool_entries_with_schemas(&s, Some("claude"), &tools, false);
    let names: Vec<&str> = claude.iter().filter_map(|e| e["name"].as_str()).collect();
    assert_eq!(
        names,
        [
            "web_search",
            "fetch",
            "tools-media-gen__generate_image",
            "tools-alt__generate_image"
        ]
    );
    assert!(
        claude[0].get("input_schema").is_none(),
        "dynamic 模式不直出 Schema"
    );
    assert_eq!(claude[0]["id"], "tool:tools-web-search::web_search");
    assert_eq!(claude[1]["id"], "tool:tools-web-search::fetch");
    assert!(claude[1].get("input_schema").is_some());
    assert_eq!(
        claude[2]["plugin_tool"],
        json!({"plugin_id": "tools-media-gen", "tool": "generate_image"})
    );
    assert_eq!(claude[2]["category"], "media");

    let codex = plugin_tool_entries_with_schemas(&s, Some("codex"), &tools, false);
    let codex_names: Vec<&str> = codex.iter().filter_map(|e| e["name"].as_str()).collect();
    assert_eq!(
        codex_names,
        ["fetch", "generate_image"],
        "未冲突时恢复裸工具名"
    );
}

fn peers() -> Vec<PeerTools> {
    parse_peers(&json!({"peers": [
        {"id": "corp-gpu", "name": "公司机房", "tools": [
            {"name": "jira_lookup", "description": "Jira", "suggested_load_mode": "static", "input_schema": {"type": "object", "properties": {"q": {"type": "string"}}}},
            {"name": "web_search", "description": "corp search"},
            {"name": "ctx7__resolve", "description": "shadow"},
            {"name": "shared", "description": "a"}
        ]},
        {"id": "cloud-hk", "tools": [
            {"name": "shared", "description": "b"},
            {"name": "fetch"}
        ]}
    ]}))
}

#[test]
fn peers_are_invisible_until_assigned() {
    let s = settings();
    assert!(
        peer_entries_with_schemas(&s, Some("claude"), &peers(), &BTreeSet::new(), false).is_empty()
    );
    assert!(!find_peer_assignment_in(&assignments_of(&s), "corp-gpu").enabled);
    assert_eq!(peers()[1].label, "cloud-hk", "缺省展示名取 id");
}

#[test]
fn peer_matrix_targets_modes_and_names() {
    let mut s = settings();
    s["assignments"] = json!([
        {"id": "peer:corp-gpu", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
        {"id": "peer:cloud-hk", "load_mode": "dynamic"}
    ]);
    let reserved: BTreeSet<String> = ["web_search".to_string(), "fetch".to_string()]
        .into_iter()
        .collect();
    let claude = peer_entries_with_schemas(&s, Some("claude"), &peers(), &reserved, false);
    let names: Vec<&str> = claude.iter().filter_map(|e| e["name"].as_str()).collect();
    assert_eq!(
        names,
        [
            "jira_lookup",
            "corp-gpu__web_search",
            "corp-gpu__ctx7__resolve",
            "corp-gpu__shared",
            "cloud-hk__shared",
            "cloud-hk__fetch"
        ],
        "与已反射插件工具、本机上游前缀或其他节点同名时加节点前缀，否则保留原名"
    );
    let jira = &claude[0];
    assert_eq!(jira["id"], "peer:corp-gpu::jira_lookup");
    assert_eq!(
        jira["peer"],
        json!({"id": "corp-gpu", "tool": "jira_lookup"})
    );
    assert_eq!(jira["input_schema"]["properties"]["q"]["type"], "string");
    assert_eq!(jira["description"], "[公司机房] Jira");
    let dynamic = claude
        .iter()
        .find(|e| e["peer"]["id"] == "cloud-hk")
        .expect("hk");
    assert_eq!(dynamic["load_mode"], "dynamic");
    assert!(
        dynamic.get("input_schema").is_none(),
        "动态条目不直出 Schema"
    );

    let codex = peer_entries_with_schemas(&s, Some("codex"), &peers(), &reserved, false);
    let names: Vec<&str> = codex.iter().filter_map(|e| e["name"].as_str()).collect();
    assert_eq!(
        names,
        ["shared", "cloud-hk__fetch"],
        "未勾选的 Agent 看不到 corp-gpu；没有冲突时恢复原名"
    );
    assert!(
        describe(&s).to_string().contains("远程服务器工具"),
        "设置页列出远程服务器工具分配"
    );
}

#[test]
fn upstream_servers_cannot_squat_reserved_prefixes() {
    let s = json!({"servers": [
        {"id": "peer:corp-gpu", "url": "https://x"},
        {"id": "tool:tools-web-search", "url": "https://y"}
    ]});
    assert!(servers(&s).is_empty());
}

#[test]
fn server_auth_headers_support_custom_headers_and_deduplicate_legacy_auth_pool() {
    let s = json!({
        "servers": [
            {
                "id": "legacy",
                "url": "https://mcp.example.com/a",
                "auth_pool": "legacy"
            },
            {
                "id": "custom",
                "url": "https://mcp.context7.com/mcp",
                "auth_headers": [
                    {"name": "CONTEXT7_API_KEY", "pool": "mcp-custom-0", "bearer": false},
                    {"name": "X-Tenant", "pool": "mcp-custom-1", "bearer": false}
                ]
            },
            {
                "id": "both",
                "url": "https://mcp.example.com/b",
                "auth_pool": "both",
                "auth_headers": [
                    {"name": "Authorization", "pool": "both", "bearer": true}
                ]
            }
        ]
    });
    let list = servers(&s);
    assert_eq!(list.len(), 3);
    assert_eq!(
        list[0].resolved_auth_headers(),
        vec![AuthHeader {
            name: "authorization".into(),
            pool: "legacy".into(),
            bearer: true,
        }]
    );
    assert_eq!(
        list[1].resolved_auth_headers(),
        vec![
            AuthHeader {
                name: "context7_api_key".into(),
                pool: "mcp-custom-0".into(),
                bearer: false,
            },
            AuthHeader {
                name: "x-tenant".into(),
                pool: "mcp-custom-1".into(),
                bearer: false,
            }
        ]
    );
    assert_eq!(
        list[2].resolved_auth_headers(),
        vec![AuthHeader {
            name: "authorization".into(),
            pool: "both".into(),
            bearer: true,
        }],
        "auth_pool 与 auth_headers 同指 authorization 时不得重复发送"
    );
}

#[test]
fn servers_trim_whitespace_and_reject_empty_id_or_url() {
    let s = json!({
        "servers": [
            {"id": "  ctx7  ", "label": "   ", "url": "  https://mcp.context7.com/mcp  "},
            {"id": "   ", "url": "https://empty-id.example"},
            {"id": "no-url", "url": "   "}
        ]
    });
    let list = servers(&s);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "ctx7");
    assert_eq!(list[0].label, "ctx7");
    assert_eq!(server_url(&list[0]), Some("https://mcp.context7.com/mcp"));
}

#[test]
fn stdio_servers_parse_command_args_env_and_reject_invalid_records() {
    let s = json!({
        "servers": [
            {
                "id": "  fs  ",
                "label": "Filesystem",
                "command": "  npx  ",
                "args": ["-y", "@modelcontextprotocol/server-filesystem", " /tmp/a b "],
                "env": [
                    {"name": "GitHub_Token", "pool": "mcp-fs-0"},
                    {"name": "github_token", "pool": "case-dup-ignored"},
                    {"name": "GitHub_Token", "pool": "dup-ignored"},
                    {"name": "_PRIVATE_2", "pool": "mcp-fs-1"},
                    {"name": "1BAD", "pool": "bad-digit"},
                    {"name": "BAD-NAME", "pool": "bad-dash"},
                    {"name": "BAD=NAME", "pool": "bad-pool"},
                    {"name": "EMPTY_POOL", "pool": "   "},
                    {"name": "PLAINTEXT", "value": "should-be-ignored"}
                ],
                "source": {"kind": "manual"}
            },
            {
                "id": "minimal-stdio",
                "url": "",
                "command": "/usr/local/bin/mcp-local"
            },
            {
                "id": "plaintext-env-obj",
                "command": "node",
                "args": ["server.js"],
                "env": {"SECRET": "raw-value-must-not-parse"}
            },
            {
                "id": "loopback-http",
                "label": "Local Loopback",
                "url": "http://127.0.0.1:8787/mcp"
            },
            {"id": "fs", "command": "duplicate-id-ignored"},
            {"id": "bad-args-type", "command": "npx", "args": "--not-array"},
            {"id": "bad-args-item", "command": "npx", "args": ["--port", 8080]},
            {"id": "bad-args-nul", "command": "npx", "args": ["a\0b"]},
            {"id": "bad-cmd-nul", "command": "npx\0evil"},
            {"id": "empty-cmd", "command": "   "},
            {"id": "both-transports", "url": "https://example.com/mcp", "command": "npx"},
            {"id": "peer:evil", "command": "npx"},
            {"id": "tool:evil", "command": "npx"}
        ],
        "assignments": [
            {"id": "fs", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"},
            {"id": "minimal-stdio", "enabled": false}
        ]
    });

    let list = servers(&s);
    assert_eq!(list.len(), 4);

    assert_eq!(list[0].id, "fs");
    assert_eq!(list[0].label, "Filesystem");
    assert_eq!(server_url(&list[0]), None);
    assert!(list[0].resolved_auth_headers().is_empty());
    assert_eq!(
        list[0].transport,
        ServerTransport::Stdio {
            command: "npx".into(),
            args: vec![
                "-y".into(),
                "@modelcontextprotocol/server-filesystem".into(),
                " /tmp/a b ".into(),
            ],
            env: vec![
                EnvVar {
                    name: "GitHub_Token".into(),
                    pool: "mcp-fs-0".into(),
                },
                EnvVar {
                    name: "_PRIVATE_2".into(),
                    pool: "mcp-fs-1".into(),
                },
            ],
            timeout_ms: None,
        }
    );
    assert_eq!(
        list[0].resolved_env(),
        vec![
            EnvVar {
                name: "GitHub_Token".into(),
                pool: "mcp-fs-0".into(),
            },
            EnvVar {
                name: "_PRIVATE_2".into(),
                pool: "mcp-fs-1".into(),
            },
        ],
        "环境变量名应保留首次声明大小写、按大小写不敏感去重且丢弃非法或明文条目"
    );

    assert_eq!(list[1].id, "minimal-stdio");
    assert_eq!(list[1].label, "minimal-stdio");
    assert_eq!(
        list[1].transport,
        ServerTransport::Stdio {
            command: "/usr/local/bin/mcp-local".into(),
            args: Vec::new(),
            env: Vec::new(),
            timeout_ms: None,
        }
    );

    assert_eq!(list[2].id, "plaintext-env-obj");
    assert!(
        list[2].resolved_env().is_empty(),
        "对象形式的明文 env 不得被解析接受"
    );

    assert_eq!(list[3].id, "loopback-http");
    assert_eq!(server_url(&list[3]), Some("http://127.0.0.1:8787/mcp"));
    assert!(list[3].resolved_env().is_empty());

    let claude: Vec<(String, LoadMode)> = visible_servers(&s, Some("claude"))
        .into_iter()
        .map(|(sv, mode)| (sv.id, mode))
        .collect();
    assert_eq!(
        claude,
        [
            ("fs".into(), LoadMode::Dynamic),
            ("plaintext-env-obj".into(), LoadMode::Static),
            ("loopback-http".into(), LoadMode::Static),
        ]
    );
    let codex: Vec<String> = visible_servers(&s, Some("codex"))
        .into_iter()
        .map(|(sv, _)| sv.id)
        .collect();
    assert_eq!(codex, ["plaintext-env-obj", "loopback-http"]);

    let stdio_entry = entry_with_schema(
        &list[0],
        LoadMode::Static,
        &json!({"name": "read_file", "description": "Read", "inputSchema": {"type": "object"}}),
        true,
    );
    assert_eq!(stdio_entry["id"], "fs::read_file");
    assert_eq!(stdio_entry["name"], "fs__read_file");
    assert_eq!(stdio_entry["description"], "[Filesystem] Read");
}

#[test]
fn describe_shows_stdio_command_and_args_without_leaking_env() {
    let s = json!({
        "servers": [
            {
                "id": "ctx7",
                "label": "Context7",
                "url": "https://mcp.context7.com/mcp",
                "auth_pool": "secret-http-pool"
            },
            {
                "id": "local-http",
                "label": "Local HTTP",
                "url": "http://127.0.0.1:8787/mcp"
            },
            {
                "id": "gh-stdio",
                "label": "GitHub Stdio",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": [
                    {"name": "GITHUB_PERSONAL_ACCESS_TOKEN", "pool": "mcp-gh-secret-pool"}
                ]
            },
            {
                "id": "bare-stdio",
                "label": "Bare Binary",
                "command": "/usr/local/bin/local-mcp"
            },
            {
                "id": "spaced-stdio",
                "label": "Spaced Args",
                "command": "node",
                "args": ["server.js", "/tmp/my docs"]
            }
        ],
        "assignments": [
            {"id": "gh-stdio", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"}
        ]
    });

    let view = describe(&s);
    let rows = view["nodes"][0]["rows"].as_array().expect("server rows");
    assert_eq!(rows.len(), 5);
    assert_eq!(
        rows[0],
        json!([
            "Context7",
            "https://mcp.context7.com/mcp",
            "全局默认",
            "常驻加载"
        ])
    );
    assert_eq!(
        rows[1],
        json!([
            "Local HTTP",
            "http://127.0.0.1:8787/mcp",
            "全局默认",
            "常驻加载"
        ])
    );
    assert_eq!(
        rows[2],
        json!([
            "GitHub Stdio",
            "npx -y @modelcontextprotocol/server-github",
            "1 款工具",
            "按需加载"
        ])
    );
    assert_eq!(
        rows[3],
        json!([
            "Bare Binary",
            "/usr/local/bin/local-mcp",
            "全局默认",
            "常驻加载"
        ])
    );
    assert_eq!(
        rows[4],
        json!([
            "Spaced Args",
            "node server.js \"/tmp/my docs\"",
            "全局默认",
            "常驻加载"
        ])
    );

    let serialized = view.to_string();
    assert!(
        !serialized.contains("GITHUB_PERSONAL_ACCESS_TOKEN"),
        "describe 不得泄露 stdio 环境变量名"
    );
    assert!(
        !serialized.contains("mcp-gh-secret-pool"),
        "describe 不得泄露 stdio env KeyPool 名称"
    );
    assert!(
        !serialized.contains("secret-http-pool"),
        "describe 不得泄露 HTTP auth KeyPool 名称"
    );
}

#[test]
fn build_stdio_request_and_prefix_disambiguation_match_contract() {
    let mut env = Map::new();
    env.insert("API_KEY".into(), Value::String("k-secret".into()));
    let req = build_stdio_request(
        "npx",
        &["-y".into(), "@scope/mcp".into()],
        env.clone(),
        "tools/call",
        json!({"name": "echo", "arguments": {"text": "hi"}}),
        None,
    );
    assert_eq!(req["command"], "npx");
    assert_eq!(req["args"], json!(["-y", "@scope/mcp"]));
    assert_eq!(req["env"], json!({"API_KEY": "k-secret"}));
    assert!(req.get("timeout_ms").is_none());
    let steps = req["steps"].as_array().expect("3 protocol steps");
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[0]["write"]["method"], "initialize");
    assert_eq!(
        steps[0]["write"]["params"]["protocolVersion"],
        MCP_PROTOCOL_VERSION
    );
    assert_eq!(steps[0]["expect_id"], 0);
    assert_eq!(steps[1]["write"]["method"], "notifications/initialized");
    assert!(steps[1].get("expect_id").is_none());
    assert_eq!(steps[2]["write"]["method"], "tools/call");
    assert_eq!(
        steps[2]["write"]["params"],
        json!({"name": "echo", "arguments": {"text": "hi"}})
    );
    assert_eq!(steps[2]["expect_id"], 1);

    let timed = build_stdio_request(
        "npx",
        &["-y".into(), "@scope/mcp".into()],
        env,
        "tools/list",
        json!({}),
        Some(500),
    );
    assert_eq!(timed["timeout_ms"], 500);

    // Response unpacking
    let ok = parse_stdio_rpc_responses(
        "fs",
        &json!({
            "responses": [
                {"jsonrpc": "2.0", "id": 0, "result": {}, "error": null},
                {"jsonrpc": "2.0", "id": 1, "result": {"tools": []}}
            ]
        }),
    )
    .expect("valid responses");
    assert_eq!(ok, json!({"tools": []}));
    assert!(
        parse_stdio_rpc_responses(
            "fs",
            &json!({"responses": [{"jsonrpc": "2.0", "id": 0, "error": {"message": "init bad"}}, {"id": 1, "result": {}}]})
        )
        .unwrap_err()
        .contains("init bad")
    );
    assert!(
        parse_stdio_rpc_responses("fs", &json!({"responses": [{"id": 0, "result": {}}]})).is_err()
    );

    let s = json!({
        "servers": [{"id": "localfs", "command": "mcp-fs"}],
        "assignments": [
            {"id": "tool:tools-custom", "enabled": true, "targets": {"mode": "global"}, "load_mode": "static"}
        ]
    });
    let tools = vec![ReflectedPluginTool {
        plugin_id: "tools-custom".into(),
        tool_id: "tool:tools-custom::localfs__read".into(),
        name: "localfs__read".into(),
        title: None,
        description: "clash".into(),
        input_schema: Some(json!({"type": "object"})),
        annotations: None,
        category: None,
        keywords: Vec::new(),
    }];
    let entries = plugin_tool_entries_with_schemas(&s, Some("claude"), &tools, false);
    assert_eq!(entries[0]["name"], "tools-custom__localfs__read");
}

#[test]
fn describe_produces_valid_zenpie_decl_1_1_status_and_actions() {
    let raw = describe(&json!({
        "servers": [
            {"id": "ctx7", "url": "https://mcp.context7.com/mcp"},
            {"id": "gh", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"]}
        ]
    }));
    let parsed: zenpie_decl::PluginUiDescribe =
        serde_json::from_value(raw).expect("valid PluginUiDescribe");
    zenpie_decl::validate_layout(&parsed.layout.expect("layout")).expect("valid layout");
    let status = parsed.status.as_ref().expect("status view");
    zenpie_decl::validate_status_view(status).expect("valid status");
    assert!(
        status
            .summary
            .as_deref()
            .unwrap_or_default()
            .contains("2 个 MCP 服务")
    );
    zenpie_decl::validate_actions(&parsed.actions).expect("valid actions");
    let action_ids: Vec<&str> = parsed.actions.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        action_ids,
        ["paste_mcp_import", "add_mcp_server", "edit_mcp_server"]
    );
    let add = &parsed.actions[1];
    let add_keys: Vec<&str> = add.inputs.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(
        add_keys,
        [
            "transport",
            "label",
            "id",
            "url",
            "auth_mode",
            "oauth_client_id",
            "oauth_callback_port",
            "oauth_scopes",
            "command",
            "args"
        ]
    );
}

#[test]
fn rpc_helpers_handle_null_error_missing_schema_and_policy_codes() {
    assert_eq!(
        rpc_error_message(&json!({"jsonrpc": "2.0", "id": 1, "result": {}, "error": null})),
        None
    );
    assert_eq!(
        rpc_error_message(&json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000}})),
        Some("未知 JSON-RPC 错误".into())
    );
    assert_eq!(
        rpc_error_message(
            &json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "boom"}})
        ),
        Some("boom".into())
    );
    assert!(!should_report_keypool_error("capability-denied"));
    assert!(!should_report_keypool_error("unsupported"));
    assert!(!should_report_keypool_error("invalid-input"));
    assert!(should_report_keypool_error("timeout"));
    assert!(should_report_keypool_error("internal"));

    assert_eq!(
        tool_input_schema(&json!({"name": "ping"})),
        json!({"type": "object"})
    );
    assert_eq!(
        tool_input_schema(
            &json!({"name": "ping", "input_schema": {"type": "object", "required": ["x"]}})
        ),
        json!({"type": "object", "required": ["x"]})
    );

    let too_long_env = "A".repeat(129);
    let s = json!({
        "servers": [
            {
                "id": "dup-headers",
                "url": "https://mcp.example.com/mcp",
                "auth_headers": [
                    {"name": "X-Api-Key", "pool": "p1", "bearer": false},
                    {"name": "x-api-key", "pool": "p2", "bearer": true}
                ]
            },
            {
                "id": "long-env",
                "command": "npx",
                "env": [{"name": too_long_env, "pool": "p-long"}]
            }
        ]
    });
    let list = servers(&s);
    assert_eq!(list[0].resolved_auth_headers().len(), 1);
    assert_eq!(list[0].resolved_auth_headers()[0].pool, "p1");
    assert!(list[1].resolved_env().is_empty());
}

#[test]
fn test_server_result_extracts_count_and_tool_summaries() {
    let out = test_server_result(&json!({
        "tools": [
            {
                "name": "search_cloudflare_documentation",
                "title": "Search Cloudflare Docs",
                "description": "Search official Cloudflare documentation.",
                "inputSchema": {"type": "object"}
            },
            {
                "name": "migrate_pages_to_workers_guide",
                "title": "migrate_pages_to_workers_guide",
                "description": "Migration guide"
            },
            {
                "name": "   ",
                "description": "ignored blank tool"
            }
        ]
    }));
    assert_eq!(out["tool_count"], json!(3));
    let tools = out["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["name"], json!("search_cloudflare_documentation"));
    assert_eq!(tools[0]["title"], json!("Search Cloudflare Docs"));
    assert_eq!(
        tools[0]["description"],
        json!("Search official Cloudflare documentation.")
    );
    assert_eq!(tools[1]["name"], json!("migrate_pages_to_workers_guide"));
    assert!(tools[1].get("title").is_none());
    assert_eq!(tools[1]["description"], json!("Migration guide"));
}
