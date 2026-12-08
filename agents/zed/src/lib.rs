//! `agent-zed`：Zed Editor 接入（Plan-Only）。
//!
//! - `settings.json`：`language_models.openai_compatible.ZenPie` 指向网关 `/v1`，
//!   `context_servers.zenpie` 指向网关 `/mcp`；Zed 的 API Key 存在系统钥匙串，不写进设置文件；
//! - 全局技能同步为 `prompts/` 下的受管副本；项目规则写进 `.rules` 的受管区块。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn settings(gw: &Gateway) -> Vec<Entry> {
    let models: Vec<Value> = gw
        .models
        .iter()
        .map(|m| json!({"name": m, "max_tokens": 128000}))
        .collect();
    let mut server = json!({"url": gw.mcp});
    if let Some(b) = gw.bearer() {
        server["headers"] = json!({"Authorization": b});
    }
    vec![
        entry(
            &["language_models", "openai_compatible", "ZenPie"],
            json!({"api_url": gw.v1, "available_models": models}),
        ),
        entry(&["context_servers", "zenpie"], server),
    ]
}

const OWNED: &[&[&str]] = &[
    &["language_models", "openai_compatible", "ZenPie"],
    &["context_servers", "zenpie"],
];

/// Zed 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-zed",
    agent_id: "zed",
    label: "Zed Editor",
    binary: "zed",
    global: Scope {
        structured: &[Structured {
            path: "$CONFIG_DIR/zed/settings.json",
            format: "jsonc",
            entries: settings,
            owned: OWNED,
        }],
        rules: None,
        skills: Some("$CONFIG_DIR/zed/prompts"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.zed/settings.json",
            format: "jsonc",
            entries: settings,
            owned: OWNED,
        }],
        rules: Some("$WORKSPACE/.rules"),
        skills: None,
    }),
};

zenpie_plugins_kit::agent_plugin!(PROFILE);
