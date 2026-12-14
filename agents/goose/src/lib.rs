//! `agent-goose`：Block Goose 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn custom_provider_entries(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let resolved = gw.unique_resolved_models();
    let models: Vec<Value> = resolved
        .iter()
        .map(|m| {
            let mut item = json!({ "name": m.id });
            if let Some(ctx) = m.max_tokens {
                item["context_limit"] = json!(ctx);
            }
            item
        })
        .collect();
    let mut edits = vec![
        entry(&["name"], json!("zenpie")),
        entry(&["engine"], json!("openai")),
        entry(&["display_name"], json!("ZenPie")),
        entry(&["base_url"], json!(gw.v1)),
        entry(&["requires_auth"], json!(false)),
        entry(&["dynamic_models"], json!(true)),
        entry(&["models"], Value::Array(models)),
    ];
    if let Some(b) = gw.bearer() {
        edits.push(entry(&["headers"], json!({ "Authorization": b })));
    }
    edits
}

fn config_yaml_entries(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        edits.push(entry(&["GOOSE_PROVIDER"], json!("zenpie")));
        let resolved = gw.unique_resolved_models();
        if let Some(first) = resolved.first() {
            edits.push(entry(&["GOOSE_MODEL"], json!(first.id)));
        }
    }
    if gw.sync_mcp {
        let mut ext = json!({
            "name": "zenpie",
            "type": "streamable_http",
            "uri": gw.mcp,
            "enabled": true,
        });
        if let Some(desc) = gw
            .mcp_description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ext["description"] = json!(desc);
        }
        if let Some(b) = gw.bearer() {
            ext["headers"] = json!({ "Authorization": b });
        }
        if gw.full_takeover {
            edits.push(entry(&["extensions"], json!({ "zenpie": ext })));
        } else {
            edits.push(entry(&["extensions", "zenpie"], ext));
        }
    }
    edits
}

const PROVIDER_OWNED: &[&[&str]] = &[
    &["name"],
    &["engine"],
    &["display_name"],
    &["base_url"],
    &["requires_auth"],
    &["dynamic_models"],
    &["models"],
    &["headers"],
];

const CONFIG_OWNED: &[&[&str]] = &[
    &["GOOSE_PROVIDER"],
    &["GOOSE_MODEL"],
    &["extensions", "zenpie"],
];

/// Goose 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-goose",
    agent_id: "goose",
    label: "Goose",
    short_label: Some("Goose"),
    aliases: &["block-goose", "goose-cli"],
    binary: "goose",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.config/goose/custom_providers/zenpie.json",
                format: "jsonc",
                entries: custom_provider_entries,
                owned: PROVIDER_OWNED,
            },
            Structured {
                path: "~/.config/goose/config.yaml",
                format: "yaml",
                entries: config_yaml_entries,
                owned: CONFIG_OWNED,
            },
        ],
        rules: Some("~/.config/goose/AGENTS.md"),
        skills: Some("~/.config/goose/skills"),
    },
    workspace: Some(Scope {
        structured: &[],
        rules: Some("$WORKSPACE/.goosehints"),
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
    fn plans_goose_custom_provider_yaml_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "goose");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_gs",
                    "models": ["gpt-5.4"]
                }
            }),
            false,
        )
        .expect("plan");
        assert_eq!(
            p["operations"][0]["path"],
            "~/.config/goose/custom_providers/zenpie.json"
        );
        assert_eq!(p["operations"][1]["path"], "~/.config/goose/config.yaml");
        assert_eq!(p["operations"][1]["format"], "yaml");

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_gs",
                    "models": ["gpt-5.4"]
                }
            }),
            false,
        )
        .expect("takeover");
        assert!(
            tk["operations"][1]["edits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["keys"] == json!(["extensions"]))
        );

        let un = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        assert_eq!(un["operations"].as_array().unwrap().len(), 3);
    }
}
