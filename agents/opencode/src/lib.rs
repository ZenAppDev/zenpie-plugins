//! `agent-opencode`：OpenCode 接入（Plan-Only）。
//!
//! 对齐 OpenCode V2 官方 Schema（`https://opencode.ai/config.json`）：
//! - 全局路径统一使用 `~/.config/opencode/`（Windows / macOS / Linux 三平台默认均读此目录，
//!   避免 Windows 上 `$CONFIG_DIR` 解析为 `%APPDATA%` 导致配置未生效）；
//! - `opencode.json`：
//!   - `providers.zenpie`：使用原生包 `@opencode/ai/providers/openai-compatible`、
//!     `settings.baseURL`（指向网关 `/v1`）与 `compatibility.supportsPromptCacheKey = true`；
//!   - `mcp.servers.zenpie`：`type = "remote"`、`url` 指向网关 `/mcp`、`oauth = false`
//!     （避免对本地/Bearer 网关触发 OAuth 自动探测）；
//!   - 若旧版 `agent-opencode` 遗留了 V1 键 `provider.zenpie` / `mcp.zenpie`，同步与解绑时一并清理；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut settings = json!({"baseURL": gw.v1});
    if let Some(k) = &gw.key {
        settings["apiKey"] = json!(k);
    }
    let models: Map<String, Value> = gw.models.iter().map(|m| (m.clone(), json!({}))).collect();
    let mut mcp = json!({
        "type": "remote",
        "url": gw.mcp,
        "oauth": false,
    });
    if let Some(b) = gw.bearer() {
        mcp["headers"] = json!({"Authorization": b});
    }
    vec![
        entry(
            &["providers", "zenpie"],
            json!({
                "name": "ZenPie",
                "package": "@opencode/ai/providers/openai-compatible",
                "compatibility": {
                    "supportsPromptCacheKey": true,
                },
                "settings": settings,
                "models": models,
            }),
        ),
        entry(&["mcp", "servers", "zenpie"], mcp),
        // 清理旧版插件写入的 OpenCode V1 键（不存在时 zenpie-edit 直接跳过，保持幂等且不报 V1/V2 冲突警告）
        entry(&["provider", "zenpie"], Value::Null),
        entry(&["mcp", "zenpie"], Value::Null),
    ]
}

const OWNED: &[&[&str]] = &[
    &["providers", "zenpie"],
    &["mcp", "servers", "zenpie"],
    &["provider", "zenpie"],
    &["mcp", "zenpie"],
];

