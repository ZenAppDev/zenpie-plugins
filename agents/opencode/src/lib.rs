//! `agent-opencode`：OpenCode 接入（Plan-Only）。
//!
//! 对齐 OpenCode V2 官方 Schema（`https://opencode.ai/config.json`）：
//! - 全局路径统一使用 `~/.config/opencode/`（Windows / macOS / Linux 三平台默认均读此目录，
//!   避免 Windows 上 `$CONFIG_DIR` 解析为 `%APPDATA%` 导致配置未生效）；
//! - `opencode.json`：
//!   - `providers.zenpie`：使用原生包 `@opencode/ai/providers/openai-compatible`、
//!     `settings.baseURL`（指向网关 `/v1`）、`compatibility.supportsPromptCacheKey = true`
//!     以及带 `name` / `capabilities`（含可选 `reasoning.effort`）、可选 `limit`（`context` / `output`）
//!     与 V2 `variants` 数组的 OpenCode V2 `models` 条目；
//!   - `model`：当网关返回了默认/可用模型时，设为 `"zenpie/<首项模型>"`（默认路由置顶），
//!     让 OpenCode 启动即默认使用 ZenPie；
//!   - `mcp.servers.zenpie`：`type = "remote"`、`url` 指向网关 `/mcp`、`oauth = false`
//!     （避免对本地/Bearer 网关触发 OAuth 自动探测）；
//!   - 若旧版 `agent-opencode` 遗留了 V1 键 `provider.zenpie` / `mcp.zenpie`，同步与解绑时一并清理；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, FileEdit, FileEdits, Gateway, ModelCleanup, Profile, Scope, Structured,
    clamp_agent_thinking_level, clamp_token_limits, entry, jsonc_has_path, jsonc_str_at,
    parse_jsonc,
};

const OPENCODE_DEFAULT_MAX_TOKENS: u64 = 16_384;

fn normalize_opencode_effort(raw: &str) -> String {
    let norm = raw.trim().to_ascii_lowercase();
    if norm == "off" {
        "none".to_string()
    } else {
        norm
    }
}

