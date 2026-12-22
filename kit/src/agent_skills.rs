//! 动态技能渐进式披露路由器（`zenpie-skills/SKILL.md` 索引路由）。
//!
//! 当宿主通过 `plan-sync` 传入 `dynamic_skills` 时，统一合成为单个受管技能目录 `zenpie-skills`：
//! - 顶层 `SKILL.md`：YAML frontmatter 的 `description` 自适应打包全部动态技能索引（`<= 1024` 字符），
//!   让模型在首轮即可感知全部按需技能；正文列出每个技能的完整说明与隐藏路径；
//! - 隐藏子目录 `.skills/<name>/...`：存放各动态技能完整 `SKILL.md` 与附属素材，避免 Agent 启动时
//!   递归全量加载所有动态技能，仅在命中任务时由模型按路径按需读取。

use serde_json::{Map, Value};
use zenpie_plugin::PluginError;

/// 生成的动态技能路由目录名（通过标准 `sync_skill` 受管同步）。
pub const ROUTER_SKILL_NAME: &str = "zenpie-skills";
/// 路由技能 frontmatter `description` 字符上限（对齐主流 Agent 技能描述预算）。
pub const ROUTER_DESC_MAX_CHARS: usize = 1024;
/// 存放按需技能正文的隐藏子目录名（点前缀避免 Agent 自动扫描重复加载）。
const HIDDEN_SKILLS_DIR: &str = ".skills";
const SKILL_MANIFEST: &str = ".zenpie-managed.json";

/// 单条动态技能输入（来自 `plan-sync` 的 `dynamic_skills[]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicSkill {
    /// 技能标识名（安全目录名，不含路径分隔符）。
    pub name: String,
    /// 可选触发描述；缺省时尝试从 `files["SKILL.md"]` 的 frontmatter 提取。
    pub description: Option<String>,
    /// 可选外部路径提示（当未内联 `files` 时供正文展示）。
    pub path: Option<String>,
    /// 可选受管文件表（相对路径 -> UTF-8 文本），同步到 `.skills/<name>/<rel>`。
    pub files: Option<Map<String, Value>>,
}

fn invalid(msg: impl Into<String>) -> PluginError {
    PluginError::invalid_input(msg)
}

fn is_safe_skill_token(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn is_safe_rel_path(rel: &str) -> bool {
    !rel.is_empty()
        && rel != SKILL_MANIFEST
        && !rel.contains('\\')
        && !rel.starts_with('/')
        && !rel
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

/// 折叠换行为空格并规范空白。
pub(crate) fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn first_clause(raw: &str, max_chars: usize) -> String {
    let cleaned = collapse_whitespace(raw);
    let end = cleaned
        .find(['.', '。', ';', '；', '\n'])
        .unwrap_or(cleaned.len());
    let clause = cleaned[..end].trim();
    let pick = if clause.is_empty() {
        cleaned.as_str()
    } else {
        clause
    };
    truncate_chars(pick, max_chars)
}

fn strip_inline_yaml_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || matches!(bytes[idx - 1], b' ' | b'\t')) {
            return raw[..idx].trim_end_matches([' ', '\t']);
        }
    }
    raw.trim_end_matches([' ', '\t'])
}

fn parse_quoted_multiline(
    lines: &[&str],
    idx: &mut usize,
    head: &str,
    quote: char,
) -> Option<String> {
    let mut joined = head[1..].to_string();
    *idx += 1;
    loop {
        let mut chars = joined.char_indices();
        let mut out = String::new();
        let mut closed = false;
        while let Some((pos, ch)) = chars.next() {
            if quote == '\'' {
                if ch == '\'' {
                    if joined[pos + 1..].starts_with('\'') {
                        let _ = chars.next();
                        out.push('\'');
                    } else {
                        let tail = joined[pos + 1..].trim_start_matches([' ', '\t']);
                        if tail.is_empty() || tail.starts_with('#') {
                            closed = true;
                            break;
                        }
                        return None;
                    }
                } else {
                    out.push(ch);
                }
            } else {
                match ch {
                    '"' => {
                        let tail = joined[pos + 1..].trim_start_matches([' ', '\t']);
                        if tail.is_empty() || tail.starts_with('#') {
                            closed = true;
                            break;
                        }
                        return None;
                    }
                    '\\' => {
                        let Some((_, esc)) = chars.next() else {
                            break;
                        };
                        match esc {
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            '/' => out.push('/'),
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            ' ' => out.push(' '),
                            other => out.push(other),
                        }
                    }
                    other => out.push(other),
                }
            }
        }
        if closed {
            return Some(out);
        }
        if *idx >= lines.len() {
            return None;
        }
        let next = lines[*idx].trim();
        *idx += 1;
        if !joined.ends_with(' ') && !next.is_empty() {
            joined.push(' ');
        }
        joined.push_str(next);
    }
}

