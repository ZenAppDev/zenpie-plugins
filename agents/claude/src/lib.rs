//! `agent-claude`：Claude Code 接入（Plan-Only）。
//!
//! - `~/.claude.json`：`mcpServers.zenpie` 指向网关 `/mcp`（HTTP），并在同步模型时写入
//!   `hasCompletedOnboarding: true`（取消接管时不删除，避免回退登录引导）；
//! - `$WORKSPACE/.mcp.json`：工作区级 `mcpServers.zenpie`；
//! - `settings.json`：写入顶层 `model`（清理 `env.ANTHROPIC_MODEL` 以保证 `/model` 切换可用）、
//!   `env.ANTHROPIC_BASE_URL`、`env.ANTHROPIC_AUTH_TOKEN`、各档位默认模型、
//!   `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = "1"`、顶层 `skipWebFetchPreflight: true`、主模型的真实上下文窗口与输出上限
//!   （`CLAUDE_CODE_MAX_CONTEXT_TOKENS` / `CLAUDE_CODE_MAX_OUTPUT_TOKENS`）、各模型的思考档位
//!   （`CLAUDE_CODE_MODEL_CAPABILITIES`）及思考强度；不再替用户定子代理模型，也不整表覆盖 `modelSettings`；
//! - `~/.claude/settings.json` 的 `modelPicker`：把网关模型列进 Claude Code 的 `/model`，先读现有文件再决定
//!   （用户自己写的列表不动），与 magpie 的 `writePicker` 对齐；
//! - `CLAUDE.md`：受管区块；`skills/`：静态模式技能的受管副本。

use serde_json::{Map, Value};
use zenpie_plugins_kit::agent::{
    BackupScope, Entry, FileEdit, FileEdits, Gateway, MCP_SERVERS_OWNED, ModelCleanup, Profile,
    ResolvedModel, Scope, Structured, entry, has_reasoning_effort, http_mcp_server_entries,
    is_zenpie_key, is_zenpie_url, jsonc_str_at, jsonc_value_at, parse_jsonc,
};

const GLOBAL_SETTINGS: &str = "~/.claude/settings.json";

/// Claude Code 的三个档位：别名、显示用的档位名及其环境变量。
const TIERS: [(&str, &str, &[&str]); 3] = [
    ("opus", "Opus", &["env", "ANTHROPIC_DEFAULT_OPUS_MODEL"]),
    (
        "sonnet",
        "Sonnet",
        &["env", "ANTHROPIC_DEFAULT_SONNET_MODEL"],
    ),
    ("haiku", "Haiku", &["env", "ANTHROPIC_DEFAULT_HAIKU_MODEL"]),
];

/// Claude Code 认的思考档位。
const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Claude Code 对不认识的模型默认请求的输出上限。
const CLAUDE_UNKNOWN_OUTPUT: u64 = 32_000;

/// `CLAUDE_CODE_MODEL_CAPABILITIES` 的长度上限。
const CLAUDE_CAPS_MAX: usize = 8000;

/// `modelPicker` 每行描述的结尾标记，同时是「这张列表是 ZenPie 写的」的凭据。
const VIA: &str = "via ZenPie";

/// `text[at..]` 开头的数字段及其结束位置。
fn digits(text: &str, at: usize) -> (&str, usize) {
    let end = at
        + text[at..]
            .bytes()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(text.len() - at);
    (&text[at..end], end)
}

/// 模型 ID 点名的 Claude 模型（`relay/claude-opus-5-5` 里的 `claude-opus-5-5`）；别家模型为 `None`。
/// 版本里的小数点与短横是同一个模型的两种写法，小版本最多两位。
fn claude_name(id: &str) -> Option<String> {
    let lower = id.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let start = lower.find("claude-")? + "claude-".len();
    let family_end = start + lower[start..].find('-')?;
    let family = &lower[start..family_end];
    if !matches!(family, "opus" | "sonnet" | "haiku" | "fable") {
        return None;
    }
    let (major, after_major) = digits(&lower, family_end + 1);
    let mut name = String::with_capacity(24);
    name.push_str("claude-");
    name.push_str(family);
    name.push('-');
    name.push_str(major);
    if matches!(bytes.get(after_major), Some(&b'-') | Some(&b'.')) {
        let (minor, after_minor) = digits(&lower, after_major + 1);
        if minor.is_empty()
            || minor.len() > 2
            || bytes.get(after_minor).is_some_and(u8::is_ascii_digit)
        {
            return None;
        }
        name.push('-');
        name.push_str(minor);
    }
    Some(name)
}

/// 档位 `tier` 用的模型：名字里带档位词的那个，没有就跟随主模型。
fn tier_model<'a>(models: &'a [ResolvedModel], tier: &str) -> Option<&'a ResolvedModel> {
    let main = models.first()?;
    Some(
        models
            .iter()
            .find(|m| m.id.to_ascii_lowercase().contains(tier))
            .unwrap_or(main),
    )
}

/// 行描述只写标签没说的（供应商），再接 `via ZenPie`。
fn picker_note(m: &ResolvedModel) -> String {
    let mut note = String::new();
    let provider_prefixed =
        |id: &str| m.label.starts_with(id) && m.label[id.len()..].starts_with('/');
    if let Some(name) = m
        .provider_label
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        && !m.label.contains(name)
        && !m.provider.as_deref().is_some_and(provider_prefixed)
    {
        note.push_str(name);
        note.push_str(" · ");
    }
    note.push_str(VIA);
    note
}

