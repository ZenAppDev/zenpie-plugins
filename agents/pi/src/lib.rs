//! `agent-pi`：Pi Agent 接入（Plan-Only）。
//!
//! - `models.json`：`providers.zenpie`（OpenAI 兼容，指向网关 `/v1`，带模型目录）；
//! - `settings.json`：`defaultProvider = "zenpie"`，有模型时同时设 `defaultModel`；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本。
//!
//! Pi 没有原生 MCP 客户端配置，MCP 维度由网关 `/mcp` 经 Pi 扩展接入，这里不写。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn models(gw: &Gateway) -> Vec<Entry> {
    let list: Vec<Value> = gw.models.iter().map(|m| json!({"id": m})).collect();
    let mut provider = json!({
        "baseUrl": gw.v1,
        "api": "openai-completions",
        "models": list,
    });
    if let Some(k) = &gw.key {
        provider["apiKey"] = json!(k);
    }
    vec![entry(&["providers", "zenpie"], provider)]
}

fn settings(gw: &Gateway) -> Vec<Entry> {
    let mut v = vec![entry(&["defaultProvider"], json!("zenpie"))];
    if let Some(m) = gw.models.first() {
        v.push(entry(&["defaultModel"], json!(m)));
    }
    v
}

const MODELS_OWNED: &[&[&str]] = &[&["providers", "zenpie"]];
const SETTINGS_OWNED: &[&[&str]] = &[&["defaultProvider"], &["defaultModel"]];

/// Pi Agent 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-pi",
    agent_id: "pi",
    label: "Pi Agent",
    binary: "pi",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.pi/agent/models.json",
                format: "jsonc",
                entries: models,
                owned: MODELS_OWNED,
            },
            Structured {
                path: "~/.pi/agent/settings.json",
                format: "jsonc",
                entries: settings,
                owned: SETTINGS_OWNED,
            },
        ],
        rules: Some("~/.pi/agent/AGENTS.md"),
        skills: Some("~/.pi/agent/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.pi/settings.json",
            format: "jsonc",
            entries: settings,
            owned: SETTINGS_OWNED,
        }],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.pi/skills"),
    }),
};

zenpie_plugins_kit::agent_plugin!(PROFILE);
