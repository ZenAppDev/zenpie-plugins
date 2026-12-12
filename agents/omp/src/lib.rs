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

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::agent::{Entry, Gateway, Profile, ResolvedModel, Scope, Structured, entry};

/// 默认输出上限基准（上下文窗口小于该值且模型未显式声明输出上限时显式裁剪）。
const OMP_DEFAULT_MAX_TOKENS: u64 = 16_384;

/// OMP `models.yml` `EffortSchema` 接受的 6 个激活思考档位顺序（不含 `off`）。
const OMP_ACTIVE_EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// OMP `config.yml` `defaultThinkingLevel` 线性档位顺序（不含 `auto`）。
const OMP_THINKING_LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// 将 ZenPie 规范思考强度归一化为 OMP `config.yml` 的 `defaultThinkingLevel`。
///
/// OMP 接受 `off | minimal | low | medium | high | xhigh | max | auto`，不接受 `"none"`，
/// 因此将 `"none"` 映射为 `"off"`。
fn normalize_omp_thinking_level(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" | "none" => Some("off"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        "auto" => Some("auto"),
        _ => None,
    }
}

/// 遵循「谁小为准」计算写入 OMP `models.yml` 的 `(contextWindow, maxTokens)`：
/// - `maxTokens` 绝不允许超过 `contextWindow`；
/// - 模型未声明 `max_output_tokens` 但 `contextWindow` 小于默认上限 `16384` 时显式裁剪为 `contextWindow`。
fn clamp_omp_limits(context: Option<u64>, output: Option<u64>) -> (Option<u64>, Option<u64>) {
    let ctx = context.filter(|&v| v > 0);
    let raw_out = output.filter(|&v| v > 0);
    let out = match (raw_out, ctx) {
        (Some(o), Some(c)) => Some(o.min(c)),
        (Some(o), None) => Some(o),
        (None, Some(c)) if c < OMP_DEFAULT_MAX_TOKENS => Some(c),
        (None, _) => None,
    };
    (ctx, out)
}

fn has_effort(efforts: &[String], target: &str) -> bool {
    efforts
        .iter()
        .any(|e| e.trim().eq_ignore_ascii_case(target))
}

/// 列出该模型在 OMP `models.yml` `thinking.efforts` 中合法的激活思考档位（有序去重）。
fn active_omp_efforts(efforts: &[String]) -> Vec<&'static str> {
    OMP_ACTIVE_EFFORTS
        .iter()
        .copied()
        .filter(|lvl| has_effort(efforts, lvl))
        .collect()
}

/// 列出该模型在 `config.yml` `defaultThinkingLevel` 下支持的全部档位（含 `off`）。
fn supported_omp_thinking_levels(efforts: &[String]) -> Vec<&'static str> {
    let mut out = Vec::new();
    if has_effort(efforts, "none") || has_effort(efforts, "off") {
        out.push("off");
    }
    out.extend(active_omp_efforts(efforts));
    out
}

/// 将目标思考强度按默认模型真实支持档位裁剪：
/// `auto` 透传；其余优先精确匹配，否则向上取最近支持档位，再否则向下取最近支持档位。
fn clamp_omp_thinking_level(raw: &str, efforts: &[String]) -> Option<&'static str> {
    let desired = normalize_omp_thinking_level(raw)?;
    if desired == "auto" || efforts.is_empty() {
        return Some(desired);
    }
    let supported = supported_omp_thinking_levels(efforts);
    if supported.is_empty() || supported.contains(&desired) {
        return Some(desired);
    }
    let idx = OMP_THINKING_LEVELS.iter().position(|&l| l == desired)?;
    for &cand in &OMP_THINKING_LEVELS[idx..] {
        if supported.contains(&cand) {
            return Some(cand);
        }
    }
    for &cand in OMP_THINKING_LEVELS[..idx].iter().rev() {
        if supported.contains(&cand) {
            return Some(cand);
        }
    }
    supported.first().copied()
}

/// 按首次出现顺序去重归一化后的模型列表，防止重复模型 ID 污染 OMP 选择器。
fn unique_resolved_models(gw: &Gateway) -> Vec<ResolvedModel> {
    let mut seen = BTreeSet::new();
    gw.resolved_models()
        .into_iter()
        .filter(|m| seen.insert(m.id.clone()))
        .collect()
}

fn models(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let list: Vec<Value> = unique_resolved_models(gw)
        .into_iter()
        .map(|m| {
            let mut obj = Map::new();
            obj.insert("id".to_string(), json!(m.id));
            if m.label != m.id {
                obj.insert("name".to_string(), json!(m.label));
            }
            let active = active_omp_efforts(&m.reasoning_efforts);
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
            let input = if m.supports_images == Some(false) {
                json!(["text"])
            } else {
                json!(["text", "image"])
            };
            obj.insert("input".to_string(), input);
            let (ctx, out) = clamp_omp_limits(m.max_tokens, m.max_output_tokens);
            if let Some(ctx) = ctx {
                obj.insert("contextWindow".to_string(), json!(ctx));
            }
            if let Some(out) = out {
                obj.insert("maxTokens".to_string(), json!(out));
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
    let resolved = unique_resolved_models(gw);
    let mut v = Vec::new();
    if let Some(m) = resolved.first() {
        let default_sel = format!("zenpie/{}", m.id);
        if gw.full_takeover {
            v.push(entry(&["modelRoles"], json!({"default": default_sel})));
        } else {
            v.push(entry(&["modelRoles", "default"], json!(default_sel)));
        }
        if let Some(effort) = gw
            .reasoning_effort
            .as_deref()
            .and_then(|raw| clamp_omp_thinking_level(raw, &m.reasoning_efforts))
        {
            v.push(entry(&["defaultThinkingLevel"], json!(effort)));
        }
    } else {
        // 模型列表为空时移除陈旧的默认角色（全权接管下清空全部第三方角色），避免 OMP 启动指向已删除或绕过网关的模型。
        if gw.full_takeover {
            v.push(entry(&["modelRoles"], json!({})));
        } else {
            v.push(entry(&["modelRoles", "default"], Value::Null));
        }
        if let Some(effort) = gw
            .reasoning_effort
            .as_deref()
            .and_then(normalize_omp_thinking_level)
        {
            v.push(entry(&["defaultThinkingLevel"], json!(effort)));
        }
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
    if let Some(bearer) = gw.bearer() {
        server["headers"] = json!({"Authorization": bearer});
    }
    if gw.full_takeover {
        vec![entry(&["mcpServers"], json!({"zenpie": server}))]
    } else {
        vec![entry(&["mcpServers", "zenpie"], server)]
    }
}

const MODELS_OWNED: &[&[&str]] = &[&["providers", "zenpie"]];
const CONFIG_OWNED: &[&[&str]] = &[&["modelRoles", "default"], &["defaultThinkingLevel"]];
const MCP_OWNED: &[&[&str]] = &[&["mcpServers", "zenpie"]];

/// Oh My Pi (`omp`) 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-omp",
    agent_id: "omp",
    label: "Oh My Pi",
    binary: "omp",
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
                owned: MCP_OWNED,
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
                owned: MCP_OWNED,
            },
        ],
        rules: Some("$WORKSPACE/AGENTS.md"),
        skills: Some("$WORKSPACE/.omp/skills"),
    }),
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
}
