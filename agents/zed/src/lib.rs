//! `agent-zed`：Zed Editor 接入（Plan-Only）。
//!
//! - `settings.json`：`language_models.openai_compatible.ZenPie` 指向网关 `/v1`（含完整模型能力声明），
//!   `agent.default_model` 指向 `ZenPie` 默认模型，`context_servers.zenpie` 指向网关 `/mcp`；
//!   Zed 的 API Key 不落明文进设置文件：同步模型时生成 `keychain` 操作（server = `api_url`、账号 `Bearer`、
//!   信任 Zed / Zed Preview），由宿主写入系统钥匙串，Zed 按 `api_url` 直接读取；
//! - 全局规则写进 `$CONFIG_DIR/zed/AGENTS.md`（Windows `%APPDATA%\Zed\AGENTS.md`、macOS/Linux `~/.config/zed/AGENTS.md`）受管区块；
//! - 全局技能同步为 `prompts/` 下的受管副本；项目规则写进 `.rules` 的受管区块。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    AuthDeliverySpec, BackupScope, Entry, Gateway, KeychainSpec, ModelCleanup, Profile, Scope,
    Structured, clamp_token_limits, entry, jsonc_has_path, jsonc_str_at, parse_jsonc,
};

const ZED_DEFAULT_MAX_TOKENS: u64 = 16_384;

fn settings(gw: &Gateway) -> Vec<Entry> {
    let mut v = Vec::new();
    if gw.sync_models {
        let resolved = gw.unique_resolved_models();
        let models: Vec<Value> = resolved
            .iter()
            .map(|m| {
                let (ctx, out) =
                    clamp_token_limits(m.max_tokens, m.max_output_tokens, ZED_DEFAULT_MAX_TOKENS);
                json!({
                    "name": m.id,
                    "display_name": m.label,
                    "max_tokens": ctx.unwrap_or(128000),
                    "max_output_tokens": out.unwrap_or(ZED_DEFAULT_MAX_TOKENS),
                    "capabilities": {
                        "tools": true,
                        "images": m.supports_images.unwrap_or(true),
                        "parallel_tool_calls": true,
                        "prompt_cache_key": true,
                        "chat_completions": true,
                    }
                })
            })
            .collect();
        let entry_val = json!({"api_url": gw.v1, "available_models": models});
        if gw.full_takeover {
            v.push(entry(
                &["language_models", "openai_compatible"],
                json!({"ZenPie": entry_val}),
            ));
        } else {
            v.push(entry(
                &["language_models", "openai_compatible", "ZenPie"],
                entry_val,
            ));
        }
        if let Some(default_model) = resolved.first() {
            v.push(entry(
                &["agent", "default_model"],
                json!({
                    "provider": "ZenPie",
                    "model": default_model.id,
                }),
            ));
        }
    }
    if gw.sync_mcp {
        let mut server = json!({"url": gw.mcp});
        if let Some(b) = gw.bearer() {
            server["headers"] = json!({"Authorization": b});
        }
        if gw.full_takeover {
            v.push(entry(&["context_servers"], json!({"zenpie": server})));
        } else {
            v.push(entry(&["context_servers", "zenpie"], server));
        }
    }
    v
}

const OWNED: &[&[&str]] = &[
    &["language_models", "openai_compatible", "ZenPie"],
    &["agent", "default_model"],
    &["context_servers", "zenpie"],
];

fn cleanup_settings(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let mut keys: Vec<&'static [&'static str]> = Vec::new();
    if jsonc_has_path(&doc, &["language_models", "openai_compatible", "ZenPie"]) {
        keys.push(&["language_models", "openai_compatible", "ZenPie"]);
    }
    if jsonc_str_at(&doc, &["agent", "default_model", "provider"]) == Some("ZenPie") {
        keys.push(&["agent", "default_model"]);
    }
    keys
}

const ZED_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "$CONFIG_DIR/zed/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.zed/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
];

