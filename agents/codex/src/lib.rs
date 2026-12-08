//! `agent-codex`：Codex CLI 接入（Plan-Only，只输出 `SyncPlan`，落盘由宿主执行）。
//!
//! - `config.toml`：`[model_providers.zenpie]` 指向网关 `/v1`，`[profiles.zenpie]` 选用它
//!   （不改用户的默认 provider），`[mcp_servers.zenpie]` 指向网关 `/mcp`；
//! - `AGENTS.md`：本插件的受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::json;
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut v = vec![
        entry(&["model_providers", "zenpie", "name"], json!("ZenPie")),
        entry(&["model_providers", "zenpie", "base_url"], json!(gw.v1)),
        entry(&["model_providers", "zenpie", "wire_api"], json!("chat")),
        entry(&["profiles", "zenpie", "model_provider"], json!("zenpie")),
        entry(&["mcp_servers", "zenpie", "url"], json!(gw.mcp)),
    ];
    if let Some(m) = gw.models.first() {
        v.push(entry(&["profiles", "zenpie", "model"], json!(m)));
    }
    if let Some(b) = gw.bearer() {
        v.push(entry(
            &["model_providers", "zenpie", "http_headers"],
            json!({"Authorization": b}),
        ));
        v.push(entry(
            &["mcp_servers", "zenpie", "http_headers"],
            json!({"Authorization": b}),
        ));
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