fn extract_frontmatter_description(skill_md: &str) -> Option<String> {
    let mut all = skill_md.trim_start_matches('\u{feff}').lines();
    if all.next()?.trim() != "---" {
        return None;
    }
    let mut fm_lines: Vec<&str> = Vec::new();
    let mut closed = false;
    for line in all {
        let trimmed = line.trim();
        if trimmed == "---" || trimmed == "..." {
            closed = true;
            break;
        }
        fm_lines.push(line);
    }
    if !closed {
        return None;
    }
    let mut idx = 0usize;
    while idx < fm_lines.len() {
        let line = fm_lines[idx];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || line.starts_with([' ', '\t', '-']) {
            idx += 1;
            continue;
        }
        let Some((key, after)) = line.split_once(':') else {
            idx += 1;
            continue;
        };
        if key.trim() != "description" {
            idx += 1;
            continue;
        }
        let head = after.trim_start_matches([' ', '\t']);
        let raw_val = if head.starts_with('>') || head.starts_with('|') {
            idx += 1;
            let mut parts: Vec<&str> = Vec::new();
            let mut indent = 0usize;
            while idx < fm_lines.len() {
                let l = fm_lines[idx];
                let spaces = l.bytes().take_while(|&b| b == b' ').count();
                if spaces == l.len() {
                    idx += 1;
                    continue;
                }
                if spaces == 0 {
                    break;
                }
                if indent == 0 {
                    indent = spaces;
                }
                if spaces < indent {
                    break;
                }
                parts.push(l[indent..].trim());
                idx += 1;
            }
            parts.join(" ")
        } else if head.starts_with('"') {
            parse_quoted_multiline(&fm_lines, &mut idx, head, '"')?
        } else if head.starts_with('\'') {
            parse_quoted_multiline(&fm_lines, &mut idx, head, '\'')?
        } else {
            let mut parts = Vec::new();
            let first = strip_inline_yaml_comment(head);
            if !first.is_empty() {
                parts.push(first.to_string());
            }
            idx += 1;
            while idx < fm_lines.len() {
                let next = fm_lines[idx];
                let t = next.trim();
                if t.is_empty() || t.starts_with('#') {
                    idx += 1;
                    continue;
                }
                if !next.starts_with(' ') {
                    break;
                }
                if parts.is_empty() && t.starts_with('"') {
                    parts.push(parse_quoted_multiline(&fm_lines, &mut idx, t, '"')?);
                    break;
                }
                if parts.is_empty() && t.starts_with('\'') {
                    parts.push(parse_quoted_multiline(&fm_lines, &mut idx, t, '\'')?);
                    break;
                }
                let clean = strip_inline_yaml_comment(t);
                if !clean.is_empty() {
                    parts.push(clean.to_string());
                }
                idx += 1;
            }
            parts.join(" ")
        };
        let norm = collapse_whitespace(&raw_val);
        if !norm.is_empty() {
            return Some(norm);
        }
        return None;
    }
    None
}

