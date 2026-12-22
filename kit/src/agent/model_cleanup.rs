//! 关闭「同步模型配置」（`sync_models == false`）时对已写入的 ZenPie 模型受管项执行安全清理。
//!
//! 设计不变量：
//! 1. **文件不存在绝不生成删除操作**：避免宿主 `edit_structured` 把不存在的文件落盘为空文件；
//! 2. **只清理确属 ZenPie 写入的模型项**：
//!    - ZenPie 专属命名空间键（如 `providers.zenpie`、`model_providers.zenpie`）仅在文件中存在时移除；
//!    - 与 Agent 原生/官方模型共享的顶层键（如 `model`、`defaultProvider`、`model_provider`、
//!      `env.ANTHROPIC_BASE_URL`）仅在文件内容当前确由 ZenPie 接管时才移除，绝不误删用户原有官方配置；
//! 3. **与同文件的 MCP 编辑合并**：若同一路径在本次计划中已有 `edit_structured` 操作（例如开启了
//!    `sync_mcp`），直接把清理键追加进同一操作，保持 `SyncPlan` 简洁无重复。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use super::{BackupScope, Gateway};

/// 关闭「同步模型配置」（`sync_models == false`）时针对单个结构化配置文件的模型清理声明。
#[derive(Debug, Clone, Copy)]
pub struct ModelCleanup {
    /// 所属作用域（全局或项目级）。
    pub scope: BackupScope,
    /// 目标结构化配置文件虚拟路径（须位于 `agent_paths` 白名单内）。
    pub path: &'static str,
    /// 配置文件格式（`"jsonc"` / `"toml"` / `"yaml"`）。
    pub format: &'static str,
    /// 给定目标文件现有原文与当前网关参数，返回本次应移除的 ZenPie 模型键路径列表。
    pub keys_to_remove: fn(&str, &Gateway) -> Vec<&'static [&'static str]>,
}

/// 当 `sync_models == false` 时，读取已存在的目标配置文件并追加需要移除的 ZenPie 模型键。
pub(super) fn append_model_cleanup_ops<F>(
    cleanups: &[ModelCleanup],
    scope: BackupScope,
    gw: Option<&Gateway>,
    ops: &mut Vec<Value>,
    read_file: &mut F,
) -> Result<(), PluginError>
where
    F: FnMut(&str) -> Result<Option<String>, PluginError>,
{
    let Some(gw) = gw else {
        return Ok(());
    };
    if gw.sync_models {
        return Ok(());
    }
    for item in cleanups {
        if item.scope != scope {
            continue;
        }
        let Some(raw) = read_file(item.path)? else {
            continue;
        };
        let keys = (item.keys_to_remove)(&raw, gw);
        if keys.is_empty() {
            continue;
        }
        let mut delete_edits: Vec<Value> = keys.into_iter().map(|k| json!({ "keys": k })).collect();
        if let Some(existing) = ops
            .iter_mut()
            .find(|op| op["kind"] == "edit_structured" && op["path"] == item.path)
            && let Some(arr) = existing.get_mut("edits").and_then(Value::as_array_mut)
        {
            arr.append(&mut delete_edits);
            continue;
        }
        ops.push(json!({
            "kind": "edit_structured",
            "path": item.path,
            "format": item.format,
            "edits": delete_edits,
        }));
    }
    Ok(())
}

/// 按键路径从已解析的 JSON/JSONC 文档中查找节点。
pub fn jsonc_value_at<'a>(doc: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut cur = doc;
    for key in keys {
        cur = cur.as_object()?.get(*key)?;
    }
    Some(cur)
}

/// 判断已解析的 JSON/JSONC 文档中是否存在指定键路径。
pub fn jsonc_has_path(doc: &Value, keys: &[&str]) -> bool {
    jsonc_value_at(doc, keys).is_some()
}

/// 按键路径从已解析的 JSON/JSONC 文档中读取字符串值。
pub fn jsonc_str_at<'a>(doc: &'a Value, keys: &[&str]) -> Option<&'a str> {
    jsonc_value_at(doc, keys).and_then(Value::as_str)
}

/// 判断配置文件中的 URL（忽略首尾空白与末尾 `/`）是否指向目标 ZenPie 网关地址。
pub fn is_zenpie_url(raw: &str, expected: &str) -> bool {
    let a = raw.trim().trim_end_matches('/');
    let b = expected.trim().trim_end_matches('/');
    !a.is_empty() && a.eq_ignore_ascii_case(b)
}

/// 判断配置文件中的 API Key 是否属于 ZenPie（匹配当前网关 Key 或 `zpk_` 前缀）。
pub fn is_zenpie_key(raw: &str, gw_key: Option<&str>) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.starts_with("zpk_") || gw_key.is_some_and(|k| k == trimmed)
}

