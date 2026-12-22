use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{
    AuthDeliverySpec, Entry, Gateway, ModelSupport, Profile, Scope, Structured, entry,
};

const MCP_PATH: &str = "~/.gemini/config/mcp_config.json";
const MCP_OWNED: &[&[&str]] = &[&["mcpServers", "zenpie"]];

fn mcp_entries(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_mcp {
        return Vec::new();
    }
    let mut server = Map::new();
    server.insert("serverUrl".into(), json!(gw.mcp));
    if let Some(bearer) = gw.bearer() {
        server.insert("headers".into(), json!({ "Authorization": bearer }));
    }
    if gw.full_takeover {
        vec![entry(
            &["mcpServers"],
            json!({ "zenpie": Value::Object(server) }),
        )]
    } else {
        vec![entry(&["mcpServers", "zenpie"], Value::Object(server))]
    }
}

pub static PROFILE: Profile = Profile {
    plugin_id: "agent-agy",
    agent_id: "agy",
    label: "Antigravity CLI",
    short_label: Some("agy"),
    aliases: &["antigravity", "antigravity-cli"],
    binary: "agy",
    probe_paths: &[],
    auth_delivery: Some(AuthDeliverySpec {
        kind: "manual_override",
        agent_key_id: "agy",
        keychain: None,
        notice: "agy 不支持模型接入，请在 agy 内使用官方模型与登录配置；ZenPie 仅同步 MCP、GEMINI.md 规则与技能。",
    }),
    launch: None,
    global: Scope {
        structured: &[Structured {
            path: MCP_PATH,
            format: "jsonc",
            entries: mcp_entries,
            owned: MCP_OWNED,
        }],
        rules: Some("~/.gemini/config/GEMINI.md"),
        skills: Some("~/.gemini/config/skills"),
    },
    workspace: None,
    model_cleanups: &[],
    legacy_cleanup_files: &["~/.gemini/antigravity-cli/zenpie-settings.json"],
    legacy_cleanup_rules: &["~/.gemini/config/AGENTS.md"],
    progressive_skills: false,
    model_support: ModelSupport::None,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use zenpie_plugins_kit::agent::{describe, list_agents, plan, plan_with_reader};

    use super::PROFILE;

    fn ops_of(plan: &Value) -> &[Value] {
        plan["operations"].as_array().expect("ops")
    }

    fn assert_only_expected_targets(plans: &[&Value]) {
        for plan in plans {
            for op in ops_of(plan) {
                assert_ne!(op["kind"], "keychain");
                let path = op["path"]
                    .as_str()
                    .or_else(|| op["target"].as_str())
                    .unwrap_or("");
                assert!(
                    !path.ends_with("settings.json") || path.ends_with("zenpie-settings.json"),
                    "绝不写 settings.json: {path}"
                );
                if path == "~/.gemini/config/AGENTS.md" {
                    assert_eq!(op["kind"], "manage_owned_file");
                }
            }
        }
    }

    #[test]
    fn metadata_exposes_global_gemini_paths_and_manual_model_notice() {
        let listed = list_agents(&PROFILE);
        let entry = &listed[0];
        assert_eq!(entry["id"], "agy");
        assert_eq!(entry["binary"], "agy");
        assert_eq!(entry["probe_paths"], json!([]));
        assert_eq!(entry["skills_dir"], "~/.gemini/config/skills");
        assert_eq!(entry["progressive_skills"], json!(false));
        assert_eq!(entry["rules_paths"], json!(["~/.gemini/config/GEMINI.md"]));
        assert_eq!(entry["model_support"], json!("none"));
        assert_eq!(entry["supports_mcp"], json!(true));
        assert_eq!(entry["supports_reasoning_effort"], json!(false));
        assert_eq!(entry["scopes"], json!(["global"]));
        assert!(entry.get("launch").is_none());
        assert_eq!(entry["auth_delivery"]["kind"], "manual_override");
        let notice = entry["auth_delivery"]["notice"].as_str().unwrap();
        assert!(notice.contains("不支持模型接入"), "{notice}");

        let desc = describe(&PROFILE);
        assert_eq!(desc["layout"], "grid_cards");
        let rows = desc.to_string();
        assert!(rows.contains("~/.gemini/config/mcp_config.json"));
        assert!(rows.contains("~/.gemini/config/GEMINI.md"));
        assert!(!rows.contains("AGENTS.md"));
    }

    #[test]
    fn sync_writes_server_url_mcp_gemini_md_and_flat_skills_without_models() {
        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "k", "models": ["m1"] },
                "rules": "Always answer concisely.",
                "skills": [{ "name": "pdf", "files": { "SKILL.md": "# pdf" } }],
                "dynamic_skills": [{ "name": "img", "description": "img", "files": { "SKILL.md": "# img" } }]
            }),
            false,
        )
        .expect("sync");
        assert_only_expected_targets(&[&p]);
        let ops = ops_of(&p);
        assert!(ops.iter().any(|op| {
            op["kind"] == "edit_structured"
                && op["path"] == "~/.gemini/config/mcp_config.json"
                && op["edits"][0]["value"]
                    == json!({
                        "serverUrl": "http://127.0.0.1:3625/mcp",
                        "headers": { "Authorization": "Bearer k" }
                    })
                && op["edits"][0]["value"].get("url").is_none()
        }));
        assert!(ops.iter().any(|op| op["kind"] == "edit_managed_markdown"
            && op["path"] == "~/.gemini/config/GEMINI.md"
            && op["body"] == "Always answer concisely."));
        assert!(ops.iter().any(|op| op["kind"] == "sync_skill"
            && op["target"] == "~/.gemini/config/skills"
            && op["name"] == "pdf"));
        assert!(ops.iter().any(|op| op["kind"] == "sync_skill"
            && op["target"] == "~/.gemini/config/skills"
            && op["name"] == "img"));
        assert!(!ops.iter().any(|op| op["name"] == "zenpie-skills"));
        assert!(
            ops.iter()
                .all(|op| op["path"] != "~/.gemini/config/AGENTS.md")
        );
    }

    #[test]
    fn sync_and_unsync_clean_disabled_mcp_and_rules_and_uninstall_skills() {
        let sync_off = plan_with_reader(
            &PROFILE,
            &json!({ "scope": "global", "sync_mcp": false, "gateway": { "base_url": "http://127.0.0.1:3625" } }),
            false,
            |path| {
                if path == "~/.gemini/config/mcp_config.json" {
                    Ok(Some(r#"{"mcpServers":{"zenpie":{"serverUrl":"old"},"mine":{"command":"npx"}}}"#.to_string()))
                } else {
                    Ok(None)
                }
            },
        )
        .expect("sync mcp off");
        assert!(
            ops_of(&sync_off)
                .iter()
                .any(|op| op["kind"] == "edit_structured"
                    && op["path"] == "~/.gemini/config/mcp_config.json"
                    && op["edits"] == json!([{ "keys": ["mcpServers", "zenpie"] }]))
        );

        let rules_off = plan(
            &PROFILE,
            &json!({ "scope": "global", "gateway": { "base_url": "http://127.0.0.1:3625" } }),
            false,
        )
        .expect("rules omitted");
        assert!(
            ops_of(&rules_off)
                .iter()
                .any(|op| op["kind"] == "edit_managed_markdown"
                    && op["path"] == "~/.gemini/config/GEMINI.md"
                    && op["body"].is_null())
        );

        let unsync = plan(
            &PROFILE,
            &json!({ "scope": "global", "skills": ["pdf"] }),
            true,
        )
        .expect("unsync");
        assert_only_expected_targets(&[&unsync]);
        let uops = ops_of(&unsync);
        assert!(uops.iter().any(|op| op["kind"] == "edit_structured"
            && op["path"] == "~/.gemini/config/mcp_config.json"
            && op["edits"] == json!([{ "keys": ["mcpServers", "zenpie"] }])));
        assert!(uops.iter().any(|op| op["kind"] == "edit_managed_markdown"
            && op["path"] == "~/.gemini/config/GEMINI.md"
            && op["body"].is_null()));
        assert!(uops.iter().any(|op| op["kind"] == "sync_skill"
            && op["name"] == "pdf"
            && op["files"] == json!({})));
    }

    #[test]
    fn full_takeover_replaces_mcp_servers_map() {
        let p = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": { "base_url": "http://127.0.0.1:3625", "api_key": "k" },
                "rules": "Takeover."
            }),
            false,
        )
        .expect("takeover");
        assert_only_expected_targets(&[&p]);
        assert!(ops_of(&p).iter().any(|op| {
            op["kind"] == "edit_structured"
                && op["path"] == "~/.gemini/config/mcp_config.json"
                && op["edits"][0]["keys"] == json!(["mcpServers"])
                && op["edits"][0]["value"]["zenpie"]["serverUrl"] == "http://127.0.0.1:3625/mcp"
        }));
    }

    #[test]
    fn cleans_legacy_v004_leftovers_preserving_surrounding_user_text() {
        let block =
            "<!-- zenpie:begin owner=\"agent-agy\" sha256=\"x\" -->\nold\n<!-- zenpie:end -->\n";
        let legacy_md = format!("user keep\n{block}tail keep\n");
        for unsync in [false, true] {
            let mut input = json!({ "scope": "global", "rules": "new rules", "gateway": { "base_url": "http://127.0.0.1:3625" } });
            if unsync {
                input = json!({ "scope": "global", "skills": ["pdf"] });
            }
            let p = plan_with_reader(&PROFILE, &input, unsync, |path| match path {
                "~/.gemini/antigravity-cli/zenpie-settings.json" => Ok(Some("{}".into())),
                "~/.gemini/config/AGENTS.md" => Ok(Some(legacy_md.clone())),
                _ => Ok(None),
            })
            .expect("plan with legacy");
            assert_only_expected_targets(&[&p]);
            let ops = ops_of(&p);
            assert!(ops.iter().any(|op| op["kind"] == "manage_owned_file"
                && op["path"] == "~/.gemini/antigravity-cli/zenpie-settings.json"
                && op["content"].is_null()));
            assert!(ops.iter().any(|op| op["kind"] == "manage_owned_file"
                && op["path"] == "~/.gemini/config/AGENTS.md"
                && op["content"] == "user keep\ntail keep\n"));
        }

        let block_only =
            "<!-- zenpie:begin owner=\"agent-agy\" -->\nold\n<!-- zenpie:end -->\n".to_string();
        let deleted = plan_with_reader(
            &PROFILE,
            &json!({ "scope": "global", "gateway": { "base_url": "http://127.0.0.1:3625" } }),
            false,
            |path| {
                if path == "~/.gemini/config/AGENTS.md" {
                    Ok(Some(block_only.clone()))
                } else {
                    Ok(None)
                }
            },
        )
        .expect("block only file deleted");
        assert!(
            ops_of(&deleted)
                .iter()
                .any(|op| op["path"] == "~/.gemini/config/AGENTS.md" && op["content"].is_null())
        );
    }

    #[test]
    fn cleans_tampered_legacy_block_and_ignores_foreign_blocks_without_failing() {
        let tampered = "<!-- zenpie:begin owner=\"agent-agy\" sha256=\"wrong\" -->\nuser edited\n<!-- zenpie:end -->\n";
        let foreign = "<!-- zenpie:begin owner=\"agent-other\" -->\nother\n<!-- zenpie:end -->\n";
        let p = plan_with_reader(
            &PROFILE,
            &json!({ "scope": "global", "gateway": { "base_url": "http://127.0.0.1:3625" } }),
            false,
            |path| {
                if path == "~/.gemini/config/AGENTS.md" {
                    Ok(Some(tampered.to_string()))
                } else {
                    Ok(None)
                }
            },
        )
        .expect("tampered legacy block cleaned without drift error");
        assert!(
            ops_of(&p)
                .iter()
                .any(|op| op["path"] == "~/.gemini/config/AGENTS.md" && op["content"].is_null())
        );

        let foreign_plan = plan_with_reader(
            &PROFILE,
            &json!({ "scope": "global", "gateway": { "base_url": "http://127.0.0.1:3625" } }),
            false,
            |path| {
                if path == "~/.gemini/config/AGENTS.md" {
                    Ok(Some(foreign.to_string()))
                } else {
                    Ok(None)
                }
            },
        )
        .expect("foreign block ignored");
        assert!(
            ops_of(&foreign_plan)
                .iter()
                .all(|op| op["path"] != "~/.gemini/config/AGENTS.md")
        );
    }
}
