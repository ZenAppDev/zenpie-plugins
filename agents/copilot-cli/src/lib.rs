//! `agent-copilot-cli`：GitHub Copilot CLI 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, MCP_SERVERS_OWNED, ModelCleanup, Profile, Scope, Structured,
    entry, http_mcp_server_entries, jsonc_str_at, parse_jsonc,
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

fn cleanup_config(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    if parse_jsonc(raw)
        .is_some_and(|d| jsonc_str_at(&d, &["custom_provider", "name"]) == Some("zenpie"))
    {
        CONFIG_OWNED.to_vec()
    } else {
        Vec::new()
    }
}

const COPILOT_CLEANUPS: &[ModelCleanup] = &[ModelCleanup {
    scope: BackupScope::Global,
    path: "~/.copilot/config.json",
    format: "jsonc",
    keys_to_remove: cleanup_config,
}];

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
    model_cleanups: COPILOT_CLEANUPS,
    progressive_skills: true,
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

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let cleaned = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"custom_provider":{"name":"zenpie"},"model":"gpt-5.4"}"#.into(),
            ))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"],
            json!([{"keys": ["custom_provider"]}, {"keys": ["model"]}])
        );
        let own = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(r#"{"model":"claude-sonnet-4"}"#.into()))
        })
        .unwrap();
        assert!(
            own["operations"]
                .as_array()
                .unwrap()
                .iter()
                .all(|op| op["kind"] != "edit_structured")
        );
    }
}
