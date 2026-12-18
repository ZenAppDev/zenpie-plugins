//! `agent-agy`：Antigravity CLI（`agy`）接入（Plan-Only）。
//!
//! 贴合 Antigravity CLI 真实行为：
//! - `~/.gemini/antigravity-cli/zenpie-settings.json`：独立受管伴随配置文件，写入
//!   `modelProvider = "gemini"`、默认 `model` 与 `customModelsConfig.customModels`（全部网关模型以
//!   `zenpie/<model-id>` 登记为 `API_PROVIDER_GOOGLE_GEMINI`）；原 `settings.json` 只读不改，
//!   避免把 `modelProvider = "gemini"` 写死导致 Google 账号登录与 `agy remote-control` 失效；
//! - `merge` 模式下自动只读携带 `~/.gemini/antigravity-cli/settings.json` 中用户自有的非 `zenpie/`
//!   自定义模型（因为 `agy --settings` 会整块接管 `customModels`）；`full_takeover` 模式下仅保留
//!   ZenPie 网关模型；`plan-unsync` 时直接删除 `zenpie-settings.json`；
//! - `agy` 对自定义模型拒绝 `/effort` 调整，且 `customModels` 接受的 `thinkingLevel` 为
//!   `low` / `medium` / `high` / `xhigh` / `max`；当某模型声明了至少 2 档 `agy` 支持的思考强度时，
//!   额外列出 `zenpie/<model-id>:<level>` 条目并在默认模型启用对应档位（无档位或关闭思考时保持基础项）；
//! - `~/.gemini/config/mcp_config.json`：写入 `mcpServers.zenpie`（Streamable HTTP `url` + 可选
//!   `Authorization` 请求头）；
//! - 全局规则 `~/.gemini/config/AGENTS.md`、项目规则 `$WORKSPACE/AGENTS.md`（受管 Markdown 区块）；
//! - 全局技能 `~/.gemini/config/skills`、项目技能 `$WORKSPACE/.agents/skills`。

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::agent::{
    AuthDeliverySpec, BackupScope, Entry, Gateway, LaunchSpec, MCP_SERVERS_OWNED, OwnedFile,
    OwnedFileAction, Profile, ResolvedModel, Scope, Structured, clamp_thinking_level, entry,
    has_reasoning_effort, parse_jsonc,
};

const AGY_GEMINI_PROVIDER: &str = "API_PROVIDER_GOOGLE_GEMINI";
const ZENPIE_MODEL_PREFIX: &str = "zenpie/";

/// `agy` 在 `customModels.<key>.thinkingLevel` 中接受的思考强度档位（由弱到强）。
const AGY_THINKING_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// 计算某个模型在 `agy` 中应展开的思考强度档位：仅保留 `AGY_THINKING_LEVELS` 且至少 2 档时才展开。
fn agy_thinking_levels(efforts: &[String]) -> Vec<&'static str> {
    let out: Vec<&'static str> = AGY_THINKING_LEVELS
        .into_iter()
        .filter(|lvl| has_reasoning_effort(efforts, lvl))
        .collect();
    if out.len() < 2 { Vec::new() } else { out }
}

/// 选择默认写入 `zenpie-settings.json` 的 `model` 键名：
/// 当配置了有效思考强度且默认模型展开了 `>= 2` 档 `agy` 档位时，裁剪匹配到对应 `:<level>` 变体；
/// 未配置、`none`/`off` 或模型未展开档位时保持基础项 `zenpie/<id>`。
fn select_default_model(model: &ResolvedModel, reasoning_effort: Option<&str>) -> String {
    let base = format!("{ZENPIE_MODEL_PREFIX}{}", model.id);
    let levels = agy_thinking_levels(&model.reasoning_efforts);
    if levels.len() < 2 {
        return base;
    }
    let Some(raw) = reasoning_effort else {
        return base;
    };
    let desired = match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" => "minimal",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" => "xhigh",
        "max" => "max",
        _ => return base,
    };
    match clamp_thinking_level(desired, &levels) {
        Some(level) => format!("{base}:{level}"),
        None => base,
    }
}