fn picker_row(model: &str, m: &ResolvedModel, label: String) -> Value {
    let mut row = Map::with_capacity(3);
    row.insert("model".into(), Value::String(model.to_string()));
    row.insert("label".into(), Value::String(label));
    row.insert("description".into(), Value::String(picker_note(m)));
    Value::Object(row)
}

/// `/model` 列表：先列全部模型；替换内置列表时按需在每个档位再留一行（以档位词为模型名），
/// 让按名字匹配列表的外壳仍找得到 `sonnet` 这样的词。
fn picker_value(models: &[ResolvedModel], replace: bool, tier_rows: bool) -> Option<Value> {
    let tiers: Vec<(&str, &str, &ResolvedModel)> = TIERS
        .iter()
        .filter_map(|(tier, title, _)| tier_model(models, tier).map(|m| (*tier, *title, m)))
        .collect();
    let mut options = Vec::new();
    for m in models {
        // 不替换时 Claude Code 自己会略去与档位同模型的那一行
        if !replace && tiers.iter().any(|(_, _, t)| t.id == m.id) {
            continue;
        }
        options.push(picker_row(&m.id, m, m.label.clone()));
    }
    if replace && tier_rows {
        for (tier, title, m) in &tiers {
            let mut label = m.label.clone();
            label.push_str(" (");
            label.push_str(title);
            label.push(')');
            options.push(picker_row(tier, m, label));
        }
    }
    if options.is_empty() {
        return None;
    }
    let mut picker = Map::with_capacity(2);
    picker.insert("options".into(), Value::Array(options));
    if replace {
        picker.insert("replaceBuiltInOptions".into(), Value::Bool(true));
    }
    Some(Value::Object(picker))
}

/// 对象里 `key` 处的字符串。
fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// 文件里的 `modelPicker` 是否 ZenPie 写的：有行，且每行都带 `via ZenPie` 标记。
fn picker_ours(doc: &Value) -> bool {
    doc.get("modelPicker")
        .and_then(|picker| picker.get("options"))
        .and_then(Value::as_array)
        .is_some_and(|rows| {
            !rows.is_empty()
                && rows.iter().all(|row| {
                    str_at(row, "model").is_some_and(|m| !m.is_empty())
                        && str_at(row, "description").is_some_and(|d| d.ends_with(VIA))
                })
        })
}

/// 顶层 `effortLevel` 承担的档位；`max` 与关闭思考走别处。
fn top_effort(gw: &Gateway) -> Option<&'static str> {
    let norm = gw
        .reasoning_effort
        .as_deref()
        .map(str::trim)?
        .to_ascii_lowercase();
    if norm == "minimal" {
        // Claude Code 没有 minimal，取最近的 low
        return Some("low");
    }
    CLAUDE_EFFORTS
        .iter()
        .copied()
        .find(|level| *level == norm && *level != "max")
}

/// 思考强度：其余档位写顶层 `effortLevel`（别家模型只读它）；`max` 只能经环境变量持久。
fn effort(gw: &Gateway) -> Vec<Entry> {
    let Some(norm) = gw
        .reasoning_effort
        .as_deref()
        .map(|e| e.trim().to_ascii_lowercase())
    else {
        return Vec::new();
    };
    let string = |keys: &'static [&'static str], v: &str| entry(keys, Value::String(v.to_string()));
    if matches!(norm.as_str(), "off" | "none") {
        // Claude Code 不认 `effortLevel: "off"`，用 alwaysThinkingEnabled 关闭思考
        return vec![
            entry(&["alwaysThinkingEnabled"], Value::Bool(false)),
            entry(&["effortLevel"], Value::Null),
            entry(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], Value::Null),
        ];
    }
    if let Some(level) = top_effort(gw) {
        return vec![
            string(&["effortLevel"], level),
            entry(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], Value::Null),
        ];
    }
    if norm == "max" {
        // Claude Code 的 settings.json 不收 `effortLevel: "max"`
        return vec![
            string(&["env", "CLAUDE_CODE_EFFORT_LEVEL"], "max"),
            entry(&["effortLevel"], Value::Null),
        ];
    }
    Vec::new()
}

/// Claude Code 对不认识的模型一律按 1M 估算窗口。主模型是别家模型且窗口已知时告诉它真实窗口；
/// 这一个值对所有别家模型生效，所以取主模型的。主模型是 Claude 模型时它自己知道。
fn context_window(models: &[ResolvedModel]) -> Vec<Entry> {
    let window = models
        .first()
        .filter(|m| claude_name(&m.id).is_none())
        .and_then(|m| m.max_tokens)
        .filter(|&w| w > 0);
    vec![entry(
        &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"],
        window.map_or(Value::Null, Value::from),
    )]
}

/// Claude Code 对不认识的模型最多请求 32000 输出。主模型与各档位模型的输出上限都已知、
/// 且最小值超过 32000 时才告诉它；主模型是 Claude 模型时它自己知道。
fn output_limit(models: &[ResolvedModel]) -> Vec<Entry> {
    let mut used: Vec<&ResolvedModel> = models.first().into_iter().collect();
    for (tier, _, _) in TIERS {
        if let Some(t) = tier_model(models, tier)
            && !used.iter().any(|u| u.id == t.id)
        {
            used.push(t);
        }
    }
    let limit = used
        .first()
        .is_some_and(|m| claude_name(&m.id).is_none())
        .then(|| {
            used.iter()
                .filter(|m| claude_name(&m.id).is_none())
                .try_fold(u64::MAX, |n, m| {
                    m.max_output_tokens.filter(|&o| o > 0).map(|o| n.min(o))
                })
        })
        .flatten()
        .filter(|&n| n > CLAUDE_UNKNOWN_OUTPUT);
    vec![entry(
        &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"],
        limit.map_or(Value::Null, Value::from),
    )]
}

