//! `agent-pi`：Pi Agent 接入（Plan-Only）。
//!
//! 对齐 Pi 1.0+（`@earendil-works/pi-coding-agent` / `pi.dev`）官方 Schema：
//! - `~/.pi/agent/models.json`：`providers.zenpie`（OpenAI 兼容，指向网关 `/v1`，带去重模型目录、
//!   遵循「谁小为准」裁剪后的 `contextWindow` / `maxTokens` 上限、完整保留真实思考强度档位的
//!   `thinkingLevelMap`、占位/转义后的 `apiKey` 以及 `compat` 会话亲和与缓存键开关）；
//! - `~/.pi/agent/settings.json` / `$WORKSPACE/.pi/settings.json`：`defaultProvider = "zenpie"`，
//!   有模型时同时设 `defaultModel`（无模型时清理陈旧 `defaultModel`），配置了思考强度时按默认模型
//!   真实支持档位裁剪并同步 `defaultThinkingLevel`；
//! - `~/.pi/agent/mcp.json` / `$WORKSPACE/.pi/mcp.json`：Pi 原生内置 MCP 配置，写 `mcpServers.zenpie`
//!   指向网关 `/mcp`（Streamable HTTP；携带 `Authorization` 头时自动跳过 OAuth；宿主传入可选
//!   `gateway.mcp_description` 时按 `<= 250` 字符裁剪写入 `description` 供 Pi 首轮提示感知能力）；
//! - `~/.pi/agent/mcp-adapter.json` / `$WORKSPACE/.pi/mcp-adapter.json`：若用户安装过第三方
//!   `pi-mcp-adapter` 扩展，在「覆盖本地（`full_takeover`）」且勾选 MCP 同步时，如该文件存在
//!   则原样改名备份为同目录 `mcp-adapter.json.zenpie-bak` 并移除原文件，避免其中旧 MCP 继续生效；
//!   关闭接管（`plan-unsync`）、切回合并共管或取消 MCP 同步时，若该备份存在且原文件不存在则自动还原；
//! - `AGENTS.md`：受管区块；`skills/`：静态模式技能的受管副本，以及按需动态技能自动合成的
//!   `zenpie-skills` 渐进式披露路由技能（`SKILL.md` + `.skills/<name>/*`）。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{
    ACTIVE_THINKING_EFFORTS, BackupScope, Entry, Gateway, MCP_SERVERS_OWNED, ModelCleanup, Profile,
    Scope, Structured, TakeoverBackup, TakeoverBackupKind, active_thinking_efforts,
    build_pi_family_model_base, clamp_agent_thinking_level, entry, has_reasoning_effort,
    jsonc_has_path, jsonc_str_at, parse_jsonc,
};

/// Pi `provider-composer.js` 在未声明 `maxTokens` 时使用的默认输出上限。
const PI_DEFAULT_MAX_TOKENS: u64 = 16_384;

/// Pi `mcp.json` 中 `mcpServers.<name>.description` 的紧凑摘要上限（供懒连接首轮提示直接展示）。
const PI_MCP_DESCRIPTION_MAX_CHARS: usize = 250;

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

