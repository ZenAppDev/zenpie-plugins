//! `agent-omp`：Oh My Pi (`omp` / `https://omp.sh/`) 接入（Plan-Only）。
//!
//! 对齐 `can1357/oh-my-pi` 官方 Schema：
//! - `~/.omp/agent/models.yml`（YAML）：写 `providers.zenpie`（OpenAI 兼容，指向网关 `/v1`，
//!   无鉴权网关使用原生 `auth: none`，有密钥时写 `auth: apiKey` + `apiKey`；去重模型目录、
//!   遵循「谁小为准」裁剪后的 `contextWindow` / `maxTokens` 上限、按 OMP `ModelThinkingSchema`
//!   构造 `thinking: { mode: "effort", efforts: [...] }`，且仅写 OMP 认可的 `compat` 键避免启动告警）；
//! - `~/.omp/agent/config.yml` / `$WORKSPACE/.omp/config.yml`（YAML）：通过 `modelRoles.default`
//!   设置 `"zenpie/<model-id>"`（无模型时清理陈旧 `modelRoles.default`），配置了思考强度时按默认模型
//!   真实支持档位裁剪并同步 `defaultThinkingLevel`；
//! - `~/.omp/agent/mcp.json` / `$WORKSPACE/.omp/mcp.json`（JSONC）：OMP 原生内置 MCP 配置，写
//!   `mcpServers.zenpie` 指向网关 `/mcp`（Streamable HTTP；携带 `Authorization` 头时禁用 OAuth 自动回退）；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, Gateway, MCP_SERVERS_OWNED, ModelCleanup, Profile, Scope, Structured,
    active_thinking_efforts, build_pi_family_model_base, clamp_agent_thinking_level, entry,
    http_mcp_server_entries, yaml_has_nested_key, yaml_nested_scalar,
};

/// 默认输出上限基准（上下文窗口小于该值且模型未显式声明输出上限时显式裁剪）。
const OMP_DEFAULT_MAX_TOKENS: u64 = 16_384;

fn models(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let list: Vec<Value> = gw
        .unique_resolved_models()
        .into_iter()
        .map(|m| {
            let mut obj = build_pi_family_model_base(&m, OMP_DEFAULT_MAX_TOKENS);
            let active = active_thinking_efforts(&m.reasoning_efforts);
            if !active.is_empty() {
                obj.insert("reasoning".to_string(), json!(true));
                obj.insert(
                    "thinking".to_string(),
                    json!({
                        "mode": "effort",
                        "efforts": active,
                    }),
                );
            }
            Value::Object(obj)
        })
        .collect();

    // 对齐 OMP `ProviderConfigSchema`：不写非标准 `name` 字段；无密钥网关直接声明 `auth: none`，
    // 有密钥网关默认声明 `auth: apiKey` + `apiKey`。若密钥以 `!` 开头，OMP 的 `resolveConfigValue`
    // 会将其当作 `/bin/sh -c` 命令执行且无转义前缀，此时改走 `auth: none` + `headers.Authorization`
    // （值以 `"Bearer "` 开头，既不触发 `!command` 也不命中环境变量名，安全发送字面 Bearer 头）。
    let mut provider = Map::new();
    provider.insert("baseUrl".to_string(), json!(gw.v1));
    provider.insert("api".to_string(), json!("openai-completions"));
    match &gw.key {
        Some(key) if key.starts_with('!') => {
            provider.insert("auth".to_string(), json!("none"));
            provider.insert(
                "headers".to_string(),
                json!({"Authorization": format!("Bearer {key}")}),
            );
        }
        Some(key) => {
            provider.insert("auth".to_string(), json!("apiKey"));
            provider.insert("apiKey".to_string(), json!(key));
        }
        None => {
            provider.insert("auth".to_string(), json!("none"));
        }
    }
    provider.insert(
        "compat".to_string(),
        json!({
            "supportsReasoningEffort": true,
        }),
    );
    provider.insert("models".to_string(), Value::Array(list));
    let provider = Value::Object(provider);

    if gw.full_takeover {
        vec![entry(&["providers"], json!({"zenpie": provider}))]
    } else {
        vec![entry(&["providers", "zenpie"], provider)]
    }
}

