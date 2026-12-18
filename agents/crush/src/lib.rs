//! `agent-crush`：Charm Crush CLI 接入（Plan-Only）。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, ModelCleanup, Profile, Scope, Structured, clamp_token_limits,
    entry, jsonc_has_path, jsonc_str_at, parse_jsonc,
};

const CRUSH_DEFAULT_MAX_TOKENS: u64 = 16_384;

fn crush_config(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        let resolved = gw.unique_resolved_models();
        let models: Vec<Value> = resolved
            .iter()
            .map(|m| {
                let (ctx, out) =
                    clamp_token_limits(m.max_tokens, m.max_output_tokens, CRUSH_DEFAULT_MAX_TOKENS);
                json!({
                    "id": m.id,
                    "name": m.label,
                    "context_window": ctx.unwrap_or(128_000),
                    "default_max_tokens": out.unwrap_or(CRUSH_DEFAULT_MAX_TOKENS),
                })
            })
            .collect();
        let mut provider = json!({
            "name": "ZenPie",
            "type": "openai-compat",
            "base_url": gw.v1,
            "models": models,
        });
        if let Some(k) = &gw.key {
            provider["api_key"] = json!(k);
        }
        if gw.full_takeover {
            edits.push(entry(&["providers"], json!({ "zenpie": provider })));
        } else {
            edits.push(entry(&["providers", "zenpie"], provider));
        }
        if let Some(first) = resolved.first() {
            let sel = json!({ "model": first.id, "provider": "zenpie" });
            edits.push(entry(&["models", "large"], sel.clone()));
            edits.push(entry(&["models", "small"], sel));
        }
    }
    if gw.sync_mcp {
        let mut server = json!({
            "type": "http",
            "url": gw.mcp,
        });
        if let Some(b) = gw.bearer() {
            server["headers"] = json!({ "Authorization": b });
        }
        if gw.full_takeover {
            edits.push(entry(&["mcp"], json!({ "zenpie": server })));
        } else {
            edits.push(entry(&["mcp", "zenpie"], server));
        }
    }
    edits
}

const OWNED: &[&[&str]] = &[
    &["providers", "zenpie"],
    &["models", "large"],
    &["models", "small"],
    &["mcp", "zenpie"],
];

fn cleanup_crush(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let mut keys: Vec<&'static [&'static str]> = Vec::new();
    if jsonc_has_path(&doc, &["providers", "zenpie"]) {
        keys.push(&["providers", "zenpie"]);
    }
    if jsonc_str_at(&doc, &["models", "large", "provider"]) == Some("zenpie") {
        keys.push(&["models", "large"]);
    }
    if jsonc_str_at(&doc, &["models", "small", "provider"]) == Some("zenpie") {
        keys.push(&["models", "small"]);
    }
    keys
}

const CRUSH_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.config/crush/crush.json",
        format: "jsonc",
        keys_to_remove: cleanup_crush,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.crush.json",
        format: "jsonc",
        keys_to_remove: cleanup_crush,
    },
];

/// Charm Crush 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-crush",
    agent_id: "crush",
    label: "Crush",
    short_label: Some("Crush"),
    aliases: &["charm-crush", "crush-cli"],
    binary: "crush",
    global: Scope {
        structured: &[Structured {
            path: "~/.config/crush/crush.json",
            format: "jsonc",
            entries: crush_config,
            owned: OWNED,
        }],
        rules: Some("~/.config/crush/CRUSH.md"),
        skills: Some("~/.config/crush/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.crush.json",
            format: "jsonc",
            entries: crush_config,
            owned: OWNED,
        }],
        rules: Some("$WORKSPACE/CRUSH.md"),
        skills: None,
    }),
    model_cleanups: CRUSH_CLEANUPS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn plans_crush_sync_takeover_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "crush");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_cr",
                    "models": ["claude-sonnet-4"]
                }
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.config/crush/crush.json");

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_cr",
                    "models": ["claude-sonnet-4"]
                }
            }),
            false,
        )
        .expect("takeover");
        let edits = tk["operations"][0]["edits"].as_array().unwrap();
        assert!(edits.iter().any(|e| e["keys"] == json!(["providers"])));
        assert!(edits.iter().any(|e| e["keys"] == json!(["mcp"])));

        let un = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        assert!(
            un["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .contains(&json!({"keys": ["mcp", "zenpie"]}))
        );

        let off = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let cleaned = zenpie_plugins_kit::agent::plan_with_reader(&PROFILE, &off, false, |_| {
            Ok(Some(
                r#"{"providers":{"zenpie":{}},"models":{"large":{"provider":"zenpie"},"small":{"provider":"anthropic"}}}"#
                    .into(),
            ))
        })
        .unwrap();
        assert_eq!(
            cleaned["operations"][0]["edits"],
            json!([{"keys": ["providers", "zenpie"]}, {"keys": ["models", "large"]}])
        );
    }
}
