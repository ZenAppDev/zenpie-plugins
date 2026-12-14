//! `agent-qwen-cli`：Qwen Code CLI 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    Entry, Gateway, Profile, Scope, Structured, entry, http_mcp_server_entries,
};

fn qwen_settings(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        let resolved = gw.unique_resolved_models();
        let entries: Vec<Value> = resolved
            .iter()
            .map(|m| {
                let mut item = json!({
                    "id": m.id,
                    "name": m.label,
                    "baseUrl": gw.v1,
                    "envKey": "OPENAI_API_KEY",
                });
                if let Some(k) = &gw.key {
                    item["apiKey"] = json!(k);
                }
                item
            })
            .collect();
        edits.push(entry(&["modelProviders", "openai"], Value::Array(entries)));
        edits.push(entry(
            &["security", "auth", "selectedType"],
            json!("openai"),
        ));
        if let Some(first) = resolved.first() {
            edits.push(entry(&["model", "name"], json!(first.id)));
        }
    }
    edits.extend(http_mcp_server_entries(
        gw,
        gw.mcp_description.as_deref(),
        None,
    ));
    edits
}

const OWNED: &[&[&str]] = &[
    &["modelProviders", "openai"],
    &["security", "auth", "selectedType"],
    &["model", "name"],
    &["mcpServers", "zenpie"],
];

/// Qwen Code CLI 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-qwen-cli",
    agent_id: "qwen-cli",
    label: "Qwen Code",
    short_label: Some("Qwen"),
    aliases: &["qwen", "qwen-code", "qwen_cli"],
    binary: "qwen",
    global: Scope {
        structured: &[Structured {
            path: "~/.qwen/settings.json",
            format: "jsonc",
            entries: qwen_settings,
            owned: OWNED,
        }],
        rules: Some("~/.qwen/QWEN.md"),
        skills: Some("~/.qwen/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.qwen/settings.json",
            format: "jsonc",
            entries: qwen_settings,
            owned: OWNED,
        }],
        rules: Some("$WORKSPACE/QWEN.md"),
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
    fn plans_qwen_cli_sync_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "qwen-cli");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_qw",
                    "models": ["qwen3-coder-plus"]
                }
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.qwen/settings.json");

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_qw" }
            }),
            false,
        )
        .expect("takeover");
        assert!(
            tk["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["keys"] == json!(["mcpServers"]))
        );

        let un = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        assert!(
            un["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .contains(&json!({"keys": ["modelProviders", "openai"]}))
        );
    }
}
