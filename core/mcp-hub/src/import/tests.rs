//! `import` 模块原生单元测试：粘贴导入解析、脱敏、安全校验与 `prepare_mcp_server`。

use serde_json::json;

use super::*;

#[test]
fn parse_mcp_import_handles_mcp_servers_json_scrubs_secrets_and_ignores_placeholder_reingest() {
    let raw = r#"{
        "mcpServers": {
            "Context7": {
                "url": "https://mcp.context7.com/mcp?api_key=url-sec-1&lang=zh",
                "headers": {
                    "X-Tenant": "tenant-sec"
                }
            },
            "github": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": {
                    "GITHUB_TOKEN": "ghp_secret_123"
                }
            }
        }
    }"#;
    let parsed = parse_mcp_import(&json!({"raw": raw})).expect("valid mcpServers JSON");
    assert_eq!(parsed["had_inline_secrets"], true);
    let scrubbed = parsed["scrubbed_text"].as_str().expect("scrubbed_text");
    assert!(!scrubbed.contains("url-sec-1"));
    assert!(!scrubbed.contains("tenant-sec"));
    assert!(!scrubbed.contains("ghp_secret_123"));
    assert!(scrubbed.contains(SCRUBBED_PLACEHOLDER));

    let servers = parsed["servers"].as_array().expect("servers array");
    assert_eq!(servers.len(), 2);

    let ctx7 = servers
        .iter()
        .find(|s| s["id"] == "context7")
        .expect("ctx7");
    assert_eq!(ctx7["transport"], "http");
    assert_eq!(ctx7["url"], "https://mcp.context7.com/mcp?lang=zh");
    assert_eq!(ctx7["secrets"].as_array().map(Vec::len), Some(2));

    let gh = servers.iter().find(|s| s["id"] == "github").expect("gh");
    assert_eq!(gh["transport"], "stdio");
    assert_eq!(gh["command"], "npx");
    assert_eq!(
        gh["args"],
        json!(["-y", "@modelcontextprotocol/server-github"])
    );
    assert_eq!(
        gh["secrets"],
        json!([{"kind": "env", "name": "GITHUB_TOKEN", "bearer": false, "value": "ghp_secret_123"}])
    );

    // Re-ingesting scrubbed text must not extract placeholder as a secret
    let reingested = parse_mcp_import(&json!({"raw": scrubbed})).expect("reingest scrubbed");
    for srv in reingested["servers"].as_array().expect("servers") {
        assert_eq!(
            srv["secrets"].as_array().map(Vec::len),
            Some(0),
            "脱敏占位符绝不得被二次提取为真实密钥"
        );
    }
}