fn config(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let resolved = gw.unique_resolved_models();
    let mut v = Vec::new();
    if let Some(m) = resolved.first() {
        let default_sel = format!("zenpie/{}", m.id);
        if gw.full_takeover {
            v.push(entry(&["modelRoles"], json!({"default": default_sel})));
        } else {
            v.push(entry(&["modelRoles", "default"], json!(default_sel)));
        }
    } else {
        // 模型列表为空时移除陈旧的默认角色（全权接管下清空全部第三方角色），避免 OMP 启动指向已删除或绕过网关的模型。
        if gw.full_takeover {
            v.push(entry(&["modelRoles"], json!({})));
        } else {
            v.push(entry(&["modelRoles", "default"], Value::Null));
        }
    }
    if gw.reasoning_effort_changed {
        let efforts: &[String] = match resolved.first() {
            Some(m) => &m.reasoning_efforts,
            None => &[],
        };
        match &gw.reasoning_effort {
            Some(raw) => {
                if let Some(effort) = clamp_agent_thinking_level(raw, efforts, true) {
                    v.push(entry(&["defaultThinkingLevel"], json!(effort)));
                }
            }
            None => {
                v.push(entry(&["defaultThinkingLevel"], Value::Null));
            }
        }
    }
    v
}

fn mcp(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, None, None)
}

const MODELS_OWNED: &[&[&str]] = &[&["providers", "zenpie"]];
const CONFIG_OWNED: &[&[&str]] = &[&["modelRoles", "default"], &["defaultThinkingLevel"]];

fn cleanup_models(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    if yaml_has_nested_key(raw, "providers", "zenpie") {
        MODELS_OWNED.to_vec()
    } else {
        Vec::new()
    }
}

fn cleanup_config(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    if yaml_nested_scalar(raw, "modelRoles", "default").is_some_and(|v| v.starts_with("zenpie/")) {
        CONFIG_OWNED.to_vec()
    } else {
        Vec::new()
    }
}

const OMP_MODEL_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.omp/agent/models.yml",
        format: "yaml",
        keys_to_remove: cleanup_models,
    },
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.omp/agent/config.yml",
        format: "yaml",
        keys_to_remove: cleanup_config,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.omp/config.yml",
        format: "yaml",
        keys_to_remove: cleanup_config,
    },
];

