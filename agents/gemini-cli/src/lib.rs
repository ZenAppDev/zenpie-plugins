//! `agent-gemini-cli`：Google Gemini CLI 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    AuthDeliverySpec, BackupScope, Entry, Gateway, ModelCleanup, Profile, Scope, Structured, entry,
    http_mcp_server_entries, is_zenpie_key, is_zenpie_url, jsonc_str_at, parse_jsonc,
};

fn settings(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        let resolved = gw.unique_resolved_models();
        if let Some(default_model) = resolved.first() {
            edits.push(entry(&["model", "name"], json!(default_model.id)));
        }
        edits.push(entry(
            &["security", "auth", "selectedType"],
            json!("gemini-api-key"),
        ));
    }
    edits.extend(http_mcp_server_entries(
        gw,
        gw.mcp_description.as_deref(),
        None,
    ));
    edits
}

const OWNED: &[&[&str]] = &[
    &["model", "name"],
    &["security", "auth", "selectedType"],
    &["mcpServers", "zenpie"],
];

fn is_zenpie_mcp(doc: &Value, gw: &Gateway) -> bool {
    let by_url = jsonc_str_at(doc, &["mcpServers", "zenpie", "url"])
        .is_some_and(|u| is_zenpie_url(u, &gw.mcp));
    let by_key = jsonc_str_at(doc, &["mcpServers", "zenpie", "headers", "Authorization"])
        .and_then(|h| h.strip_prefix("Bearer "))
        .is_some_and(|k| is_zenpie_key(k, gw.key.as_deref()));
    by_url || by_key
}

fn cleanup_settings(raw: &str, gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    if jsonc_str_at(&doc, &["security", "auth", "selectedType"]) != Some("gemini-api-key") {
        return Vec::new();
    }
    let model_is_zenpie = jsonc_str_at(&doc, &["model", "name"])
        .is_some_and(|m| m.contains('/') || gw.models.iter().any(|gm| gm == m));
    if model_is_zenpie || is_zenpie_mcp(&doc, gw) {
        vec![&["model", "name"], &["security", "auth", "selectedType"]]
    } else {
        Vec::new()
    }
}

const GEMINI_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.gemini/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.gemini/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
];

/// Gemini CLI 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-gemini-cli",
    agent_id: "gemini-cli",
    label: "Gemini CLI",
    short_label: Some("Gemini"),
    aliases: &["gemini", "gemini_cli"],
    binary: "gemini",
    auth_delivery: Some(AuthDeliverySpec {
        kind: "env_vars",
        agent_key_id: "gemini-cli",
        keychain: None,
        notice: "启动 Gemini CLI 时请设置 GOOGLE_GEMINI_BASE_URL（ZenPie 网关地址）与 GEMINI_API_KEY（ZenPie 密钥）以接管模型推理。",
    }),
    global: Scope {
        structured: &[Structured {
            path: "~/.gemini/settings.json",
            format: "jsonc",
            entries: settings,
            owned: OWNED,
        }],
        rules: Some("~/.gemini/GEMINI.md"),
        skills: Some("~/.gemini/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.gemini/settings.json",
            format: "jsonc",
            entries: settings,
            owned: OWNED,
        }],
        rules: Some("$WORKSPACE/GEMINI.md"),
        skills: Some("$WORKSPACE/.gemini/skills"),
    }),
    model_cleanups: GEMINI_CLEANUPS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn lists_agent_and_plans_sync_takeover_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "gemini-cli");
        assert_eq!(listed[0]["skills_dir"], "~/.gemini/skills");

        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_gem",
                "models": ["gemini-2.5-pro"]
            },
            "rules": "Follow ZenPie."
        });
        let merge = plan(&PROFILE, &input, false).expect("merge");
        let edits = merge["operations"][0]["edits"].as_array().unwrap();
        assert!(edits.contains(&json!({"keys": ["model", "name"], "value": "gemini-2.5-pro"})));
        assert!(
            edits
                .iter()
                .any(|e| e["keys"] == json!(["mcpServers", "zenpie"]))
        );

        let takeover_input = json!({
            "scope": "global",
            "mode": "full_takeover",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_gem",
                "models": ["gemini-2.5-pro"]
            }
        });
        let takeover = plan(&PROFILE, &takeover_input, false).expect("takeover");
        assert!(
            takeover["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["keys"] == json!(["mcpServers"]))
        );

        let unsync = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        let unsync_edits = unsync["operations"][0]["edits"].as_array().unwrap();
        assert!(unsync_edits.contains(&json!({"keys": ["mcpServers", "zenpie"]})));

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let cleaned = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"model":{"name":"zenmux/gemini-2.5-pro"},"security":{"auth":{"selectedType":"gemini-api-key"}}}"#
                    .into(),
            ))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"],
            json!([{"keys": ["model", "name"]}, {"keys": ["security", "auth", "selectedType"]}])
        );
        let own_api_key = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"model":{"name":"gemini-2.5-pro"},"security":{"auth":{"selectedType":"gemini-api-key"}}}"#
                    .into(),
            ))
        })
        .unwrap();
        assert!(
            own_api_key["operations"]
                .as_array()
                .unwrap()
                .iter()
                .all(|op| op["kind"] != "edit_structured")
        );
        let oauth = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"model":{"name":"gemini-2.5-pro"},"security":{"auth":{"selectedType":"oauth-personal"}}}"#
                    .into(),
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