#[test]
fn parse_mcp_import_supports_single_object_claude_cli_curl_and_loopback_urls() {
    // 1. Single-object JSON (stdio)
    let single = parse_mcp_import(&json!({
        "raw": r#"{"command": "uvx", "args": ["mcp-server-sqlite", "/tmp/a.db"], "env": {"DB_KEY": "k1"}}"#
    }))
    .expect("single stdio object");
    assert_eq!(single["servers"][0]["transport"], "stdio");
    assert_eq!(single["servers"][0]["command"], "uvx");
    assert_eq!(single["servers"][0]["label"], "uvx");
    assert_eq!(single["servers"][0]["secrets"][0]["value"], "k1");

    // 2. `claude mcp add` stdio with -e and --
    let cli_stdio = parse_mcp_import(&json!({
        "raw": r#"claude mcp add -e API_KEY=topsecret github -- npx -y @modelcontextprotocol/server-github"#
    }))
    .expect("claude cli stdio");
    assert_eq!(cli_stdio["had_inline_secrets"], true);
    assert!(
        !cli_stdio["scrubbed_text"]
            .as_str()
            .unwrap()
            .contains("topsecret")
    );
    assert_eq!(cli_stdio["servers"][0]["id"], "github");
    assert_eq!(cli_stdio["servers"][0]["transport"], "stdio");
    assert_eq!(cli_stdio["servers"][0]["command"], "npx");
    assert_eq!(
        cli_stdio["servers"][0]["secrets"],
        json!([{"kind": "env", "name": "API_KEY", "bearer": false, "value": "topsecret"}])
    );

    // 3. `claude mcp add` HTTP with -H Bearer
    let cli_http = parse_mcp_import(&json!({
        "raw": r#"claude mcp add --transport http docs https://mcp.example.com/mcp -H "Authorization: Bearer tok-1""#
    }))
    .expect("claude cli http");
    assert_eq!(cli_http["servers"][0]["transport"], "http");
    assert_eq!(cli_http["servers"][0]["url"], "https://mcp.example.com/mcp");
    assert_eq!(
        cli_http["servers"][0]["secrets"],
        json!([{"kind": "header", "name": "Authorization", "bearer": true, "value": "tok-1"}])
    );

    // 4. Bare loopback IPv4 & IPv6 URLs + curl -H
    let v4 = parse_mcp_import(&json!({"raw": "http://127.0.0.1:8787/mcp"})).expect("loopback v4");
    assert_eq!(v4["servers"][0]["label"], "Local MCP (8787)");
    let v6 = parse_mcp_import(&json!({"raw": "http://[::1]:9090/mcp"})).expect("loopback v6");
    assert_eq!(v6["servers"][0]["label"], "Local MCP (9090)");
    let curl = parse_mcp_import(&json!({
        "raw": r#"curl -H "X-Api-Key: sec-9" https://mcp.context7.com/mcp"#
    }))
    .expect("curl");
    assert_eq!(curl["servers"][0]["url"], "https://mcp.context7.com/mcp");
    assert_eq!(curl["servers"][0]["secrets"][0]["value"], "sec-9");
    // 5. Plain HTTP intranet, corporate hostname, Tailscale CGNAT, and localhost endpoints
    for ok_url in [
        "http://localhost:8787/mcp",
        "http://192.168.1.10:8080/mcp",
        "http://10.0.8.2:9000/mcp",
        "http://100.64.0.5:8080/mcp",
        "http://mcp.corp.internal:8080/mcp",
        "http://mcp.example.com/mcp",
        "https://127.0.0.1:8787/mcp",
    ] {
        let parsed = parse_mcp_import(&json!({"raw": ok_url}))
            .unwrap_or_else(|e| panic!("should accept {ok_url}: {e}"));
        assert_eq!(parsed["servers"][0]["transport"], "http");
        assert_eq!(parsed["servers"][0]["url"], ok_url);
    }
}

#[test]
fn parse_mcp_import_rejects_unsafe_urls_commands_cwd_and_skill_repos() {
    for bad in [
        "http://169.254.169.254/latest/meta-data",
        "http://[::ffff:169.254.169.254]/mcp",
        "http://0.0.0.0:8080/mcp",
        "http://[fe80::1]/mcp",
        "https://user:pass@mcp.example.com/mcp",
        "https://mcp.example.com/mcp#frag",
        "https://mcp.example.com/{tenant}/mcp",
        "owner/skill-repo",
        "https://github.com/owner/skill-repo",
        r#"{"a": {"command": "../evil"}}"#,
        r#"{"a": {"command": "npx", "cwd": "/tmp"}}"#,
        r#"{"a": {"command": "run.bat", "args": ["a\nb"]}}"#,
        r#"{"a": {"url": "https://mcp.example.com/mcp", "env": {"K": "v"}}}"#,
        r#"{"a": {"command": "npx", "headers": {"X-A": "1"}}}"#,
        r#"{"a": {"command": "npx", "env": {"1BAD": "v"}}}"#,
        r#"{"a": {"command": "npx", "env": {"TOKEN": "1", "token": "2"}}}"#,
    ] {
        assert!(
            parse_mcp_import(&json!({"raw": bad})).is_err(),
            "should reject invalid input: {bad}"
        );
    }
}