/// Oh My Pi (`omp`) 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-omp",
    agent_id: "omp",
    label: "Oh My Pi",
    short_label: Some("OMP"),
    aliases: &["oh-my-pi", "oh_my_pi"],
    binary: "omp",
    probe_paths: &[
        "~/.local/bin/omp",
        "~/.bun/bin/omp",
        "%LOCALAPPDATA%/omp/omp.exe",
    ],
    global: Scope {
        structured: &[
            Structured {
                path: "~/.omp/agent/models.yml",
                format: "yaml",
                entries: models,
                owned: MODELS_OWNED,
            },
            Structured {
                path: "~/.omp/agent/config.yml",
                format: "yaml",
                entries: config,
                owned: CONFIG_OWNED,
            },
            Structured {
                path: "~/.omp/agent/mcp.json",
                format: "jsonc",
                entries: mcp,
                owned: MCP_SERVERS_OWNED,
            },
        ],
        rules: Some("~/.omp/agent/AGENTS.md"),
        skills: Some("~/.omp/agent/skills"),
    },
    workspace: Some(Scope {
        structured: &[
            Structured {
                path: "$WORKSPACE/.omp/config.yml",
                format: "yaml",
                entries: config,
                owned: CONFIG_OWNED,
            },
            Structured {
                path: "$WORKSPACE/.omp/mcp.json",
                format: "jsonc",
                entries: mcp,
                owned: MCP_SERVERS_OWNED,
            },
        ],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.omp/skills"),
    }),
    model_cleanups: OMP_MODEL_CLEANUPS,
    progressive_skills: true,
    supports_reasoning_effort: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{describe, list_agents, plan};

    #[test]
    fn global_sync_writes_yaml_models_config_and_native_mcp() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625/",
                "api_key": "zpk_secret",
                "models": ["claude-sonnet", "gpt-5"],
            },
            "rules": "Use ZenPie MCP.",
            "skills": [{"name": "pdf", "files": {"SKILL.md": "# pdf\n"}}],
        });
        let p = plan(&PROFILE, &input, false).expect("global plan");
        assert_eq!(p["agent"], "agent-omp");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(ops.len(), 5);

        assert_eq!(ops[0]["path"], "~/.omp/agent/models.yml");
        assert_eq!(ops[0]["format"], "yaml");
        assert_eq!(ops[0]["edits"][0]["keys"], json!(["providers", "zenpie"]));
        assert_eq!(
            ops[0]["edits"][0]["value"],
            json!({
                "baseUrl": "http://127.0.0.1:3625/v1",
                "api": "openai-completions",
                "auth": "apiKey",
                "apiKey": "zpk_secret",
                "compat": {
                    "supportsReasoningEffort": true,
                },
                "models": [
                    {"id": "claude-sonnet", "input": ["text", "image"]},
                    {"id": "gpt-5", "input": ["text", "image"]},
                ],
            })
        );

        assert_eq!(ops[1]["path"], "~/.omp/agent/config.yml");
        assert_eq!(ops[1]["format"], "yaml");
        assert_eq!(
            ops[1]["edits"],
            json!([
                {"keys": ["modelRoles", "default"], "value": "zenpie/claude-sonnet"},
            ])
        );

        assert_eq!(ops[2]["path"], "~/.omp/agent/mcp.json");
        assert_eq!(ops[2]["format"], "jsonc");
        assert_eq!(ops[2]["edits"][0]["keys"], json!(["mcpServers", "zenpie"]));
        assert_eq!(
            ops[2]["edits"][0]["value"],
            json!({
                "type": "http",
                "url": "http://127.0.0.1:3625/mcp",
                "headers": {"Authorization": "Bearer zpk_secret"},
            })
        );

        assert_eq!(ops[3]["path"], "~/.omp/agent/AGENTS.md");
        assert_eq!(ops[3]["body"], "Use ZenPie MCP.");

        assert_eq!(ops[4]["kind"], "sync_skill");
        assert_eq!(ops[4]["target"], "~/.omp/agent/skills");
        assert_eq!(ops[4]["name"], "pdf");
    }

    #[test]
    fn keyless_gateway_uses_auth_none_and_omits_mcp_headers() {
        let input = json!({
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]},
        });
        let p = plan(&PROFILE, &input, false).expect("plan");
        let ops = p["operations"].as_array().expect("ops");

        let provider = &ops[0]["edits"][0]["value"];
        assert_eq!(provider["auth"], "none");
        assert!(provider.get("apiKey").is_none());
        assert!(provider.get("name").is_none());

        assert_eq!(
            ops[2]["edits"][0]["value"],
            json!({
                "type": "http",
                "url": "http://127.0.0.1:3625/mcp",
            })
        );
        assert!(ops[2]["edits"][0]["value"].get("headers").is_none());
    }

    #[test]
    fn maps_thinking_efforts_clamps_limits_and_deduplicates_models() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "reasoning_effort": "xhigh",
                "models": ["m1", "m2", "small", "m2"],
                "model_details": [
                    {
                        "id": "m1",
                        "display_name": "Model One (ZenMux)",
                        "max_tokens": 262_144,
                        "max_output_tokens": 524_288,
                        "reasoning_efforts": ["none", "low", "high", "max"],
                        "supports_images": true,
                    },
                    {
                        "id": "m2",
                        "max_tokens": 200_000,
                        "max_output_tokens": 65_536,
                        "reasoning_efforts": ["minimal", "medium", "xhigh"],
                        "supports_images": true,
                    },
                    {
                        "id": "small",
                        "max_tokens": 8_192,
                        "supports_images": false,
                    }
                ]
            }
        });
        let p = plan(&PROFILE, &input, false).expect("plan");
        let ops = p["operations"].as_array().expect("ops");
        let models = ops[0]["edits"][0]["value"]["models"]
            .as_array()
            .expect("models");
        assert_eq!(models.len(), 3);

        assert_eq!(models[0]["id"], "m1");
        assert_eq!(models[0]["name"], "Model One (ZenMux)");
        assert_eq!(models[0]["contextWindow"], 262_144);
        assert_eq!(models[0]["maxTokens"], 262_144);
        assert_eq!(models[0]["reasoning"], true);
        assert_eq!(
            models[0]["thinking"],
            json!({"mode": "effort", "efforts": ["low", "high", "max"]})
        );

        assert_eq!(models[1]["id"], "m2");
        assert_eq!(models[1]["contextWindow"], 200_000);
        assert_eq!(models[1]["maxTokens"], 65_536);
        assert_eq!(
            models[1]["thinking"],
            json!({"mode": "effort", "efforts": ["minimal", "medium", "xhigh"]})
        );

        assert_eq!(models[2]["id"], "small");
        assert_eq!(models[2]["contextWindow"], 8_192);
        assert_eq!(models[2]["maxTokens"], 8_192);
        assert_eq!(models[2]["input"], json!(["text"]));
        assert!(models[2].get("reasoning").is_none());
        assert!(models[2].get("thinking").is_none());

        // m1 不支持 xhigh，向上裁剪为 max
        assert_eq!(
            ops[1]["edits"],
            json!([
                {"keys": ["modelRoles", "default"], "value": "zenpie/m1"},
                {"keys": ["defaultThinkingLevel"], "value": "max"},
            ])
        );
    }

    #[test]
    fn empty_models_clears_default_role_and_normalizes_none_effort() {
        let input = json!({
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "reasoning_effort": "none",
                "models": [],
            }
        });
        let p = plan(&PROFILE, &input, false).expect("plan");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(
            ops[1]["edits"],
            json!([
                {"keys": ["modelRoles", "default"], "value": null},
                {"keys": ["defaultThinkingLevel"], "value": "off"},
            ])
        );
    }

    #[test]
    fn workspace_scope_and_full_takeover_and_unsync() {
        let ws_input = json!({
            "scope": "workspace",
            "mode": "full_takeover",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "models": ["claude-sonnet"],
            },
            "rules": "Workspace rules.",
        });
        let p = plan(&PROFILE, &ws_input, false).expect("workspace plan");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0]["path"], "$WORKSPACE/.omp/config.yml");
        assert_eq!(ops[0]["format"], "yaml");
        assert_eq!(
            ops[0]["edits"],
            json!([{"keys": ["modelRoles"], "value": {"default": "zenpie/claude-sonnet"}}])
        );
        assert_eq!(ops[1]["path"], "$WORKSPACE/.omp/mcp.json");
        assert_eq!(ops[1]["edits"][0]["keys"], json!(["mcpServers"]));
        assert_eq!(ops[2]["kind"], "manage_owned_file");
        assert_eq!(ops[2]["path"], "$WORKSPACE/AGENTS.md");

        let unsync = plan(&PROFILE, &json!({"scope": "global"}), true).expect("unsync");
        let uops = unsync["operations"].as_array().expect("uops");
        assert_eq!(uops[0]["path"], "~/.omp/agent/models.yml");
        assert_eq!(uops[0]["edits"], json!([{"keys": ["providers", "zenpie"]}]));
        assert_eq!(uops[1]["path"], "~/.omp/agent/config.yml");
        assert_eq!(
            uops[1]["edits"],
            json!([
                {"keys": ["modelRoles", "default"]},
                {"keys": ["defaultThinkingLevel"]},
            ])
        );
        assert_eq!(uops[2]["path"], "~/.omp/agent/mcp.json");
        assert_eq!(
            uops[2]["edits"],
            json!([{"keys": ["mcpServers", "zenpie"]}])
        );

        let desc = describe(&PROFILE);
        assert_eq!(desc["nodes"][0]["title"], "Oh My Pi");
        let agents = list_agents(&PROFILE);
        assert_eq!(agents[0]["id"], "omp");
        assert_eq!(agents[0]["label"], "Oh My Pi");
        assert_eq!(agents[0]["short_label"], "OMP");
        assert_eq!(agents[0]["aliases"], json!(["oh-my-pi", "oh_my_pi"]));
        assert_eq!(agents[0]["skills_dir"], "~/.omp/agent/skills");

        // 以 `!` 开头的网关密钥自动降级为 `auth: none` + `headers.Authorization`，阻断 OMP `!command` 执行
        let bang_input = json!({
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "!echo pwned",
                "models": ["claude-sonnet"],
            }
        });
        let bang_plan = plan(&PROFILE, &bang_input, false).expect("bang key plan");
        let bang_provider = &bang_plan["operations"][0]["edits"][0]["value"];
        assert_eq!(bang_provider["auth"], "none");
        assert!(bang_provider.get("apiKey").is_none());
        assert_eq!(
            bang_provider["headers"]["Authorization"],
            "Bearer !echo pwned"
        );
    }

    #[test]
    fn disabling_sync_models_cleans_zenpie_yaml_and_preserves_own_model_role() {
        use zenpie_plugins_kit::agent::plan_with_reader;
        let input = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625"}
        });
        let cleaned = plan_with_reader(&PROFILE, &input, false, |p| match p {
            "~/.omp/agent/models.yml" => Ok(Some("providers:\n  zenpie:\n    auth: none\n".into())),
            "~/.omp/agent/config.yml" => Ok(Some(
                "modelRoles:\n  default: zenpie/claude-sonnet\ndefaultThinkingLevel: high\n".into(),
            )),
            _ => Ok(None),
        })
        .expect("cleaned");
        let ops: Vec<&Value> = cleaned["operations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|op| op["kind"] == "edit_structured")
            .collect();
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0]["edits"], json!([{"keys": ["providers", "zenpie"]}]));
        assert_eq!(
            ops[1]["edits"],
            json!([{"keys": ["modelRoles", "default"]}, {"keys": ["defaultThinkingLevel"]}])
        );

        let untouched = plan_with_reader(&PROFILE, &input, false, |p| match p {
            "~/.omp/agent/config.yml" => Ok(Some(
                "modelRoles:\n  default: anthropic/claude-sonnet\n".into(),
            )),
            _ => Ok(None),
        })
        .expect("untouched");
        assert!(
            untouched["operations"]
                .as_array()
                .unwrap()
                .iter()
                .all(|op| op["kind"] != "edit_structured")
        );
    }
}
