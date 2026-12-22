use serde_json::{Map, Value, json};

use super::{BackupScope, Profile};

pub(super) fn string(value: &str) -> Value {
    Value::String(value.to_string())
}

pub(super) fn strings(values: &[&str]) -> Value {
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        out.push(string(value));
    }
    Value::Array(out)
}

pub(super) fn object(fields: Vec<(&str, Value)>) -> Value {
    let mut map = Map::with_capacity(fields.len());
    for (key, value) in fields {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

/// `list-agents`。
pub fn list_agents(p: &Profile) -> Value {
    let aliases = p.normalized_aliases();
    let rules = p.rules_paths();
    let mut entry = object(vec![
        ("id", string(p.agent_id)),
        ("label", string(p.label)),
        ("short_label", string(p.effective_short_label())),
        ("aliases", strings(&aliases)),
        ("binary", string(p.binary)),
        ("probe_paths", strings(p.probe_paths)),
        (
            "scopes",
            strings(if p.workspace.is_some() {
                &["global", "workspace"]
            } else {
                &["global"]
            }),
        ),
        ("skills", Value::Bool(p.global.skills.is_some())),
        (
            "skills_dir",
            p.global.skills.map_or(Value::Null, Value::from),
        ),
        ("progressive_skills", Value::Bool(p.progressive_skills)),
        ("rules_paths", strings(&rules)),
        ("model_support", string(p.model_support.as_str())),
        ("supports_mcp", Value::Bool(p.supports_mcp)),
        (
            "supports_reasoning_effort",
            Value::Bool(p.supports_reasoning_effort),
        ),
    ]);
    if let Some(delivery) = &p.auth_delivery {
        entry["auth_delivery"] = delivery.to_json();
    }
    if let Some(launch) = &p.launch {
        entry["launch"] = launch.to_json();
    }
    Value::Array(vec![entry])
}

/// 设置页声明（GridCards 卡片抽屉）。
pub fn describe(p: &Profile) -> Value {
    let mut files = Vec::new();
    for o in p
        .owned_files
        .iter()
        .filter(|o| o.scope == BackupScope::Global)
    {
        files.push(json!([o.path, o.format]));
    }
    for s in p.global.structured {
        files.push(json!([s.path, s.format]));
    }
    if let Some(r) = p.global.rules {
        files.push(json!([r, "markdown"]));
    }
    let children = vec![
        object(vec![
            ("type", string("key_value")),
            ("label", string("工具标识")),
            ("value", string(p.agent_id)),
        ]),
        object(vec![
            ("type", string("key_value")),
            ("label", string("检测命令")),
            ("value", string(p.binary)),
        ]),
        object(vec![
            ("type", string("table")),
            ("columns", json!(["配置文件", "格式"])),
            ("rows", Value::Array(files)),
        ]),
        object(vec![
            ("type", string("key_value")),
            ("label", string("适用范围")),
            (
                "value",
                string(if p.workspace.is_some() {
                    "全局 / 项目目录"
                } else {
                    "全局"
                }),
            ),
        ]),
    ];
    object(vec![
        ("layout", string("grid_cards")),
        (
            "nodes",
            Value::Array(vec![object(vec![
                ("type", string("section")),
                ("title", string(p.label)),
                ("children", Value::Array(children)),
            ])]),
        ),
    ])
}
