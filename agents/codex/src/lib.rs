//! `agent-codex`：Codex CLI 接入（Plan-Only，只输出 `SyncPlan`，落盘由宿主执行）。
//!
//! - `config.toml`：写入顶层 `model_provider = "zenpie"`、`model`、`model_reasoning_effort`、
//!   `[model_providers.zenpie]`（`wire_api = "responses"` + `experimental_bearer_token`）
//!   以及 `[mcp_servers.zenpie]`（指向网关 `/mcp`，保留无关的其它 `[model_providers.*]` 表）；
//! - `AGENTS.md`：本插件的受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, ModelCleanup, Profile, Scope, Structured, entry, toml_has_table,
    toml_top_string,
};

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut v = Vec::new();
    if gw.sync_models {
        v.push(entry(&["model_provider"], json!("zenpie")));
        if let Some(m) = gw.models.first() {
            v.push(entry(&["model"], json!(m)));
        }
        if gw.reasoning_effort_changed {
            match &gw.reasoning_effort {
                Some(effort) => v.push(entry(&["model_reasoning_effort"], json!(effort))),
                None => v.push(entry(&["model_reasoning_effort"], Value::Null)),
            }
        }
        v.push(entry(
            &["model_providers", "zenpie", "name"],
            json!("ZenPie"),
        ));
        v.push(entry(
            &["model_providers", "zenpie", "base_url"],
            json!(gw.v1),
        ));
        v.push(entry(
            &["model_providers", "zenpie", "wire_api"],
            json!("responses"),
        ));
        // 清理早期版本遗留的已废弃字段与 profile，避免与现代 Codex CLI 冲突
        v.push(entry(
            &["model_providers", "zenpie", "http_headers"],
            Value::Null,
        ));
        v.push(entry(&["profiles", "zenpie"], Value::Null));
        if let Some(k) = &gw.key {
            v.push(entry(
                &["model_providers", "zenpie", "experimental_bearer_token"],
                json!(k),
            ));
        }
    }
    if gw.sync_mcp {
        if gw.full_takeover {
            v.push(entry(&["mcp_servers"], Value::Null));
        }
        v.push(entry(&["mcp_servers", "zenpie", "url"], json!(gw.mcp)));
        if let Some(b) = gw.bearer() {
            v.push(entry(
                &["mcp_servers", "zenpie", "http_headers"],
                json!({"Authorization": b}),
            ));
        }
    }
    v
}

const OWNED: &[&[&str]] = &[
    &["model_providers", "zenpie"],
    &["profiles", "zenpie"],
    &["mcp_servers", "zenpie"],
    &["model_provider"],
    &["model"],
    &["model_reasoning_effort"],
];

fn cleanup_config(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    let mut keys: Vec<&'static [&'static str]> = Vec::new();
    if toml_has_table(raw, "model_providers.zenpie") {
        keys.push(&["model_providers", "zenpie"]);
    }
    if toml_has_table(raw, "profiles.zenpie") {
        keys.push(&["profiles", "zenpie"]);
    }
    if toml_top_string(raw, "model_provider").as_deref() == Some("zenpie") {
        keys.push(&["model_provider"]);
        keys.push(&["model"]);
        keys.push(&["model_reasoning_effort"]);
    }
    keys
}

const CODEX_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.codex/config.toml",
        format: "toml",
        keys_to_remove: cleanup_config,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.codex/config.toml",
        format: "toml",
        keys_to_remove: cleanup_config,
    },
];

