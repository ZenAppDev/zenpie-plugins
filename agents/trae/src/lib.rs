//! `agent-trae`：Trae IDE 接入（Plan-Only）。

use zenpie_plugins_kit::agent::{
    AuthDeliverySpec, Entry, Gateway, MCP_SERVERS_OWNED, ModelSupport, Profile, Scope, Structured,
    http_mcp_server_entries,
};

fn mcp_config(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, gw.mcp_description.as_deref(), None)
}

/// Trae IDE 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-trae",
    agent_id: "trae",
    label: "Trae",
    short_label: Some("Trae"),
    aliases: &["trae-ide", "trae_ide"],
    binary: "trae",
    auth_delivery: Some(AuthDeliverySpec {
        kind: "manual_override",
        agent_key_id: "trae",
        keychain: None,
        notice: "MCP、规则与技能已同步；如需接入 ZenPie 模型路由，请在 Trae 模型管理中添加自定义 OpenAI 兼容模型并填写 ZenPie 网关 `/v1` 与专属密钥。",
    }),
    global: Scope {
        structured: &[Structured {
            path: "~/.trae/mcp.json",
            format: "jsonc",
            entries: mcp_config,
            owned: MCP_SERVERS_OWNED,
        }],
        rules: Some("~/.trae/rules/zenpie.md"),
        skills: Some("~/.trae/skills"),
    },
    workspace: Some(Scope {
        structured: &[Structured {
            path: "$WORKSPACE/.trae/mcp.json",
            format: "jsonc",
            entries: mcp_config,
            owned: MCP_SERVERS_OWNED,
        }],
        rules: Some("$WORKSPACE/.trae/rules/zenpie.md"),
        skills: Some("$WORKSPACE/.trae/skills"),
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
    fn plans_trae_mcp_rules_and_unsync() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "trae");

        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "zpk_tr" },
                "rules": "Use ZenPie."
            }),
            false,
        )
        .expect("plan");
        assert_eq!(p["operations"][0]["path"], "~/.trae/mcp.json");
        assert_eq!(p["operations"][1]["path"], "~/.trae/rules/zenpie.md");

        let un = plan(&PROFILE, &json!({"scope": "workspace"}), true).expect("unsync");
        assert_eq!(un["operations"][0]["path"], "$WORKSPACE/.trae/mcp.json");
    }
}