fn escape_yaml_double_quoted(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' | '\n' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// 解析 `plan-sync` 输入中的可选 `dynamic_skills` 列表（按 `name` 排序去重）。
pub fn parse_dynamic_skills(input: &Value) -> Result<Vec<DynamicSkill>, PluginError> {
    let Some(raw) = input.get("dynamic_skills") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let arr = raw
        .as_array()
        .ok_or_else(|| invalid("dynamic_skills 必须是数组"))?;
    let mut out: Vec<DynamicSkill> = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item
            .as_object()
            .ok_or_else(|| invalid("dynamic_skills[] 元素必须是对象"))?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("dynamic_skills[].name 缺失"))?;
        if !is_safe_skill_token(name) || name == ROUTER_SKILL_NAME {
            return Err(invalid(format!("dynamic_skills[].name {name} 不合法")));
        }
        let files = match obj.get("files") {
            None | Some(Value::Null) => None,
            Some(v) => {
                let map = v
                    .as_object()
                    .filter(|m| !m.is_empty() && m.values().all(Value::is_string))
                    .ok_or_else(|| {
                        invalid(format!("动态技能 {name} 的 files 必须是非空的文本表"))
                    })?;
                for rel in map.keys() {
                    if !is_safe_rel_path(rel) {
                        return Err(invalid(format!("动态技能 {name} 包含非法文件路径 {rel}")));
                    }
                }
                Some(map.clone())
            }
        };
        let explicit_desc = obj
            .get("description")
            .and_then(Value::as_str)
            .map(collapse_whitespace)
            .filter(|s| !s.is_empty());
        let description = explicit_desc.or_else(|| {
            files
                .as_ref()
                .and_then(|f| f.get("SKILL.md"))
                .and_then(Value::as_str)
                .and_then(extract_frontmatter_description)
        });
        let path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .map(str::to_string);
        let entry = DynamicSkill {
            name: name.to_string(),
            description,
            path,
            files,
        };
        if let Some(slot) = out.iter_mut().find(|existing| existing.name == name) {
            *slot = entry;
        } else {
            out.push(entry);
        }
    }
    for i in 1..out.len() {
        let mut j = i;
        while j > 0 && out[j - 1].name > out[j].name {
            out.swap(j - 1, j);
            j -= 1;
        }
    }
    Ok(out)
}

/// 自适应打包路由技能 frontmatter `description`（严格 `<= 1024` 字符）。
pub fn pack_router_description(skills: &[DynamicSkill]) -> String {
    const PREFIX: &str = "On-demand ZenPie skills (read this skill for exact SKILL.md paths before acting when a task matches): ";

    for clause_cap in [80usize, 48, 24] {
        let mut parts = Vec::with_capacity(skills.len());
        for s in skills {
            match s.description.as_deref() {
                Some(d) if !d.is_empty() => {
                    let clause = first_clause(d, clause_cap);
                    parts.push(format!("{} — {clause}", s.name));
                }
                _ => parts.push(s.name.clone()),
            }
        }
        let candidate = format!("{PREFIX}{}", parts.join("; "));
        if candidate.chars().count() <= ROUTER_DESC_MAX_CHARS {
            return candidate;
        }
    }

    // 超多技能时退化为紧凑名称列表 + 剩余计数，严格不超 1024 字符
    let mut out = PREFIX.to_string();
    let mut out_chars = out.chars().count();
    let total = skills.len();
    for (idx, s) in skills.iter().enumerate() {
        let sep = if idx == 0 { "" } else { ", " };
        let sep_chars = sep.len();
        let name_chars = s.name.chars().count();
        let remaining = total.saturating_sub(idx);
        let tail_reserve = format!(", … (+{remaining} more)").chars().count();
        let next_len = out_chars + sep_chars + name_chars;
        let fits = if idx + 1 == total {
            next_len <= ROUTER_DESC_MAX_CHARS
        } else {
            next_len + tail_reserve <= ROUTER_DESC_MAX_CHARS
        };
        if !fits {
            let suffix = if idx == 0 {
                format!("(+{remaining} skills)")
            } else {
                format!(", … (+{remaining} more)")
            };
            out.push_str(&suffix);
            break;
        }
        out.push_str(sep);
        out.push_str(&s.name);
        out_chars = next_len;
    }
    truncate_chars(&out, ROUTER_DESC_MAX_CHARS)
}

