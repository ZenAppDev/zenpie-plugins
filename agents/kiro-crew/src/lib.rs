//! `agent-kiro-crew`：Kiro CLI / Kiro Crew 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, MCP_SERVERS_OWNED, ModelCleanup, Profile, Scope, Structured,
    entry, http_mcp_server_entries, jsonc_has_path, parse_jsonc,
};

fn crew_config(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let resolved = gw.unique_resolved_models();
    let model_ids: Vec<Value> = resolved.iter().map(|m| json!(m.id)).collect();
    let mut zp = json!({
        "base_url": gw.v1,
        "models": model_ids,
    });
    if let Some(k) = &gw.key {
        zp["api_key"] = json!(k);
    }
    vec![
        entry(&["agent", "acp_backend"], json!("kiro-cli")),
        entry(&["agent", "member_acp_backend"], json!("kiro-cli")),
        entry(&["zenpie"], zp),
    ]
}

fn mcp_config(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, gw.mcp_description.as_deref(), None)
}

const CREW_OWNED: &[&[&str]] = &[
    &["agent", "acp_backend"],
    &["agent", "member_acp_backend"],
    &["zenpie"],
];

fn cleanup_crew(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    if parse_jsonc(raw).is_some_and(|d| jsonc_has_path(&d, &["zenpie"])) {
        CREW_OWNED.to_vec()
    } else {
        Vec::new()
    }
}

const KIRO_CLEANUPS: &[ModelCleanup] = &[ModelCleanup {
    scope: BackupScope::Global,
    path: "~/.kiro-crew/config.json",
    format: "jsonc",
    keys_to_remove: cleanup_crew,
}];

/// Kiro Crew 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-kiro-crew",
    agent_id: "kiro-crew",
    label: "Kiro Crew",
    short_label: Some("Kiro"),
    aliases: &["kiro", "kiro-cli", "kiro_crew"],
    binary: "kiro-cli",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.kiro-crew/config.json",
                format: "jsonc",
                entries: crew_config,
                owned: CREW_OWNED,
            },
            Structured {
                path: "~/.kiro/settings/mcp.json",
                format: "jsonc",
                entries: mcp_config,
                owned: MCP_SERVERS_OWNED,
            },
        ],
        rules: Some("~/.kiro/steering/zenpie.md"),
        skills: Some("~/.kiro/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.kiro/settings/mcp.json",
            format: "jsonc",
            entries: mcp_config,
            owned: MCP_SERVERS_OWNED,
        }],
        rules: Some("$WORKSPACE/.kiro/steering/zenpie.md"),
        skills: None,
    }),
    model_cleanups: KIRO_CLEANUPS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn plans_kiro_crew_config_mcp_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "kiro-crew");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_kc",
                    "models": ["claude-sonnet-4.5"]
                }
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.kiro-crew/config.json");
        assert_eq!(p["operations"][1]["path"], "~/.kiro/settings/mcp.json");

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "workspace",
                "mode": "full_takeover",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_kc" }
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

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let cleaned = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"zenpie":{"base_url":"http://127.0.0.1:3625/v1"}}"#.into(),
            ))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"].as_array().unwrap().len(),
            3
        );
        let own = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(r#"{"agent":{"acp_backend":"kiro-cli"}}"#.into()))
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
