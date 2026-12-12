//! `mcp-hub` 原生单元测试。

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

#[test]
fn naming_entries_and_sse_parsing() {
    assert_eq!(
        tool_name("ctx7", "resolve.library id"),
        "ctx7__resolve_library_id"
    );
    assert_eq!(split_id("ctx7::resolve"), Some(("ctx7", "resolve")));
    let sv = &servers(&settings())[0];
    let st = entry(
        sv,
        LoadMode::Static,
        &json!({"name": "a", "description": "d", "inputSchema": {"type": "object"}}),
    );
    assert_eq!(st["input_schema"], json!({"type": "object"}));
    let dy = entry(sv, LoadMode::Dynamic, &json!({"name": "a"}));
    assert!(dy.get("input_schema").is_none(), "动态条目不直出 Schema");
    let sse = b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[]}}\n\n";
    assert_eq!(
        parse_rpc_body(sse).expect("sse")["result"],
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
    assert!(plugin_tool_entries(&s, Some("claude"), &tools).is_empty());
    assert!(!plugin_tool_assignment(&s, "tools-media-gen", "generate_image").enabled);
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
    });

    let claude = plugin_tool_entries(&s, Some("claude"), &tools);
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

    let codex = plugin_tool_entries(&s, Some("codex"), &tools);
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
    assert!(peer_entries(&s, Some("claude"), &peers(), &BTreeSet::new()).is_empty());
    assert!(!peer_assignment(&s, "corp-gpu").enabled);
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
    let claude = peer_entries(&s, Some("claude"), &peers(), &reserved);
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

    let codex = peer_entries(&s, Some("codex"), &peers(), &reserved);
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
    assert_eq!(list[0].url(), Some("https://mcp.context7.com/mcp"));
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
                    {"name": "API_TOKEN", "pool": "mcp-fs-0"},
                    {"name": "api_token", "pool": "mcp-fs-1"},
                    {"name": "API_TOKEN", "pool": "dup-ignored"},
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
    assert_eq!(list[0].url(), None);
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
                    name: "API_TOKEN".into(),
                    pool: "mcp-fs-0".into(),
                },
                EnvVar {
                    name: "api_token".into(),
                    pool: "mcp-fs-1".into(),
                },
            ],
        }
    );
    assert_eq!(
        list[0].resolved_env(),
        vec![
            EnvVar {
                name: "API_TOKEN".into(),
                pool: "mcp-fs-0".into(),
            },
            EnvVar {
                name: "api_token".into(),
                pool: "mcp-fs-1".into(),
            },
        ],
        "环境变量名应区分大小写、首个同名项生效且丢弃非法或明文条目"
    );

    assert_eq!(list[1].id, "minimal-stdio");
    assert_eq!(list[1].label, "minimal-stdio");
    assert_eq!(
        list[1].transport,
        ServerTransport::Stdio {
            command: "/usr/local/bin/mcp-local".into(),
            args: Vec::new(),
            env: Vec::new(),
        }
    );

    assert_eq!(list[2].id, "plaintext-env-obj");
    assert!(
        list[2].resolved_env().is_empty(),
        "对象形式的明文 env 不得被解析接受"
    );

    assert_eq!(list[3].id, "loopback-http");
    assert_eq!(list[3].url(), Some("http://127.0.0.1:8787/mcp"));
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

    let stdio_entry = entry(
        &list[0],
        LoadMode::Static,
        &json!({"name": "read_file", "description": "Read", "inputSchema": {"type": "object"}}),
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
        env,
        "tools/call",
        json!({"name": "echo", "arguments": {"text": "hi"}}),
    );
    assert_eq!(
        req,
        json!({
            "command": "npx",
            "args": ["-y", "@scope/mcp"],
            "env": {"API_KEY": "k-secret"},
            "method": "tools/call",
            "params": {"name": "echo", "arguments": {"text": "hi"}}
        })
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
    }];
    let entries = plugin_tool_entries(&s, Some("claude"), &tools);
    assert_eq!(entries[0]["name"], "tools-custom__localfs__read");
}
