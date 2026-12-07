//! `skills-hub`：唯一 Skills 总控（`skills` 独占槽位）。
//!
//! 设置（模块 `default`）：
//!
//! ```json
//! {
//!   "skills": [
//!     {"id": "pdf", "name": "PDF", "summary": "读写 PDF", "files": {"SKILL.md": "...", "scripts/run.sh": "..."}}
//!   ],
//!   "assignments": [{"id": "pdf", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"}]
//! }
//! ```
//!
//! - `list-index(scope)`：按 `scope.agent` 过滤可见技能，返回 L1 轻索引（id / 名称 / 一句话 / 静动态）；
//!   静态技能附带完整文件表，供 Agent 插件的 `plan-sync` 落成受管副本；动态技能只给索引；
//! - `load-skill(id)`：L2 `SKILL.md` 正文；`load-asset(id, rel)`：L3 附属文件（Base64）。
//!
//! 没有 `assignments` 条目的技能默认对全部 Agent 静态可见（与能力中心「加载什么」的默认值一致）。

use serde_json::{Value, json};
use zenpie_decl::{Assignment, LoadMode, assignments_of};
use zenpie_plugin::{PluginError, result};

/// 一个技能。
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    /// id（也是落盘目录名）。
    pub id: String,
    /// 展示名。
    pub name: String,
    /// 一句话说明（L1）。
    pub summary: String,
    /// `相对路径 → 文本`。
    pub files: serde_json::Map<String, Value>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 设置里的全部合法技能（纯函数）。
pub fn skills(settings: &Value) -> Vec<Skill> {
    settings
        .get("skills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let id = s.get("id")?.as_str()?.to_string();
            if !valid_id(&id) {
                return None;
            }
            let files = s
                .get("files")
                .and_then(Value::as_object)
                .filter(|f| f.values().all(Value::is_string))
                .cloned()
                .unwrap_or_default();
            Some(Skill {
                name: s
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_string(),
                summary: s
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                id,
                files,
            })
        })
        .collect()
}

fn assignment<'a>(list: &'a [Assignment], id: &str) -> Option<&'a Assignment> {
    list.iter().find(|a| a.id == id)
}

/// L1 索引（纯函数）。`scope.agent` 缺省时只返回全局可见的技能。
pub fn list_index(settings: &Value, scope: &Value) -> Value {
    let agent = scope.get("agent").and_then(Value::as_str);
    let assigned = assignments_of(settings);
    let items: Vec<Value> = skills(settings)
        .into_iter()
        .filter_map(|s| {
            let (visible, mode) = match assignment(&assigned, &s.id) {
                Some(a) => (a.visible_to(agent), a.load_mode),
                None => (true, LoadMode::Static),
            };
            if !visible {
                return None;
            }
            let mut item = json!({
                "id": s.id,
                "name": s.name,
                "summary": s.summary,
                "load_mode": mode,
            });
            if mode == LoadMode::Static {
                item["files"] = Value::Object(s.files);
            }
            Some(item)
        })
        .collect();
    json!({"skills": items})
}

/// L2 正文。
pub fn load_skill(settings: &Value, id: &str) -> Result<Value, PluginError> {
    let s = skills(settings)
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| PluginError::invalid_input(format!("技能 {id} 不存在")))?;
    let body = s
        .files
        .get("SKILL.md")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Ok(json!({"id": s.id, "name": s.name, "body": body}))
}

/// L3 附属文件（Base64 文本，对应 WIT `list<u8>`）。
pub fn load_asset(settings: &Value, id: &str, rel: &str) -> Result<Value, PluginError> {
    let s = skills(settings)
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| PluginError::invalid_input(format!("技能 {id} 不存在")))?;
    let text = s
        .files
        .get(rel)
        .and_then(Value::as_str)
        .ok_or_else(|| PluginError::invalid_input(format!("技能 {id} 没有文件 {rel}")))?;
    Ok(json!(zenpie_plugins_kit::b64_encode(text.as_bytes())))
}