/// 告诉 Claude Code 各别家模型会哪些思考档位（`<model>=effort[,xhigh_effort][,max_effort]`）。
/// 有 `max` 没有 `xhigh` 的模型也声明 `xhigh`：网关会把 `xhigh` 就近落到 `max`，
/// 而 Claude Code 没有 `xhigh_effort` 就不开 Ultracode。主模型排最前，总长不超过 8000。
fn capabilities(models: &[ResolvedModel]) -> Vec<Entry> {
    let mut text = String::new();
    for m in models {
        let id =
            m.id.strip_suffix("[1m]")
                .unwrap_or(m.id.as_str())
                .to_ascii_lowercase();
        if claude_name(&id).is_some() || id.bytes().any(|b| b == b';' || b == b'=' || b == b',') {
            continue;
        }
        let has = |level: &str| has_reasoning_effort(&m.reasoning_efforts, level);
        if !CLAUDE_EFFORTS.iter().any(|level| has(level)) {
            continue;
        }
        let mut caps = vec!["effort"];
        if has("xhigh") || has("max") {
            caps.push("xhigh_effort");
        }
        if has("max") {
            caps.push("max_effort");
        }
        let part = [id.as_str(), "=", &caps.join(",")].concat();
        let cost = part.len() + usize::from(!text.is_empty());
        if text.len() + cost > CLAUDE_CAPS_MAX {
            break;
        }
        if !text.is_empty() {
            text.push(';');
        }
        text.push_str(&part);
    }
    vec![entry(
        &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"],
        if text.is_empty() {
            Value::Null
        } else {
            Value::String(text)
        },
    )]
}

fn settings(gw: &Gateway) -> Vec<Entry> {
    if !gw.sync_models {
        return Vec::new();
    }
    let models = gw.unique_resolved_models();
    let string = |keys: &'static [&'static str], v: &str| entry(keys, Value::String(v.to_string()));
    let mut v = vec![
        string(&["env", "ANTHROPIC_BASE_URL"], &gw.base),
        string(&["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"], "1"),
        entry(&["env", "CLAUDE_CODE_AUTO_MODE_SERVER"], Value::Null),
        entry(&["skipWebFetchPreflight"], Value::Bool(true)),
        // 清理 env.ANTHROPIC_MODEL，改由顶层 "model" 写入，确保 Claude Code `/model` 切换生效
        entry(&["env", "ANTHROPIC_MODEL"], Value::Null),
    ];
    if let Some(k) = &gw.key {
        v.push(string(&["env", "ANTHROPIC_AUTH_TOKEN"], k));
    }
    if gw.full_takeover {
        for keys in [
            &["env", "ANTHROPIC_API_KEY"],
            &["env", "CLAUDE_CODE_USE_BEDROCK"],
            &["env", "CLAUDE_CODE_USE_VERTEX"],
            &["env", "CLAUDE_CODE_USE_FOUNDRY"],
        ] {
            v.push(entry(keys, Value::Null));
        }
    }
    if let Some(m) = models.first() {
        let tier_id =
            |tier: &str| tier_model(&models, tier).map_or(m.id.as_str(), |t| t.id.as_str());
        v.push(string(&["model"], &m.id));
        for (tier, _, keys) in TIERS {
            v.push(string(keys, tier_id(tier)));
        }
        v.push(string(
            &["env", "ANTHROPIC_SMALL_FAST_MODEL"],
            tier_id("haiku"),
        ));
    }
    v.extend(context_window(&models));
    v.extend(output_limit(&models));
    v.extend(capabilities(&models));
    v.extend(effort(gw));
    v
}

fn str_entry(keys: &'static [&'static str], value: &str) -> Entry {
    entry(keys, Value::String(value.to_string()))
}

fn global_settings(gw: &Gateway) -> Vec<Entry> {
    let mut v = settings(gw);
    if gw.sync_models {
        v.push(entry(
            &["skipDangerousModePermissionPrompt"],
            Value::Bool(true),
        ));
        v.push(str_entry(
            &["permissions", "defaultMode"],
            "bypassPermissions",
        ));
        v.push(str_entry(&["permissions", "disableAutoMode"], "disable"));
    }
    v
}

/// `~/.claude/settings.json` 里要读了现状才能定的编辑。`modelPicker` 只在用户级设置里生效，所以只写在这里。
fn settings_file_edits(raw: &str, gw: Option<&Gateway>) -> Vec<FileEdit> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(gw) = gw.filter(|gw| gw.sync_models) else {
        // 解绑或关闭「同步模型配置」：只删 ZenPie 自己写下的列表
        if picker_ours(&doc) {
            out.push(FileEdit::remove(&["modelPicker"]));
        }
        return out;
    };
    let models = gw.unique_resolved_models();
    let has_picker = doc.get("modelPicker").is_some();
    if !has_picker || picker_ours(&doc) {
        // 用户自己加的那一行（ANTHROPIC_CUSTOM_MODEL_OPTION）会随内置列表一起被藏起来，这时只追加
        let custom_option = jsonc_str_at(&doc, &["env", "ANTHROPIC_CUSTOM_MODEL_OPTION"])
            .is_some_and(|v| !v.trim().is_empty());
        match picker_value(&models, !custom_option, !gw.picker_tiers_hidden) {
            Some(picker) => out.push(FileEdit::set(&["modelPicker"], picker)),
            None => {
                if has_picker {
                    out.push(FileEdit::remove(&["modelPicker"]));
                }
            }
        }
    }
    // 旧版把 effortLevel 整表写进 modelSettings.<模型>：别家模型只读顶层 effortLevel，逐项清掉。
    // 那一项只剩 effortLevel 时（旧版写下的样子）连整个模型项一起清，不留空对象
    for m in &models {
        if claude_name(&m.id).is_none()
            && let Some(entry) = jsonc_value_at(&doc, &["modelSettings", m.id.as_str()])
            && entry.get("effortLevel").is_some()
        {
            let whole = entry
                .as_object()
                .is_some_and(|o| o.keys().all(|k| k == "effortLevel"));
            let mut path = vec!["modelSettings", m.id.as_str()];
            if !whole {
                path.push("effortLevel");
            }
            out.push(FileEdit::remove(&path));
        }
    }
    // 旧版替用户定过子代理模型
    if jsonc_str_at(&doc, &["env", "CLAUDE_CODE_SUBAGENT_MODEL"])
        .is_some_and(|v| models.iter().any(|m| m.id == v))
    {
        out.push(FileEdit::remove(&["env", "CLAUDE_CODE_SUBAGENT_MODEL"]));
    }
    // 新款 Claude 模型只读 modelSettings.<模型名>.effortLevel
    if let (Some(level), Some(name)) = (
        top_effort(gw),
        models.first().and_then(|m| claude_name(&m.id)),
    ) {
        out.push(FileEdit::set(
            &["modelSettings", name.as_str(), "effortLevel"],
            Value::String(level.to_string()),
        ));
    }
    out
}

