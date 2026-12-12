//! `agent-claude`：Claude Code 接入（Plan-Only）。
//!
//! - `~/.claude.json` / `$WORKSPACE/.mcp.json`：`mcpServers.zenpie` 指向网关 `/mcp`（HTTP）；
//! - `settings.json`：`env.ANTHROPIC_BASE_URL` 指向网关根地址（网关提供 `/v1/messages`），
//!   `env.ANTHROPIC_AUTH_TOKEN` 为按 Agent 收窄的 API Key；
//! - `CLAUDE.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn mcp(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_mcp {
        return Vec::new();
    }
    let mut server = json!({"type": "http", "url": gw.mcp});
    if let Some(b) = gw.bearer() {
        server["headers"] = json!({"Authorization": b});
    }
    if gw.full_takeover {
        vec![entry(&["mcpServers"], json!({"zenpie": server}))]
    } else {
        vec![entry(&["mcpServers", "zenpie"], server)]
    }
}

fn settings(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let mut v = vec![entry(&["env", "ANTHROPIC_BASE_URL"], json!(gw.base))];
    if let Some(k) = &gw.key {
        v.push(entry(&["env", "ANTHROPIC_AUTH_TOKEN"], json!(k)));
    }
    if let Some(m) = gw.models.first() {
        v.push(entry(&["env", "ANTHROPIC_MODEL"], json!(m)));
    }
    if let Some(effort) = &gw.reasoning_effort {
        let norm = effort.trim().to_ascii_lowercase();
        if matches!(norm.as_str(), "off" | "none") {
            // Claude Code rejects `effortLevel: "off"` / `"none"`; disable thinking via
            // `alwaysThinkingEnabled: false` and clear effort keys.
            v.push(entry(&["alwaysThinkingEnabled"], json!(false)));
            v.push(entry(&["effortLevel"], Value::Null));
            v.push(entry(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], Value::Null));
        } else if norm == "max" {
            // Claude Code `settings.json` rejects `effortLevel: "max"`, so `max` goes through env.
            v.push(entry(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], json!("max")));
            v.push(entry(&["effortLevel"], Value::Null));
            v.push(entry(&["alwaysThinkingEnabled"], Value::Null));
        } else if !norm.is_empty() {
            v.push(entry(&["effortLevel"], json!(norm)));
            v.push(entry(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], Value::Null));
            v.push(entry(&["alwaysThinkingEnabled"], Value::Null));
        }
    }
    v
}

const MCP_OWNED: &[&[&str]] = &[&["mcpServers", "zenpie"]];
const ENV_OWNED: &[&[&str]] = &[
    &["env", "ANTHROPIC_BASE_URL"],
    &["env", "ANTHROPIC_AUTH_TOKEN"],
    &["env", "ANTHROPIC_MODEL"],
    &["env", "CLAUDE_CODE_EFFORT_LEVEL"],
    &["effortLevel"],
    &["alwaysThinkingEnabled"],
];

/// Claude Code 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-claude",
    agent_id: "claude",
    label: "Claude Code",
    short_label: Some("Claude"),
    aliases: &["claude-code", "claude_code"],
    binary: "claude",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.claude.json",
                format: "jsonc",
                entries: mcp,
                owned: MCP_OWNED,
            },
            Structured {
                path: "~/.claude/settings.json",
                format: "jsonc",
                entries: settings,
                owned: ENV_OWNED,
            },
        ],
        rules: Some("~/.claude/CLAUDE.md"),
        skills: Some("~/.claude/skills"),
    },
    workspace: Some(Scope {
        structured: &[
            Structured {
                path: "$WORKSPACE/.mcp.json",
                format: "jsonc",
                entries: mcp,
                owned: MCP_OWNED,
            },
            Structured {
                path: "$WORKSPACE/.claude/settings.json",
                format: "jsonc",
                entries: settings,
                owned: ENV_OWNED,
            },
        ],
        rules: Some("$WORKSPACE/CLAUDE.md"),
        skills: Some("$WORKSPACE/.claude/skills"),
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
        assert_eq!(agents[0]["id"], "claude");
        assert_eq!(agents[0]["label"], "Claude Code");
        assert_eq!(agents[0]["short_label"], "Claude");
        assert_eq!(agents[0]["aliases"], json!(["claude-code", "claude_code"]));
        assert_eq!(agents[0]["skills_dir"], "~/.claude/skills");
    }

    #[test]
    fn syncs_effort_level_via_settings_or_env_for_max() {
        // Without reasoning_effort: backward-compatible, omits effort keys.
        let legacy = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_c",
                    "models": ["claude-sonnet-4"]
                }
            }),
            false,
        )
        .expect("legacy claude plan");
        let legacy_edits = legacy["operations"][1]["edits"].as_array().expect("edits");
        assert!(
            !legacy_edits
                .iter()
                .any(|e| e["keys"] == json!(["effortLevel"]))
        );
        assert!(
            !legacy_edits
                .iter()
                .any(|e| e["keys"] == json!(["env", "CLAUDE_CODE_EFFORT_LEVEL"]))
        );

        // low / medium / high / xhigh -> top-level effortLevel
        let high = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "models": ["claude-sonnet-4"],
                    "reasoning_effort": "high"
                }
            }),
            false,
        )
        .expect("high claude plan");
        let high_edits = high["operations"][1]["edits"].as_array().expect("edits");
        assert!(high_edits.contains(&json!({"keys": ["effortLevel"], "value": "high"})));
        assert!(high_edits.contains(&json!({
            "keys": ["env", "CLAUDE_CODE_EFFORT_LEVEL"],
            "value": null
        })));

        // max -> env.CLAUDE_CODE_EFFORT_LEVEL
        let max_plan = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "models": ["claude-opus-4"],
                    "reasoning_effort": "max"
                }
            }),
            false,
        )
        .expect("max claude plan");
        let max_edits = max_plan["operations"][1]["edits"]
            .as_array()
            .expect("edits");
        assert!(max_edits.contains(&json!({
            "keys": ["env", "CLAUDE_CODE_EFFORT_LEVEL"],
            "value": "max"
        })));
        assert!(max_edits.contains(&json!({"keys": ["effortLevel"], "value": null})));
        assert!(max_edits.contains(&json!({"keys": ["alwaysThinkingEnabled"], "value": null})));

        // off / none -> alwaysThinkingEnabled: false and clears effortLevel/env
        for disabled in ["off", "none"] {
            let off_plan = plan(
                &PROFILE,
                &json!({
                    "scope": "global",
                    "gateway": {
                        "base_url": "http://127.0.0.1:3625",
                        "models": ["claude-opus-4-7"],
                        "reasoning_effort": disabled
                    }
                }),
                false,
            )
            .expect("off claude plan");
            let off_edits = off_plan["operations"][1]["edits"]
                .as_array()
                .expect("edits");
            assert!(off_edits.contains(&json!({
                "keys": ["alwaysThinkingEnabled"],
                "value": false
            })));
            assert!(off_edits.contains(&json!({"keys": ["effortLevel"], "value": null})));
            assert!(off_edits.contains(&json!({
                "keys": ["env", "CLAUDE_CODE_EFFORT_LEVEL"],
                "value": null
            })));
        }
    }
}
