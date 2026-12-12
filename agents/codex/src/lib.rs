//! `agent-codex`：Codex CLI 接入（Plan-Only，只输出 `SyncPlan`，落盘由宿主执行）。
//!
//! - `config.toml`：`[model_providers.zenpie]` 指向网关 `/v1`，`[profiles.zenpie]` 选用它
//!   （不改用户的默认 provider），`[mcp_servers.zenpie]` 指向网关 `/mcp`；
//! - `AGENTS.md`：本插件的受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut v = Vec::new();
    if gw.sync_models {
        if gw.full_takeover {
            // 先删除旧 [model_providers] 表再重建标准 TOML 表，避免 Table/InlineTable 冲突
            v.push(entry(&["model_providers"], Value::Null));
            v.push(entry(&["model_provider"], json!("zenpie")));
            if let Some(m) = gw.models.first() {
                v.push(entry(&["model"], json!(m)));
            }
            if let Some(effort) = &gw.reasoning_effort {
                v.push(entry(&["model_reasoning_effort"], json!(effort)));
            }
        }
        v.push(entry(
            &["model_providers", "zenpie", "name"],
            json!("ZenPie"),
        ));
        v.push(entry(
            &["model_providers", "zenpie", "base_url"],
            json!(gw.v1),
        ));
        v.push(entry(
            &["model_providers", "zenpie", "wire_api"],
            json!("chat"),
        ));
        v.push(entry(
            &["profiles", "zenpie", "model_provider"],
            json!("zenpie"),
        ));
        if let Some(m) = gw.models.first() {
            v.push(entry(&["profiles", "zenpie", "model"], json!(m)));
        }
        if let Some(effort) = &gw.reasoning_effort {
            v.push(entry(
                &["profiles", "zenpie", "model_reasoning_effort"],
                json!(effort),
            ));
        }
        if let Some(b) = gw.bearer() {
            v.push(entry(
                &["model_providers", "zenpie", "http_headers"],
                json!({"Authorization": b}),
            ));
        }
    }
    if gw.sync_mcp {
        if gw.full_takeover {
            v.push(entry(&["mcp_servers"], Value::Null));
        }
        v.push(entry(&["mcp_servers", "zenpie", "url"], json!(gw.mcp)));
        if let Some(b) = gw.bearer() {
            v.push(entry(
                &["mcp_servers", "zenpie", "http_headers"],
                json!({"Authorization": b}),
            ));
        }
    }
    v
}

const OWNED: &[&[&str]] = &[
    &["model_providers", "zenpie"],
    &["profiles", "zenpie"],
    &["mcp_servers", "zenpie"],
];

/// Codex CLI 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-codex",
    agent_id: "codex",
    label: "Codex CLI",
    short_label: Some("Codex"),
    aliases: &["codex-cli", "codex_cli", "openai-codex"],
    binary: "codex",
    global: Scope {
        structured: &[Structured {
            path: "~/.codex/config.toml",
            format: "toml",
            entries: config,
            owned: OWNED,
        }],
        rules: Some("~/.codex/AGENTS.md"),
        skills: Some("~/.codex/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.codex/config.toml",
            format: "toml",
            entries: config,
            owned: OWNED,
        }],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.codex/skills"),
    }),
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    use super::PROFILE;

    #[test]
    fn list_agents_exports_metadata_and_skills_dir() {
        let agents = list_agents(&PROFILE);
        assert_eq!(agents[0]["id"], "codex");
        assert_eq!(agents[0]["label"], "Codex CLI");
        assert_eq!(agents[0]["short_label"], "Codex");
        assert_eq!(
            agents[0]["aliases"],
            json!(["codex-cli", "codex_cli", "openai-codex"])
        );
        assert_eq!(agents[0]["skills_dir"], "~/.codex/skills");
    }

    #[test]
    fn writes_model_reasoning_effort_in_profile_and_full_takeover() {
        let legacy = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "models": ["gpt-5"]
                }
            }),
            false,
        )
        .expect("legacy codex plan");
        let legacy_edits = legacy["operations"][0]["edits"].as_array().expect("edits");
        assert!(
            !legacy_edits
                .iter()
                .any(|e| e["keys"] == json!(["profiles", "zenpie", "model_reasoning_effort"]))
        );

        let merge = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "models": ["gpt-5"],
                    "reasoning_effort": "high"
                }
            }),
            false,
        )
        .expect("merge codex plan");
        let merge_edits = merge["operations"][0]["edits"].as_array().expect("edits");
        assert!(merge_edits.contains(&json!({
            "keys": ["profiles", "zenpie", "model_reasoning_effort"],
            "value": "high"
        })));
        assert!(
            !merge_edits
                .iter()
                .any(|e| e["keys"] == json!(["model_reasoning_effort"]))
        );

        let takeover = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "models": ["gpt-5"],
                    "reasoning_effort": "xhigh"
                }
            }),
            false,
        )
        .expect("takeover codex plan");
        let takeover_edits = takeover["operations"][0]["edits"]
            .as_array()
            .expect("edits");
        assert!(takeover_edits.contains(&json!({
            "keys": ["model_reasoning_effort"],
            "value": "xhigh"
        })));
        assert!(takeover_edits.contains(&json!({
            "keys": ["profiles", "zenpie", "model_reasoning_effort"],
            "value": "xhigh"
        })));
    }
}
