//! `agent-dsh`：Dsh 接入（Plan-Only）。
//!
//! - `config.toml`：`[providers.zenpie]` 指向网关 `/v1`（带模型列表），`[mcp_servers.zenpie]` 指向网关 `/mcp`；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, ModelCleanup, Profile, Scope, Structured, entry, toml_has_table,
};

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut v = Vec::new();
    if gw.sync_models {
        if gw.full_takeover {
            v.push(entry(&["providers"], Value::Null));
        }
        let models: Vec<Value> = gw
            .unique_resolved_models()
            .into_iter()
            .map(|m| json!(m.id))
            .collect();
        v.push(entry(&["providers", "zenpie", "base_url"], json!(gw.v1)));
        v.push(entry(
            &["providers", "zenpie", "models"],
            Value::Array(models),
        ));
        if let Some(k) = &gw.key {
            v.push(entry(&["providers", "zenpie", "api_key"], json!(k)));
        }
    }
    if gw.sync_mcp {
        if gw.full_takeover {
            v.push(entry(&["mcp_servers"], Value::Null));
        }
        v.push(entry(&["mcp_servers", "zenpie", "url"], json!(gw.mcp)));
        if let Some(b) = gw.bearer() {
            v.push(entry(
                &["mcp_servers", "zenpie", "headers"],
                json!({ "Authorization": b }),
            ));
        }
    }
    v
}

const OWNED: &[&[&str]] = &[&["providers", "zenpie"], &["mcp_servers", "zenpie"]];

fn cleanup_toml(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    if toml_has_table(raw, "providers.zenpie") {
        vec![&["providers", "zenpie"]]
    } else {
        Vec::new()
    }
}

const DSH_CLEANUPS: &[ModelCleanup] = &[ModelCleanup {
    scope: BackupScope::Global,
    path: "$CONFIG_DIR/dsh/config.toml",
    format: "toml",
    keys_to_remove: cleanup_toml,
}];

/// Dsh 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-dsh",
    agent_id: "dsh",
    label: "Dsh",
    short_label: Some("Dsh"),
    aliases: &[],
    binary: "dsh",
    global: Scope {
        structured: &[Structured {
            path: "$CONFIG_DIR/dsh/config.toml",
            format: "toml",
            entries: config,
            owned: OWNED,
        }],
        rules: Some("$CONFIG_DIR/dsh/AGENTS.md"),
        skills: Some("$CONFIG_DIR/dsh/skills"),
    },
    workspace: Some(Scope {
        structured: &[],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: None,
    }),
    model_cleanups: DSH_CLEANUPS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    use super::PROFILE;

    #[test]
    fn list_agents_exports_metadata_and_sync_plan_writes_config() {
        let agents = list_agents(&PROFILE);
        assert_eq!(agents[0]["id"], "dsh");
        assert_eq!(agents[0]["label"], "Dsh");
        assert_eq!(agents[0]["short_label"], "Dsh");
        assert_eq!(agents[0]["aliases"], json!([]));
        assert_eq!(agents[0]["skills_dir"], "$CONFIG_DIR/dsh/skills");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_dsh",
                    "models": ["claude-sonnet-4"]
                }
            }),
            false,
        )
        .expect("dsh global plan");
        assert_eq!(p["agent"], "agent-dsh");
        assert_eq!(p["operations"][0]["path"], "$CONFIG_DIR/dsh/config.toml");

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let cleaned = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                "[providers.zenpie]\nbase_url = \"http://127.0.0.1:3625/v1\"\n".into(),
            ))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"],
            json!([{"keys": ["providers", "zenpie"]}])
        );
    }
}
