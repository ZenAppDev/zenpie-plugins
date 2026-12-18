//! `agent-kimi-cli`：Moonshot Kimi CLI 接入（Plan-Only）。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, ModelCleanup, Profile, Scope, Structured, entry, toml_has_table,
    toml_top_string,
};

fn kimi_toml(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        let mut prov = json!({
            "type": "openai_legacy",
            "base_url": gw.v1,
        });
        if let Some(k) = &gw.key {
            prov["api_key"] = json!(k);
        }
        if gw.full_takeover {
            edits.push(entry(&["providers"], json!({ "zenpie": prov })));
        } else {
            edits.push(entry(&["providers", "zenpie"], prov));
        }

        let resolved = gw.unique_resolved_models();
        let mut models_map = Map::new();
        for m in &resolved {
            let mut item = json!({
                "provider": "zenpie",
                "model": m.id,
            });
            if let Some(ctx) = m.max_tokens {
                item["max_context_size"] = json!(ctx);
            }
            models_map.insert(format!("zenpie/{}", m.id), item);
        }
        if !models_map.is_empty() {
            edits.push(entry(&["models"], Value::Object(models_map)));
        }
        if let Some(first) = resolved.first() {
            edits.push(entry(
                &["default_model"],
                json!(format!("zenpie/{}", first.id)),
            ));
        }
    }
    if gw.sync_mcp {
        let mut srv = json!({
            "type": "http",
            "url": gw.mcp,
        });
        if let Some(b) = gw.bearer() {
            srv["headers"] = json!({ "Authorization": b });
        }
        if gw.full_takeover {
            edits.push(entry(&["mcp", "servers"], json!({ "zenpie": srv })));
        } else {
            edits.push(entry(&["mcp", "servers", "zenpie"], srv));
        }
    }
    edits
}

const OWNED: &[&[&str]] = &[
    &["providers", "zenpie"],
    &["default_model"],
    &["mcp", "servers", "zenpie"],
];

fn cleanup_toml(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    let mut keys: Vec<&'static [&'static str]> = Vec::new();
    if toml_has_table(raw, "providers.zenpie") {
        keys.push(&["providers", "zenpie"]);
    }
    if toml_top_string(raw, "default_model").is_some_and(|m| m.starts_with("zenpie/")) {
        keys.push(&["default_model"]);
    }
    keys
}

const KIMI_CLEANUPS: &[ModelCleanup] = &[ModelCleanup {
    scope: BackupScope::Global,
    path: "~/.kimi/config.toml",
    format: "toml",
    keys_to_remove: cleanup_toml,
}];

/// Kimi CLI 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-kimi-cli",
    agent_id: "kimi-cli",
    label: "Kimi CLI",
    short_label: Some("Kimi"),
    aliases: &["kimi", "kimi-code", "kimi_cli"],
    binary: "kimi",
    global: Scope {
        structured: &[Structured {
            path: "~/.kimi/config.toml",
            format: "toml",
            entries: kimi_toml,
            owned: OWNED,
        }],
        rules: Some("~/.kimi/AGENTS.md"),
        skills: Some("~/.kimi/skills"),
    },
    workspace: None,
    model_cleanups: KIMI_CLEANUPS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn plans_kimi_toml_sync_takeover_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "kimi-cli");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_km",
                    "models": ["kimi-k2-thinking"]
                }
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.kimi/config.toml");
        assert_eq!(p["operations"][0]["format"], "toml");

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_km",
                    "models": ["kimi-k2-thinking"]
                }
            }),
            false,
        )
        .expect("takeover");
        assert!(
            tk["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["keys"] == json!(["providers"]))
        );

        let un = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        assert!(
            un["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .contains(&json!({"keys": ["providers", "zenpie"]}))
        );

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let cleaned = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some("default_model = \"zenpie/kimi-k2\"\n[providers.zenpie]\nbase_url = \"http://127.0.0.1:3625/v1\"\n".into()))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"],
            json!([{"keys": ["providers", "zenpie"]}, {"keys": ["default_model"]}])
        );
        let own = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some("default_model = \"kimi-k2\"\n".into()))
        })
        .unwrap();
        assert!(own["operations"].as_array().unwrap().is_empty());
    }
}
