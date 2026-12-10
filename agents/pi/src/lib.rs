//! `agent-pi`：Pi Agent 接入（Plan-Only）。
//!
//! 对齐 Pi 1.0+（`@earendil-works/pi-coding-agent` / `pi.dev`）官方 Schema：
//! - `~/.pi/agent/models.json`：`providers.zenpie`（OpenAI 兼容，指向网关 `/v1`，带模型目录
//!   与可选 `contextWindow` / `maxTokens` 上限、占位/转义后的 `apiKey` 以及 `compat` 会话亲和与缓存键开关）；
//! - `~/.pi/agent/settings.json` / `$WORKSPACE/.pi/settings.json`：`defaultProvider = "zenpie"`，
//!   有模型时同时设 `defaultModel`，配置了思考强度时同步 `defaultThinkingLevel`；
//! - `~/.pi/agent/mcp.json` / `$WORKSPACE/.pi/mcp.json`：Pi 原生内置 MCP 配置，写 `mcpServers.zenpie`
//!   指向网关 `/mcp`（Streamable HTTP；携带 `Authorization` 头时自动跳过 OAuth）；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, Scope, Structured, entry};

/// Pi 对 `models.json` 的 `apiKey` 与 `mcp.json` 的 `headers` 统一使用同一套配置值解析器，
/// 会把 `$NAME` / `${NAME}` 当作环境变量、把行首 `!cmd` 当作命令执行；
/// 官网约定用 `$$` 与 `$!` 表示字面 `$` 与行首 `!`。
fn escape_pi_config_value(raw: &str) -> String {
    let escaped = raw.replace('$', "$$");
    if escaped.starts_with('!') {
        format!("${escaped}")
    } else {
        escaped
    }
}