/// 为 Pi 1.x `models.json` 构造单模型的 `thinkingLevelMap`：
/// - `pi-ai::getSupportedThinkingLevels` 仅在 `model.reasoning == true` 且 `xhigh`/`max`
///   在 `thinkingLevelMap` 中显式映射时才会开放对应档位；
/// - 完整保留模型声明的全部真实档位（`off` / `minimal` / `low` / `medium` / `high` / `xhigh` / `max`），
///   未支持的档位显式写 `null`，避免 Pi 展示或发送模型不支持的思考强度。
fn build_pi_thinking_level_map(efforts: &[String]) -> Value {
    let mut map = Map::new();
    let off_val = if has_reasoning_effort(efforts, "none") {
        json!("none")
    } else if has_reasoning_effort(efforts, "off") {
        json!("off")
    } else {
        Value::Null
    };
    map.insert("off".to_string(), off_val);
    for lvl in ACTIVE_THINKING_EFFORTS {
        if has_reasoning_effort(efforts, lvl) {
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
        .unique_resolved_models()
        .into_iter()
        .map(|m| {
            let mut obj = build_pi_family_model_base(&m, PI_DEFAULT_MAX_TOKENS);
            if !active_thinking_efforts(&m.reasoning_efforts).is_empty() {
                obj.insert("reasoning".to_string(), json!(true));
                obj.insert(
                    "thinkingLevelMap".to_string(),
                    build_pi_thinking_level_map(&m.reasoning_efforts),
                );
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
    let resolved = gw.unique_resolved_models();
    let mut v = vec![entry(&["defaultProvider"], json!("zenpie"))];
    if let Some(m) = resolved.first() {
        v.push(entry(&["defaultModel"], json!(m.id)));
        if let Some(effort) = gw
            .reasoning_effort
            .as_deref()
            .and_then(|raw| clamp_agent_thinking_level(raw, &m.reasoning_efforts, false))
        {
            v.push(entry(&["defaultThinkingLevel"], json!(effort)));
        }
    } else {
        // 模型列表为空时移除陈旧的 defaultModel，避免 Pi 启动指向已删除模型。
        v.push(entry(&["defaultModel"], Value::Null));
        if let Some(effort) = gw
            .reasoning_effort
            .as_deref()
            .and_then(|raw| clamp_agent_thinking_level(raw, &[], false))
        {
            v.push(entry(&["defaultThinkingLevel"], json!(effort)));
        }
    }
    v
}

fn clamp_pi_mcp_description(raw: &str) -> Option<String> {
    let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.chars().count() <= PI_MCP_DESCRIPTION_MAX_CHARS {
        return Some(cleaned);
    }
    let mut out: String = cleaned
        .chars()
        .take(PI_MCP_DESCRIPTION_MAX_CHARS - 1)
        .collect();
    out.push('…');
    Some(out)
}

fn mcp(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_mcp {
        return Vec::new();
    }
    let mut server = json!({
        "type": "http",
        "url": gw.mcp,
    });
    if let Some(desc) = gw
        .mcp_description
        .as_deref()
        .and_then(clamp_pi_mcp_description)
    {
        server["description"] = json!(desc);
    }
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
const PI_TAKEOVER_BACKUPS: &[TakeoverBackup] = &[
    TakeoverBackup {
        scope: BackupScope::Global,
        path: "~/.pi/agent/mcp-adapter.json",
        backup_path: "~/.pi/agent/mcp-adapter.json.zenpie-bak",
        kind: TakeoverBackupKind::Mcp,
        inspect_format: Some("jsonc"),
    },
    TakeoverBackup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.pi/mcp-adapter.json",
        backup_path: "$WORKSPACE/.pi/mcp-adapter.json.zenpie-bak",
        kind: TakeoverBackupKind::Mcp,
        inspect_format: Some("jsonc"),
    },
];

fn cleanup_models(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    if parse_jsonc(raw).is_some_and(|d| jsonc_has_path(&d, &["providers", "zenpie"])) {
        MODELS_OWNED.to_vec()
    } else {
        Vec::new()
    }
}

fn cleanup_settings(raw: &str, _gw: &Gateway) -> Vec<&'static [&'static str]> {
    if parse_jsonc(raw).is_some_and(|d| jsonc_str_at(&d, &["defaultProvider"]) == Some("zenpie")) {
        SETTINGS_OWNED.to_vec()
    } else {
        Vec::new()
    }
}

const PI_MODEL_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.pi/agent/models.json",
        format: "jsonc",
        keys_to_remove: cleanup_models,
    },
    ModelCleanup {
        scope: BackupScope::Global,
        path: "~/.pi/agent/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.pi/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
];

/// Pi Agent 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-pi",
    agent_id: "pi",
    label: "Pi Agent",
    short_label: Some("Pi"),
    aliases: &["pi-agent", "pi_agent", "pi-coding-agent"],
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
                owned: MCP_SERVERS_OWNED,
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
                owned: MCP_SERVERS_OWNED,
            },
        ],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.pi/skills"),
    }),
    takeover_backups: PI_TAKEOVER_BACKUPS,
    model_cleanups: PI_MODEL_CLEANUPS,
    ..Profile::DEFAULTS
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
        assert_eq!(agents[0]["label"], "Pi Agent");
        assert_eq!(agents[0]["short_label"], "Pi");
        assert_eq!(
            agents[0]["aliases"],
            json!(["pi-agent", "pi_agent", "pi-coding-agent"])
        );
        assert_eq!(agents[0]["skills_dir"], "~/.pi/agent/skills");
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

        // settings.json clamps unsupported "none" on always-thinking Claude Opus 4.7 to nearest supported "low"
        assert_eq!(
            ops[1]["edits"],
            json!([
                {"keys": ["defaultProvider"], "value": "zenpie"},
                {"keys": ["defaultModel"], "value": "anthropic/claude-opus-4.7"},
                {"keys": ["defaultThinkingLevel"], "value": "low"}
            ])
        );
    }

    #[test]
    fn clamps_max_tokens_to_context_window_for_all_models_min_wins() {
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "models": [
                    "meta/muse-ember-1.1",
                    "mimo-v2.6-pro",
                    "small-local-model",
                    "mimo-v2.6-pro"
                ],
                "model_details": [
                    {
                        "id": "meta/muse-ember-1.1",
                        "display_name": "meta/muse-ember-1.1 (ZenMux)",
                        "max_tokens": 262144,
                        "max_output_tokens": 524288,
                        "reasoning_efforts": ["minimal", "low", "medium", "high", "xhigh", "max"]
                    },
                    {
                        "id": "mimo-v2.6-pro",
                        "display_name": "mimo-v2.6-pro (Xiaomi MiMo)",
                        "max_tokens": 262144,
                        "max_output_tokens": 131072,
                        "reasoning_efforts": ["none", "high"]
                    },
                    {
                        "id": "small-local-model",
                        "max_tokens": 8192
                    }
                ]
            }
        });
        let p = plan(&PROFILE, &input, false).expect("clamped pi plan");
        let ops = p["operations"].as_array().expect("ops");
        let models = ops[0]["edits"][0]["value"]["models"]
            .as_array()
            .expect("models");
        // Duplicate mimo-v2.6-pro is deduplicated
        assert_eq!(models.len(), 3);
        // cap < real_output: maxTokens clamped down to contextWindow (262144)
        assert_eq!(models[0]["contextWindow"], 262144);
        assert_eq!(models[0]["maxTokens"], 262144);
        assert_eq!(
            models[0]["thinkingLevelMap"],
            json!({
                "off": null,
                "minimal": "minimal",
                "low": "low",
                "medium": "medium",
                "high": "high",
                "xhigh": "xhigh",
                "max": "max"
            })
        );
        // cap > real_output: maxTokens stays at smaller real output (131072)
        assert_eq!(models[1]["contextWindow"], 262144);
        assert_eq!(models[1]["maxTokens"], 131072);
        // Small context window (< Pi default 16384) without explicit max_output_tokens gets clamped to 8192
        assert_eq!(models[2]["contextWindow"], 8192);
        assert_eq!(models[2]["maxTokens"], 8192);
    }

    #[test]
    fn normalizes_none_when_supported_clamps_unsupported_and_clears_stale_default_model() {
        // Default model supports "none" -> settings.json writes "off"
        let supported_none = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "reasoning_effort": "none",
                "models": ["mimo-v2.6-pro"],
                "model_details": [
                    {
                        "id": "mimo-v2.6-pro",
                        "reasoning_efforts": ["none", "high"]
                    }
                ]
            }
        });
        let p1 = plan(&PROFILE, &supported_none, false).expect("supported none");
        assert_eq!(
            p1["operations"][1]["edits"][2],
            json!({"keys": ["defaultThinkingLevel"], "value": "off"})
        );

        // Default model supports ["none", "high"] and effort is "medium" -> clamps upward to "high"
        let clamp_up = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "reasoning_effort": "medium",
                "models": ["mimo-v2.6-pro"],
                "model_details": [
                    {
                        "id": "mimo-v2.6-pro",
                        "reasoning_efforts": ["none", "high"]
                    }
                ]
            }
        });
        let p2 = plan(&PROFILE, &clamp_up, false).expect("clamp up");
        assert_eq!(
            p2["operations"][1]["edits"][2],
            json!({"keys": ["defaultThinkingLevel"], "value": "high"})
        );

        // Model with only ["none"] does NOT set reasoning: true
        let only_none = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "models": ["non-think"],
                "model_details": [{"id": "non-think", "reasoning_efforts": ["none"]}]
            }
        });
        let p3 = plan(&PROFILE, &only_none, false).expect("only none");
        assert!(
            p3["operations"][0]["edits"][0]["value"]["models"][0]
                .get("reasoning")
                .is_none()
        );

        // Empty models list removes stale defaultModel in settings.json
        let empty_models = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "models": []
            }
        });
        let p4 = plan(&PROFILE, &empty_models, false).expect("empty models");
        assert_eq!(
            p4["operations"][1]["edits"],
            json!([
                {"keys": ["defaultProvider"], "value": "zenpie"},
                {"keys": ["defaultModel"], "value": null}
            ])
        );
    }

    #[test]
    fn writes_clamped_mcp_description_and_dynamic_skills_router() {
        let long_desc = format!(
            "ZenPie MCP hub: generate_image, generate_video, web_search, fetch — {}",
            "extra ".repeat(60)
        );
        let input = json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_pi",
                "mcp_description": long_desc,
                "models": ["claude-sonnet-4"],
            },
            "skills": [{"name": "static-one", "files": {"SKILL.md": "# static\n"}}],
            "dynamic_skills": [
                {
                    "name": "media-helper",
                    "description": "Generate images and videos with ZenPie media tools.",
                    "files": {"SKILL.md": "# media-helper\n"}
                }
            ],
            "remove_skills": ["zenpie-skills", "obsolete-skill"],
        });
        let p = plan(&PROFILE, &input, false).expect("progressive disclosure plan");
        let ops = p["operations"].as_array().expect("ops");

        let mcp_val = &ops[2]["edits"][0]["value"];
        let written_desc = mcp_val["description"]
            .as_str()
            .expect("mcpServers.zenpie.description");
        assert!(written_desc.starts_with("ZenPie MCP hub: generate_image"));
        assert_eq!(written_desc.chars().count(), PI_MCP_DESCRIPTION_MAX_CHARS);
        assert!(written_desc.ends_with('…'));

        // Static skill + synthesized zenpie-skills router + obsolete-skill removal
        // (zenpie-skills must NOT be removed while actively generated!)
        let skill_ops: Vec<&Value> = ops.iter().filter(|op| op["kind"] == "sync_skill").collect();
        assert_eq!(skill_ops.len(), 3);
        assert_eq!(skill_ops[0]["name"], "static-one");
        assert_eq!(skill_ops[1]["name"], "zenpie-skills");
        assert_eq!(skill_ops[1]["target"], "~/.pi/agent/skills");
        assert_eq!(
            skill_ops[1]["files"][".skills/media-helper/SKILL.md"],
            "# media-helper\n"
        );
        let router_md = skill_ops[1]["files"]["SKILL.md"]
            .as_str()
            .expect("router SKILL.md");
        assert!(router_md.contains("media-helper — Generate images and videos"));
        assert!(
            router_md.contains("~/.pi/agent/skills/zenpie-skills/.skills/media-helper/SKILL.md")
        );
        assert_eq!(skill_ops[2]["name"], "obsolete-skill");
        assert!(skill_ops[2]["files"].as_object().expect("files").is_empty());
    }

    #[test]
    fn full_takeover_backs_up_mcp_adapter_json_in_global_and_workspace_scopes() {
        use zenpie_plugins_kit::agent::plan_with_reader;

        let adapter_raw =
            "// user adapter config\n{\"mcpServers\":{\"legacy\":{\"command\":\"npx\"}}}\n";
        let global_input = json!({
            "scope": "global",
            "mode": "full_takeover",
            "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]},
        });

        let p = plan_with_reader(&PROFILE, &global_input, false, |path| {
            if path == "~/.pi/agent/mcp-adapter.json" {
                Ok(Some(adapter_raw.to_string()))
            } else {
                Ok(None)
            }
        })
        .expect("global full_takeover");
        let ops = p["operations"].as_array().expect("ops");
        let managed: Vec<&Value> = ops
            .iter()
            .filter(|op| op["kind"] == "manage_owned_file")
            .collect();
        assert_eq!(
            managed,
            vec![
                &json!({
                    "kind": "manage_owned_file",
                    "path": "~/.pi/agent/mcp-adapter.json.zenpie-bak",
                    "content": adapter_raw,
                }),
                &json!({
                    "kind": "manage_owned_file",
                    "path": "~/.pi/agent/mcp-adapter.json",
                    "content": null,
                }),
            ]
        );

        // sync_mcp = false 时不备份原文件（且无 .zenpie-bak 时不产生操作）
        let no_mcp = plan_with_reader(
            &PROFILE,
            &json!({
                "scope": "global",
                "mode": "full_takeover",
                "sync_mcp": false,
                "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]},
            }),
            false,
            |path| {
                if path == "~/.pi/agent/mcp-adapter.json" {
                    Ok(Some(adapter_raw.to_string()))
                } else {
                    Ok(None)
                }
            },
        )
        .expect("sync_mcp=false");
        assert!(
            no_mcp["operations"]
                .as_array()
                .expect("ops")
                .iter()
                .all(|op| op["kind"] != "manage_owned_file")
        );

        // 关闭接管（unsync）时自动把 .zenpie-bak 还原为 mcp-adapter.json
        let unsync_restore = plan_with_reader(&PROFILE, &json!({"scope": "global"}), true, |p| {
            if p == "~/.pi/agent/mcp-adapter.json.zenpie-bak" {
                Ok(Some(adapter_raw.to_string()))
            } else {
                Ok(None)
            }
        })
        .expect("unsync restore");
        let restored: Vec<&Value> = unsync_restore["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .filter(|op| op["kind"] == "manage_owned_file")
            .collect();
        assert_eq!(
            restored,
            vec![
                &json!({
                    "kind": "manage_owned_file",
                    "path": "~/.pi/agent/mcp-adapter.json",
                    "content": adapter_raw,
                }),
                &json!({
                    "kind": "manage_owned_file",
                    "path": "~/.pi/agent/mcp-adapter.json.zenpie-bak",
                    "content": null,
                }),
            ]
        );

        // workspace 作用域覆盖本地时备份 $WORKSPACE/.pi/mcp-adapter.json
        let ws = plan_with_reader(
            &PROFILE,
            &json!({
                "scope": "workspace",
                "mode": "full_takeover",
                "gateway": {"base_url": "http://127.0.0.1:3625", "models": ["sonnet"]},
            }),
            false,
            |path| {
                if path == "$WORKSPACE/.pi/mcp-adapter.json" {
                    Ok(Some(adapter_raw.to_string()))
                } else {
                    Ok(None)
                }
            },
        )
        .expect("workspace full_takeover");
        let ws_managed: Vec<&Value> = ws["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .filter(|op| op["kind"] == "manage_owned_file")
            .collect();
        assert_eq!(
            ws_managed,
            vec![
                &json!({
                    "kind": "manage_owned_file",
                    "path": "$WORKSPACE/.pi/mcp-adapter.json.zenpie-bak",
                    "content": adapter_raw,
                }),
                &json!({
                    "kind": "manage_owned_file",
                    "path": "$WORKSPACE/.pi/mcp-adapter.json",
                    "content": null,
                }),
            ]
        );
    }
}
