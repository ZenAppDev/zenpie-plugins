//! `agent-opencode`：OpenCode 接入（Plan-Only）。
//!
//! - `opencode.json`：`provider.zenpie`（OpenAI 兼容，指向网关 `/v1`）与 `mcp.zenpie`（远程 MCP）；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut options = json!({"baseURL": gw.v1});
    if let Some(k) = &gw.key {
        options["apiKey"] = json!(k);
    }
    let models: Map<String, Value> = gw.models.iter().map(|m| (m.clone(), json!({}))).collect();
    let mut mcp = json!({"type": "remote", "url": gw.mcp, "enabled": true});
    if let Some(b) = gw.bearer() {
        mcp["headers"] = json!({"Authorization": b});
    }
    vec![
        entry(
            &["provider", "zenpie"],
            json!({
                "npm": "@ai-sdk/openai-compatible",
                "name": "ZenPie",
                "options": options,
                "models": models,
            }),
        ),
        entry(&["mcp", "zenpie"], mcp),
    ]
}

const OWNED: &[&[&str]] = &[&["provider", "zenpie"], &["mcp", "zenpie"]];

/// OpenCode 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-opencode",
    agent_id: "opencode",
    label: "OpenCode",
    binary: "opencode",
    global: Scope {
        structured: &[Structured {
            path: "$CONFIG_DIR/opencode/opencode.json",
            format: "jsonc",
            entries: config,
            owned: OWNED,
        }],
        rules: Some("$CONFIG_DIR/opencode/AGENTS.md"),
        skills: Some("$CONFIG_DIR/opencode/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/opencode.json",
            format: "jsonc",
            entries: config,
            owned: OWNED,
        }],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.opencode/skills"),
    }),
};

zenpie_plugins_kit::agent_plugin!(PROFILE);
