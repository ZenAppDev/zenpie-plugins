//! `agent-gemini-cli`：Google Gemini CLI 接入（Plan-Only）。

use serde_json::json;
use zenpie_plugins_kit::agent::{
    AuthDeliverySpec, Entry, Gateway, Profile, Scope, Structured, entry, http_mcp_server_entries,
};

fn settings(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        let resolved = gw.unique_resolved_models();
        if let Some(default_model) = resolved.first() {
            edits.push(entry(&["model", "name"], json!(default_model.id)));
        }
        edits.push(entry(
            &["security", "auth", "selectedType"],
            json!("gemini-api-key"),
        ));
    }
    edits.extend(http_mcp_server_entries(
        gw,
        gw.mcp_description.as_deref(),
        None,
    ));
    edits
}

const OWNED: &[&[&str]] = &[
    &["model", "name"],
    &["security", "auth", "selectedType"],
    &["mcpServers", "zenpie"],
];

/// Gemini CLI 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-gemini-cli",
    agent_id: "gemini-cli",
    label: "Gemini CLI",
    short_label: Some("Gemini"),
    aliases: &["gemini", "gemini_cli"],
    binary: "gemini",
    auth_delivery: Some(AuthDeliverySpec {
        kind: "env_vars",
        agent_key_id: "gemini-cli",
        keychain_account_template: None,
        notice: "启动 Gemini CLI 时请设置 GOOGLE_GEMINI_BASE_URL（ZenPie 网关地址）与 GEMINI_API_KEY（ZenPie 密钥）以接管模型推理。",
    }),
    global: Scope {
        structured: &[Structured {
            path: "~/.gemini/settings.json",
            format: "jsonc",
            entries: settings,
            owned: OWNED,
        }],
        rules: Some("~/.gemini/GEMINI.md"),
        skills: Some("~/.gemini/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.gemini/settings.json",
            format: "jsonc",
            entries: settings,
            owned: OWNED,
        }],
        rules: Some("$WORKSPACE/GEMINI.md"),
        skills: Some("$WORKSPACE/.gemini/skills"),
    }),
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn lists_agent_and_plans_sync_takeover_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "gemini-cli");
        assert_eq!(listed[0]["skills_dir"], "~/.gemini/skills");

        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_gem",
                "models": ["gemini-2.5-pro"]
            },
            "rules": "Follow ZenPie."
        });
        let merge = plan(&PROFILE, &input, false).expect("merge");
        let edits = merge["operations"][0]["edits"].as_array().unwrap();
        assert!(edits.contains(&json!({"keys": ["model", "name"], "value": "gemini-2.5-pro"})));
        assert!(
            edits
                .iter()
                .any(|e| e["keys"] == json!(["mcpServers", "zenpie"]))
        );

        let takeover_input = json!({
            "scope": "global",
            "mode": "full_takeover",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_gem",
                "models": ["gemini-2.5-pro"]
            }
        });
        let takeover = plan(&PROFILE, &takeover_input, false).expect("takeover");
        assert!(
            takeover["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["keys"] == json!(["mcpServers"]))
        );

        let unsync = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        let unsync_edits = unsync["operations"][0]["edits"].as_array().unwrap();
        assert!(unsync_edits.contains(&json!({"keys": ["mcpServers", "zenpie"]})));
    }
}