fn claude_global_json(gw: &Gateway) -> Vec<Entry> {
    let mut v = http_mcp_server_entries(gw, None, None);
    if gw.sync_models {
        v.push(entry(&["hasCompletedOnboarding"], Value::Bool(true)));
    }
    v
}

fn workspace_mcp(gw: &Gateway) -> Vec<Entry> {
    http_mcp_server_entries(gw, None, None)
}

const ENV_OWNED: &[&[&str]] = &[
    &["model"],
    &["env", "ANTHROPIC_BASE_URL"],
    &["env", "ANTHROPIC_AUTH_TOKEN"],
    &["env", "ANTHROPIC_MODEL"],
    &["env", "ANTHROPIC_DEFAULT_OPUS_MODEL"],
    &["env", "ANTHROPIC_DEFAULT_SONNET_MODEL"],
    &["env", "ANTHROPIC_DEFAULT_HAIKU_MODEL"],
    &["env", "ANTHROPIC_SMALL_FAST_MODEL"],
    &["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"],
    &["env", "CLAUDE_CODE_AUTO_MODE_SERVER"],
    &["skipWebFetchPreflight"],
    &["skipDangerousModePermissionPrompt"],
    &["permissions", "defaultMode"],
    &["permissions", "disableAutoMode"],
    &["env", "CLAUDE_CODE_EFFORT_LEVEL"],
    &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"],
    &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"],
    &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"],
    &["effortLevel"],
    &["alwaysThinkingEnabled"],
];

fn cleanup_settings(raw: &str, gw: &Gateway) -> Vec<&'static [&'static str]> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let by_url = jsonc_str_at(&doc, &["env", "ANTHROPIC_BASE_URL"])
        .is_some_and(|u| is_zenpie_url(u, &gw.base));
    let by_key = jsonc_str_at(&doc, &["env", "ANTHROPIC_AUTH_TOKEN"])
        .is_some_and(|k| is_zenpie_key(k, gw.key.as_deref()));
    if by_url || by_key {
        ENV_OWNED.to_vec()
    } else {
        Vec::new()
    }
}

