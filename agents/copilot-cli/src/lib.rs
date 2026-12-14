//! `agent-copilot-cli`：GitHub Copilot CLI 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    Entry, Gateway, MCP_SERVERS_OWNED, Profile, Scope, Structured, entry, http_mcp_server_entries,
};

fn copilot_config(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let resolved = gw.unique_resolved_models();
    let models: Vec<Value> = resolved.iter().map(|m| json!(m.id)).collect();
    let mut provider = json!({
        "name": "zenpie",
        "type": "openai",
        "base_url": gw.v1,
        "models": models,
    });
    if let Some(k) = &gw.key {
        provider["api_key"] = json!(k);
    }
    let mut edits = vec![entry(&["custom_provider"], provider)];
    if let Some(first) = resolved.first() {
        edits.push(entry(&["model"], json!(first.id)));
    }
    edits
}

fn mcp_config(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, gw.mcp_description.as_deref(), None)
}

const CONFIG_OWNED: &[&[&str]] = &[&["custom_provider"], &["model"]];

/// GitHub Copilot CLI 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-copilot-cli",
    agent_id: "copilot-cli",
    label: "Copilot CLI",
    short_label: Some("Copilot"),
    aliases: &["copilot", "github-copilot-cli", "copilot_cli"],
    binary: "copilot",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.copilot/config.json",
                format: "jsonc",
                entries: copilot_config,
                owned: CONFIG_OWNED,
            },
            Structured {
                path: "~/.copilot/mcp-config.json",
                format: "jsonc",
                entries: mcp_config,
                owned: MCP_SERVERS_OWNED,
            },
        ],
        rules: Some("~/.copilot/copilot-instructions.md"),
        skills: Some("~/.copilot/skills"),
    },
    workspace: Some(Scope {
        structured: &[],
        rules: Some("$WORKSPACE/.github/copilot-instructions.md"),
        skills: None,
    }),
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn plans_copilot_cli_sync_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "copilot-cli");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_cp",
                    "models": ["gpt-5.4"]
                }
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.copilot/config.json");
        assert_eq!(p["operations"][1]["path"], "~/.copilot/mcp-config.json");

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_cp" }
            }),
            false,
        )
        .expect("takeover");
        assert_eq!(
            tk["operations"][1]["edits"][0]["keys"],
            json!(["mcpServers"])
        );

        let un = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        assert_eq!(un["operations"].as_array().unwrap().len(), 3);
    }
}
