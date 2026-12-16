//! `agent-claude`：Claude Code 接入（Plan-Only）。
//!
//! - `~/.claude.json`：`mcpServers.zenpie` 指向网关 `/mcp`（HTTP），并在同步模型时写入
//!   `hasCompletedOnboarding: true`（取消接管时不删除，避免回退登录引导）；
//! - `$WORKSPACE/.mcp.json`：工作区级 `mcpServers.zenpie`；
//! - `settings.json`：写入顶层 `model`（清理 `env.ANTHROPIC_MODEL` 以保证 `/model` 切换可用）、
//!   `env.ANTHROPIC_BASE_URL`、`env.ANTHROPIC_AUTH_TOKEN`、各档位默认模型与子代理环境变量、
//!   `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = "1"` 及思考强度（同步镜像 `modelSettings.<model>.effortLevel`）；
//! - `CLAUDE.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, MCP_SERVERS_OWNED, ModelCleanup, Profile, Scope, Structured,
    entry, http_mcp_server_entries, is_zenpie_key, is_zenpie_url, jsonc_str_at, parse_jsonc,
};

fn pick_tier_model<'a>(models: &'a [String], keyword: &str, fallback: &'a str) -> &'a str {
    models
        .iter()
        .find(|m| m.to_ascii_lowercase().contains(keyword))
        .map(String::as_str)
        .unwrap_or(fallback)
}

fn settings(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let mut v = vec![
        entry(&["env", "ANTHROPIC_BASE_URL"], json!(gw.base)),
        entry(
            &["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"],
            json!("1"),
        ),
        // 清理 env.ANTHROPIC_MODEL，改由顶层 "model" 写入，确保 Claude Code `/model` 切换生效
        entry(&["env", "ANTHROPIC_MODEL"], Value::Null),
    ];
    if let Some(k) = &gw.key {
        v.push(entry(&["env", "ANTHROPIC_AUTH_TOKEN"], json!(k)));
    }
    if gw.full_takeover {
        v.push(entry(&["env", "ANTHROPIC_API_KEY"], Value::Null));
        v.push(entry(&["env", "CLAUDE_CODE_USE_BEDROCK"], Value::Null));
        v.push(entry(&["env", "CLAUDE_CODE_USE_VERTEX"], Value::Null));
        v.push(entry(&["env", "CLAUDE_CODE_USE_FOUNDRY"], Value::Null));
    }
    let primary_model = gw.models.first().map(String::as_str);
    if let Some(m) = primary_model {
        let opus = pick_tier_model(&gw.models, "opus", m);
        let sonnet = pick_tier_model(&gw.models, "sonnet", m);
        let haiku = pick_tier_model(&gw.models, "haiku", m);
        v.push(entry(&["model"], json!(m)));
        v.push(entry(&["env", "ANTHROPIC_DEFAULT_OPUS_MODEL"], json!(opus)));
        v.push(entry(
            &["env", "ANTHROPIC_DEFAULT_SONNET_MODEL"],
            json!(sonnet),
        ));
        v.push(entry(
            &["env", "ANTHROPIC_DEFAULT_HAIKU_MODEL"],
            json!(haiku),
        ));
        v.push(entry(&["env", "ANTHROPIC_SMALL_FAST_MODEL"], json!(haiku)));
        v.push(entry(&["env", "CLAUDE_CODE_SUBAGENT_MODEL"], json!(sonnet)));
    }
    if let Some(effort) = &gw.reasoning_effort {
        let norm = effort.trim().to_ascii_lowercase();
        if matches!(norm.as_str(), "off" | "none") {
            // Claude Code rejects `effortLevel: "off"` / `"none"`; disable thinking via
            // `alwaysThinkingEnabled: false` and clear effort keys.
            v.push(entry(&["alwaysThinkingEnabled"], json!(false)));
            v.push(entry(&["effortLevel"], Value::Null));
            v.push(entry(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], Value::Null));
            v.push(entry(&["modelSettings"], Value::Null));
        } else if norm == "max" {
            // Claude Code `settings.json` rejects `effortLevel: "max"`, so `max` goes through env + modelSettings.
            v.push(entry(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], json!("max")));
            v.push(entry(&["effortLevel"], Value::Null));
            v.push(entry(&["alwaysThinkingEnabled"], Value::Null));
            if let Some(m) = primary_model {
                v.push(entry(
                    &["modelSettings"],
                    json!({ m: { "effortLevel": "max" } }),
                ));
            }
        } else if !norm.is_empty() {
            v.push(entry(&["effortLevel"], json!(norm)));
            v.push(entry(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], Value::Null));
            v.push(entry(&["alwaysThinkingEnabled"], Value::Null));
            if let Some(m) = primary_model {
                v.push(entry(
                    &["modelSettings"],
                    json!({ m: { "effortLevel": norm } }),
                ));
            }
        }
    }
    v
}

fn claude_global_json(gw: &Gateway) -> Vec<Entry> {
    let mut v = http_mcp_server_entries(gw, None, None);
    if gw.sync_models {
        v.push(entry(&["hasCompletedOnboarding"], json!(true)));
    }
    v
}

fn workspace_mcp(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, None, None)
}

const ENV_OWNED: &[&[&str]] = &[
    &["model"],
    &["env", "ANTHROPIC_BASE_URL"],
    &["env", "ANTHROPIC_AUTH_TOKEN"],
    &["env", "ANTHROPIC_MODEL"],
    &["env", "ANTHROPIC_DEFAULT_OPUS_MODEL"],
    &["env", "ANTHROPIC_DEFAULT_SONNET_MODEL"],
    &["env", "ANTHROPIC_DEFAULT_HAIKU_MODEL"],
    &["env", "ANTHROPIC_SMALL_FAST_MODEL"],
    &["env", "CLAUDE_CODE_SUBAGENT_MODEL"],
    &["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"],
    &["env", "CLAUDE_CODE_EFFORT_LEVEL"],
    &["effortLevel"],
    &["alwaysThinkingEnabled"],
    &["modelSettings"],
];

