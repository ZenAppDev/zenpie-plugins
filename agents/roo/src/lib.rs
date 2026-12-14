//! `agent-roo`：Roo Code 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    Entry, Gateway, MCP_SERVERS_OWNED, Profile, Scope, Structured, entry, http_mcp_server_entries,
};

fn settings_config(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let resolved = gw.unique_resolved_models();
    let mut edits = vec![
        entry(&["apiProvider"], json!("openai")),
        entry(&["openAiBaseUrl"], json!(gw.v1)),
    ];
    if let Some(k) = &gw.key {
        edits.push(entry(&["openAiApiKey"], json!(k)));
    }
    if let Some(first) = resolved.first() {
        edits.push(entry(&["openAiModelId"], json!(first.id)));
    }
    if !resolved.is_empty() {
        let list: Vec<Value> = resolved.iter().map(|m| json!(m.id)).collect();
        edits.push(entry(&["openAiModels"], Value::Array(list)));
    }
    edits
}

fn mcp_config(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, gw.mcp_description.as_deref(), None)
}

const SETTINGS_OWNED: &[&[&str]] = &[
    &["apiProvider"],
    &["openAiBaseUrl"],
    &["openAiApiKey"],
    &["openAiModelId"],
    &["openAiModels"],
];

/// Roo Code 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-roo",
    agent_id: "roo",
    label: "Roo Code",
    short_label: Some("Roo"),
    aliases: &["roo-code", "roocode", "roo_code"],
    binary: "roo",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.roo/settings.json",
                format: "jsonc",
                entries: settings_config,
                owned: SETTINGS_OWNED,
            },
            Structured {
                path: "~/.roo/mcp.json",
                format: "jsonc",
                entries: mcp_config,
                owned: MCP_SERVERS_OWNED,
            },
        ],
        rules: Some("~/.roo/rules/zenpie.md"),
        skills: Some("~/.roo/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.roo/mcp.json",
            format: "jsonc",
            entries: mcp_config,
            owned: MCP_SERVERS_OWNED,
        }],
        rules: Some("$WORKSPACE/.roo/rules/zenpie.md"),
        skills: Some("$WORKSPACE/.roo/skills"),
    }),
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn plans_roo_settings_mcp_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "roo");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_roo",
                    "models": ["claude-sonnet-4"]
                }
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.roo/settings.json");
        assert_eq!(p["operations"][1]["path"], "~/.roo/mcp.json");

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "workspace",
                "mode": "full_takeover",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_roo" }
            }),
            false,
        )
        .expect("takeover");
        assert_eq!(
            tk["operations"][0]["edits"][0]["keys"],
            json!(["mcpServers"])
        );

        let un = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        assert_eq!(un["operations"].as_array().unwrap().len(), 3);
    }
}