pub fn build_dynamic_skills_router(target: &str, skills: &[DynamicSkill]) -> Map<String, Value> {
    let normalized_target = target.trim().replace('\\', "/");
    let target_root = normalized_target.trim_end_matches('/');
    let has_virtual_var = target_root.is_empty() || target_root.starts_with('$');
    let desc = pack_router_description(skills);
    let escaped_desc = escape_yaml_double_quoted(&desc);

    let mut md = format!(
        "---\nname: {ROUTER_SKILL_NAME}\ndescription: \"{escaped_desc}\"\n---\n\n\
         # ZenPie On-Demand Skills\n\n\
         These skills are stored inside `{HIDDEN_SKILLS_DIR}/` so they are not all loaded upfront.\n\
         When a user request matches any skill below, read its `SKILL.md` file before proceeding.\n\n"
    );

    let mut files = Map::new();
    for s in skills {
        let summary = s
            .description
            .as_deref()
            .unwrap_or("On-demand skill managed by ZenPie.");
        if let Some(bundle) = &s.files {
            let entry_rel = if bundle.contains_key("SKILL.md") {
                format!("{HIDDEN_SKILLS_DIR}/{}/SKILL.md", s.name)
            } else if let Some(first) = bundle.keys().next() {
                format!("{HIDDEN_SKILLS_DIR}/{}/{first}", s.name)
            } else {
                format!("{HIDDEN_SKILLS_DIR}/{}/SKILL.md", s.name)
            };
            if has_virtual_var {
                md.push_str(&format!(
                    "- **{}**: {summary}\n  - Path: `{entry_rel}`\n",
                    s.name
                ));
            } else {
                let full_path = format!("{target_root}/{ROUTER_SKILL_NAME}/{entry_rel}");
                md.push_str(&format!(
                    "- **{}**: {summary}\n  - Path: `{full_path}` (relative: `{entry_rel}`)\n",
                    s.name
                ));
            }
            for (rel, val) in bundle {
                files.insert(format!("{HIDDEN_SKILLS_DIR}/{}/{rel}", s.name), val.clone());
            }
        } else if let Some(path) = &s.path {
            md.push_str(&format!(
                "- **{}**: {summary}\n  - Path: `{path}`\n",
                s.name
            ));
        } else {
            md.push_str(&format!("- **{}**: {summary}\n", s.name));
        }
    }

    files.insert("SKILL.md".to_string(), Value::String(md));
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_router_skill_and_hides_bundled_files_under_dot_skills() {
        let input = json!({
            "dynamic_skills": [
                {
                    "name": "sql-tune",
                    "files": {
                        "SKILL.md": "---\nname: sql-tune\ndescription: \"Optimize Postgres queries and indexes.\"\n---\n# SQL Tune\n",
                        "refs/checklist.md": "- EXPLAIN ANALYZE\n"
                    }
                },
                {
                    "name": "pdf-extract",
                    "description": "Extract text and tables from PDF documents. Handles scanned files too.",
                    "files": {
                        "SKILL.md": "# PDF Extract\n"
                    }
                }
            ]
        });
        let parsed = parse_dynamic_skills(&input).expect("parse dynamic_skills");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "pdf-extract");
        assert_eq!(parsed[1].name, "sql-tune");
        assert_eq!(
            parsed[1].description.as_deref(),
            Some("Optimize Postgres queries and indexes.")
        );

        let files = build_dynamic_skills_router("~/.pi/agent/skills", &parsed);
        let router_md = files["SKILL.md"].as_str().expect("router SKILL.md");
        assert!(router_md.starts_with("---\nname: zenpie-skills\ndescription: \""));
        assert!(router_md.contains("pdf-extract — Extract text and tables from PDF documents"));
        assert!(router_md.contains("sql-tune — Optimize Postgres queries and indexes"));
        assert!(
            router_md.contains("~/.pi/agent/skills/zenpie-skills/.skills/pdf-extract/SKILL.md")
        );
        assert!(router_md.contains(".skills/sql-tune/SKILL.md"));
        assert_eq!(files[".skills/pdf-extract/SKILL.md"], "# PDF Extract\n");
        assert_eq!(
            files[".skills/sql-tune/refs/checklist.md"],
            "- EXPLAIN ANALYZE\n"
        );
    }

    #[test]
    fn adaptive_description_packing_never_exceeds_1024_chars() {
        let skills: Vec<DynamicSkill> = (0..80)
            .map(|i| DynamicSkill {
                name: format!("skill-catalog-item-{i:02}"),
                description: Some(
                    "Very detailed trigger description explaining every scenario for this specialized tool. Extra sentence."
                        .into(),
                ),
                path: None,
                files: None,
            })
            .collect();
        let desc = pack_router_description(&skills);
        assert!(
            desc.chars().count() <= ROUTER_DESC_MAX_CHARS,
            "desc len {} exceeded cap",
            desc.chars().count()
        );
        assert!(desc.contains("skill-catalog-item-00"));
        assert!(desc.contains("more)"));
    }

    #[test]
    fn rejects_unsafe_dynamic_skill_names_and_paths() {
        for bad in [
            json!({"dynamic_skills": [{"name": "../escape"}]}),
            json!({"dynamic_skills": [{"name": "zenpie-skills"}]}),
            json!({"dynamic_skills": [{"name": "ok", "files": {"../pwn.md": "x"}}]}),
            json!({"dynamic_skills": [{"name": "ok", "files": {".zenpie-managed.json": "{}"}}]}),
            json!({"dynamic_skills": [{"name": "ok", "files": {}}]}),
        ] {
            assert!(parse_dynamic_skills(&bad).is_err(), "{bad}");
        }
    }
}