fn cleanup_settings(raw: &str, gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let by_url = jsonc_str_at(&doc, &["env", "ANTHROPIC_BASE_URL"])
        .is_some_and(|u| is_zenpie_url(u, &gw.base));
    let by_key = jsonc_str_at(&doc, &["env", "ANTHROPIC_AUTH_TOKEN"])
        .is_some_and(|k| is_zenpie_key(k, gw.key.as_deref()));
    if by_url || by_key {
        ENV_OWNED.to_vec()
    } else {
        Vec::new()
    }
}

const CLAUDE_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.claude/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.claude/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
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
                entries: claude_global_json,
                owned: MCP_SERVERS_OWNED,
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
                entries: workspace_mcp,
                owned: MCP_SERVERS_OWNED,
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
    model_cleanups: CLAUDE_CLEANUPS,
    ..Profile::DEFAULTS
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
    fn syncs_onboarding_top_level_model_tiers_and_effort_levels() {
        let base = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_c",
                    "models": ["gpt-5.4", "claude-haiku-4-5"]
                }
            }),
            false,
        )
        .expect("base claude plan");
        let global_json_edits = base["operations"][0]["edits"].as_array().expect("edits");
        assert!(global_json_edits.contains(&json!({
            "keys": ["hasCompletedOnboarding"],
            "value": true
        })));
        let settings_edits = base["operations"][1]["edits"].as_array().expect("edits");
        assert!(settings_edits.contains(&json!({"keys": ["model"], "value": "gpt-5.4"})));
        assert!(
            settings_edits.contains(&json!({"keys": ["env", "ANTHROPIC_MODEL"], "value": null}))
        );
        assert!(settings_edits.contains(&json!({
            "keys": ["env", "ANTHROPIC_DEFAULT_OPUS_MODEL"],
            "value": "gpt-5.4"
        })));
        assert!(settings_edits.contains(&json!({
            "keys": ["env", "ANTHROPIC_DEFAULT_HAIKU_MODEL"],
            "value": "claude-haiku-4-5"
        })));
        assert!(settings_edits.contains(&json!({
            "keys": ["env", "ANTHROPIC_SMALL_FAST_MODEL"],
            "value": "claude-haiku-4-5"
        })));
        assert!(settings_edits.contains(&json!({
            "keys": ["env", "CLAUDE_CODE_SUBAGENT_MODEL"],
            "value": "gpt-5.4"
        })));
        assert!(settings_edits.contains(&json!({
            "keys": ["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"],
            "value": "1"
        })));
        assert!(
            !settings_edits
                .iter()
                .any(|e| e["keys"] == json!(["effortLevel"]))
        );

        // low / medium / high / xhigh -> top-level effortLevel + modelSettings.<model>.effortLevel
        let high = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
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
            "keys": ["modelSettings"],
            "value": { "claude-sonnet-4": { "effortLevel": "high" } }
        })));
        assert!(high_edits.contains(&json!({"keys": ["env", "ANTHROPIC_API_KEY"], "value": null})));
        assert!(high_edits.contains(&json!({
            "keys": ["env", "CLAUDE_CODE_USE_BEDROCK"],
            "value": null
        })));

        // max -> env.CLAUDE_CODE_EFFORT_LEVEL + modelSettings.<model>.effortLevel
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
        assert!(max_edits.contains(&json!({
            "keys": ["modelSettings"],
            "value": { "claude-opus-4": { "effortLevel": "max" } }
        })));
        assert!(max_edits.contains(&json!({"keys": ["effortLevel"], "value": null})));

        // off / none -> alwaysThinkingEnabled: false and clears effortLevel/env/modelSettings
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
            assert!(off_edits.contains(&json!({
                "keys": ["modelSettings"],
                "value": null
            })));
        }

        // unsync leaves hasCompletedOnboarding intact in ~/.claude.json
        let unsync = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        let unsync_global = unsync["operations"][0]["edits"].as_array().expect("edits");
        assert!(
            !unsync_global
                .iter()
                .any(|e| e["keys"] == json!(["hasCompletedOnboarding"]))
        );
    }

    #[test]
    fn disabling_sync_models_cleans_only_zenpie_owned_claude_settings() {
        use zenpie_plugins_kit::agent::plan_with_reader;
        let input = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "zpk_c"}
        });
        let zenpie_cfg = r#"{"model":"gpt-5.4","env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3625","ANTHROPIC_AUTH_TOKEN":"zpk_c"}}"#;
        let cleaned = plan_with_reader(&PROFILE, &input, false, |p| {
            Ok((p == "~/.claude/settings.json").then(|| zenpie_cfg.to_string()))
        })
        .expect("cleaned");
        assert_eq!(cleaned["operations"][0]["path"], "~/.claude/settings.json");
        assert!(
            cleaned["operations"][0]["edits"]
                .as_array()
                .unwrap()
                .contains(&json!({"keys": ["env", "ANTHROPIC_BASE_URL"]}))
        );

        let official_cfg = r#"{"model":"claude-opus-4-6"}"#;
        let untouched = plan_with_reader(&PROFILE, &input, false, |p| {
            Ok((p == "~/.claude/settings.json").then(|| official_cfg.to_string()))
        })
        .expect("untouched");
        assert!(untouched["operations"].as_array().unwrap().is_empty());
    }
}
