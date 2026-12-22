//! `CLEAN` 模式下的维度清理：关闭「同步 MCP」时移除 MCP 受管键，以及清理旧版本遗留文件与受管区块。
//!
//! MCP 键识别不硬编码 `mcpServers` 等键名，也不直接删除 `Structured::owned`（部分插件在同一文件混放模型键与 MCP 键）：
//! 复用同一个探针 `Gateway`（固定 `full_takeover = false`），分别取 `sync_mcp = false/true` 时纯函数 `entries`
//! 的非空值写入键差集，归并到 `s.owned` 中最具体的匹配前缀。模型键两次输出一致，落在差集之外。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use super::{Gateway, MAX_TAKEOVER_BACKUP_BYTES, Scope, Structured};

type ReadFile<'a> = dyn FnMut(&str) -> Result<Option<String>, PluginError> + 'a;

fn written_keys(entries: Vec<super::Entry>) -> Vec<&'static [&'static str]> {
    let mut keys: Vec<_> = entries
        .into_iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(keys, _)| keys)
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

fn read_within_limit(
    path: &str,
    read_file: &mut ReadFile<'_>,
) -> Result<Option<String>, PluginError> {
    let content = read_file(path)?;
    if content
        .as_ref()
        .is_some_and(|raw| raw.len() > MAX_TAKEOVER_BACKUP_BYTES)
    {
        return Err(PluginError::invalid_input(format!(
            "清理配置 {path} 超过读取上限 {MAX_TAKEOVER_BACKUP_BYTES} 字节，请先手动检查并精简该文件"
        )));
    }
    Ok(content)
}

/// 从文本中摘除指定 `owner` 的全部受管区块（保留区块外字节原文）。
/// 返回 `Some` 表示确实移除了区块：若剩余内容全是空白则返回 `None` 表示整文件删除，外层以元组区分「无操作」。
fn strip_owned_blocks(raw: &str, owner: &str) -> Option<Option<String>> {
    let bom = raw.len() - raw.trim_start_matches('\u{feff}').len();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut open_start: Option<usize> = None;
    let mut open_is_owner = false;
    let mut pos = bom;
    for line in raw[bom..].split_inclusive('\n') {
        let marker = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = marker.strip_prefix("<!-- zenpie:begin owner=\"") {
            if open_start.is_none() {
                open_is_owner = rest.split_once('"').is_some_and(|(id, _)| id == owner);
                if open_is_owner {
                    open_start = Some(pos);
                }
            }
        } else if marker == "<!-- zenpie:end -->" {
            if open_is_owner && let Some(start) = open_start.take() {
                ranges.push((start, pos + line.len()));
            }
            open_is_owner = false;
        }
        pos += line.len();
    }
    if ranges.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0;
    for (start, end) in ranges {
        out.push_str(&raw[cursor..start]);
        cursor = end;
    }
    out.push_str(&raw[cursor..]);
    if out.trim_start_matches('\u{feff}').trim().is_empty() {
        Some(None)
    } else {
        Some(Some(out))
    }
}

pub(super) fn mcp_owned_keys(s: &Structured, gw: &Gateway) -> Vec<&'static [&'static str]> {
    let mut probe = gw.clone();
    probe.full_takeover = false;
    probe.sync_mcp = false;
    let off_keys = written_keys((s.entries)(&probe));
    probe.sync_mcp = true;
    let on_keys = written_keys((s.entries)(&probe));

    let mut targets: Vec<&'static [&'static str]> = Vec::new();
    for k in on_keys {
        if off_keys.binary_search(&k).is_ok() {
            continue;
        }
        let matched = s
            .owned
            .iter()
            .filter(|o| !o.is_empty() && k.starts_with(o))
            .max_by_key(|o| o.len())
            .copied()
            .or_else(|| s.owned.is_empty().then_some(k));
        if let Some(target) = matched
            && !targets.contains(&target)
        {
            targets.push(target);
        }
    }
    targets
}

#[inline(never)]
pub(super) fn append_mcp_cleanup_ops(
    scope: &Scope,
    gw: Option<&Gateway>,
    ops: &mut Vec<Value>,
    read_file: &mut ReadFile<'_>,
) -> Result<(), PluginError> {
    let Some(gw) = gw.filter(|g| !g.sync_mcp) else {
        return Ok(());
    };

    for s in scope.structured {
        let targets = mcp_owned_keys(s, gw);
        if targets.is_empty() {
            continue;
        }
        let Some(raw) = read_within_limit(s.path, read_file)? else {
            continue;
        };
        let mut delete_edits: Vec<Value> = targets
            .into_iter()
            .filter(|keys| keys.iter().all(|seg| raw.contains(seg)))
            .map(|keys| json!({ "keys": keys }))
            .collect();
        if delete_edits.is_empty() {
            continue;
        }
        if let Some(arr) = ops
            .iter_mut()
            .find(|op| op["kind"] == "edit_structured" && op["path"] == s.path)
            .and_then(|op| op.get_mut("edits"))
            .and_then(Value::as_array_mut)
        {
            arr.append(&mut delete_edits);
        } else {
            ops.push(json!({
                "kind": "edit_structured",
                "path": s.path,
                "format": s.format,
                "edits": delete_edits,
            }));
        }
    }
    Ok(())
}

#[inline(never)]
pub(super) fn append_legacy_cleanup_ops(
    owner: &str,
    files: &[&str],
    rules: &[&str],
    ops: &mut Vec<Value>,
    read_file: &mut ReadFile<'_>,
) -> Result<(), PluginError> {
    for path in files {
        if read_within_limit(path, read_file)?.is_some() {
            ops.push(json!({ "kind": "manage_owned_file", "path": path, "content": null }));
        }
    }
    for path in rules {
        let Some(raw) = read_within_limit(path, read_file)? else {
            continue;
        };
        if let Some(stripped) = strip_owned_blocks(&raw, owner) {
            ops.push(json!({
                "kind": "manage_owned_file",
                "path": path,
                "content": stripped,
            }));
        }
    }
    Ok(())
}