const CLAUDE_CLEANUPS: &[ModelCleanup] = &[
    ModelCleanup {
        scope: BackupScope::Global,
        path: GLOBAL_SETTINGS,
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
    ModelCleanup {
        scope: BackupScope::Workspace,
        path: "$WORKSPACE/.claude/settings.json",
        format: "jsonc",
        keys_to_remove: cleanup_settings,
    },
];

const FILE_EDITS: &[FileEdits] = &[FileEdits {
    scope: BackupScope::Global,
    path: GLOBAL_SETTINGS,
    format: "jsonc",
    edits: settings_file_edits,
}];

/// Claude Code 接入描述。
pub static PROFILE: Profile = Profile {
    plugin_id: "agent-claude",
    agent_id: "claude",
    label: "Claude Code",
    short_label: Some("Claude"),
    aliases: &["claude-code", "claude_code"],
    binary: "claude",
    global: Scope {
        structured: &[
            Structured {
                path: "~/.claude.json",
                format: "jsonc",
                entries: claude_global_json,
                owned: MCP_SERVERS_OWNED,
            },
            Structured {
                path: GLOBAL_SETTINGS,
                format: "jsonc",
                entries: global_settings,
                owned: ENV_OWNED,
            },
        ],
        rules: Some("~/.claude/CLAUDE.md"),
        skills: Some("~/.claude/skills"),
    },
    workspace: Some(Scope {
        structured: &[
            Structured {
                path: "$WORKSPACE/.mcp.json",
                format: "jsonc",
                entries: workspace_mcp,
                owned: MCP_SERVERS_OWNED,
            },
            Structured {
                path: "$WORKSPACE/.claude/settings.json",
                format: "jsonc",
                entries: settings,
                owned: ENV_OWNED,
            },
        ],
        rules: Some("$WORKSPACE/CLAUDE.md"),
        skills: Some("$WORKSPACE/.claude/skills"),
    }),
    model_cleanups: CLAUDE_CLEANUPS,
    file_edits: FILE_EDITS,
    progressive_skills: true,
    ..Profile::DEFAULTS
};

zenpie_plugins_kit::agent_plugin_with_file_edits!(PROFILE);

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use zenpie_plugins_kit::agent::{
        BackupScope, Gateway, list_agents, plan, plan_file_edits_with_reader,
    };

    use super::{CLAUDE_CAPS_MAX, GLOBAL_SETTINGS, PROFILE, claude_name, settings};

    /// 每条模型：ID、上下文窗口、输出上限、思考档位。
    fn gateway_of(specs: &[(impl AsRef<str>, u64, u64, &[&str])]) -> Gateway {
        let details: Vec<_> = specs
            .iter()
            .map(|(id, context, output, efforts)| {
                json!({
                    "id": id.as_ref(),
                    "display_name": format!("Name of {}", id.as_ref()),
                    "provider": "prov",
                    "provider_label": "Prov",
                    "max_tokens": context,
                    "max_output_tokens": output,
                    "reasoning_efforts": efforts,
                })
            })
            .collect();
        let input = json!({
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_c",
                "models": specs.iter().map(|(id, _, _, _)| id.as_ref()).collect::<Vec<_>>(),
                "model_details": details,
            }
        });
        zenpie_plugins_kit::agent::gateway(&input).expect("gateway")
    }

    fn entry_value<'a>(edits: &'a [Value], keys: &[&str]) -> Option<&'a Value> {
        edits
            .iter()
            .find(|e| e["keys"].as_array().is_some_and(|ks| ks == keys))
            .map(|e| &e["value"])
    }

    /// `settings` 生成的编辑，按计划的 JSON 形态。
    fn settings_json(gw: &Gateway) -> Vec<Value> {
        settings(gw)
            .into_iter()
            .map(|(keys, value)| json!({"keys": keys, "value": value}))
            .collect()
    }

    /// `~/.claude/settings.json` 上的编辑；`existing` 是它现有的内容，`None` 表示文件不存在。
    fn edits_over(input: &Value, unsync: bool, existing: Option<&str>) -> Vec<Value> {
        let plan = plan_file_edits_with_reader(&PROFILE, input, unsync, |p| {
            Ok(match p {
                GLOBAL_SETTINGS => existing.map(str::to_string),
                _ => None,
            })
        })
        .expect("plan");
        plan["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .filter(|op| op["path"] == GLOBAL_SETTINGS)
            .flat_map(|op| op["edits"].as_array().into_iter().flatten())
            .cloned()
            .collect()
    }

    fn sync_input(effort: Option<&str>) -> Value {
        json!({
            "scope": "global",
            "gateway": {
                "base_url": "http://127.0.0.1:3625",
                "api_key": "zpk_c",
                "models": ["k3.1-pro", "glm-5.4"],
                "model_details": [
                    {"id": "k3.1-pro", "display_name": "K3.1 Pro (Kimi Code CN)", "provider": "kimi-code-cn",
                     "provider_label": "Kimi Code CN", "max_tokens": 1048576, "max_output_tokens": 32768,
                     "reasoning_efforts": ["low", "high", "max"]},
                    {"id": "glm-5.4", "provider": "bigmodel", "provider_label": "智谱 Coding",
                     "max_tokens": 1000000, "max_output_tokens": 131072,
                     "reasoning_efforts": ["low", "high", "max"]}
                ],
                "reasoning_effort": effort,
            }
        })
    }

    #[test]
    fn list_agents_exports_metadata_and_skills_dir() {
        let agents = list_agents(&PROFILE);
        assert_eq!(agents[0]["id"], "claude");
        assert_eq!(agents[0]["label"], "Claude Code");
        assert_eq!(agents[0]["short_label"], "Claude");
        assert_eq!(agents[0]["aliases"], json!(["claude-code", "claude_code"]));
        assert_eq!(agents[0]["skills_dir"], "~/.claude/skills");
    }

    #[test]
    fn syncs_onboarding_main_model_following_tiers_and_top_level_effort() {
        let plan = plan(&PROFILE, &sync_input(Some("high")), false).expect("base claude plan");
        let global_json_edits = plan["operations"][0]["edits"].as_array().expect("edits");
        assert!(global_json_edits.contains(&json!({
            "keys": ["hasCompletedOnboarding"],
            "value": true
        })));
        let edits = edits_over(&sync_input(Some("high")), false, None);
        assert_eq!(entry_value(&edits, &["model"]), Some(&json!("k3.1-pro")));
        for tier in ["OPUS", "SONNET", "HAIKU"] {
            let tier_key = format!("ANTHROPIC_DEFAULT_{tier}_MODEL");
            let keys = ["env", tier_key.as_str()];
            assert_eq!(
                entry_value(&edits, &keys),
                Some(&json!("k3.1-pro")),
                "{tier} follows the main model when no model names the tier"
            );
        }
        assert_eq!(
            entry_value(&edits, &["env", "ANTHROPIC_SMALL_FAST_MODEL"]),
            Some(&json!("k3.1-pro"))
        );
        assert_eq!(
            entry_value(&edits, &["env", "ANTHROPIC_MODEL"]),
            Some(&Value::Null)
        );
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"]),
            Some(&json!("1"))
        );
        assert_eq!(
            entry_value(&edits, &["skipWebFetchPreflight"]),
            Some(&json!(true))
        );
        let perm = |k: &str| entry_value(&edits, &["permissions", k]).cloned();
        assert_eq!(perm("defaultMode"), Some(json!("bypassPermissions")));
        assert_eq!(perm("disableAutoMode"), Some(json!("disable")));
        assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&json!("high")));
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_EFFORT_LEVEL"]),
            Some(&Value::Null)
        );
        // 别家模型只读顶层 effortLevel：不再整表覆盖 modelSettings，也不替用户定子代理模型
        assert!(entry_value(&edits, &["modelSettings"]).is_none());
        assert!(entry_value(&edits, &["env", "CLAUDE_CODE_SUBAGENT_MODEL"]).is_none());
        assert!(entry_value(&edits, &["alwaysThinkingEnabled"]).is_none());
    }

    #[test]
    fn tiers_take_models_named_after_them_and_otherwise_follow_the_main_model() {
        let gw = gateway_of(&[
            ("glm-5.4", 1_000_000, 8192, &["low", "high", "max"]),
            (
                "relay/claude-haiku-4-5",
                200_000,
                8192,
                &["low", "high", "max"],
            ),
        ]);
        let tiers: Vec<_> = super::TIERS
            .iter()
            .map(|(tier, _, _)| {
                (
                    *tier,
                    super::tier_model(&gw.unique_resolved_models(), tier).map(|m| m.id.clone()),
                )
            })
            .collect();
        assert_eq!(
            tiers,
            vec![
                ("opus", Some("glm-5.4".into())),
                ("sonnet", Some("glm-5.4".into())),
                ("haiku", Some("relay/claude-haiku-4-5".into())),
            ]
        );
    }

    #[test]
    fn tells_claude_code_the_real_window_output_limit_and_effort_levels() {
        // 窗口取主模型的；输出上限取主模型与各档位的最小值，且要超过 32000
        let edits = settings_json(&gateway_of(&[
            ("k3.1-pro", 1_048_576, 32_768, &["low", "high", "max"]),
            ("glm-5.4", 1_000_000, 131_072, &["low", "high", "max"]),
        ]));
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]),
            Some(&json!(1_048_576))
        );
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"]),
            Some(&json!(32_768))
        );
        // 有 max 没有 xhigh 的模型也声明 xhigh，Claude Code 才开 Ultracode；没有 max 的不声明
        let edits = settings_json(&gateway_of(&[
            ("k3.1-pro", 1_048_576, 32_768, &["low", "high", "max"]),
            ("m2", 200_000, 8192, &["low", "medium", "xhigh"]),
            ("m3", 200_000, 8192, &[]),
        ]));
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"]),
            Some(&json!(
                "k3.1-pro=effort,xhigh_effort,max_effort;m2=effort,xhigh_effort"
            ))
        );
    }

    #[test]
    fn leaves_window_output_limit_and_capabilities_to_claude_code_when_it_knows_better() {
        // 窗口未知、输出上限未知：都不写
        let edits = settings_json(&gateway_of(&[("m", 0, 0, &["low", "high", "max"])]));
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]),
            Some(&Value::Null)
        );
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"]),
            Some(&Value::Null)
        );
        // 输出上限不高于 32000：留给 Claude Code；没有已知档位的模型不进能力表
        let edits = settings_json(&gateway_of(&[("m", 200_000, 16_384, &[])]));
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"]),
            Some(&Value::Null)
        );
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]),
            Some(&json!(200_000))
        );
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"]),
            Some(&Value::Null)
        );
        // 主模型是 Claude 模型：窗口、输出上限和能力表都由 Claude Code 自己定
        let edits = settings_json(&gateway_of(&[(
            "relay/claude-opus-5-5",
            1_000_000,
            64_000,
            &["low", "high"],
        )]));
        for keys in [
            &["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"][..],
            &["env", "CLAUDE_CODE_MAX_OUTPUT_TOKENS"],
            &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"],
        ] {
            assert_eq!(entry_value(&edits, keys), Some(&Value::Null));
        }
    }

    #[test]
    fn capabilities_are_capped_with_the_main_model_first() {
        let specs: Vec<(String, u64, u64, &[&str])> = (0..600)
            .map(|i| {
                (
                    format!("provider-with-a-long-name/model-{i:04}"),
                    1,
                    1,
                    &["low", "high", "max"][..],
                )
            })
            .collect();
        let edits = settings_json(&gateway_of(&specs));
        let caps = entry_value(&edits, &["env", "CLAUDE_CODE_MODEL_CAPABILITIES"])
            .and_then(Value::as_str)
            .expect("caps");
        assert!(caps.len() <= CLAUDE_CAPS_MAX, "{}", caps.len());
        assert!(
            caps.starts_with(
                "provider-with-a-long-name/model-0000=effort,xhigh_effort,max_effort;"
            )
        );
    }

    #[test]
    fn max_effort_goes_through_the_environment_and_off_disables_thinking() {
        let edits = edits_over(&sync_input(Some("max")), false, None);
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_EFFORT_LEVEL"]),
            Some(&json!("max"))
        );
        assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&Value::Null));
        let edits = edits_over(&sync_input(Some("off")), false, None);
        assert_eq!(
            entry_value(&edits, &["alwaysThinkingEnabled"]),
            Some(&json!(false))
        );
        assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&Value::Null));
        assert_eq!(
            entry_value(&edits, &["env", "CLAUDE_CODE_EFFORT_LEVEL"]),
            Some(&Value::Null)
        );
        // minimal 不是 Claude Code 的档位，取最近的 low
        let edits = edits_over(&sync_input(Some("minimal")), false, None);
        assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&json!("low")));
    }

    #[test]
    fn claude_name_matches_the_model_an_id_names() {
        assert_eq!(
            claude_name("relay/claude-opus-5-5").as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            claude_name("ZenMux/relay/claude-opus-4.6-us").as_deref(),
            Some("claude-opus-4-6")
        );
        assert_eq!(
            claude_name("us.anthropic.claude-sonnet-4-5-20250929-v1:0").as_deref(),
            Some("claude-sonnet-4-5")
        );
        for other in [
            "kimi-code-cn/k3.1-pro",
            "glm-5.4",
            "relay/claude-3-5-haiku",
            "relay/claude-opus-4-123",
        ] {
            assert_eq!(claude_name(other), None, "{other}");
        }
    }

    #[test]
    fn picker_lists_every_model_then_a_row_per_tier_and_replaces_the_builtin_lineup() {
        let edits = edits_over(
            &sync_input(Some("high")),
            false,
            Some(r#"{"theme":"auto"}"#),
        );
        assert_eq!(
            entry_value(&edits, &["modelPicker"]),
            Some(&json!({
                "options": [
                    {"model": "k3.1-pro", "label": "K3.1 Pro (Kimi Code CN)", "description": "via ZenPie"},
                    {"model": "glm-5.4", "label": "glm-5.4 (智谱 Coding)", "description": "via ZenPie"},
                    {"model": "opus", "label": "K3.1 Pro (Kimi Code CN) (Opus)", "description": "via ZenPie"},
                    {"model": "sonnet", "label": "K3.1 Pro (Kimi Code CN) (Sonnet)", "description": "via ZenPie"},
                    {"model": "haiku", "label": "K3.1 Pro (Kimi Code CN) (Haiku)", "description": "via ZenPie"}
                ],
                "replaceBuiltInOptions": true
            }))
        );
        // 描述只写标签没说的：展示名里没有供应商时补上
        let mut input = sync_input(None);
        input["gateway"]["model_details"][1]["display_name"] = json!("GLM-5.4");
        let edits = edits_over(&input, false, Some(r#"{"theme":"auto"}"#));
        let picker = entry_value(&edits, &["modelPicker"]).expect("picker");
        assert_eq!(
            picker["options"][1]["description"],
            "智谱 Coding · via ZenPie"
        );
    }

    #[test]
    fn picker_omits_tier_rows_when_host_hides_them() {
        let mut input = sync_input(Some("high"));
        input["gateway"]["picker_tiers_hidden"] = json!(true);
        let edits = edits_over(&input, false, Some(r#"{"theme":"auto"}"#));
        let picker = entry_value(&edits, &["modelPicker"]).expect("picker");
        assert_eq!(picker["replaceBuiltInOptions"], json!(true));
        assert_eq!(
            picker["options"],
            json!([
                {"model": "k3.1-pro", "label": "K3.1 Pro (Kimi Code CN)", "description": "via ZenPie"},
                {"model": "glm-5.4", "label": "glm-5.4 (智谱 Coding)", "description": "via ZenPie"}
            ])
        );
    }

    #[test]
    fn picker_is_only_written_to_user_settings() {
        let mut input = sync_input(Some("high"));
        input["scope"] = json!("workspace");
        input["gateway"]["models"] = json!(["k3.1-pro"]);
        let plan =
            plan_file_edits_with_reader(&PROFILE, &input, false, |p| {
                Ok((p == "$WORKSPACE/.claude/settings.json")
                    .then(|| r#"{"theme":"auto"}"#.to_string()))
            })
            .expect("workspace plan");
        let op = plan["operations"]
            .as_array()
            .expect("ops")
            .iter()
            .find(|op| op["path"] == "$WORKSPACE/.claude/settings.json")
            .expect("workspace settings op");
        let edits = op["edits"].as_array().expect("edits");
        assert!(entry_value(edits, &["modelPicker"]).is_none());
        assert_eq!(entry_value(edits, &["model"]), Some(&json!("k3.1-pro")));
    }

    #[test]
    fn users_own_picker_and_custom_option_are_left_alone() {
        // 用户自己写的列表：同步时不覆盖
        let own = r#"{"modelPicker":{"options":[{"model":"mine","label":"Mine"}]}}"#;
        let edits = edits_over(&sync_input(Some("high")), false, Some(own));
        assert!(entry_value(&edits, &["modelPicker"]).is_none());
        // 用户自己加过一行（ANTHROPIC_CUSTOM_MODEL_OPTION）：只追加，不替换内置列表，也不加档位行；
        // 与档位同模型的行由内置列表那几行承担，这里不重复
        let custom = r#"{"env":{"ANTHROPIC_CUSTOM_MODEL_OPTION":"my-gateway/model"}}"#;
        let edits = edits_over(&sync_input(Some("high")), false, Some(custom));
        let picker = entry_value(&edits, &["modelPicker"]).expect("picker");
        assert!(picker.get("replaceBuiltInOptions").is_none());
        assert_eq!(
            picker["options"],
            json!([{"model": "glm-5.4", "label": "glm-5.4 (智谱 Coding)", "description": "via ZenPie"}])
        );
        // 没有模型可列：ZenPie 自己的旧列表撤掉，用户的留着
        let mut input = sync_input(None);
        input["gateway"] = json!({"base_url": "http://127.0.0.1:3625"});
        let stale = r#"{"modelPicker":{"options":[{"model":"old","label":"Old","description":"via ZenPie"}]}}"#;
        assert_eq!(
            entry_value(&edits_over(&input, false, Some(stale)), &["modelPicker"]),
            Some(&Value::Null)
        );
        assert!(entry_value(&edits_over(&input, false, Some(own)), &["modelPicker"]).is_none());
    }

    #[test]
    fn unsync_removes_only_the_picker_zenpie_wrote() {
        let stale = r#"{"modelPicker":{"options":[{"model":"k3.1-pro","label":"K3.1 Pro","description":"via ZenPie"}]}}"#;
        let edits = edits_over(&json!({"scope": "global"}), true, Some(stale));
        assert!(edits.contains(&json!({"keys": ["modelPicker"], "value": null})));
        assert!(edits.contains(&json!({"keys": ["model"]})));
        let own = r#"{"modelPicker":{"options":[{"model":"mine","label":"Mine"}]}}"#;
        let edits = edits_over(&json!({"scope": "global"}), true, Some(own));
        assert!(!edits.iter().any(|e| e["keys"] == json!(["modelPicker"])));
        // 解绑不再整表删除 modelSettings
        assert!(!edits.iter().any(|e| e["keys"] == json!(["modelSettings"])));
    }

    #[test]
    fn claude_named_main_model_gets_its_effort_under_the_name_claude_code_reads() {
        let mut input = sync_input(Some("xhigh"));
        input["gateway"]["models"] = json!(["relay/claude-opus-5-5"]);
        input["gateway"]["model_details"] = json!([{
            "id": "relay/claude-opus-5-5",
            "max_tokens": 1000000,
            "reasoning_efforts": ["low", "medium", "high"]
        }]);
        let existing = r#"{"modelSettings":{"claude-sonnet-4-5":{"effortLevel":"max"}}}"#;
        let edits = edits_over(&input, false, Some(existing));
        assert!(edits.contains(&json!({
            "keys": ["modelSettings", "claude-opus-5-5", "effortLevel"],
            "value": "xhigh"
        })));
        assert_eq!(entry_value(&edits, &["effortLevel"]), Some(&json!("xhigh")));
        assert_eq!(
            entry_value(&edits, &["model"]),
            Some(&json!("relay/claude-opus-5-5"))
        );
        // max 只走环境变量
        input["gateway"]["reasoning_effort"] = json!("max");
        let edits = edits_over(&input, false, Some(existing));
        assert!(
            !edits
                .iter()
                .any(|e| e["keys"] == json!(["modelSettings", "claude-opus-5-5", "effortLevel"]))
        );
    }

    #[test]
    fn cleans_what_older_versions_left_behind_without_touching_the_users_settings() {
        let existing = r#"{
            "env": {"CLAUDE_CODE_SUBAGENT_MODEL": "k3.1-pro"},
            "modelSettings": {
                "k3.1-pro": {"effortLevel": "high"},
                "glm-5.4": {"effortLevel": "low", "maxEffortLevel": "high"},
                "relay/claude-opus-5-5": {"effortLevel": "low"},
                "claude-sonnet-4-5": {"effortLevel": "max"}
            }
        }"#;
        let edits = edits_over(&sync_input(Some("high")), false, Some(existing));
        assert!(
            edits.contains(&json!({"keys": ["env", "CLAUDE_CODE_SUBAGENT_MODEL"], "value": null}))
        );
        // 旧版写下的那一项只剩 effortLevel：整个模型项一起清；用户加过别的键就只清 effortLevel
        assert!(edits.contains(&json!({"keys": ["modelSettings", "k3.1-pro"], "value": null})));
        assert!(edits.contains(
            &json!({"keys": ["modelSettings", "glm-5.4", "effortLevel"], "value": null})
        ));
        // 不整表删除，其他模型的设置不动
        assert!(!edits.iter().any(|e| e["keys"] == json!(["modelSettings"])));
        assert!(
            !edits
                .iter()
                .any(|e| e["keys"] == json!(["modelSettings", "glm-5.4"])
                    || e["keys"] == json!(["modelSettings", "claude-sonnet-4-5"]))
        );
        // 用户自己的子代理模型不动
        let existing = r#"{"env":{"CLAUDE_CODE_SUBAGENT_MODEL":"my-own-model"}}"#;
        let edits = edits_over(&sync_input(Some("high")), false, Some(existing));
        assert!(
            !edits
                .iter()
                .any(|e| e["keys"] == json!(["env", "CLAUDE_CODE_SUBAGENT_MODEL"]))
        );
    }

    #[test]
    fn disabling_sync_models_cleans_only_zenpie_owned_claude_settings() {
        let input = json!({
            "scope": "global",
            "sync_models": false,
            "sync_mcp": false,
            "gateway": {"base_url": "http://127.0.0.1:3625", "api_key": "zpk_c"}
        });
        let zenpie_cfg = r#"{"modelPicker":{"options":[{"model":"m","description":"via ZenPie"}]},"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:3625","ANTHROPIC_AUTH_TOKEN":"zpk_c","CLAUDE_CODE_MAX_CONTEXT_TOKENS":"200000","modelSettings":{"m":{"effortLevel":"high"}}}}"#;
        let edits = edits_over(&input, false, Some(zenpie_cfg));
        assert!(edits.contains(&json!({"keys": ["env", "ANTHROPIC_BASE_URL"]})));
        assert!(edits.contains(&json!({"keys": ["env", "CLAUDE_CODE_MAX_CONTEXT_TOKENS"]})));
        assert!(edits.contains(&json!({"keys": ["modelPicker"], "value": null})));
        assert!(!edits.iter().any(|e| e["keys"] == json!(["modelSettings"])));

        let official_cfg = r#"{"model":"claude-opus-4-6","modelSettings":{"claude-opus-4-6":{"effortLevel":"high"}}}"#;
        assert!(edits_over(&input, false, Some(official_cfg)).is_empty());

        // 解绑与关闭「同步模型配置」走同一份 ZenPie 受管键清单
        let cleanup = super::CLAUDE_CLEANUPS
            .iter()
            .find(|c| c.scope == BackupScope::Global)
            .expect("global cleanup");
        let no_models: [(String, u64, u64, &[&str]); 0] = [];
        assert_eq!(
            (cleanup.keys_to_remove)(zenpie_cfg, &gateway_of(&no_models)),
            super::ENV_OWNED.to_vec()
        );
    }
}