/// 将 ZenPie 规范思考强度归一化为 Pi 1.x `settings.json` 的 `defaultThinkingLevel`。
///
/// Pi 仅接受 `off | minimal | low | medium | high | xhigh | max`，不接受 `"none"`，
/// 因此必须把 `"none"` 映射为 `"off"`。
fn normalize_pi_thinking_level(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => Some("off"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

/// 为 Pi 1.x `models.json` 构造单模型的 `thinkingLevelMap`：
/// - `pi-ai::getSupportedThinkingLevels` 仅在 `model.reasoning == true` 且 `xhigh`/`max`
///   在 `thinkingLevelMap` 中显式映射时才会开放对应档位；
/// - 未支持的档位显式写 `null`，避免 Pi 展示或发送模型不支持的思考强度。
fn build_pi_thinking_level_map(efforts: &[String]) -> Value {
    let has = |target: &str| {
        efforts
            .iter()
            .any(|e| e.trim().eq_ignore_ascii_case(target))
    };
    let mut map = Map::new();
    let off_val = if has("none") {
        json!("none")
    } else if has("off") {
        json!("off")
    } else {
        Value::Null
    };
    map.insert("off".to_string(), off_val);
    for lvl in ["minimal", "low", "medium", "high", "xhigh", "max"] {
        if has(lvl) {
            map.insert(lvl.to_string(), json!(lvl));
        } else {
            map.insert(lvl.to_string(), Value::Null);
        }
    }
    Value::Object(map)
}

fn models(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let list: Vec<Value> = gw
        .resolved_models()
        .into_iter()
        .map(|m| {
            let mut obj = Map::new();
            obj.insert("id".to_string(), json!(m.id));
            if m.label != m.id {
                obj.insert("name".to_string(), json!(m.label));
            }
            if !m.reasoning_efforts.is_empty() {
                obj.insert("reasoning".to_string(), json!(true));
                obj.insert(
                    "thinkingLevelMap".to_string(),
                    build_pi_thinking_level_map(&m.reasoning_efforts),
                );
            }
            let input = if m.supports_images == Some(false) {
                json!(["text"])
            } else {
                json!(["text", "image"])
            };
            obj.insert("input".to_string(), input);
            if let Some(ctx) = m.max_tokens {
                obj.insert("contextWindow".to_string(), json!(ctx));
            }
            if let Some(out) = m.max_output_tokens {
                obj.insert("maxTokens".to_string(), json!(out));
            }
            Value::Object(obj)
        })
        .collect();
    // Pi 要求自定义 provider 必须配置可用认证（无 apiKey 时 provider-composer 报
    // "no authentication method configured"，模型不会出现在 /model 中）；本地无鉴权网关时
    // 按 Pi 官方 Ollama/本地端点约定写入占位 apiKey。
    let api_key = match &gw.key {
        Some(k) => escape_pi_config_value(k),
        None => "zenpie".to_string(),
    };
    let provider = json!({
        "name": "ZenPie",
        "baseUrl": gw.v1,
        "api": "openai-completions",
        "apiKey": api_key,
        "compat": {
            "sendSessionAffinityHeaders": true,
            "promptCacheKeyMode": "enabled",
            "supportsReasoningEffort": true,
        },
        "models": list,
    });
    if gw.full_takeover {
        vec![entry(&["providers"], json!({"zenpie": provider}))]
    } else {
        vec![entry(&["providers", "zenpie"], provider)]
    }
}

fn settings(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let mut v = vec![entry(&["defaultProvider"], json!("zenpie"))];
    if let Some(m) = gw.resolved_models().first() {
        v.push(entry(&["defaultModel"], json!(m.id)));
    }
    if let Some(effort) = gw
        .reasoning_effort
        .as_deref()
        .and_then(normalize_pi_thinking_level)
    {
        v.push(entry(&["defaultThinkingLevel"], json!(effort)));
    }
    v
}

fn mcp(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_mcp {
        return Vec::new();
    }
    let mut server = json!({
        "type": "http",
        "url": gw.mcp,
    });
    if let Some(b) = gw.bearer() {
        server["headers"] = json!({"Authorization": escape_pi_config_value(&b)});
    }
    if gw.full_takeover {
        vec![entry(&["mcpServers"], json!({"zenpie": server}))]
    } else {
        vec![entry(&["mcpServers", "zenpie"], server)]
    }
}

const MODELS_OWNED: &[&[&str]] = &[&["providers", "zenpie"]];
const SETTINGS_OWNED: &[&[&str]] = &[
    &["defaultProvider"],
    &["defaultModel"],
    &["defaultThinkingLevel"],
];
const MCP_OWNED: &[&[&str]] = &[&["mcpServers", "zenpie"]];

/// Pi Agent 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-pi",
    agent_id: "pi",
    label: "Pi Agent",
    binary: "pi",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.pi/agent/models.json",
                format: "jsonc",
                entries: models,
                owned: MODELS_OWNED,
            },
            Structured {
                path: "~/.pi/agent/settings.json",
                format: "jsonc",
                entries: settings,
                owned: SETTINGS_OWNED,
            },
            Structured {
                path: "~/.pi/agent/mcp.json",
                format: "jsonc",
                entries: mcp,
                owned: MCP_OWNED,
            },
        ],
        rules: Some("~/.pi/agent/AGENTS.md"),
        skills: Some("~/.pi/agent/skills"),
    },
    workspace: Some(Scope {
        structured: &[
            Structured {
                path: "$WORKSPACE/.pi/settings.json",
                format: "jsonc",
                entries: settings,
                owned: SETTINGS_OWNED,
            },
            Structured {
                path: "$WORKSPACE/.pi/mcp.json",
                format: "jsonc",
                entries: mcp,
                owned: MCP_OWNED,
            },
        ],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.pi/skills"),
    }),
};

