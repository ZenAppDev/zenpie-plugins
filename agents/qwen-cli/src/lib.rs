use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, FileEdit, FileEdits, Gateway, ModelCleanup, Profile, Scope, Structured,
    entry, http_mcp_server_entries, is_zenpie_key, is_zenpie_url, jsonc_str_at, jsonc_value_at,
    parse_jsonc,
};

fn is_zenpie_openai_entry(item: &Value, gw: Option<&Gateway>) -> bool {
    let by_url = gw.is_some_and(|g| {
        item.get("baseUrl")
            .and_then(Value::as_str)
            .is_some_and(|u| is_zenpie_url(u, &g.v1))
    });
    let by_key = item
        .get("apiKey")
        .and_then(Value::as_str)
        .is_some_and(|k| is_zenpie_key(k, gw.and_then(|g| g.key.as_deref())));
    by_url || by_key
}

fn qwen_settings(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        let resolved = gw.unique_resolved_models();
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

fn qwen_provider_file_edits(raw: Option<&str>, gw: Option<&Gateway>) -> Vec<FileEdit> {
    let existing_arr: Vec<Value> = raw
        .and_then(parse_jsonc)
        .and_then(|doc| {
            jsonc_value_at(&doc, &["modelProviders", "openai"])
                .and_then(Value::as_array)
                .cloned()
        })
        .unwrap_or_default();
    let Some(gw) = gw.filter(|g| g.sync_models) else {
        let had_zenpie = existing_arr
            .iter()
            .any(|item| is_zenpie_openai_entry(item, gw));
        if !had_zenpie {
            return Vec::new();
        }
        let kept: Vec<Value> = existing_arr
            .into_iter()
            .filter(|item| !is_zenpie_openai_entry(item, gw))
            .collect();
        if kept.is_empty() {
            return vec![FileEdit::remove(&["modelProviders", "openai"])];
        }
        return vec![FileEdit::set(
            &["modelProviders", "openai"],
            Value::Array(kept),
        )];
    };
    let resolved = gw.unique_resolved_models();
    let mut entries: Vec<Value> = resolved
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
    if !gw.full_takeover {
        for item in existing_arr {
            if !is_zenpie_openai_entry(&item, Some(gw)) {
                entries.push(item);
            }
        }
    }
    vec![FileEdit::set(
        &["modelProviders", "openai"],
        Value::Array(entries),
    )]
}

const OWNED: &[&[&str]] = &[
    &["security", "auth", "selectedType"],
    &["model", "name"],
    &["mcpServers", "zenpie"],
];

fn cleanup_settings(raw: &str, gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let Some(arr) = jsonc_value_at(&doc, &["modelProviders", "openai"]).and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let (zenpie_entries, user_entries): (Vec<&Value>, Vec<&Value>) = arr
        .iter()
        .partition(|item| is_zenpie_openai_entry(item, Some(gw)));
    if zenpie_entries.is_empty() {
        return Vec::new();
    }
    let mut keys: Vec<&'static [&'static str]> = Vec::new();
    if user_entries.is_empty() {
        keys.push(&["security", "auth", "selectedType"]);
        keys.push(&["model", "name"]);
    } else if let Some(current_model) = jsonc_str_at(&doc, &["model", "name"])
        && zenpie_entries
            .iter()
            .any(|item| item.get("id").and_then(Value::as_str) == Some(current_model))
    {
        keys.push(&["model", "name"]);
    }
    keys
}

const QWEN_FILE_EDITS: &[FileEdits] = &[
    FileEdits {
        scope: BackupScope::Global,
        path: "~/.qwen/settings.json",
        format: "jsonc",
        edits: qwen_provider_file_edits,
    },
    FileEdits {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.qwen/settings.json",
        format: "jsonc",
        edits: qwen_provider_file_edits,
    },
];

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
    file_edits: QWEN_FILE_EDITS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin_with_file_edits!(PROFILE);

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

        let un = zenpie_plugins_kit::agent::plan_file_edits_with_reader(
            &PROFILE,
            &json!({"scope": "global"}),
            true,
            |_| {
                Ok(Some(
                    r#"{"modelProviders":{"openai":[{"id":"qwen3-coder-plus","baseUrl":"http://127.0.0.1:3625/v1","apiKey":"zpk_qw"}]},"security":{"auth":{"selectedType":"openai"}},"model":{"name":"qwen3-coder-plus"}}"#
                        .into(),
                ))
            },
        )
        .expect("unsync");
        assert!(
            un["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .contains(&json!({"keys": ["modelProviders", "openai"], "value": null}))
        );

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "zpk_qw"}
        });
        let cleaned =
            zenpie_plugins_kit::agent::plan_file_edits_with_reader(&PROFILE, &off, false, |_| {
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
        let oauth =
            zenpie_plugins_kit::agent::plan_file_edits_with_reader(&PROFILE, &off, false, |_| {
                Ok(Some(
                    r#"{"security":{"auth":{"selectedType":"qwen-oauth"}}}"#.into(),
                ))
            })
            .unwrap();
        assert!(
            oauth["operations"]
                .as_array()
                .unwrap()
                .iter()
                .all(|op| op["kind"] != "edit_structured")
        );
    }
}
