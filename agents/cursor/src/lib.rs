//! `agent-cursor`：Cursor IDE 接入（Plan-Only）。

use zenpie_plugins_kit::agent::{
    AuthDeliverySpec, Entry, Gateway, MCP_SERVERS_OWNED, ModelSupport, Profile, Scope, Structured,
    http_mcp_server_entries,
};

fn mcp_config(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, gw.mcp_description.as_deref(), None)
}

/// Cursor IDE 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-cursor",
    agent_id: "cursor",
    label: "Cursor",
    short_label: Some("Cursor"),
    aliases: &["cursor-ide", "cursor_ide"],
    binary: "cursor",
    auth_delivery: Some(AuthDeliverySpec {
        kind: "manual_override",
        agent_key_id: "cursor",
        keychain: None,
        notice: "MCP、规则与技能已自动同步；如需走 ZenPie 模型路由，请在 Cursor Settings -> Models -> Override OpenAI Base URL 填入 ZenPie 网关 `/v1` 与专属密钥。",
    }),
    global: Scope {
        structured: &[Structured {
            path: "~/.cursor/mcp.json",
            format: "jsonc",
            entries: mcp_config,
            owned: MCP_SERVERS_OWNED,
        }],
        rules: Some("~/.cursor/rules/zenpie.mdc"),
        skills: Some("~/.cursor/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.cursor/mcp.json",
            format: "jsonc",
            entries: mcp_config,
            owned: MCP_SERVERS_OWNED,
        }],
        rules: Some("$WORKSPACE/.cursor/rules/zenpie.mdc"),
        skills: Some("$WORKSPACE/.cursor/skills"),
    }),
    progressive_skills: true,
    model_support: ModelSupport::Manual,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    #[test]
    fn plans_cursor_mcp_rules_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "cursor");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_cur" },
                "rules": "Use ZenPie."
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.cursor/mcp.json");
        assert_eq!(p["operations"][1]["path"], "~/.cursor/rules/zenpie.mdc");

        let tk = plan(
            &PROFILE,
            &json!({
                "scope": "workspace",
                "mode": "full_takeover",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_cur" }
            }),
            false,
        )
        .expect("takeover");
        assert_eq!(
            tk["operations"][0]["edits"][0]["keys"],
            json!(["mcpServers"])
        );

        let un = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        assert_eq!(
            un["operations"][0]["edits"][0]["keys"],
            json!(["mcpServers", "zenpie"])
        );
    }
}
