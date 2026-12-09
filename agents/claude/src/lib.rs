//! `agent-claude`：Claude Code 接入（Plan-Only）。
//!
//! - `~/.claude.json` / `$WORKSPACE/.mcp.json`：`mcpServers.zenpie` 指向网关 `/mcp`（HTTP）；
//! - `settings.json`：`env.ANTHROPIC_BASE_URL` 指向网关根地址（网关提供 `/v1/messages`），
//!   `env.ANTHROPIC_AUTH_TOKEN` 为按 Agent 收窄的 API Key；
//! - `CLAUDE.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::json;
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
    v
}

const MCP_OWNED: &[&[&str]] = &[&["mcpServers", "zenpie"]];
const ENV_OWNED: &[&[&str]] = &[
    &["env", "ANTHROPIC_BASE_URL"],
    &["env", "ANTHROPIC_AUTH_TOKEN"],
    &["env", "ANTHROPIC_MODEL"],
];

/// Claude Code 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-claude",
    agent_id: "claude",
    label: "Claude Code",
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