/// 从只读的 `settings.json` 文本中提取用户自有的（非 `zenpie/` 前缀）自定义模型条目。
fn extract_own_custom_models(base_raw: Option<&str>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(doc) = base_raw.and_then(parse_jsonc) else {
        return out;
    };
    let Some(custom) = doc
        .get("customModelsConfig")
        .and_then(|c| c.get("customModels"))
        .and_then(Value::as_object)
    else {
        return out;
    };
    for (k, v) in custom {
        if !k.starts_with(ZENPIE_MODEL_PREFIX) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

/// 渲染 `~/.gemini/antigravity-cli/zenpie-settings.json`。
pub fn render_zenpie_settings(
    gw: &Gateway,
    base_raw: Option<&str>,
) -> Result<OwnedFileAction, PluginError> {
    if !gw.sync_models {
        return Ok(OwnedFileAction::DeleteIfExists);
    }
    let mut custom = if gw.full_takeover {
        Map::new()
    } else {
        extract_own_custom_models(base_raw)
    };
    let resolved = gw.unique_resolved_models();
    for m in &resolved {
        custom.insert(
            format!("{ZENPIE_MODEL_PREFIX}{}", m.id),
            json!({
                "apiProvider": AGY_GEMINI_PROVIDER,
                "modelName": m.id,
            }),
        );
        for level in agy_thinking_levels(&m.reasoning_efforts) {
            custom.insert(
                format!("{ZENPIE_MODEL_PREFIX}{}:{level}", m.id),
                json!({
                    "apiProvider": AGY_GEMINI_PROVIDER,
                    "modelName": m.id,
                    "thinkingLevel": level,
                }),
            );
        }
    }

    let mut doc = Map::new();
    if let Some(default_model) = resolved.first() {
        doc.insert(
            "model".to_string(),
            json!(select_default_model(
                default_model,
                gw.reasoning_effort.as_deref()
            )),
        );
    }
    doc.insert("modelProvider".to_string(), json!("gemini"));
    doc.insert(
        "customModelsConfig".to_string(),
        json!({ "customModels": Value::Object(custom) }),
    );
    let mut rendered = serde_json::to_string_pretty(&Value::Object(doc))
        .map_err(|e| PluginError::internal(format!("序列化 zenpie-settings.json 失败：{e}")))?;
    rendered.push('\n');
    Ok(OwnedFileAction::Write(rendered))
}

/// 生成 `~/.gemini/config/mcp_config.json` 中的 Streamable HTTP MCP 项。
fn mcp_config(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_mcp {
        return Vec::new();
    }
    let mut server = json!({ "url": gw.mcp });
    if let Some(b) = gw.bearer() {
        server["headers"] = json!({ "Authorization": b });
    }
    if gw.full_takeover {
        vec![entry(&["mcpServers"], json!({ "zenpie": server }))]
    } else {
        vec![entry(&["mcpServers", "zenpie"], server)]
    }
}

const AGY_OWNED_FILES: &[OwnedFile] = &[OwnedFile {
    scope: BackupScope::Global,
    path: "~/.gemini/antigravity-cli/zenpie-settings.json",
    format: "json",
    base_path: Some("~/.gemini/antigravity-cli/settings.json"),
    render: render_zenpie_settings,
}];

/// Antigravity CLI（`agy`）接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-agy",
    agent_id: "agy",
    label: "Antigravity CLI",
    short_label: Some("agy"),
    aliases: &["antigravity-cli", "antigravity", "antigravity_cli"],
    binary: "agy",
    probe_paths: &[
        "~/.local/bin/agy",
        "~/.gemini/antigravity-cli/bin/agy",
        "%LOCALAPPDATA%/agy/agy.exe",
    ],
    auth_delivery: Some(AuthDeliverySpec {
        kind: "env_vars",
        agent_key_id: "agy",
        keychain: None,
        notice: "开启 Shell 自动接管后，直接运行 agy 即可经 ZenPie 网关启动（agy remote-control 保持原样走 Google 账号登录）；若在已打开终端或未启用自动接管时手动启动，请设置 GOOGLE_GEMINI_BASE_URL、GEMINI_API_KEY 并附加 --settings ~/.gemini/antigravity-cli/zenpie-settings.json --model zenpie/<model-id>。",
    }),
    launch: Some(LaunchSpec {
        env: &[
            ("GEMINI_API_KEY", "{key}"),
            ("GOOGLE_GEMINI_BASE_URL", "{url}"),
        ],
        args: &["--settings", "{config}"],
        config_path: Some("~/.gemini/antigravity-cli/zenpie-settings.json"),
        model_field: Some("model"),
        model_flag: Some("--model"),
        plain_args: &["remote-control", "--remote-control", "-remote-control"],
    }),
    global: Scope {
        structured: &[Structured {
            path: "~/.gemini/config/mcp_config.json",
            format: "jsonc",
            entries: mcp_config,
            owned: MCP_SERVERS_OWNED,
        }],
        rules: Some("~/.gemini/config/AGENTS.md"),
        skills: Some("~/.gemini/config/skills"),
    },
    workspace: Some(Scope {
        structured: &[],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.agents/skills"),
    }),
    owned_files: AGY_OWNED_FILES,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{describe, list_agents, plan, plan_with_reader};

    fn parse_owned_settings(plan: &Value) -> Value {
        let op = plan["operations"]
            .as_array()
            .expect("operations")
            .iter()
            .find(|op| {
                op["kind"] == "manage_owned_file"
                    && op["path"] == "~/.gemini/antigravity-cli/zenpie-settings.json"
            })
            .expect("zenpie-settings.json op");
        serde_json::from_str(op["content"].as_str().expect("json content"))
            .expect("valid zenpie-settings.json")
    }

    #[test]
    fn exports_metadata_aliases_probe_paths_and_ui_files() {
        let listed = list_agents(&PROFILE);
        assert_eq!(listed[0]["id"], "agy");
        assert_eq!(listed[0]["label"], "Antigravity CLI");
        assert_eq!(listed[0]["short_label"], "agy");
        assert_eq!(
            listed[0]["aliases"],
            json!(["antigravity-cli", "antigravity", "antigravity_cli"])
        );
        assert_eq!(listed[0]["binary"], "agy");
        assert_eq!(listed[0]["skills_dir"], "~/.gemini/config/skills");
        assert_eq!(listed[0]["scopes"], json!(["global", "workspace"]));
        assert_eq!(listed[0]["auth_delivery"]["kind"], "env_vars");
        assert_eq!(listed[0]["auth_delivery"]["agent_key_id"], "agy");
        let notice = listed[0]["auth_delivery"]["notice"]
            .as_str()
            .expect("notice");
        assert!(notice.contains("Shell"));
        assert!(notice.contains("--model"));
        assert_eq!(
            listed[0]["launch"],
            json!({
                "env": {
                    "GEMINI_API_KEY": "{key}",
                    "GOOGLE_GEMINI_BASE_URL": "{url}",
                },
                "args": ["--settings", "{config}"],
                "config_path": "~/.gemini/antigravity-cli/zenpie-settings.json",
                "model_field": "model",
                "model_flag": "--model",
                "plain_args": ["remote-control", "--remote-control", "-remote-control"],
            })
        );
        assert!(
            listed[0]["probe_paths"]
                .as_array()
                .expect("probe_paths")
                .contains(&json!("~/.local/bin/agy"))
        );

        let ui = describe(&PROFILE);
        let rows = ui["nodes"][0]["children"][2]["rows"]
            .as_array()
            .expect("rows");
        assert!(rows.contains(&json!([
            "~/.gemini/antigravity-cli/zenpie-settings.json",
            "json"
        ])));
        assert!(rows.contains(&json!(["~/.gemini/config/mcp_config.json", "jsonc"])));
        assert!(rows.contains(&json!(["~/.gemini/config/AGENTS.md", "markdown"])));
    }

    #[test]
    fn carries_users_own_custom_models_from_settings_json_in_merge_and_drops_them_in_takeover() {
        let base_settings = r#"{
            // user custom models in settings.json
            "model": "gemini-4-neon-high",
            "customModelsConfig": {
                "customModels": {
                    "my-claude": { "apiProvider": "API_PROVIDER_ANTHROPIC", "modelName": "claude-sonnet-4-5" },
                    "zenpie/old": { "apiProvider": "API_PROVIDER_GOOGLE_GEMINI", "modelName": "old" },
                },
            },
        }"#;

        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_agy",
                "models": ["deepseek/pro", "deepseek/flash"]
            }
        });
        let merge_plan = plan_with_reader(&PROFILE, &input, false, |path| {
            if path == "~/.gemini/antigravity-cli/settings.json" {
                Ok(Some(base_settings.to_string()))
            } else {
                Ok(None)
            }
        })
        .expect("merge plan");
        let merge_doc = parse_owned_settings(&merge_plan);
        assert_eq!(
            merge_doc,
            json!({
                "model": "zenpie/deepseek/pro",
                "modelProvider": "gemini",
                "customModelsConfig": {
                    "customModels": {
                        "my-claude": {
                            "apiProvider": "API_PROVIDER_ANTHROPIC",
                            "modelName": "claude-sonnet-4-5"
                        },
                        "zenpie/deepseek/pro": {
                            "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                            "modelName": "deepseek/pro"
                        },
                        "zenpie/deepseek/flash": {
                            "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                            "modelName": "deepseek/flash"
                        }
                    }
                }
            })
        );

        let takeover_input = json!({
            "scope": "global",
            "mode": "full_takeover",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_agy",
                "models": ["deepseek/pro"]
            }
        });
        let takeover_plan = plan_with_reader(&PROFILE, &takeover_input, false, |path| {
            if path == "~/.gemini/antigravity-cli/settings.json" {
                Ok(Some(base_settings.to_string()))
            } else {
                Ok(None)
            }
        })
        .expect("takeover plan");
        let takeover_doc = parse_owned_settings(&takeover_plan);
        assert_eq!(
            takeover_doc["customModelsConfig"]["customModels"],
            json!({
                "zenpie/deepseek/pro": {
                    "apiProvider": "API_PROVIDER_GOOGLE_GEMINI",
                    "modelName": "deepseek/pro"
                }
            })
        );
    }

    #[test]
    fn expands_thinking_levels_only_when_two_or_more_agy_levels_and_selects_default_effort() {
        let make_input = |effort: Option<&str>| {
            let mut gw = json!({
                "base_url": "http://127.0.0.1:3625",
                "models": [
                    "sf/gemini-4-neon",
                    "deepseek/pro",
                    "kimi/k2",
                    "plain/model",
                    "old/model",
                    "deepseek/pro"
                ],
                "model_details": [
                    {
                        "id": "sf/gemini-4-neon",
                        "reasoning_efforts": ["low", "medium", "high", "xhigh"]
                    },
                    {
                        "id": "deepseek/pro",
                        "reasoning_efforts": ["none", "high", "max"]
                    },
                    {
                        "id": "kimi/k2",
                        "reasoning_efforts": ["none", "high"]
                    },
                    {
                        "id": "plain/model",
                        "reasoning_efforts": []
                    }
                ]
            });
            if let Some(e) = effort {
                gw["reasoning_effort"] = json!(e);
            }
            json!({ "scope": "global", "gateway": gw })
        };

        let no_effort = plan(&PROFILE, &make_input(None), false).expect("no effort");
        let doc = parse_owned_settings(&no_effort);
        assert_eq!(doc["model"], "zenpie/sf/gemini-4-neon");
        assert_eq!(
            doc["customModelsConfig"]["customModels"],
            json!({
                "zenpie/sf/gemini-4-neon": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "sf/gemini-4-neon" },
                "zenpie/sf/gemini-4-neon:low": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "sf/gemini-4-neon", "thinkingLevel": "low" },
                "zenpie/sf/gemini-4-neon:medium": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "sf/gemini-4-neon", "thinkingLevel": "medium" },
                "zenpie/sf/gemini-4-neon:high": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "sf/gemini-4-neon", "thinkingLevel": "high" },
                "zenpie/sf/gemini-4-neon:xhigh": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "sf/gemini-4-neon", "thinkingLevel": "xhigh" },
                "zenpie/deepseek/pro": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "deepseek/pro" },
                "zenpie/deepseek/pro:high": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "deepseek/pro", "thinkingLevel": "high" },
                "zenpie/deepseek/pro:max": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "deepseek/pro", "thinkingLevel": "max" },
                "zenpie/kimi/k2": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "kimi/k2" },
                "zenpie/plain/model": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "plain/model" },
                "zenpie/old/model": { "apiProvider": AGY_GEMINI_PROVIDER, "modelName": "old/model" },
            })
        );

        let high = parse_owned_settings(&plan(&PROFILE, &make_input(Some("high")), false).unwrap());
        assert_eq!(high["model"], "zenpie/sf/gemini-4-neon:high");

        // sf/gemini-4-neon 最高仅支持 xhigh，配置 max 时向下裁剪到 xhigh
        let clamped_max =
            parse_owned_settings(&plan(&PROFILE, &make_input(Some("max")), false).unwrap());
        assert_eq!(clamped_max["model"], "zenpie/sf/gemini-4-neon:xhigh");

        // 配置 none / off 时保持基础项，不强行写入 low
        for disabled in ["none", "off"] {
            let doc =
                parse_owned_settings(&plan(&PROFILE, &make_input(Some(disabled)), false).unwrap());
            assert_eq!(doc["model"], "zenpie/sf/gemini-4-neon");
        }
    }

    #[test]
    fn plans_mcp_rules_skills_workspace_and_clean_unsync() {
        let sync = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "gateway": {
                    "base_url": "http://127.0.0.1:3625/",
                    "api_key": "zpk_agy",
                    "models": ["claude-sonnet-4"]
                },
                "rules": "Use ZenPie MCP.",
                "skills": [{"name": "pdf", "files": {"SKILL.md": "# pdf\n"}}]
            }),
            false,
        )
        .expect("global sync");
        let ops = sync["operations"].as_array().expect("ops");
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[0]["kind"], "manage_owned_file");
        assert_eq!(
            ops[0]["path"],
            "~/.gemini/antigravity-cli/zenpie-settings.json"
        );
        assert_eq!(ops[1]["path"], "~/.gemini/config/mcp_config.json");
        assert_eq!(
            ops[1]["edits"],
            json!([{
                "keys": ["mcpServers", "zenpie"],
                "value": {
                    "url": "http://127.0.0.1:3625/mcp",
                    "headers": { "Authorization": "Bearer zpk_agy" }
                }
            }])
        );
        assert_eq!(ops[2]["path"], "~/.gemini/config/AGENTS.md");
        assert_eq!(ops[3]["target"], "~/.gemini/config/skills");

        // sync_models=false + keyless MCP
        let mcp_only = plan(
            &PROFILE,
            &json!({
                "scope": "global",
                "sync_models": false,
                "gateway": { "base_url": "http://127.0.0.1:3625" }
            }),
            false,
        )
        .expect("mcp only");
        let mcp_ops = mcp_only["operations"].as_array().expect("ops");
        assert_eq!(mcp_ops.len(), 1);
        assert_eq!(
            mcp_ops[0]["edits"][0]["value"],
            json!({ "url": "http://127.0.0.1:3625/mcp" })
        );

        // workspace scope covers AGENTS.md and .agents/skills without touching global settings/MCP
        let ws = plan(
            &PROFILE,
            &json!({
                "scope": "workspace",
                "gateway": { "base_url": "http://127.0.0.1:3625", "models": ["m"] },
                "rules": "Repo rules.",
                "skills": [{"name": "lint", "files": {"SKILL.md": "# lint\n"}}]
            }),
            false,
        )
        .expect("workspace sync");
        let ws_ops = ws["operations"].as_array().expect("ws ops");
        assert_eq!(ws_ops.len(), 2);
        assert_eq!(ws_ops[0]["path"], "$WORKSPACE/AGENTS.md");
        assert_eq!(ws_ops[1]["target"], "$WORKSPACE/.agents/skills");

        // unsync removes zenpie-settings.json, mcpServers.zenpie, managed AGENTS.md block, and skills
        let unsync = plan(
            &PROFILE,
            &json!({ "scope": "global", "skills": ["pdf"] }),
            true,
        )
        .expect("global unsync");
        let uops = unsync["operations"].as_array().expect("uops");
        assert_eq!(
            uops[0],
            json!({
                "kind": "manage_owned_file",
                "path": "~/.gemini/antigravity-cli/zenpie-settings.json",
                "content": null
            })
        );
        assert_eq!(uops[1]["path"], "~/.gemini/config/mcp_config.json");
        assert_eq!(
            uops[1]["edits"],
            json!([{ "keys": ["mcpServers", "zenpie"] }])
        );
        assert_eq!(uops[2]["path"], "~/.gemini/config/AGENTS.md");
        assert!(uops[2]["body"].is_null());
        assert_eq!(uops[3]["name"], "pdf");
        assert!(uops[3]["files"].as_object().expect("files").is_empty());
    }
}
