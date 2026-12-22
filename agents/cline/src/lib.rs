//! `agent-cline`：Cline 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, MCP_SERVERS_OWNED, ModelCleanup, Profile, Scope, Structured,
    entry, http_mcp_server_entries, jsonc_has_path, jsonc_str_at, parse_jsonc,
};

fn providers_config(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let resolved = gw.unique_resolved_models();
    let model_ids: Vec<Value> = resolved.iter().map(|m| json!(m.id)).collect();
    let mut prov = json!({
        "type": "openai",
        "baseUrl": gw.v1,
        "models": model_ids,
    });
    if let Some(k) = &gw.key {
        prov["apiKey"] = json!(k);
    }
    let mut edits = Vec::new();
    if gw.full_takeover {
        edits.push(entry(&["providers"], json!({ "zenpie": prov })));
    } else {
        edits.push(entry(&["providers", "zenpie"], prov));
    }
    edits.push(entry(&["defaultProvider"], json!("zenpie")));
    if let Some(first) = resolved.first() {
        edits.push(entry(&["defaultModel"], json!(first.id)));
    }
    edits
}

fn mcp_config(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, gw.mcp_description.as_deref(), None)
}

const PROVIDERS_OWNED: &[&[&str]] = &[
    &["providers", "zenpie"],
    &["defaultProvider"],
    &["defaultModel"],
];

fn cleanup_providers(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let mut keys: Vec<&'static [&'static str]> = Vec::new();
    if jsonc_has_path(&doc, &["providers", "zenpie"]) {
        keys.push(&["providers", "zenpie"]);
    }
    if jsonc_str_at(&doc, &["defaultProvider"]) == Some("zenpie") {
        keys.push(&["defaultProvider"]);
        keys.push(&["defaultModel"]);
    }
    keys
}

const CLINE_CLEANUPS: &[ModelCleanup] = &[ModelCleanup {
    scope: BackupScope::Global,
    path: "~/.cline/data/settings/providers.json",
    format: "jsonc",
    keys_to_remove: cleanup_providers,
}];

/// Cline 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-cline",
    agent_id: "cline",
    label: "Cline",
    short_label: Some("Cline"),
    aliases: &["cline-cli", "claude-dev"],
    binary: "cline",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.cline/data/settings/providers.json",
                format: "jsonc",
                entries: providers_config,
                owned: PROVIDERS_OWNED,
            },
            Structured {
                path: "~/.cline/data/settings/cline_mcp_settings.json",
                format: "jsonc",
                entries: mcp_config,
                owned: MCP_SERVERS_OWNED,
            },
        ],
        rules: Some("~/.cline/rules/zenpie.md"),
        skills: Some("~/.cline/skills"),
    },
    workspace: Some(Scope {
        structured: &[],
        rules: Some("$WORKSPACE/.clinerules/zenpie.md"),
        skills: None,
    }),
    model_cleanups: CLINE_CLEANUPS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn plans_cline_providers_mcp_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "cline");

        let merge = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_cl",
                    "models": ["claude-sonnet-4"]
                }
            }),
            false,
        )
        .expect("merge");
        let ops = merge["operations"].as_array().unwrap();
        assert_eq!(ops[0]["path"], "~/.cline/data/settings/providers.json");
        assert_eq!(
            ops[1]["path"],
            "~/.cline/data/settings/cline_mcp_settings.json"
        );

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_cl",
                    "models": ["claude-sonnet-4"]
                }
            }),
            false,
        )
        .expect("takeover");
        assert_eq!(
            tk["operations"][0]["edits"][0]["keys"],
            json!(["providers"])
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
                r#"{"providers":{"zenpie":{}},"defaultProvider":"zenpie","defaultModel":"m"}"#
                    .into(),
            ))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"].as_array().unwrap().len(),
            3
        );
        let own = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"defaultProvider":"anthropic","defaultModel":"claude"}"#.into(),
            ))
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