/// Zed 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-zed",
    agent_id: "zed",
    label: "Zed Editor",
    short_label: Some("Zed"),
    aliases: &["zed-editor", "zed_editor"],
    binary: "zed",
    global: Scope {
        structured: &[Structured {
            path: "$CONFIG_DIR/zed/settings.json",
            format: "jsonc",
            entries: settings,
            owned: OWNED,
        }],
        rules: Some("$CONFIG_DIR/zed/AGENTS.md"),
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
    auth_delivery: Some(AuthDeliverySpec {
        kind: "desktop_key_store",
        agent_key_id: "zed",
        keychain: Some(KeychainSpec {
            account: "Bearer",
            trusted_apps: &["dev.zed.Zed", "dev.zed.Zed-Preview"],
        }),
        notice: "macOS 上同步时 API Key 会写入系统钥匙串，Zed 直接读取，无需手动填入；其他系统请从 .zenpie/data/desktop-agent-keys.json 复制后粘贴到 Zed。",
    }),
    model_cleanups: ZED_CLEANUPS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zenpie_plugins_kit::agent::{list_agents, plan};

    use super::PROFILE;

    #[test]
    fn list_agents_exports_metadata_and_skills_dir() {
        let agents = list_agents(&PROFILE);
        assert_eq!(agents[0]["id"], "zed");
        assert_eq!(agents[0]["label"], "Zed Editor");
        assert_eq!(agents[0]["short_label"], "Zed");
        assert_eq!(agents[0]["aliases"], json!(["zed-editor", "zed_editor"]));
        assert_eq!(agents[0]["skills_dir"], "$CONFIG_DIR/zed/prompts");
        assert_eq!(agents[0]["auth_delivery"]["kind"], "desktop_key_store");
        assert_eq!(agents[0]["auth_delivery"]["agent_key_id"], "zed");
    }

    #[test]
    fn sync_plan_writes_gateway_key_to_keychain_only_with_models() {
        let input = |sync_models: bool| {
            json!({
                "scope": "global",
                "sync_models": sync_models,
                "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "zpk_zed", "models": ["m"]},
            })
        };
        let keychain_ops = |plan: serde_json::Value| -> Vec<serde_json::Value> {
            plan["operations"]
                .as_array()
                .expect("ops")
                .iter()
                .filter(|op| op["kind"] == "keychain")
                .cloned()
                .collect()
        };
        let sync = plan(&PROFILE, &input(true), false).expect("plan");
        let ops = keychain_ops(sync.clone());
        assert_eq!(
            ops,
            vec![json!({
                "kind": "keychain",
                "service": "http://127.0.0.1:3625/v1",
                "account": "Bearer",
                "value": "zpk_zed",
                "trusted_apps": ["dev.zed.Zed", "dev.zed.Zed-Preview"],
            })]
        );
        // service 必须和 settings.json 里的 api_url 一致，Zed 才找得到
        assert_eq!(
            sync["operations"][0]["edits"][0]["value"]["api_url"],
            ops[0]["service"]
        );
        assert!(keychain_ops(plan(&PROFILE, &input(false), false).expect("plan")).is_empty());
        assert!(
            keychain_ops(plan(&PROFILE, &json!({"scope": "global"}), true).expect("plan"))
                .is_empty()
        );
    }

    #[test]
    fn global_sync_and_unsync_manage_zed_global_agents_md() {
        let sync_plan = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "models": ["MiniMax-M4"]
                },
                "rules": "# Global Zed Rules\n\n- Be concise.\n"
            }),
            false,
        )
        .expect("zed global plan");
        assert_eq!(sync_plan["agent"], "agent-zed");
        let ops = sync_plan["operations"].as_array().expect("operations");
        let settings_op = ops
            .iter()
            .find(|op| op["path"] == "$CONFIG_DIR/zed/settings.json")
            .expect("global settings.json op");
        let edits = settings_op["edits"].as_array().expect("edits");
        let provider_edit = edits
            .iter()
            .find(|e| e["keys"] == json!(["language_models", "openai_compatible", "ZenPie"]))
            .expect("ZenPie provider edit");
        let first_model = &provider_edit["value"]["available_models"][0];
        assert_eq!(first_model["name"], "MiniMax-M4");
        assert_eq!(first_model["display_name"], "MiniMax-M4");
        assert_eq!(first_model["max_output_tokens"], 16384);
        assert_eq!(first_model["capabilities"]["tools"], true);
        assert_eq!(first_model["capabilities"]["prompt_cache_key"], true);
        assert_eq!(first_model["capabilities"]["chat_completions"], true);
        let default_edit = edits
            .iter()
            .find(|e| e["keys"] == json!(["agent", "default_model"]))
            .expect("agent.default_model edit");
        assert_eq!(
            default_edit["value"],
            json!({"provider": "ZenPie", "model": "MiniMax-M4"})
        );

        let rules_op = ops
            .iter()
            .find(|op| op["path"] == "$CONFIG_DIR/zed/AGENTS.md")
            .expect("global AGENTS.md op");
        assert_eq!(rules_op["kind"], "edit_managed_markdown");
        assert_eq!(rules_op["body"], "# Global Zed Rules\n\n- Be concise.\n");

        let takeover_plan = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "models": ["MiniMax-M4"]
                },
                "rules": "# Owned Zed Rules\n"
            }),
            false,
        )
        .expect("zed full takeover plan");
        let takeover_ops = takeover_plan["operations"]
            .as_array()
            .expect("takeover operations");
        let owned_op = takeover_ops
            .iter()
            .find(|op| op["path"] == "$CONFIG_DIR/zed/AGENTS.md")
            .expect("global AGENTS.md full takeover op");
        assert_eq!(owned_op["kind"], "manage_owned_file");
        assert_eq!(owned_op["content"], "# Owned Zed Rules\n");

        let unsync_plan = plan(&PROFILE, &json!({"scope": "global"}), true).expect("zed unsync");
        let unsync_ops = unsync_plan["operations"]
            .as_array()
            .expect("unsync operations");
        assert!(unsync_ops.iter().any(|op| {
            op["kind"] == "edit_managed_markdown"
                && op["path"] == "$CONFIG_DIR/zed/AGENTS.md"
                && op["body"].is_null()
        }));
    }

    #[test]
    fn model_details_sets_display_name_and_real_token_limits_for_zed() {
        let sync_plan = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "models": ["anthropic/claude-sonnet-4", "zenmux-builder/claude-sonnet-4"],
                    "model_details": [
                        {
                            "id": "anthropic/claude-sonnet-4",
                            "display_name": "claude-sonnet-4 (Anthropic)",
                            "provider": "anthropic",
                            "provider_label": "Anthropic",
                            "max_tokens": 200000,
                            "max_output_tokens": 64000
                        },
                        {
                            "id": "zenmux-builder/claude-sonnet-4",
                            "provider": "zenmux-builder",
                            "provider_label": "ZenMux Builder"
                        }
                    ]
                }
            }),
            false,
        )
        .expect("zed enriched plan");
        let ops = sync_plan["operations"].as_array().expect("operations");
        let edits = ops[0]["edits"].as_array().expect("edits");
        let models = edits[0]["value"]["available_models"]
            .as_array()
            .expect("available_models");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["name"], "anthropic/claude-sonnet-4");
        assert_eq!(models[0]["display_name"], "claude-sonnet-4 (Anthropic)");
        assert_eq!(models[0]["max_tokens"], 200000);
        assert_eq!(models[0]["max_output_tokens"], 64000);

        assert_eq!(models[1]["name"], "zenmux-builder/claude-sonnet-4");
        assert_eq!(
            models[1]["display_name"],
            "zenmux-builder/claude-sonnet-4 (ZenMux Builder)"
        );
        assert_eq!(models[1]["max_tokens"], 128000);
        assert_eq!(models[1]["max_output_tokens"], 16384);

        assert_eq!(
            edits[1]["value"],
            json!({"provider": "ZenPie", "model": "anthropic/claude-sonnet-4"})
        );
    }

    #[test]
    fn disabling_sync_models_cleans_zenpie_provider_and_preserves_own_default_model() {
        use zenpie_plugins_kit::agent::plan_with_reader;
        let input = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let zenpie = r#"{"language_models":{"openai_compatible":{"ZenPie":{}}},"agent":{"default_model":{"provider":"ZenPie","model":"m"}}}"#;
        let p = plan_with_reader(&PROFILE, &input, false, |_| Ok(Some(zenpie.into()))).unwrap();
        assert_eq!(
            p["operations"][0]["edits"],
            json!([
                {"keys": ["language_models", "openai_compatible", "ZenPie"]},
                {"keys": ["agent", "default_model"]}
            ])
        );
        let own = r#"{"agent":{"default_model":{"provider":"anthropic","model":"claude"}}}"#;
        let p2 = plan_with_reader(&PROFILE, &input, false, |_| Ok(Some(own.into()))).unwrap();
        assert!(
            p2["operations"]
                .as_array()
                .unwrap()
                .iter()
                .all(|op| op["kind"] != "edit_structured")
        );
    }
}
