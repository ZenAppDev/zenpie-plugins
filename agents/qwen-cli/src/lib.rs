//! `agent-qwen-cli`：Qwen Code CLI 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, ModelCleanup, Profile, Scope, Structured, entry,
    http_mcp_server_entries, is_zenpie_key, is_zenpie_url, jsonc_value_at, parse_jsonc,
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

fn cleanup_settings(raw: &str, gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let is_zenpie = jsonc_value_at(&doc, &["modelProviders", "openai"])
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|item| {
                item.get("baseUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|u| is_zenpie_url(u, &gw.v1))
                    || item
                        .get("apiKey")
                        .and_then(Value::as_str)
                        .is_some_and(|k| is_zenpie_key(k, gw.key.as_deref()))
            })
        });
    if is_zenpie {
        vec![
            &["modelProviders", "openai"],
            &["security", "auth", "selectedType"],
            &["model", "name"],
        ]
    } else {
        Vec::new()
    }
}

const QWEN_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.qwen/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.qwen/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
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
    model_cleanups: QWEN_CLEANUPS,
    progressive_skills: true,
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

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "zpk_qw"}
        });
        let cleaned = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"modelProviders":{"openai":[{"baseUrl":"http://127.0.0.1:3625/v1"}]},"security":{"auth":{"selectedType":"openai"}}}"#
                    .into(),
            ))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"].as_array().unwrap().len(),
            3
        );
        let oauth = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"security":{"auth":{"selectedType":"qwen-oauth"}}}"#.into(),
            ))
        })
        .unwrap();
        assert!(oauth["operations"].as_array().unwrap().is_empty());
    }
}
