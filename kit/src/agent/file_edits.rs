//! 需要先读取目标文件现有内容的结构化编辑（[`FileEdits`]）。
//!
//! [`super::Structured::entries`] 只按静态键路径生成编辑，也看不到文件现状。要「读到现状再决定」的
//! Agent（如 Claude Code 判定 `modelPicker` 是否 ZenPie 写的、按键写 `modelSettings.<model>`）用它追加编辑：
//!
//! - 键路径可含动态段（如模型 ID）；值为 [`Value::Null`] 表示删除该键；
//! - 文件不存在时不生成任何操作，避免宿主把删除操作落盘成空文件；
//! - 同一路径已有 `edit_structured` 操作时追加到它的 `edits` 末尾（同键后写的覆盖先写的）；
//! - 解绑或关闭「同步模型配置」时网关参数为 [`None`]，钩子按文件现状只删 ZenPie 自己写下的键。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use super::{BackupScope, Gateway};

/// 一条可含动态键段的编辑；`value` 为 [`Value::Null`] 表示删除该键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdit {
    /// 自根节点起的键路径。
    pub keys: Vec<String>,
    /// 写入值；[`Value::Null`] 表示删除该键。
    pub value: Value,
}

impl FileEdit {
    /// 把 `keys` 写为 `value`。
    pub fn set(keys: &[&str], value: Value) -> Self {
        Self {
            keys: keys.iter().map(|k| (*k).to_string()).collect(),
            value,
        }
    }

    /// 删除 `keys`。
    pub fn remove(keys: &[&str]) -> Self {
        Self::set(keys, Value::Null)
    }
}

/// 需要读取目标文件现有内容的结构化编辑声明。
#[derive(Debug, Clone, Copy)]
pub struct FileEdits {
    /// 所属作用域（全局或项目级）。
    pub scope: BackupScope,
    /// 目标结构化配置文件虚拟路径（须位于 `agent_paths` 白名单内）。
    pub path: &'static str,
    /// 配置文件格式（`"jsonc"` / `"toml"` / `"yaml"`）。
    pub format: &'static str,
    /// 给定文件现有原文与网关参数（解绑或关闭「同步模型配置」时为 [`None`]），返回本次追加的编辑。
    pub edits: fn(&str, Option<&Gateway>) -> Vec<FileEdit>,
}

/// 读取各钩子声明的目标文件，把返回的编辑并入本次计划。
pub(super) fn append_ops<F>(
    hooks: &[FileEdits],
    scope: BackupScope,
    gw: Option<&Gateway>,
    ops: &mut Vec<Value>,
    read_file: &mut F,
) -> Result<(), PluginError>
where
    F: FnMut(&str) -> Result<Option<String>, PluginError>,
{
    for item in hooks {
        if item.scope != scope {
            continue;
        }
        let Some(raw) = read_file(item.path)? else {
            continue;
        };
        let edits: Vec<Value> = (item.edits)(&raw, gw)
            .iter()
            .map(|e| json!({ "keys": e.keys, "value": e.value }))
            .collect();
        if edits.is_empty() {
            continue;
        }
        if let Some(arr) = ops
            .iter_mut()
            .find(|op| op["kind"] == "edit_structured" && op["path"] == item.path)
            .and_then(|op| op.get_mut("edits"))
            .and_then(Value::as_array_mut)
        {
            arr.extend(edits);
            continue;
        }
        ops.push(json!({
            "kind": "edit_structured",
            "path": item.path,
            "format": item.format,
            "edits": edits,
        }));
    }
    Ok(())
}
