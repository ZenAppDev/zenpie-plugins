//! `agent-aider`：Aider CLI 接入（Plan-Only）。

use serde_json::json;
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn aider_yaml(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let mut edits = vec![
        entry(&["openai-api-base"], json!(gw.v1)),
        entry(&["show-model-warnings"], json!(false)),
    ];
    if let Some(k) = &gw.key {
        edits.push(entry(&["openai-api-key"], json!(k)));
    }
    let resolved = gw.unique_resolved_models();
    if let Some(first) = resolved.first() {
        let model_name = if first.id.starts_with("openai/") {
            first.id.clone()
        } else {
            format!("openai/{}", first.id)
        };
        edits.push(entry(&["model"], json!(model_name)));
    }
    edits
}

const OWNED: &[&[&str]] = &[
    &["openai-api-base"],
    &["openai-api-key"],
    &["model"],
    &["show-model-warnings"],
];

/// Aider 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-aider",
    agent_id: "aider",
    label: "Aider",
    short_label: Some("Aider"),
    aliases: &["aider-chat", "aider-cli"],
    binary: "aider",
    global: Scope {
        structured: &[Structured {
            path: "~/.aider.conf.yml",
            format: "yaml",
            entries: aider_yaml,
            owned: OWNED,
        }],
        rules: None,
        skills: None,
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.aider.conf.yml",
            format: "yaml",
            entries: aider_yaml,
            owned: OWNED,
        }],
        rules: Some("$WORKSPACE/CONVENTIONS.md"),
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
    fn plans_aider_yaml_sync_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "aider");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_aid",
                    "models": ["claude-sonnet-4"]
                }
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.aider.conf.yml");
        assert_eq!(p["operations"][0]["format"], "yaml");
        let edits = p["operations"][0]["edits"].as_array().unwrap();
        assert!(edits.contains(&json!({"keys": ["model"], "value": "openai/claude-sonnet-4"})));

        let un = plan(&PROFILE, &json!({"scope": "workspace"}), true).expect("unsync");
        assert_eq!(un["operations"][0]["path"], "$WORKSPACE/.aider.conf.yml");
    }
}