pub(super) fn unquote_ident(raw: &str) -> &str {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn strip_unquoted_hash_comment(raw: &str) -> &str {
    let t = raw.trim();
    if t.starts_with('"') || t.starts_with('\'') {
        return t;
    }
    t.split('#').next().unwrap_or(t).trim()
}

fn parse_quoted_or_bare_scalar(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    if let Some(rest) = t.strip_prefix('"') {
        let mut out = String::new();
        let mut escaped = false;
        for ch in rest.chars() {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Some(out);
            } else {
                out.push(ch);
            }
        }
        return None;
    }
    if let Some(rest) = t.strip_prefix('\'') {
        let end = rest.find('\'')?;
        return Some(rest[..end].to_string());
    }
    let bare = strip_unquoted_hash_comment(t);
    (!bare.is_empty()).then(|| bare.to_string())
}

pub(super) fn toml_table_headers(raw: &str) -> impl Iterator<Item = &str> {
    raw.lines().filter_map(|line| {
        let trimmed = line.trim();
        if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
            return None;
        }
        let end = trimmed.rfind(']')?;
        let after = trimmed[end + 1..].trim();
        if !after.is_empty() && !after.starts_with('#') {
            return None;
        }
        Some(trimmed[1..end].trim())
    })
}

pub(super) fn split_toml_table_path(header: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut had_token = false;
    for ch in header.chars() {
        if let Some(q) = quote {
            if q == '"' && escaped {
                cur.push(ch);
                escaped = false;
            } else if q == '"' && ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                had_token = true;
            }
            '.' => {
                let seg = cur.trim().to_string();
                if had_token || !seg.is_empty() {
                    out.push(seg);
                }
                cur.clear();
                had_token = false;
            }
            _ => {
                cur.push(ch);
            }
        }
    }
    let seg = cur.trim().to_string();
    if had_token || !seg.is_empty() {
        out.push(seg);
    }
    out
}

pub fn toml_has_table(raw: &str, table: &str) -> bool {
    let target = split_toml_table_path(table);
    if target.is_empty() {
        return false;
    }
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    for header in toml_table_headers(content) {
        let segs = split_toml_table_path(header);
        if segs.len() >= target.len() && segs[..target.len()] == target[..] {
            return true;
        }
    }
    false
}

pub fn toml_subtable_keys(raw: &str, parent: &str) -> Vec<String> {
    let prefix = split_toml_table_path(parent);
    if prefix.is_empty() {
        return Vec::new();
    }
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut out = Vec::new();
    for header in toml_table_headers(content) {
        let segs = split_toml_table_path(header);
        if segs.len() > prefix.len() && segs[..prefix.len()] == prefix[..] {
            let key = &segs[prefix.len()];
            if !key.is_empty() && !out.contains(key) {
                out.push(key.clone());
            }
        }
    }
    out
}

/// 读取 TOML 顶层（首个 `[table]` 之前）指定键的字符串值。
pub fn toml_top_string(raw: &str, key: &str) -> Option<String> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            break;
        }
        let Some((lhs, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        if unquote_ident(lhs) == key {
            return parse_quoted_or_bare_scalar(rhs);
        }
    }
    None
}

/// 读取 YAML 顶层（无缩进）标量键的字符串值。
pub fn yaml_top_scalar(raw: &str, key: &str) -> Option<String> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    for line in content.lines() {
        if line.is_empty() || line.starts_with([' ', '\t', '#', '-']) {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        if unquote_ident(lhs) == key {
            return parse_quoted_or_bare_scalar(rhs);
        }
    }
    None
}

fn find_nested_yaml_value<'a>(raw: &'a str, parent: &str, child: &str) -> Option<&'a str> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut in_parent = false;
    let mut child_indent: Option<usize> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        if indent == 0 {
            in_parent = false;
            child_indent = None;
            if let Some((lhs, rhs)) = line.split_once(':')
                && unquote_ident(lhs) == parent
                && strip_unquoted_hash_comment(rhs).is_empty()
            {
                in_parent = true;
            }
            continue;
        }
        if !in_parent {
            continue;
        }
        let expected_indent = *child_indent.get_or_insert(indent);
        if indent != expected_indent {
            continue;
        }
        if let Some((lhs, rhs)) = trimmed.split_once(':')
            && unquote_ident(lhs) == child
        {
            return Some(rhs);
        }
    }
    None
}

/// 判断 YAML 顶层映射 `parent:` 下是否存在子键 `child:`。
pub fn yaml_has_nested_key(raw: &str, parent: &str, child: &str) -> bool {
    find_nested_yaml_value(raw, parent, child).is_some()
}

/// 读取 YAML 顶层映射 `parent:` 下直接子键 `child:` 的标量值。
pub fn yaml_nested_scalar(raw: &str, parent: &str, child: &str) -> Option<String> {
    find_nested_yaml_value(raw, parent, child).and_then(parse_quoted_or_bare_scalar)
}
