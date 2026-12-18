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
//! - 权限模式不归插件定：不写 `permissions.defaultMode` / `permissions.disableAutoMode` /
//!   `skipDangerousModePermissionPrompt`，只把 0.0.9 版整组写进用户级设置的这三项清掉（认
//!   `permissions.disableAutoMode = "disable"` 这个凭据，用户自己设的不动）；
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

/// 0.0.9 版替用户写进用户级设置的权限组涉及的三个键，顺序即 [`v009_permission_edits`] 里期望值的顺序，
/// 也是生成的删除编辑的顺序。
const V009_KEYS: [&[&str]; 3] = [
    &["permissions", "defaultMode"],
    &["skipDangerousModePermissionPrompt"],
    &["permissions", "disableAutoMode"],
];

/// 0.0.9 版替用户写进用户级设置的权限组。权限模式不归插件定，现在不再写，只把它留下的清掉：
/// 认 `permissions.disableAutoMode = "disable"` 这个凭据（用户基本不会手写）：它在且三项里至少两项原样还在
/// 才认定是它写的，对还在的逐项删除。「默认 bypass + 跳过危险模式警告」是用户常自己成对写的，只数命中数
/// 会把它当成残留，所以没有凭据一律不碰。
fn v009_permission_edits(doc: &Value) -> Vec<FileEdit> {
    let [mode, prompt, auto] = V009_KEYS;
    let hits = [
        jsonc_str_at(doc, mode) == Some("bypassPermissions"),
        jsonc_value_at(doc, prompt).is_some_and(|v| matches!(v, Value::Bool(true))),
        jsonc_str_at(doc, auto) == Some("disable"),
    ];
    // 凭据在，且另两项至少一项原样还在
    if !hits[2] || !(hits[0] || hits[1]) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (keys, hit) in V009_KEYS.into_iter().zip(hits) {
        if hit {
            out.push(FileEdit::remove(keys));
        }
    }
    out
}

/// `~/.claude/settings.json` 里要读了现状才能定的编辑。`modelPicker` 只在用户级设置里生效，所以只写在这里；
/// 0.0.9 版留下的权限组也在这里清，解绑或关闭「同步模型配置」时同样清。
fn settings_file_edits(raw: &str, gw: Option<&Gateway>) -> Vec<FileEdit> {
    let Some(doc) = parse_jsonc(raw) else {
        return Vec::new();
    };
    let mut out = v009_permission_edits(&doc);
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
                entries: settings,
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
mod tests;
