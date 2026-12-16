//! 插件独立管理的整文件（通过 `manage_owned_file` 写入、解绑或关闭维度时删除）。
//!
//! 适用于像 Antigravity CLI（`agy`）这类需要生成独立伴随配置文件（如 `zenpie-settings.json`）
//! 且可选只读参考用户主配置文件（`base_path`，如 `settings.json`）的 Agent：
//! - 同步时按需只读读取 `base_path`（绝不写入或删除 `base_path`），将内容传给 `render`：
//!   - [`OwnedFileAction::Write`]：追加 `manage_owned_file` 写入操作；
//!   - [`OwnedFileAction::DeleteIfExists`]：若目标文件已存在，追加 `manage_owned_file`（`content: null`）清理；
//!   - [`OwnedFileAction::Skip`]：本次跳过，不触碰该文件；
//! - 解绑（`plan-unsync`）时直接追加 `manage_owned_file`（`content: null`）清理伴随文件。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use super::{BackupScope, Gateway, MAX_TAKEOVER_BACKUP_BYTES};

/// 独立受管文件在同步时的执行动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnedFileAction {
    /// 写入（或覆盖）目标文件完整文本。
    Write(String),
    /// 若目标文件当前存在，则删除（适用于取消勾选对应同步维度后清理此前写入的伴随文件）。
    DeleteIfExists,
    /// 本次同步跳过，不触碰该文件。
    Skip,
}

/// 插件独立管理的整文件静态声明。
#[derive(Debug, Clone, Copy)]
pub struct OwnedFile {
    /// 所属作用域（全局或项目级）。
    pub scope: BackupScope,
    /// 目标受管文件虚拟路径（如 `~/.gemini/antigravity-cli/zenpie-settings.json`）。
    pub path: &'static str,
    /// 展示格式标签（用于 `ui-decl#describe` 表格展示，如 `"json"`）。
    pub format: &'static str,
    /// 可选的只读参考基础文件虚拟路径（如 `~/.gemini/antigravity-cli/settings.json`）；
    /// 同步时若存在则只读传入 `render`，绝不写入或删除该路径。
    pub base_path: Option<&'static str>,
    /// 同步时计算目标文件动作。
    pub render: fn(&Gateway, Option<&str>) -> Result<OwnedFileAction, PluginError>,
}

/// 根据当前同步/解绑状态，追加插件独立受管文件的写入或删除计划。
pub(super) fn append_owned_file_ops<F>(
    owned_files: &[OwnedFile],
    scope: BackupScope,
    gw: Option<&Gateway>,
    ops: &mut Vec<Value>,
    read_file: &mut F,
) -> Result<(), PluginError>
where
    F: FnMut(&str) -> Result<Option<String>, PluginError>,
{
    for item in owned_files {
        if item.scope != scope {
            continue;
        }
        match gw {
            Some(gw) => {
                let base_raw = match item.base_path {
                    Some(base) => read_file(base)?
                        .filter(|content| content.len() <= MAX_TAKEOVER_BACKUP_BYTES),
                    None => None,
                };
                match (item.render)(gw, base_raw.as_deref())? {
                    OwnedFileAction::Write(content) => {
                        ops.push(json!({
                            "kind": "manage_owned_file",
                            "path": item.path,
                            "content": content,
                        }));
                    }
                    OwnedFileAction::DeleteIfExists => {
                        if read_file(item.path)?.is_some() {
                            ops.push(json!({
                                "kind": "manage_owned_file",
                                "path": item.path,
                                "content": null,
                            }));
                        }
                    }
                    OwnedFileAction::Skip => {}
                }
            }
            None => {
                ops.push(json!({
                    "kind": "manage_owned_file",
                    "path": item.path,
                    "content": null,
                }));
            }
        }
    }
    Ok(())
}