#[test]
fn prepare_mcp_server_validates_http_and_stdio_without_plaintext_secrets() {
    let http_ok = prepare_mcp_server(&json!({
        "mode": "add",
        "values": {
            "transport": "http",
            "url": "http://127.0.0.1:8787/mcp",
            "label": "",
            "id": "local_1"
        },
        "secrets": [
            {"kind": "header", "name": "Authorization", "bearer": true, "has_value": true, "keep_existing": false}
        ]
    }))
    .expect("valid http prepare");
    assert_eq!(http_ok["id"], "local_1");
    assert_eq!(http_ok["label"], "Local MCP (8787)");
    assert_eq!(http_ok["transport"], "http");

    let stdio_ok = prepare_mcp_server(&json!({
        "mode": "edit",
        "values": {
            "transport": "stdio",
            "label": "GitHub",
            "command": "npx",
            "args": "-y\n@modelcontextprotocol/server-github\n"
        },
        "secrets": [
            {"kind": "env", "name": "GITHUB_TOKEN", "bearer": false, "has_value": false, "keep_existing": true}
        ]
    }))
    .expect("valid stdio edit with keep_existing");
    assert_eq!(stdio_ok["transport"], "stdio");
    assert_eq!(
        stdio_ok["args"],
        json!(["-y", "@modelcontextprotocol/server-github"])
    );

    // Reject missing secret when not keeping existing
    assert!(
        prepare_mcp_server(&json!({
            "mode": "add",
            "values": {"transport": "stdio", "command": "npx"},
            "secrets": [{"kind": "env", "name": "TOKEN", "bearer": false, "has_value": false, "keep_existing": false}]
        }))
        .is_err()
    );
    // Reject wrong secret kind, reserved header, duplicate env, reserved id prefix
    assert!(
        prepare_mcp_server(&json!({
            "mode": "add",
            "values": {"transport": "http", "url": "https://mcp.example.com/mcp"},
            "secrets": [{"kind": "env", "name": "TOKEN", "bearer": false, "has_value": true, "keep_existing": false}]
        }))
        .is_err()
    );
    assert!(
        prepare_mcp_server(&json!({
            "mode": "add",
            "values": {"transport": "http", "url": "https://mcp.example.com/mcp"},
            "secrets": [{"kind": "header", "name": "Host", "bearer": false, "has_value": true, "keep_existing": false}]
        }))
        .is_err()
    );
    assert!(
        prepare_mcp_server(&json!({
            "mode": "add",
            "values": {"transport": "stdio", "id": "tool:bad", "command": "npx"}
        }))
        .is_err()
    );

    // HTTP OAuth mode with optional static OAuth App fields
    let oauth_ok = prepare_mcp_server(&json!({
        "mode": "add",
        "values": {
            "transport": "http",
            "url": "https://mcp.notion.com/mcp",
            "auth_mode": "oauth",
            "oauth_client_id": "my-cid",
            "oauth_callback_port": "48222",
            "oauth_scopes": "read write"
        },
        "secrets": [
            {"kind": "oauth_client_secret", "name": "oauth_client_secret", "has_value": true, "keep_existing": false}
        ]
    }))
    .expect("valid http oauth prepare");
    assert_eq!(oauth_ok["auth_mode"], "oauth");
    assert_eq!(oauth_ok["oauth"]["enabled"], true);
    assert_eq!(oauth_ok["oauth"]["client_id"], "my-cid");
    assert_eq!(oauth_ok["oauth"]["callback_port"], 48222);
    assert_eq!(oauth_ok["oauth"]["has_client_secret"], true);
    assert_eq!(oauth_ok["oauth"]["clear_client_secret"], false);

    // Edit drawer clearing saved Client Secret emits clear_client_secret=true and keep_client_secret=false
    let oauth_clear = prepare_mcp_server(&json!({
        "mode": "edit",
        "values": {
            "transport": "http",
            "label": "Notion",
            "url": "https://mcp.notion.com/mcp",
            "auth_mode": "oauth",
            "oauth_client_id": "my-cid",
            "clear_oauth_client_secret": true
        },
        "secrets": [
            {"kind": "oauth_client_secret", "name": "oauth_client_secret", "has_value": false, "keep_existing": true}
        ]
    }))
    .expect("valid http oauth edit clearing secret");
    assert_eq!(oauth_clear["oauth"]["clear_client_secret"], true);
    assert_eq!(oauth_clear["oauth"]["keep_client_secret"], false);
    assert_eq!(oauth_clear["oauth"]["has_client_secret"], false);

    // OAuth secret rejected when auth_mode != oauth or client_id missing
    assert!(
        prepare_mcp_server(&json!({
            "mode": "add",
            "values": {"transport": "http", "url": "https://mcp.notion.com/mcp", "auth_mode": "headers"},
            "secrets": [{"kind": "oauth_client_secret", "has_value": true}]
        }))
        .is_err()
    );
    assert!(
        prepare_mcp_server(&json!({
            "mode": "add",
            "values": {"transport": "http", "url": "https://mcp.notion.com/mcp", "auth_mode": "oauth"},
            "secrets": [{"kind": "oauth_client_secret", "has_value": true}]
        }))
        .is_err()
    );
}