/// Codex CLI 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-codex",
    agent_id: "codex",
    label: "Codex CLI",
    short_label: Some("Codex"),
    aliases: &["codex-cli", "codex_cli", "openai-codex"],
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
    model_cleanups: CODEX_CLEANUPS,
    progressive_skills: true,
    supports_reasoning_effort: true,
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
        assert_eq!(agents[0]["id"], "codex");
        assert_eq!(agents[0]["label"], "Codex CLI");
        assert_eq!(agents[0]["short_label"], "Codex");
        assert_eq!(
            agents[0]["aliases"],
            json!(["codex-cli", "codex_cli", "openai-codex"])
        );
        assert_eq!(agents[0]["skills_dir"], "~/.codex/skills");
    }

    #[test]
    fn writes_responses_wire_api_top_level_provider_and_bearer_token() {
        let merge = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_codex_1",
                    "models": ["gpt-5.4"],
                    "reasoning_effort": "high"
                }
            }),
            false,
        )
        .expect("merge codex plan");
        let merge_edits = merge["operations"][0]["edits"].as_array().expect("edits");
        assert!(merge_edits.contains(&json!({
            "keys": ["model_provider"],
            "value": "zenpie"
        })));
        assert!(merge_edits.contains(&json!({
            "keys": ["model"],
            "value": "gpt-5.4"
        })));
        assert!(merge_edits.contains(&json!({
            "keys": ["model_reasoning_effort"],
            "value": "high"
        })));
        assert!(merge_edits.contains(&json!({
            "keys": ["model_providers", "zenpie", "wire_api"],
            "value": "responses"
        })));
        assert!(merge_edits.contains(&json!({
            "keys": ["model_providers", "zenpie", "experimental_bearer_token"],
            "value": "zpk_codex_1"
        })));
        assert!(merge_edits.contains(&json!({
            "keys": ["profiles", "zenpie"],
            "value": null
        })));
        assert!(merge_edits.contains(&json!({
            "keys": ["mcp_servers", "zenpie", "http_headers"],
            "value": {"Authorization": "Bearer zpk_codex_1"}
        })));
        // 绝不清空用户的其它 [model_providers.*] 表
        assert!(
            !merge_edits
                .iter()
                .any(|e| e["keys"] == json!(["model_providers"]))
        );

        let takeover = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": "zpk_codex_2",
                    "models": ["gpt-5.4"],
                    "reasoning_effort": "xhigh"
                }
            }),
            false,
        )
        .expect("takeover codex plan");
        let takeover_edits = takeover["operations"][0]["edits"]
            .as_array()
            .expect("edits");
        assert!(takeover_edits.contains(&json!({
            "keys": ["model_reasoning_effort"],
            "value": "xhigh"
        })));
        assert!(
            !takeover_edits
                .iter()
                .any(|e| e["keys"] == json!(["model_providers"]))
        );
    }

    #[test]
    fn disabling_sync_models_cleans_zenpie_provider_and_preserves_official_model() {
        use zenpie_plugins_kit::agent::plan_with_reader;
        let input = json!({
            "scope": "global",
            "sync_models": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "zpk_cx"}
        });
        let zenpie_toml = "model_provider = \"zenpie\"\nmodel = \"gpt-5.4\"\n[model_providers.zenpie]\nbase_url = \"http://127.0.0.1:3625/v1\"\n";
        let cleaned = plan_with_reader(&PROFILE, &input, false, |_| Ok(Some(zenpie_toml.into())))
            .expect("cleaned");
        let edits = cleaned["operations"][0]["edits"].as_array().unwrap();
        assert!(edits.contains(&json!({"keys": ["model_providers", "zenpie"]})));
        assert!(edits.contains(&json!({"keys": ["model_provider"]})));
        assert!(edits.contains(&json!({"keys": ["model"]})));
        assert!(
            edits
                .iter()
                .any(|e| e["keys"] == json!(["mcp_servers", "zenpie", "url"]))
        );

        let official_toml = "model = \"gpt-5.4\"\n";
        let untouched =
            plan_with_reader(&PROFILE, &input, false, |_| Ok(Some(official_toml.into())))
                .expect("untouched");
        let uedits = untouched["operations"][0]["edits"].as_array().unwrap();
        assert!(!uedits.iter().any(|e| e["keys"] == json!(["model"])));
    }
}