/// OpenCode 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-opencode",
    agent_id: "opencode",
    label: "OpenCode",
    binary: "opencode",
    global: Scope {
        structured: &[Structured {
            path: "~/.config/opencode/opencode.json",
            format: "jsonc",
            entries: config,
            owned: OWNED,
        }],
        rules: Some("~/.config/opencode/AGENTS.md"),
        skills: Some("~/.config/opencode/skills"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{describe, list_agents, plan};

    #[test]
    fn global_sync_writes_opencode_v2_schema_and_cleans_v1_keys() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625/",
                "api_key": "zpk_oc",
                "models": ["claude-sonnet", "gpt-5"],
            },
            "rules": "Use ZenPie MCP.",
            "skills": [{"name": "pdf", "files": {"SKILL.md": "# pdf\n"}}],
        });
        let p = plan(&PROFILE, &input, false).expect("global plan");
        assert_eq!(p["agent"], "agent-opencode");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(ops.len(), 3);

        assert_eq!(ops[0]["path"], "~/.config/opencode/opencode.json");
        let edits = ops[0]["edits"].as_array().expect("edits");
        assert_eq!(edits.len(), 4);

        assert_eq!(edits[0]["keys"], json!(["providers", "zenpie"]));
        assert_eq!(
            edits[0]["value"],
            json!({
                "name": "ZenPie",
                "package": "@opencode/ai/providers/openai-compatible",
                "compatibility": {"supportsPromptCacheKey": true},
                "settings": {
                    "baseURL": "http://127.0.0.1:3625/v1",
                    "apiKey": "zpk_oc",
                },
                "models": {
                    "claude-sonnet": {},
                    "gpt-5": {},
                },
            })
        );

        assert_eq!(edits[1]["keys"], json!(["mcp", "servers", "zenpie"]));
        assert_eq!(
            edits[1]["value"],
            json!({
                "type": "remote",
                "url": "http://127.0.0.1:3625/mcp",
                "oauth": false,
                "headers": {"Authorization": "Bearer zpk_oc"},
            })
        );
        // V2 Mcp.RemoteConfigEncoded 禁止 enabled 字段
        assert!(edits[1]["value"].get("enabled").is_none());

        assert_eq!(
            edits[2],
            json!({"keys": ["provider", "zenpie"], "value": null})
        );
        assert_eq!(edits[3], json!({"keys": ["mcp", "zenpie"], "value": null}));

        assert_eq!(ops[1]["path"], "~/.config/opencode/AGENTS.md");
        assert_eq!(ops[1]["body"], "Use ZenPie MCP.");

        assert_eq!(ops[2]["kind"], "sync_skill");
        assert_eq!(ops[2]["target"], "~/.config/opencode/skills");
    }

    #[test]
    fn keyless_gateway_omits_api_key_and_mcp_headers() {
        let input = json!({
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]},
        });
        let p = plan(&PROFILE, &input, false).expect("plan");
        let edits = p["operations"][0]["edits"].as_array().expect("edits");

        assert_eq!(
            edits[0]["value"]["settings"],
            json!({"baseURL": "http://127.0.0.1:3625/v1"})
        );
        assert_eq!(
            edits[1]["value"],
            json!({
                "type": "remote",
                "url": "http://127.0.0.1:3625/mcp",
                "oauth": false,
            })
        );
    }

    #[test]
    fn workspace_sync_and_unsync_cover_v2_and_legacy_v1_keys() {
        let sync = plan(
            &PROFILE,
            &json!({
                "scope": "workspace",
                "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]},
                "rules": "Workspace rule.",
                "skills": [{"name": "review", "files": {"SKILL.md": "# review\n"}}],
            }),
            false,
        )
        .expect("ws sync");
        let ops = sync["operations"].as_array().expect("ops");
        assert_eq!(ops[0]["path"], "$WORKSPACE/opencode.json");
        assert_eq!(ops[1]["path"], "$WORKSPACE/AGENTS.md");
        assert_eq!(ops[2]["target"], "$WORKSPACE/.opencode/skills");

        let unsync = plan(
            &PROFILE,
            &json!({"scope": "workspace", "skills": ["review"]}),
            true,
        )
        .expect("ws unsync");
        let uops = unsync["operations"].as_array().expect("uops");
        assert_eq!(uops[0]["path"], "$WORKSPACE/opencode.json");
        assert_eq!(
            uops[0]["edits"],
            json!([
                {"keys": ["providers", "zenpie"]},
                {"keys": ["mcp", "servers", "zenpie"]},
                {"keys": ["provider", "zenpie"]},
                {"keys": ["mcp", "zenpie"]},
            ])
        );
        assert!(uops[1]["body"].is_null());
        assert_eq!(uops[2]["name"], "review");
        assert!(uops[2]["files"].as_object().expect("files").is_empty());
    }

    #[test]
    fn metadata_uses_dot_config_path_across_platforms() {
        let agents = list_agents(&PROFILE);
        assert_eq!(agents[0]["id"], "opencode");
        assert_eq!(agents[0]["scopes"], json!(["global", "workspace"]));
        let ui = describe(&PROFILE);
        let rows = ui["nodes"][0]["children"][2]["rows"]
            .as_array()
            .expect("rows");
        assert!(rows.contains(&json!(["~/.config/opencode/opencode.json", "jsonc"])));
    }
}