zenpie_plugins_kit::agent_plugin!(PROFILE);

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::agent::{describe, list_agents, plan};

    #[test]
    fn global_sync_writes_models_settings_and_native_mcp() {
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
        assert_eq!(p["agent"], "agent-pi");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(ops.len(), 5);

        assert_eq!(ops[0]["path"], "~/.pi/agent/models.json");
        assert_eq!(ops[0]["edits"][0]["keys"], json!(["providers", "zenpie"]));
        assert_eq!(
            ops[0]["edits"][0]["value"],
            json!({
                "name": "ZenPie",
                "baseUrl": "http://127.0.0.1:3625/v1",
                "api": "openai-completions",
                "apiKey": "zpk_secret",
                "compat": {
                    "sendSessionAffinityHeaders": true,
                    "promptCacheKeyMode": "enabled",
                    "supportsReasoningEffort": true,
                },
                "models": [
                    {"id": "claude-sonnet", "input": ["text", "image"]},
                    {"id": "gpt-5", "input": ["text", "image"]},
                ],
            })
        );

        assert_eq!(ops[1]["path"], "~/.pi/agent/settings.json");
        assert_eq!(
            ops[1]["edits"],
            json!([
                {"keys": ["defaultProvider"], "value": "zenpie"},
                {"keys": ["defaultModel"], "value": "claude-sonnet"},
            ])
        );

        assert_eq!(ops[2]["path"], "~/.pi/agent/mcp.json");
        assert_eq!(ops[2]["edits"][0]["keys"], json!(["mcpServers", "zenpie"]));
        assert_eq!(
            ops[2]["edits"][0]["value"],
            json!({
                "type": "http",
                "url": "http://127.0.0.1:3625/mcp",
                "headers": {"Authorization": "Bearer zpk_secret"},
            })
        );

        assert_eq!(ops[3]["path"], "~/.pi/agent/AGENTS.md");
        assert_eq!(ops[3]["body"], "Use ZenPie MCP.");

        assert_eq!(ops[4]["kind"], "sync_skill");
        assert_eq!(ops[4]["target"], "~/.pi/agent/skills");
        assert_eq!(ops[4]["name"], "pdf");
    }

    #[test]
    fn keyless_gateway_uses_placeholder_model_key_and_omits_mcp_headers() {
        let input = json!({
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]},
        });
        let p = plan(&PROFILE, &input, false).expect("plan");
        let ops = p["operations"].as_array().expect("ops");

        assert_eq!(ops[0]["edits"][0]["value"]["apiKey"], "zenpie");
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
    fn escapes_special_chars_in_models_api_key_and_mcp_headers() {
        assert_eq!(escape_pi_config_value("zpk_123"), "zpk_123");
        assert_eq!(escape_pi_config_value("!cmd"), "$!cmd");
        assert_eq!(escape_pi_config_value("a$HOME"), "a$$HOME");
        assert_eq!(escape_pi_config_value("$!raw"), "$$!raw");

        for (raw_key, expect_models_key, expect_mcp_auth) in [
            ("a$HOME", "a$$HOME", "Bearer a$$HOME"),
            (
                "pre_${TOKEN}_post",
                "pre_$${TOKEN}_post",
                "Bearer pre_$${TOKEN}_post",
            ),
            ("!cmd", "$!cmd", "Bearer !cmd"),
            ("$!raw", "$$!raw", "Bearer $$!raw"),
        ] {
            let input = json!({
                "gateway": {
                    "base_url": "http://127.0.0.1:3625",
                    "api_key": raw_key,
                    "models": ["sonnet"],
                },
            });
            let p = plan(&PROFILE, &input, false).expect("plan");
            let ops = p["operations"].as_array().expect("ops");
            assert_eq!(ops[0]["edits"][0]["value"]["apiKey"], expect_models_key);
            assert_eq!(
                ops[2]["edits"][0]["value"]["headers"]["Authorization"],
                expect_mcp_auth
            );
        }
    }

    #[test]
    fn workspace_sync_and_unsync_cover_settings_and_project_mcp() {
        let sync_input = json!({
            "scope": "workspace",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_ws",
                "models": ["sonnet"],
            },
            "rules": "Workspace rule.",
            "skills": [{"name": "lint", "files": {"SKILL.md": "# lint\n"}}],
        });
        let p = plan(&PROFILE, &sync_input, false).expect("workspace plan");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[0]["path"], "$WORKSPACE/.pi/settings.json");
        assert_eq!(ops[1]["path"], "$WORKSPACE/.pi/mcp.json");
        assert_eq!(
            ops[1]["edits"][0],
            json!({
                "keys": ["mcpServers", "zenpie"],
                "value": {
                    "type": "http",
                    "url": "http://127.0.0.1:3625/mcp",
                    "headers": {"Authorization": "Bearer zpk_ws"},
                }
            })
        );
        assert_eq!(ops[2]["path"], "$WORKSPACE/AGENTS.md");
        assert_eq!(ops[3]["target"], "$WORKSPACE/.pi/skills");

        let unsync = plan(
            &PROFILE,
            &json!({"scope": "workspace", "skills": ["lint"]}),
            true,
        )
        .expect("workspace unsync");
        let uops = unsync["operations"].as_array().expect("uops");
        assert_eq!(uops[0]["path"], "$WORKSPACE/.pi/settings.json");
        assert_eq!(
            uops[0]["edits"],
            json!([
                {"keys": ["defaultProvider"]},
                {"keys": ["defaultModel"]},
                {"keys": ["defaultThinkingLevel"]}
            ])
        );
        assert_eq!(uops[1]["path"], "$WORKSPACE/.pi/mcp.json");
        assert_eq!(
            uops[1]["edits"],
            json!([{"keys": ["mcpServers", "zenpie"]}])
        );
        assert_eq!(uops[2]["path"], "$WORKSPACE/AGENTS.md");
        assert!(uops[2]["body"].is_null());
        assert_eq!(uops[3]["name"], "lint");
        assert!(uops[3]["files"].as_object().expect("files").is_empty());
    }

    #[test]
    fn global_unsync_removes_only_zenpie_owned_entries() {
        let p = plan(
            &PROFILE,
            &json!({"scope": "global", "skills": ["pdf"]}),
            true,
        )
        .expect("global unsync");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(ops[0]["path"], "~/.pi/agent/models.json");
        assert_eq!(ops[0]["edits"], json!([{"keys": ["providers", "zenpie"]}]));
        assert_eq!(ops[1]["path"], "~/.pi/agent/settings.json");
        assert_eq!(
            ops[1]["edits"],
            json!([
                {"keys": ["defaultProvider"]},
                {"keys": ["defaultModel"]},
                {"keys": ["defaultThinkingLevel"]}
            ])
        );
        assert_eq!(ops[2]["path"], "~/.pi/agent/mcp.json");
        assert_eq!(ops[2]["edits"], json!([{"keys": ["mcpServers", "zenpie"]}]));
        assert_eq!(ops[3]["path"], "~/.pi/agent/AGENTS.md");
        assert!(ops[3]["body"].is_null());
    }

    #[test]
    fn metadata_lists_mcp_config_and_both_scopes() {
        let agents = list_agents(&PROFILE);
        assert_eq!(agents[0]["id"], "pi");
        assert_eq!(agents[0]["scopes"], json!(["global", "workspace"]));
        let ui = describe(&PROFILE);
        let rows = ui["nodes"][0]["children"][2]["rows"]
            .as_array()
            .expect("rows");
        assert!(rows.contains(&json!(["~/.pi/agent/mcp.json", "jsonc"])));
    }

    #[test]
    fn model_details_writes_provider_display_names_for_pi() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_pi",
                "models": [
                    "anthropic/claude-sonnet-4",
                    "zenmux-builder/claude-sonnet-4",
                    "bare-model"
                ],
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
        let p = plan(&PROFILE, &input, false).expect("enriched pi plan");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(
            ops[0]["edits"][0]["value"]["models"],
            json!([
                {"id": "anthropic/claude-sonnet-4", "name": "claude-sonnet-4 (Anthropic)", "input": ["text", "image"]},
                {"id": "zenmux-builder/claude-sonnet-4", "name": "zenmux-builder/claude-sonnet-4 (ZenMux Builder)", "input": ["text", "image"]},
                {"id": "bare-model", "input": ["text", "image"]}
            ])
        );
        assert_eq!(
            ops[1]["edits"][1],
            json!({"keys": ["defaultModel"], "value": "anthropic/claude-sonnet-4"})
        );
    }

    #[test]
    fn writes_default_thinking_level_when_reasoning_effort_is_set() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "models": ["claude-sonnet-4"],
                "reasoning_effort": "high"
            }
        });
        let p = plan(&PROFILE, &input, false).expect("pi effort plan");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(
            ops[1]["edits"],
            json!([
                {"keys": ["defaultProvider"], "value": "zenpie"},
                {"keys": ["defaultModel"], "value": "claude-sonnet-4"},
                {"keys": ["defaultThinkingLevel"], "value": "high"}
            ])
        );
    }

    #[test]
    fn model_details_writes_context_window_and_max_tokens_for_pi() {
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
        let p = plan(&PROFILE, &input, false).expect("pi limits plan");
        let ops = p["operations"].as_array().expect("ops");
        assert_eq!(
            ops[0]["edits"][0]["value"]["models"],
            json!([
                {
                    "id": "anthropic/claude-sonnet-4",
                    "name": "claude-sonnet-4 (Anthropic)",
                    "input": ["text", "image"],
                    "contextWindow": 512000,
                    "maxTokens": 64000
                },
                {
                    "id": "openai/gpt-5",
                    "input": ["text", "image"],
                    "contextWindow": 256000
                },
                {
                    "id": "bare-model",
                    "input": ["text", "image"]
                }
            ])
        );
    }

    #[test]
    fn emits_reasoning_thinking_level_map_vision_and_normalizes_none_to_off() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_pi",
                "reasoning_effort": "none",
                "models": [
                    "anthropic/claude-opus-4.7",
                    "openai/gpt-5.4",
                    "deepseek/deepseek-r1"
                ],
                "model_details": [
                    {
                        "id": "anthropic/claude-opus-4.7",
                        "display_name": "claude-opus-4.7 (ZenMux)",
                        "max_tokens": 200000,
                        "max_output_tokens": 64000,
                        "reasoning_efforts": ["low", "medium", "high", "xhigh", "max"],
                        "supports_images": true
                    },
                    {
                        "id": "openai/gpt-5.4",
                        "display_name": "gpt-5.4 (ZenMux)",
                        "max_tokens": 400000,
                        "reasoning_efforts": ["none", "low", "medium", "high", "xhigh"]
                    },
                    {
                        "id": "deepseek/deepseek-r1",
                        "supports_images": false
                    }
                ]
            }
        });
        let p = plan(&PROFILE, &input, false).expect("pi reasoning plan");
        let ops = p["operations"].as_array().expect("ops");
        let provider = &ops[0]["edits"][0]["value"];
        assert_eq!(provider["compat"]["supportsReasoningEffort"], json!(true));
        let models = provider["models"].as_array().expect("models");

        // Claude Opus 4.7: reasoning=true, low..max enabled, off/minimal explicitly null, images enabled
        assert_eq!(models[0]["reasoning"], json!(true));
        assert_eq!(
            models[0]["thinkingLevelMap"],
            json!({
                "off": null,
                "minimal": null,
                "low": "low",
                "medium": "medium",
                "high": "high",
                "xhigh": "xhigh",
                "max": "max"
            })
        );
        assert_eq!(models[0]["input"], json!(["text", "image"]));

        // GPT-5.4: reasoning=true, off mapped to "none", low..xhigh enabled, minimal/max null
        assert_eq!(models[1]["reasoning"], json!(true));
        assert_eq!(
            models[1]["thinkingLevelMap"],
            json!({
                "off": "none",
                "minimal": null,
                "low": "low",
                "medium": "medium",
                "high": "high",
                "xhigh": "xhigh",
                "max": null
            })
        );
        assert_eq!(models[1]["input"], json!(["text", "image"]));

        // Text-only / levelless model: omits reasoning/thinkingLevelMap and emits input=["text"]
        assert!(models[2].get("reasoning").is_none());
        assert!(models[2].get("thinkingLevelMap").is_none());
        assert_eq!(models[2]["input"], json!(["text"]));

        // settings.json normalizes "none" -> "off" (Pi 1.x schema rejects "none")
        assert_eq!(
            ops[1]["edits"],
            json!([
                {"keys": ["defaultProvider"], "value": "zenpie"},
                {"keys": ["defaultModel"], "value": "anthropic/claude-opus-4.7"},
                {"keys": ["defaultThinkingLevel"], "value": "off"}
            ])
        );
    }
}