fn config(gw: &Gateway) -> Vec<Entry> {
    let mut edits = Vec::new();
    if gw.sync_models {
        let mut settings = json!({"baseURL": gw.v1});
        if let Some(k) = &gw.key {
            settings["apiKey"] = json!(k);
        }
        let resolved = gw.unique_resolved_models();
        let mut default_has_efforts = false;
        let models: Map<String, Value> = resolved
            .iter()
            .enumerate()
            .map(|(idx, m)| {
                let mut normalized_efforts: Vec<String> = Vec::new();
                for effort in &m.reasoning_efforts {
                    let norm = normalize_opencode_effort(effort);
                    if !norm.is_empty() && !normalized_efforts.contains(&norm) {
                        normalized_efforts.push(norm);
                    }
                }
                if idx == 0 {
                    default_has_efforts = !normalized_efforts.is_empty();
                }
                let input = if m.supports_images == Some(true) {
                    json!(["text", "image"])
                } else {
                    json!(["text"])
                };
                let mut capabilities = json!({
                    "tools": true,
                    "input": input,
                    "output": ["text"],
                });
                if !normalized_efforts.is_empty() {
                    capabilities["reasoning"] = json!({
                        "supported": true,
                        "effort": normalized_efforts,
                    });
                }
                let mut model_obj = json!({
                    "name": m.label,
                    "capabilities": capabilities,
                });
                let (ctx, out) = clamp_token_limits(
                    m.max_tokens,
                    m.max_output_tokens,
                    OPENCODE_DEFAULT_MAX_TOKENS,
                );
                let mut limit = Map::new();
                if let Some(ctx) = ctx {
                    limit.insert("context".to_string(), json!(ctx));
                }
                if let Some(out) = out {
                    limit.insert("output".to_string(), json!(out));
                }
                if !limit.is_empty() {
                    model_obj["limit"] = Value::Object(limit);
                }
                if !normalized_efforts.is_empty() {
                    let variants: Vec<Value> = normalized_efforts
                        .iter()
                        .map(|effort| {
                            json!({
                                "id": effort,
                                "body": {"reasoning_effort": effort},
                            })
                        })
                        .collect();
                    model_obj["variants"] = Value::Array(variants);
                }
                (m.id.clone(), model_obj)
            })
            .collect();
        let provider_obj = json!({
            "name": "ZenPie",
            "package": "@opencode/ai/providers/openai-compatible",
            "compatibility": {
                "supportsPromptCacheKey": true,
            },
            "settings": settings,
            "models": models,
        });
        if gw.full_takeover {
            edits.push(entry(&["providers"], json!({"zenpie": provider_obj})));
            edits.push(entry(&["provider"], Value::Null));
        } else {
            edits.push(entry(&["providers", "zenpie"], provider_obj));
            // 清理旧版插件写入的 OpenCode V1 键（不存在时 zenpie-edit 直接跳过）
            edits.push(entry(&["provider", "zenpie"], Value::Null));
        }
        if let Some(default_model) = resolved.first() {
            let model_ref = if gw.reasoning_effort_changed {
                match &gw.reasoning_effort {
                    Some(effort) if default_has_efforts => {
                        match clamp_agent_thinking_level(
                            effort,
                            &default_model.reasoning_efforts,
                            false,
                        ) {
                            Some("off") => format!("zenpie/{}#none", default_model.id),
                            Some(clamped) => format!("zenpie/{}#{clamped}", default_model.id),
                            None => format!("zenpie/{}", default_model.id),
                        }
                    }
                    _ => format!("zenpie/{}", default_model.id),
                }
            } else {
                format!("zenpie/{}", default_model.id)
            };
            edits.push(entry(&["model"], json!(model_ref)));
        }
    }
    if gw.sync_mcp {
        let mut mcp = json!({
            "type": "remote",
            "url": gw.mcp,
            "oauth": false,
        });
        if let Some(b) = gw.bearer() {
            mcp["headers"] = json!({"Authorization": b});
        }
        if gw.full_takeover {
            edits.push(entry(&["mcp", "servers"], json!({"zenpie": mcp})));
        } else {
            edits.push(entry(&["mcp", "servers", "zenpie"], mcp));
        }
        edits.push(entry(&["mcp", "zenpie"], Value::Null));
    }
    edits
}

const OWNED: &[&[&str]] = &[
    &["providers", "zenpie"],
    &["mcp", "servers", "zenpie"],
    &["provider", "zenpie"],
    &["mcp", "zenpie"],
    &["model"],
];

fn cleanup_config(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let mut keys: Vec<&'static [&'static str]> = Vec::new();
    if jsonc_has_path(&doc, &["providers", "zenpie"]) {
        keys.push(&["providers", "zenpie"]);
    }
    if jsonc_has_path(&doc, &["provider", "zenpie"]) {
        keys.push(&["provider", "zenpie"]);
    }
    if jsonc_str_at(&doc, &["model"]).is_some_and(|m| m.starts_with("zenpie/")) {
        keys.push(&["model"]);
    }
    keys
}

const OPENCODE_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.config/opencode/opencode.json",
        format: "jsonc",
        keys_to_remove: cleanup_config,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/opencode.json",
        format: "jsonc",
        keys_to_remove: cleanup_config,
    },
];

fn preserve_effort_suffix(raw: Option<&str>, gw: Option<&Gateway>) -> Vec<FileEdit> {
    let Some(gw) = gw.filter(|g| g.sync_models && !g.reasoning_effort_changed) else {
        return Vec::new();
    };
    let Some(doc) = raw.and_then(parse_jsonc) else {
        return Vec::new();
    };
    let resolved = gw.unique_resolved_models();
    let Some(default_model) = resolved.first() else {
        return Vec::new();
    };
    let prefix = format!("zenpie/{}#", default_model.id);
    if let Some(existing) = jsonc_str_at(&doc, &["model"])
        && let Some(suffix) = existing.strip_prefix(&prefix)
        && !suffix.trim().is_empty()
    {
        return vec![FileEdit::set(&["model"], json!(existing))];
    }
    Vec::new()
}

