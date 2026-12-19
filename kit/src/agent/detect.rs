//! `detect`：只读探测二进制、全局配置文件、规则路径、技能目录及现有私有 MCP 名称列表。
//!
//! 仅当本机真正探测到可执行文件（`binary.is_some()`）时才报告 `installed: true`；
//! 孤立残留或由第三方工具写入的配置文件仅通过 `configs` 回传作诊断信息，绝不误判为已安装。

use serde_json::Value;
use zenpie_plugin::PluginError;

use super::Profile;

#[cfg(target_arch = "wasm32")]
pub fn detect(p: &Profile, _args: &Value) -> Result<Value, PluginError> {
    use std::collections::BTreeSet;

    use zenpie_plugin::guest::host;

    use super::ui::{object, string};
    use super::{BackupScope, extract_private_mcp_servers};

    const MAX_INSPECT_BYTES: u32 = 256 * 1024;
    let binary = host::probe_binary(p.binary)?;
    let mut configs = Vec::new();
    let mut private_mcp = BTreeSet::new();
    for o in p
        .owned_files
        .iter()
        .filter(|o| o.scope == BackupScope::Global)
    {
        for path in [Some(o.path), o.base_path].into_iter().flatten() {
            if host::path_exists(path)? && !configs.contains(&path) {
                configs.push(path);
            }
        }
    }
    for s in p.global.structured {
        if host::path_exists(s.path)? {
            configs.push(s.path);
            if let Ok(Some(raw)) = host::read_text_file(s.path, MAX_INSPECT_BYTES) {
                private_mcp.extend(extract_private_mcp_servers(s.format, &raw));
            }
        }
    }
    for b in p
        .takeover_backups
        .iter()
        .filter(|b| b.scope == BackupScope::Global)
    {
        if host::path_exists(b.path)? {
            if !configs.contains(&b.path) {
                configs.push(b.path);
            }
            if let Some(fmt) = b.inspect_format
                && let Ok(Some(raw)) = host::read_text_file(b.path, MAX_INSPECT_BYTES)
            {
                private_mcp.extend(extract_private_mcp_servers(fmt, &raw));
            }
        }
    }
    if let Some(path) = p.global.rules
        && host::path_exists(path)?
    {
        configs.push(path);
    }
    let private_mcp_servers: Vec<String> = private_mcp.into_iter().collect();
    Ok(object(vec![
        ("agent", string(p.agent_id)),
        ("installed", Value::Bool(binary.is_some())),
        ("binary", binary.unwrap_or(Value::Null)),
        ("probe_paths", serde_json::json!(p.probe_paths)),
        ("configs", serde_json::json!(configs)),
        (
            "private_mcp_servers",
            serde_json::json!(private_mcp_servers),
        ),
        ("rules_paths", serde_json::json!(p.rules_paths())),
        (
            "skills_dir",
            p.global.skills.map_or(Value::Null, Value::from),
        ),
    ]))
}

/// 原生目标没有宿主探测。
#[cfg(not(target_arch = "wasm32"))]
pub fn detect(_: &Profile, _: &Value) -> Result<Value, PluginError> {
    Err(PluginError::unsupported("detect 只在 Wasm 宿主中可用"))
}
