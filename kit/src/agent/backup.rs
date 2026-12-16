//! 覆盖本地（`full_takeover`）时对遗留/冲突配置文件执行改名备份及关闭接管时自动恢复的通用逻辑。
//!
//! 某些 Agent 生态存在第三方扩展引入的独立配置文件（如 Pi 的 `pi-mcp-adapter` 使用的
//! `mcp-adapter.json`），其优先级高于或并行于官方原生配置文件：
//! - 当用户选择「覆盖本地（`full_takeover`）」且勾选对应维度时，若源文件存在，则通过两条
//!   `manage_owned_file` 计划将其原样备份到专属 `backup_path`（如 `*.zenpie-bak`）并移除源文件；
//! - 当用户关闭接管（`plan-unsync`）、切换回「合并共管（`merge`）」或取消勾选该维度时，
//!   若专属备份文件存在且原文件当前不存在，则自动原样恢复回原路径并移除备份文件
//!   （若用户期间已新建同名原文件，则绝不覆盖，保留备份文件）。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use super::Gateway;

/// 单份覆盖本地改名备份/恢复文件的最大文本体积（1 MiB），防止截断导致原文件丢数据。
pub const MAX_TAKEOVER_BACKUP_BYTES: usize = 1024 * 1024;

/// 覆盖本地备份项所属作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupScope {
    /// 全局作用域（`scope == "global"`）。
    Global,
    /// 项目作用域（`scope == "workspace"`）。
    Workspace,
}

/// 覆盖本地备份项关联的同步维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeoverBackupKind {
    /// 仅在勾选「同步 MCP」（`sync_mcp == true`）时触发备份。
    Mcp,
    /// 仅在勾选「同步模型」（`sync_models == true`）时触发备份。
    Models,
}

/// 覆盖本地时对冲突配置文件执行改名备份与恢复的静态声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakeoverBackup {
    /// 所属作用域（全局或项目级）。
    pub scope: BackupScope,
    /// 源配置文件虚拟路径（如 `~/.pi/agent/mcp-adapter.json`）。
    pub path: &'static str,
    /// ZenPie 专属备份目标虚拟路径（如 `~/.pi/agent/mcp-adapter.json.zenpie-bak`）。
    pub backup_path: &'static str,
    /// 关联的同步维度。
    pub kind: TakeoverBackupKind,
    /// `detect` 探测全局私有 MCP 时的文件格式（如 `Some("jsonc")`；`None` 表示不参与探测）。
    pub inspect_format: Option<&'static str>,
}

/// 根据当前同步/解绑状态，追加冲突文件的「改名备份」或「自动恢复」计划。
pub(super) fn append_takeover_backup_ops<F>(
    backups: &[TakeoverBackup],
    scope: BackupScope,
    gw: Option<&Gateway>,
    ops: &mut Vec<Value>,
    read_file: &mut F,
) -> Result<(), PluginError>
where
    F: FnMut(&str) -> Result<Option<String>, PluginError>,
{
    for item in backups {
        if item.scope != scope {
            continue;
        }
        let should_backup = gw.is_some_and(|g| {
            g.full_takeover
                && match item.kind {
                    TakeoverBackupKind::Mcp => g.sync_mcp,
                    TakeoverBackupKind::Models => g.sync_models,
                }
        });
        if should_backup {
            let Some(content) = read_file(item.path)? else {
                continue;
            };
            if content.len() > MAX_TAKEOVER_BACKUP_BYTES {
                return Err(PluginError::invalid_input(format!(
                    "待备份的 {} 超过 {} 字节上限，请先手动备份并移除该文件",
                    item.path, MAX_TAKEOVER_BACKUP_BYTES
                )));
            }
            ops.push(json!({
                "kind": "manage_owned_file",
                "path": item.backup_path,
                "content": content,
            }));
            ops.push(json!({
                "kind": "manage_owned_file",
                "path": item.path,
                "content": null,
            }));
        } else {
            let Some(backup_content) = read_file(item.backup_path)? else {
                continue;
            };
            if backup_content.len() > MAX_TAKEOVER_BACKUP_BYTES {
                return Err(PluginError::invalid_input(format!(
                    "待恢复的备份文件 {} 超过 {} 字节上限，请先手动将其改名还原",
                    item.backup_path, MAX_TAKEOVER_BACKUP_BYTES
                )));
            }
            // 用户期间若已手动新建同名原文件，绝不覆盖，保留备份文件由用户自行处理。
            if read_file(item.path)?.is_some() {
                continue;
            }
            ops.push(json!({
                "kind": "manage_owned_file",
                "path": item.path,
                "content": backup_content,
            }));
            ops.push(json!({
                "kind": "manage_owned_file",
                "path": item.backup_path,
                "content": null,
            }));
        }
    }
    Ok(())
}

/// Wasm 运行时通过 `host-local-probe` 只读读取待备份/恢复文件内容（多读 1 字节以检测超限截断）。
///
/// 若当前宿主未提供 `host-local-probe`（如无本地探测服务的纯计划测试夹具），返回 `Ok(None)` 跳过。
#[cfg(target_arch = "wasm32")]
pub(super) fn read_file_wasm(path: &str) -> Result<Option<String>, PluginError> {
    use zenpie_plugin::guest::host;
    let limit = (MAX_TAKEOVER_BACKUP_BYTES + 1) as u32;
    match host::read_text_file(path, limit) {
        Ok(content) => Ok(content),
        Err(err) if err.code == "capability-denied" && err.message.contains("host-local-probe") => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}