const OPENCODE_FILE_EDITS: &[FileEdits] = &[
    FileEdits {
        scope: BackupScope::Global,
        path: "~/.config/opencode/opencode.json",
        format: "jsonc",
        edits: preserve_effort_suffix,
    },
    FileEdits {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/opencode.json",
        format: "jsonc",
        edits: preserve_effort_suffix,
    },
];

pub static PROFILE: Profile = Profile {
    plugin_id: "agent-opencode",
    agent_id: "opencode",
    label: "OpenCode",
    short_label: Some("OpenCode"),
    aliases: &["open-code", "open_code"],
    binary: "opencode",
    probe_paths: &[
        "~/.opencode/bin/opencode",
        "%LOCALAPPDATA%/Programs/ai.opencode.desktop/OpenCode.exe",
        "%LOCALAPPDATA%/Programs/ai.opencode.desktop/resources/opencode-cli.exe",
        "%LOCALAPPDATA%/Programs/ai.opencode.desktop.beta/OpenCode Beta.exe",
        "%LOCALAPPDATA%/Programs/ai.opencode.desktop.beta/resources/opencode-cli.exe",
        "%LOCALAPPDATA%/Programs/ai.opencode.desktop.dev/OpenCode Dev.exe",
        "%LOCALAPPDATA%/Programs/ai.opencode.desktop.dev/resources/opencode-cli.exe",
        "%LOCALAPPDATA%/Programs/@opencodedesktop/OpenCode.exe",
        "%LOCALAPPDATA%/Programs/OpenCode Rune/opencode-desktop.exe",
        "%LOCALAPPDATA%/Programs/OpenCode Rune/opencode-cli.exe",
        "%LOCALAPPDATA%/Programs/OpenCode Rune Stable/opencode-desktop.exe",
        "%LOCALAPPDATA%/Programs/OpenCode Rune Stable/opencode-cli.exe",
        "%LOCALAPPDATA%/Programs/OpenCode Rune Beta/opencode-desktop.exe",
        "%LOCALAPPDATA%/Programs/OpenCode Rune Beta/opencode-cli.exe",
        "%LOCALAPPDATA%/Programs/OpenCode/OpenCode.exe",
        "%LOCALAPPDATA%/OpenCode/OpenCode.exe",
        "%LOCALAPPDATA%/OpenCode/opencode-cli.exe",
        "%ProgramFiles%/OpenCode/OpenCode.exe",
        "%ProgramFiles%/OpenCode/opencode-cli.exe",
        "/Applications/OpenCode.app/Contents/MacOS/OpenCode",
        "/Applications/OpenCode.app/Contents/Resources/opencode-cli",
        "~/Applications/OpenCode.app/Contents/MacOS/OpenCode",
        "~/Applications/OpenCode.app/Contents/Resources/opencode-cli",
        "/Applications/OpenCode Beta.app/Contents/MacOS/OpenCode Beta",
        "/Applications/OpenCode Beta.app/Contents/Resources/opencode-cli",
        "~/Applications/OpenCode Beta.app/Contents/MacOS/OpenCode Beta",
        "~/Applications/OpenCode Beta.app/Contents/Resources/opencode-cli",
        "/Applications/OpenCode Dev.app/Contents/MacOS/OpenCode Dev",
        "/Applications/OpenCode Dev.app/Contents/Resources/opencode-cli",
        "~/Applications/OpenCode Dev.app/Contents/MacOS/OpenCode Dev",
        "~/Applications/OpenCode Dev.app/Contents/Resources/opencode-cli",
        "/Applications/OpenCode (Rune).app/Contents/MacOS/opencode-desktop",
        "/Applications/OpenCode (Rune).app/Contents/Resources/opencode-cli",
        "~/Applications/OpenCode (Rune).app/Contents/MacOS/opencode-desktop",
        "~/Applications/OpenCode (Rune).app/Contents/Resources/opencode-cli",
        "/opt/OpenCode/ai.opencode",
        "/opt/OpenCode/resources/opencode-cli",
        "/opt/OpenCode Beta/ai.opencode.desktop.beta",
        "/opt/OpenCode Beta/resources/opencode-cli",
        "/opt/OpenCode Dev/ai.opencode.desktop.dev",
        "/opt/OpenCode Dev/resources/opencode-cli",
        "/usr/bin/opencode-rune",
        "/usr/share/opencode-rune/opencode-cli",
    ],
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
    model_cleanups: OPENCODE_CLEANUPS,
    file_edits: OPENCODE_FILE_EDITS,
    progressive_skills: true,
    supports_reasoning_effort: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin_with_file_edits!(PROFILE);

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
        assert_eq!(edits.len(), 5);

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
                    "claude-sonnet": {
                        "name": "claude-sonnet",
                        "capabilities": {
                            "tools": true,
                            "input": ["text"],
                            "output": ["text"],
                        },
                    },
                    "gpt-5": {
                        "name": "gpt-5",
                        "capabilities": {
                            "tools": true,
                            "input": ["text"],
                            "output": ["text"],
                        },
                    },
                },
            })
        );

        assert_eq!(
            edits[1],
            json!({"keys": ["provider", "zenpie"], "value": null})
        );
        assert_eq!(
            edits[2],
            json!({"keys": ["model"], "value": "zenpie/claude-sonnet"})
        );
        assert_eq!(edits[3]["keys"], json!(["mcp", "servers", "zenpie"]));
        assert_eq!(
            edits[3]["value"],
            json!({
                "type": "remote",
                "url": "http://127.0.0.1:3625/mcp",
                "oauth": false,
                "headers": {"Authorization": "Bearer zpk_oc"},
            })
        );
        // V2 Mcp.RemoteConfigEncoded 禁止 enabled 字段
        assert!(edits[3]["value"].get("enabled").is_none());
        assert_eq!(edits[4], json!({"keys": ["mcp", "zenpie"], "value": null}));

        assert_eq!(ops[1]["path"], "~/.config/opencode/AGENTS.md");
        assert_eq!(ops[1]["body"], "Use ZenPie MCP.");

        assert_eq!(ops[2]["kind"], "sync_skill");
        assert_eq!(ops[2]["target"], "~/.config/opencode/skills");
    }

    #[test]
    fn full_takeover_replaces_providers_mcp_and_rules() {
        let input = json!({
            "scope": "global",
            "mode": "full_takeover",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_oc",
                "models": ["MiniMax-M4"],
            },
            "rules": "# Full Takeover\n",
        });
        let p = plan(&PROFILE, &input, false).expect("takeover plan");
        let ops = p["operations"].as_array().expect("ops");
        let edits = ops[0]["edits"].as_array().expect("edits");
        assert_eq!(edits[0]["keys"], json!(["providers"]));
        assert!(edits[0]["value"].get("zenpie").is_some());
        assert_eq!(edits[1], json!({"keys": ["provider"], "value": null}));
        assert_eq!(
            edits[2],
            json!({"keys": ["model"], "value": "zenpie/MiniMax-M4"})
        );
        assert_eq!(edits[3]["keys"], json!(["mcp", "servers"]));
        assert!(edits[3]["value"].get("zenpie").is_some());
        assert_eq!(ops[1]["kind"], "manage_owned_file");
        assert_eq!(ops[1]["path"], "~/.config/opencode/AGENTS.md");
    }

    #[test]
    fn dimension_toggles_skip_unchecked_sections() {
        let input = json!({
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["MiniMax-M4"]},
            "rules": "# Rules Only\n",
        });
        let p = plan(&PROFILE, &input, false).expect("rules only plan");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["kind"], "edit_managed_markdown");
        assert_eq!(ops[0]["path"], "~/.config/opencode/AGENTS.md");
    }

    #[test]
    fn empty_models_omits_default_model_field() {
        let input = json!({
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": []},
        });
        let p = plan(&PROFILE, &input, false).expect("plan");
        let edits = p["operations"][0]["edits"].as_array().expect("edits");
        assert_eq!(edits.len(), 4);
        assert!(!edits.iter().any(|e| e["keys"] == json!(["model"])));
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
            edits[3]["value"],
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
                {"keys": ["model"]},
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
        assert_eq!(agents[0]["label"], "OpenCode");
        assert_eq!(agents[0]["short_label"], "OpenCode");
        assert_eq!(agents[0]["aliases"], json!(["open-code", "open_code"]));
        assert_eq!(agents[0]["skills_dir"], "~/.config/opencode/skills");
        assert_eq!(agents[0]["scopes"], json!(["global", "workspace"]));
        let ui = describe(&PROFILE);
        let rows = ui["nodes"][0]["children"][2]["rows"]
            .as_array()
            .expect("rows");
        assert!(rows.contains(&json!(["~/.config/opencode/opencode.json", "jsonc"])));
    }

    #[test]
    fn model_details_emits_provider_labels_while_preserving_routing_ids() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_oc",
                "models": ["anthropic/claude-sonnet-4", "zenmux-builder/claude-sonnet-4"],
                "model_details": [
                    {
                        "id": "anthropic/claude-sonnet-4",
                        "display_name": "claude-sonnet-4 (Anthropic)",
                        "provider": "anthropic",
                        "provider_label": "Anthropic"
                    },
                    {
                        "id": "zenmux-builder/claude-sonnet-4",
                        "provider": "zenmux-builder",
                        "provider_label": "ZenMux Builder"
                    }
                ]
            }
        });
        let p = plan(&PROFILE, &input, false).expect("enriched opencode plan");
        let edits = p["operations"][0]["edits"].as_array().expect("edits");
        let models = &edits[0]["value"]["models"];
        assert_eq!(
            models["anthropic/claude-sonnet-4"]["name"],
            "claude-sonnet-4 (Anthropic)"
        );
        assert_eq!(
            models["zenmux-builder/claude-sonnet-4"]["name"],
            "zenmux-builder/claude-sonnet-4 (ZenMux Builder)"
        );
        assert_eq!(
            edits[2],
            json!({"keys": ["model"], "value": "zenpie/anthropic/claude-sonnet-4"})
        );
    }

    #[test]
    fn emits_model_variants_and_effort_suffix_for_opencode() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "models": ["anthropic/claude-sonnet-4", "openai/gpt-4o-mini"],
                "reasoning_effort": "high",
                "model_details": [
                    {
                        "id": "anthropic/claude-sonnet-4",
                        "display_name": "claude-sonnet-4 (Anthropic)",
                        "reasoning_efforts": ["low", "medium", "high", "max"]
                    },
                    {
                        "id": "openai/gpt-4o-mini",
                        "display_name": "gpt-4o-mini (OpenAI)"
                    }
                ]
            }
        });
        let p = plan(&PROFILE, &input, false).expect("opencode effort plan");
        let edits = p["operations"][0]["edits"].as_array().expect("edits");
        let models = &edits[0]["value"]["models"];
        assert_eq!(
            models["anthropic/claude-sonnet-4"]["capabilities"]["reasoning"],
            json!({
                "supported": true,
                "effort": ["low", "medium", "high", "max"]
            })
        );
        assert_eq!(
            models["anthropic/claude-sonnet-4"]["variants"],
            json!([
                {"id": "low", "body": {"reasoning_effort": "low"}},
                {"id": "medium", "body": {"reasoning_effort": "medium"}},
                {"id": "high", "body": {"reasoning_effort": "high"}},
                {"id": "max", "body": {"reasoning_effort": "max"}}
            ])
        );
        assert!(
            models["openai/gpt-4o-mini"]["capabilities"]
                .get("reasoning")
                .is_none()
        );
        assert!(models["openai/gpt-4o-mini"].get("variants").is_none());
        assert_eq!(
            edits[2],
            json!({"keys": ["model"], "value": "zenpie/anthropic/claude-sonnet-4#high"})
        );

        // `off` is normalized to OpenCode V2 `none` and deduplicated.
        let off_input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "models": ["openai/gpt-5.4"],
                "reasoning_effort": "off",
                "model_details": [
                    {
                        "id": "openai/gpt-5.4",
                        "display_name": "gpt-5.4",
                        "reasoning_efforts": ["off", "none", "low", "medium", "high", "xhigh"]
                    }
                ]
            }
        });
        let off_plan = plan(&PROFILE, &off_input, false).expect("opencode off plan");
        let off_edits = off_plan["operations"][0]["edits"]
            .as_array()
            .expect("edits");
        let off_model = &off_edits[0]["value"]["models"]["openai/gpt-5.4"];
        assert_eq!(
            off_model["capabilities"]["reasoning"]["effort"],
            json!(["none", "low", "medium", "high", "xhigh"])
        );
        assert_eq!(
            off_model["variants"][0],
            json!({"id": "none", "body": {"reasoning_effort": "none"}})
        );
        assert_eq!(
            off_edits[2],
            json!({"keys": ["model"], "value": "zenpie/openai/gpt-5.4#none"})
        );
    }

    #[test]
    fn emits_model_token_limits_for_opencode() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "models": [
                    "anthropic/claude-sonnet-4",
                    "openai/gpt-5",
                    "bare-model"
                ],
                "model_details": [
                    {
                        "id": "anthropic/claude-sonnet-4",
                        "display_name": "claude-sonnet-4 (Anthropic)",
                        "max_tokens": 512000,
                        "max_output_tokens": 64000
                    },
                    {
                        "id": "openai/gpt-5",
                        "max_tokens": 256000
                    }
                ]
            }
        });
        let p = plan(&PROFILE, &input, false).expect("opencode limits plan");
        let edits = p["operations"][0]["edits"].as_array().expect("edits");
        let models = &edits[0]["value"]["models"];
        assert_eq!(
            models["anthropic/claude-sonnet-4"]["limit"],
            json!({"context": 512000, "output": 64000})
        );
        assert_eq!(models["openai/gpt-5"]["limit"], json!({"context": 256000}));
        assert!(models["bare-model"].get("limit").is_none());
    }

    #[test]
    fn disabling_sync_models_cleans_zenpie_provider_and_keeps_own_model() {
        use zenpie_plugins_kit::agent::plan_with_reader;
        let input = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let zenpie_cfg = r#"{"providers":{"zenpie":{}},"model":"zenpie/claude-sonnet"}"#;
        let cleaned = plan_with_reader(&PROFILE, &input, false, |_| Ok(Some(zenpie_cfg.into())))
            .expect("cleaned");
        assert_eq!(
            cleaned["operations"][0]["edits"],
            json!([{"keys": ["providers", "zenpie"]}, {"keys": ["model"]}])
        );

        let own_cfg = r#"{"providers":{"zenpie":{}},"model":"anthropic/claude-sonnet"}"#;
        let partial = plan_with_reader(&PROFILE, &input, false, |_| Ok(Some(own_cfg.into())))
            .expect("partial");
        assert_eq!(
            partial["operations"][0]["edits"],
            json!([{"keys": ["providers", "zenpie"]}])
        );
    }
}
