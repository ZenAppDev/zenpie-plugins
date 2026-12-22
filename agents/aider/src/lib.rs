//! `agent-aider`：Aider CLI 接入（Plan-Only）。

use serde_json::json;
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, ModelCleanup, Profile, Scope, Structured, entry, is_zenpie_key,
    is_zenpie_url, yaml_top_scalar,
};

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
        let model = if first.id.starts_with("openai/") {
            json!(first.id)
        } else {
            json!(format!("openai/{}", first.id))
        };
        edits.push(entry(&["model"], model));
    }
    edits
}

const OWNED: &[&[&str]] = &[
    &["openai-api-base"],
    &["openai-api-key"],
    &["model"],
    &["show-model-warnings"],
];

fn cleanup_aider(raw: &str, gw: &Gateway) -> Vec<&'static [&'static str]> {
    let by_url = yaml_top_scalar(raw, "openai-api-base").is_some_and(|u| is_zenpie_url(&u, &gw.v1));
    let by_key = yaml_top_scalar(raw, "openai-api-key")
        .is_some_and(|k| is_zenpie_key(&k, gw.key.as_deref()));
    if by_url || by_key {
        OWNED.to_vec()
    } else {
        Vec::new()
    }
}

const AIDER_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.aider.conf.yml",
        format: "yaml",
        keys_to_remove: cleanup_aider,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.aider.conf.yml",
        format: "yaml",
        keys_to_remove: cleanup_aider,
    },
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
    model_cleanups: AIDER_CLEANUPS,
    progressive_skills: true,
    supports_mcp: false,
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

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "zpk_aid"}
        });
        let cleaned = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                "openai-api-base: http://127.0.0.1:3625/v1\nmodel: openai/m\n".into(),
            ))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"].as_array().unwrap().len(),
            4
        );
        let own = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some("model: claude-sonnet-4\n".into()))
        })
        .unwrap();
        assert!(own["operations"].as_array().unwrap().is_empty());
    }
}
