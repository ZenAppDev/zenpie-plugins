//! `agent-dsh`：Dsh 接入（Plan-Only）。
//!
//! - `config.toml`：`[providers.zenpie]` 指向网关 `/v1`（带模型列表），`[mcp_servers.zenpie]` 指向网关 `/mcp`；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut v = Vec::new();
    if gw.sync_models {
        if gw.full_takeover {
            v.push(entry(&["providers"], Value::Null));
        }
        v.push(entry(&["providers", "zenpie", "base_url"], json!(gw.v1)));
        v.push(entry(&["providers", "zenpie", "models"], json!(gw.models)));
        if let Some(k) = &gw.key {
            v.push(entry(&["providers", "zenpie", "api_key"], json!(k)));
        }
    }
    if gw.sync_mcp {
        if gw.full_takeover {
            v.push(entry(&["mcp_servers"], Value::Null));
        }
        v.push(entry(&["mcp_servers", "zenpie", "url"], json!(gw.mcp)));
    }
    v
}

const OWNED: &[&[&str]] = &[&["providers", "zenpie"], &["mcp_servers", "zenpie"]];

/// Dsh 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-dsh",
    agent_id: "dsh",
    label: "Dsh",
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
};

zenpie_plugins_kit::agent_plugin!(PROFILE);
