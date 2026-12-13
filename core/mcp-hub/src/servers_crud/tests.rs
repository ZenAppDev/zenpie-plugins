use super::*;
use serde_json::json;

#[test]
fn normalize_url_and_duplicate_slug_matching_works() {
    assert_eq!(
        normalize_mcp_url("HTTPS://MCP.Context7.com:443/mcp/"),
        "https://mcp.context7.com/mcp"
    );
    assert_eq!(
        normalize_mcp_url("HTTP://127.0.0.1:80/mcp/#frag"),
        "http://127.0.0.1/mcp"
    );
    assert_eq!(
        normalize_mcp_url("http://[::1]:17321/mcp/?q=1#sec"),
        "http://[::1]:17321/mcp?q=1"
    );

    let settings = json!({
        "servers": [{
            "id": "context7",
            "label": "Context7",
            "url": "https://mcp.context7.com/mcp",
            "source": {"kind": "registry", "registry_name": "io.github.upstash/context7"}
        }]
    });
    assert!(
        check_duplicate_action(&json!({
            "settings": settings,
            "url": "HTTPS://MCP.CONTEXT7.COM/mcp/",
        }))["duplicate"]
            == true
    );
    assert!(
        check_duplicate_action(&json!({
            "settings": settings,
            "id": "mcp-context7",
            "url": "https://alt.example.com/mcp",
        }))["duplicate"]
            == true
    );
    assert!(
        check_duplicate_action(&json!({
            "settings": settings,
            "registry_name": "com.example/context7",
            "url": "https://other.example.com/mcp",
        }))["duplicate"]
            == true
    );
    assert!(
        check_duplicate_action(&json!({
            "settings": settings,
            "id": "context7",
            "skip_id": "context7",
        }))["duplicate"]
            == false
    );
}

#[test]
fn list_normalized_handles_legacy_auth_pool_and_stdio_env() {
    let settings = json!({
        "servers": [
            {
                "id": "legacy",
                "label": "Legacy",
                "url": "https://example.com/mcp",
                "auth_pool": "legacy-pool"
            },
            {
                "id": "local",
                "command": "npx",
                "args": ["-y", "pkg"],
                "env": [{"name": "API_KEY", "pool": "local-env-0"}]
            }
        ]
    });
    let res = list_normalized_action(&json!({
        "plugin_id": "mcp-alt",
        "settings": settings,
    }));
    let list = res["servers"].as_array().expect("servers");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["plugin_id"], "mcp-alt");
    assert_eq!(list[0]["auth_headers"][0]["name"], "authorization");
    assert_eq!(list[0]["auth_headers"][0]["bearer"], true);
    assert_eq!(list[0]["auth_headers"][0]["pool"], "legacy-pool");
    assert_eq!(list[1]["label"], "local");
    assert_eq!(list[1]["env"][0]["name"], "API_KEY");
    assert_eq!(list[1]["env"][0]["pool"], "local-env-0");
}

#[test]
fn prepare_upsert_and_delete_shape_settings_secret_ops_and_orphans() {
    // 1. Add HTTP server with custom header
    let add = prepare_upsert_action(&json!({
        "mode": "add",
        "settings": {},
        "id": "context7",
        "label": "Context7",
        "url": "https://mcp.context7.com/mcp",
        "auth_headers": [{
            "name": "CONTEXT7_API_KEY",
            "bearer": false,
            "has_value": true
        }],
        "agents": ["claude", "claude", " "],
    }))
    .expect("add");
    assert_eq!(add["ok"], true);
    assert_eq!(add["id"], "context7");
    assert_eq!(add["host"], "mcp.context7.com");
    assert_eq!(add["secret_ops"][0]["pool"], "mcp-context7-0");
    assert_eq!(
        add["settings"]["assignments"][0]["targets"]["agents"][0],
        "claude"
    );

    // 2. Duplicate returns conflict=true cleanly
    let dup = prepare_upsert_action(&json!({
        "mode": "add",
        "settings": add["settings"],
        "label": "Dup",
        "url": "HTTPS://MCP.CONTEXT7.COM/mcp/",
    }))
    .expect("dup ok response");
    assert_eq!(dup["ok"], false);
    assert_eq!(dup["conflict"], true);

    // 3. Update switching to single Authorization Bearer reuses server id as pool & marks orphan
    let upd = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": add["settings"],
        "existing_pools": ["mcp-context7-0"],
        "id": "context7",
        "label": "Context7 Docs",
        "auth_headers": [{
            "name": "Authorization",
            "bearer": true,
            "has_value": true
        }],
    }))
    .expect("update");
    assert_eq!(upd["ok"], true);
    assert_eq!(
        upd["settings"]["servers"][0]["auth_headers"][0]["pool"],
        "context7"
    );
    assert_eq!(upd["settings"]["assignments"][0]["label"], "Context7 Docs");
    assert_eq!(upd["orphan_pools"], json!(["mcp-context7-0"]));

    // 4. Delete emits server id pool in orphan_pools and removes assignment
    let del = prepare_delete_action(&json!({
        "settings": upd["settings"],
        "id": "context7",
    }))
    .expect("delete");
    assert_eq!(del["settings"]["servers"], json!([]));
    assert_eq!(del["settings"]["assignments"], json!([]));
    assert_eq!(del["orphan_pools"], json!(["context7"]));
}

#[test]
fn prepare_upsert_stdio_rejects_traversal_and_tracks_env_pools() {
    for bad_cmd in ["../bin/mcp", "mcp\nserver", "   "] {
        assert!(
            prepare_upsert_action(&json!({
                "mode": "add",
                "label": "Bad Stdio",
                "command": bad_cmd,
            }))
            .is_err()
        );
    }

    let added = prepare_upsert_action(&json!({
        "mode": "add",
        "id": "computer-use",
        "label": "Computer Use",
        "command": "computer-use",
        "args": ["--profile", "default"],
        "env": [{"name": "MCP_TOKEN", "has_value": true}],
    }))
    .expect("add stdio");
    let pool0 = added["secret_ops"][0]["pool"]
        .as_str()
        .expect("env pool")
        .to_string();
    assert!(pool0.contains("computer-use-env"));

    // Updating stdio with duplicate pool hint on second env must allocate distinct pool
    let upd = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": added["settings"],
        "existing_pools": [pool0],
        "id": "computer-use",
        "command": "computer-use-next",
        "args": ["--readonly"],
        "env": [
            {"name": "MCP_TOKEN", "pool": pool0, "has_value": false},
            {"name": "SECOND_KEY", "pool": pool0, "has_value": true},
        ],
    }))
    .expect("update stdio");
    assert_eq!(upd["secret_ops"][0]["pool"], pool0);
    assert_eq!(upd["secret_ops"][0]["existed_on_server"], true);
    let pool1 = upd["secret_ops"][1]["pool"]
        .as_str()
        .expect("second pool")
        .to_string();
    assert_ne!(pool1, pool0);
    assert!(pool1.contains("computer-use-env"));

    // Updating missing id reports not_found=true cleanly
    let missing = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": {},
        "id": "nonexistent",
        "label": "Nope",
    }))
    .expect("missing id structured response");
    assert_eq!(missing["ok"], false);
    assert_eq!(missing["not_found"], true);
}