/// 设置页声明（MasterDetail）。
pub fn describe(settings: &Value) -> Value {
    let assigned = assignments_of(settings);
    let rows: Vec<Value> = skills(settings)
        .iter()
        .map(|s| {
            let (targets, mode) = match assignment(&assigned, &s.id) {
                Some(a) => (
                    serde_json::to_value(&a.targets).unwrap_or(Value::Null),
                    a.load_mode,
                ),
                None => (json!({"mode": "global"}), LoadMode::Static),
            };
            json!([s.name, s.summary, targets, mode])
        })
        .collect();
    json!({
        "layout": "master_detail",
        "nodes": [{"type": "section", "title": "Skills", "children": [
            {"type": "table", "columns": ["名称", "说明", "给谁", "静/动态"], "rows": rows}
        ]}]
    })
}

zenpie_plugin::abi_section!("skills-hub-plugin");
zenpie_plugin::export!("skills-hub", "list-index", wasm_list_index);
zenpie_plugin::export!("skills-hub", "load-skill", wasm_load_skill);
zenpie_plugin::export!("skills-hub", "load-asset", wasm_load_asset);
zenpie_plugin::export!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", wasm_unsupported);

#[cfg(target_arch = "wasm32")]
fn conf() -> Value {
    zenpie_plugins_kit::wasm::settings("default")
}

#[cfg(not(target_arch = "wasm32"))]
fn conf() -> Value {
    Value::Null
}

fn wasm_list_index(args: Value) -> Option<Value> {
    result(Ok(list_index(&conf(), &args["scope"])))
}

fn wasm_load_skill(args: Value) -> Option<Value> {
    result(load_skill(
        &conf(),
        args["skill-id"].as_str().unwrap_or_default(),
    ))
}

fn wasm_load_asset(args: Value) -> Option<Value> {
    result(load_asset(
        &conf(),
        args["skill-id"].as_str().unwrap_or_default(),
        args["rel-path"].as_str().unwrap_or_default(),
    ))
}

fn wasm_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&conf())))
}

fn wasm_unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported("skills-hub 没有界面动作")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Value {
        json!({
            "skills": [
                {"id": "pdf", "name": "PDF", "summary": "读写 PDF", "files": {"SKILL.md": "# pdf", "a.sh": "echo"}},
                {"id": "web", "summary": "检索", "files": {"SKILL.md": "# web"}},
                {"id": "free", "files": {"SKILL.md": "# free"}},
                {"id": "../bad", "files": {"SKILL.md": "x"}}
            ],
            "assignments": [
                {"id": "pdf", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
                {"id": "web", "load_mode": "dynamic"}
            ]
        })
    }

    #[test]
    fn index_filters_by_agent_and_mode() {
        let idx = list_index(&settings(), &json!({"agent": "claude"}));
        let items = idx["skills"].as_array().expect("skills");
        let ids: Vec<&str> = items.iter().filter_map(|s| s["id"].as_str()).collect();
        assert_eq!(ids, ["pdf", "web", "free"]);
        assert_eq!(items[0]["files"]["a.sh"], "echo", "静态技能带完整文件");
        assert!(items[1].get("files").is_none(), "动态技能只给索引");
        assert_eq!(items[1]["load_mode"], "dynamic");

        let codex = list_index(&settings(), &json!({"agent": "codex"}));
        let ids: Vec<&str> = codex["skills"]
            .as_array()
            .expect("skills")
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert_eq!(ids, ["web", "free"]);
    }

    #[test]
    fn progressive_loading() {
        assert_eq!(load_skill(&settings(), "pdf").expect("l2")["body"], "# pdf");
        assert_eq!(
            load_asset(&settings(), "pdf", "a.sh").expect("l3"),
            json!(zenpie_plugins_kit::b64_encode(b"echo"))
        );
        assert!(load_skill(&settings(), "../bad").is_err());
        assert!(load_asset(&settings(), "pdf", "nope").is_err());
    }
}
