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

#[test]
fn prepare_upsert_and_delete_manage_oauth_pools_and_url_change() {
    // Stdio rejects oauth
    assert!(
        prepare_upsert_action(&json!({
            "mode": "add",
            "label": "Bad OAuth Stdio",
            "command": "npx",
            "oauth": {"enabled": true},
        }))
        .is_err()
    );

    // Client secret without client_id rejected
    assert!(
        prepare_upsert_action(&json!({
            "mode": "add",
            "label": "Missing CID",
            "url": "https://mcp.example.com/mcp",
            "oauth": {"enabled": true, "has_client_secret": true},
        }))
        .is_err()
    );

    // Add HTTP server with static OAuth App
    let added = prepare_upsert_action(&json!({
        "mode": "add",
        "id": "gh",
        "label": "GitHub",
        "url": "https://api.githubcopilot.com/mcp",
        "oauth": {
            "enabled": true,
            "client_id": "cid-1",
            "has_client_secret": true,
            "callback_port": 48100,
            "scopes": "repo read:org"
        }
    }))
    .expect("add oauth server");
    assert_eq!(added["ok"], true);
    assert_eq!(added["secret_ops"][0]["kind"], "oauth_client_secret");
    assert_eq!(added["secret_ops"][0]["pool"], "mcp-gh-oauth-client");
    assert_eq!(added["secret_ops"][0]["has_value"], true);
    assert_eq!(
        added["settings"]["servers"][0]["oauth"]["client_secret_pool"],
        "mcp-gh-oauth-client"
    );

    // List normalized exposes oauth metadata
    let listed = list_normalized_action(&json!({
        "settings": added["settings"]
    }));
    assert_eq!(listed["servers"][0]["oauth"]["enabled"], true);
    assert_eq!(listed["servers"][0]["oauth"]["client_id"], "cid-1");
    assert_eq!(listed["servers"][0]["oauth"]["callback_port"], 48100);

    // Simulate signed-in state then change URL -> clears session and orphans token pool, keeps static app
    let mut signed = added["settings"].clone();
    signed["servers"][0]["oauth"]["pool"] = json!("mcp-gh-oauth");
    signed["servers"][0]["oauth"]["issuer"] = json!("https://github.com");
    signed["servers"][0]["oauth"]["has_refresh_token"] = json!(true);

    let url_upd = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": signed,
        "id": "gh",
        "url": "https://mcp.github.enterprise.test/mcp",
        "oauth": {"enabled": true}
    }))
    .expect("url change");
    assert_eq!(url_upd["orphan_pools"], json!(["mcp-gh-oauth"]));
    assert_eq!(url_upd["secret_ops"][0]["kind"], "oauth_client_secret");
    assert_eq!(url_upd["secret_ops"][0]["existed_on_server"], true);
    assert_eq!(url_upd["secret_ops"][0]["has_value"], false);
    assert!(
        url_upd["settings"]["servers"][0]["oauth"]
            .get("pool")
            .is_none()
    );
    assert_eq!(
        url_upd["settings"]["servers"][0]["oauth"]["client_secret_pool"],
        "mcp-gh-oauth-client"
    );

    // Disabling OAuth removes oauth object and orphans both pools
    let disabled = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": signed,
        "id": "gh",
        "oauth": {"enabled": false}
    }))
    .expect("disable oauth");
    assert!(disabled["settings"]["servers"][0].get("oauth").is_none());
    let orphans: Vec<&str> = disabled["orphan_pools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(orphans.contains(&"mcp-gh-oauth"));
    assert!(orphans.contains(&"mcp-gh-oauth-client"));

    // Deleting signed-in OAuth server orphans both pools
    let del = prepare_delete_action(&json!({
        "id": "gh",
        "settings": signed
    }))
    .expect("delete oauth server");
    let del_orphans: Vec<&str> = del["orphan_pools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(del_orphans.contains(&"mcp-gh-oauth"));
    assert!(del_orphans.contains(&"mcp-gh-oauth-client"));
}

#[test]
fn prepare_upsert_resets_oauth_session_on_client_id_change_or_secret_clear() {
    let signed_confidential = json!({
        "servers": [{
            "id": "gh",
            "label": "GitHub",
            "url": "https://api.githubcopilot.com/mcp",
            "oauth": {
                "enabled": true,
                "pool": "mcp-gh-oauth",
                "client_id": "cid-1",
                "client_secret_pool": "mcp-gh-oauth-client",
                "issuer": "https://github.com",
                "auth_method": "client_secret_post",
                "has_refresh_token": true,
                "retry_unavailable": false,
                "dead": false
            }
        }],
        "assignments": []
    });

    // Unrelated update with same client_id preserves active session
    let kept = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": signed_confidential,
        "id": "gh",
        "oauth": {
            "enabled": true,
            "client_id": "cid-1",
            "callback_port": 48200
        }
    }))
    .expect("keep session when client_id unchanged");
    assert_eq!(kept["orphan_pools"], json!([]));
    assert_eq!(
        kept["settings"]["servers"][0]["oauth"]["pool"],
        "mcp-gh-oauth"
    );
    assert_eq!(
        kept["settings"]["servers"][0]["oauth"]["auth_method"],
        "client_secret_post"
    );
    assert_eq!(
        kept["settings"]["servers"][0]["oauth"]["has_refresh_token"],
        true
    );

    // Changing client_id orphans token pool and clears stale runtime fields (incl. auth_method)
    let cid_changed = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": signed_confidential,
        "id": "gh",
        "oauth": {
            "enabled": true,
            "client_id": "cid-2"
        }
    }))
    .expect("change client_id");
    assert_eq!(cid_changed["orphan_pools"], json!(["mcp-gh-oauth"]));
    let oauth_cid = &cid_changed["settings"]["servers"][0]["oauth"];
    assert_eq!(oauth_cid["client_id"], "cid-2");
    assert_eq!(oauth_cid["client_secret_pool"], "mcp-gh-oauth-client");
    assert!(oauth_cid.get("pool").is_none());
    assert!(oauth_cid.get("issuer").is_none());
    assert!(oauth_cid.get("auth_method").is_none());
    assert_eq!(oauth_cid["has_refresh_token"], false);

    // Clearing client_secret orphans both pools and clears stale auth_method
    let secret_cleared = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": signed_confidential,
        "id": "gh",
        "oauth": {
            "enabled": true,
            "client_id": "cid-1",
            "clear_client_secret": true
        }
    }))
    .expect("clear client_secret");
    let cleared_orphans: Vec<&str> = secret_cleared["orphan_pools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(cleared_orphans.contains(&"mcp-gh-oauth"));
    assert!(cleared_orphans.contains(&"mcp-gh-oauth-client"));
    let oauth_clr = &secret_cleared["settings"]["servers"][0]["oauth"];
    assert_eq!(oauth_clr["client_id"], "cid-1");
    assert!(oauth_clr.get("pool").is_none());
    assert!(oauth_clr.get("client_secret_pool").is_none());
    assert!(oauth_clr.get("issuer").is_none());
    assert!(oauth_clr.get("auth_method").is_none());
    assert_eq!(oauth_clr["has_refresh_token"], false);

    // Adding client_secret onto a signed-in public static client also resets runtime session
    let signed_public = json!({
        "servers": [{
            "id": "gh",
            "label": "GitHub",
            "url": "https://api.githubcopilot.com/mcp",
            "oauth": {
                "enabled": true,
                "pool": "mcp-gh-oauth",
                "client_id": "cid-1",
                "issuer": "https://github.com",
                "auth_method": "none",
                "has_refresh_token": true,
                "retry_unavailable": false,
                "dead": false
            }
        }],
        "assignments": []
    });
    let secret_added = prepare_upsert_action(&json!({
        "mode": "update",
        "settings": signed_public,
        "id": "gh",
        "oauth": {
            "enabled": true,
            "client_id": "cid-1",
            "has_client_secret": true
        }
    }))
    .expect("add client_secret to public client");
    assert_eq!(secret_added["orphan_pools"], json!(["mcp-gh-oauth"]));
    let oauth_add = &secret_added["settings"]["servers"][0]["oauth"];
    assert_eq!(oauth_add["client_secret_pool"], "mcp-gh-oauth-client");
    assert!(oauth_add.get("pool").is_none());
    assert!(oauth_add.get("auth_method").is_none());
    assert_eq!(oauth_add["has_refresh_token"], false);
}
