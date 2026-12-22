//! MCP 渐进式工具披露（Pi 250 字符摘要、`initialize.instructions`、`zenpie_find_tools` /
//! `zenpie_call_tool` 元工具、英/中文双语同义词与词干检索排序、容错名称解析）与
//! `Slot::Tools` 工具组归一化迁移（纯 Rust，供 `ui-decl#invoke-action` 调用）。

#[cfg(test)]
mod tests;

mod tool_groups;

pub(crate) use tool_groups::assignment_to_json;
pub use tool_groups::{
    DETACHED_PLUGIN_SUFFIX, strip_detached_plugin_suffix, tool_groups_normalize_action,
    tool_plugin_id,
};

use std::sync::OnceLock;

use serde_json::Value;
use zenpie_decl::LoadMode;
use zenpie_plugins_kit::str_of;

use crate::{TOOL_PREFIX, cat2, cat3, cat4, set_field, u_str};

/// Pi `MAX_SERVER_DESCRIPTION_CHARS`（首行能力摘要字符上限）。
pub const HUB_LINE_MAX_CHARS: usize = 250;
/// `zenpie_find_tools` 描述字符预算。
pub const FIND_TOOLS_DESC_MAX_CHARS: usize = 1_200;
/// MCP `initialize.instructions` 字符预算（Claude Code 4096 上限的一半）。
pub const INSTRUCTIONS_MAX_CHARS: usize = 2_000;
/// `zenpie_find_tools` 默认返回完整 Schema 的命中条数上限。
pub const MAX_FULL_SCHEMA_HITS: usize = 8;

const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "any", "are", "as", "at", "be", "by", "can", "do", "for", "from", "get",
    "help", "how", "i", "in", "into", "is", "it", "mcp", "me", "my", "of", "on", "or", "please",
    "some", "that", "the", "this", "to", "tool", "tools", "use", "using", "want", "with", "you",
];

/// 中英文能力同义词表（确保中文检索词如 `"生图"`、`"联网"` 可命中英文描述的工具）。
const CJK_SYNONYMS: &[(&str, &[&str])] = &[
    ("生图", &["image", "generate", "generate_image"]),
    ("画图", &["image", "generate", "generate_image"]),
    ("绘图", &["image", "generate", "generate_image"]),
    ("作图", &["image", "generate", "generate_image"]),
    ("出图", &["image", "generate", "generate_image"]),
    ("图片", &["image", "generate_image"]),
    ("图像", &["image", "generate_image"]),
    ("插画", &["image", "generate_image"]),
    ("海报", &["image", "generate_image"]),
    ("修图", &["image", "edit", "generate_image"]),
    ("视频", &["video", "generate_video"]),
    ("生视频", &["video", "generate_video"]),
    ("动画", &["video", "generate_video"]),
    ("结果", &["result", "generation_result", "poll"]),
    ("进度", &["result", "generation_result", "poll"]),
    ("搜索", &["search", "web", "web_search"]),
    ("联网", &["search", "web", "web_search"]),
    ("检索", &["search", "web", "query"]),
    ("网页", &["fetch", "web", "page", "url"]),
    ("抓取", &["fetch", "web", "url"]),
    ("文档", &["docs", "documentation", "context7"]),
    ("代码库", &["github", "repo", "repository"]),
    ("仓库", &["github", "repo", "repository"]),
];

/// 供渐进式披露纯函数消费的轻量化目录条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub load_mode: LoadMode,
    pub placeholder: bool,
    pub plugin_id: Option<String>,
    pub peer_id: Option<String>,
    pub group_label: Option<String>,
    pub keywords: Vec<String>,
}

impl CatalogItem {
    /// 从宿主传入 JSON 解析单条目。
    pub fn from_json(v: &Value) -> Option<Self> {
        let name = str_of(v, "name").trim().to_string();
        let id = str_of(v, "id").trim().to_string();
        if name.is_empty() && id.is_empty() {
            return None;
        }
        let resolved_name = if name.is_empty() { id.clone() } else { name };
        let resolved_id = if id.is_empty() {
            resolved_name.clone()
        } else {
            id
        };
        let load_mode = match v.get("load_mode").and_then(Value::as_str) {
            Some("dynamic") => LoadMode::Dynamic,
            _ => LoadMode::Static,
        };
        let plugin_id = v
            .get("plugin_tool")
            .and_then(|p| p.get("plugin_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                resolved_id
                    .strip_prefix(TOOL_PREFIX)
                    .and_then(|rest| rest.split_once("::").map(|(pid, _)| pid.to_string()))
            });
        let peer_id = v
            .get("peer")
            .and_then(|p| p.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let group_label = v
            .get("group_label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let keywords = v
            .get("keywords")
            .and_then(Value::as_array)
            .map(|ks| {
                ks.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            id: resolved_id,
            name: resolved_name,
            description: str_of(v, "description").to_string(),
            load_mode,
            placeholder: v
                .get("placeholder")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            plugin_id,
            peer_id,
            group_label,
            keywords,
        })
    }

    fn parse_list(val: Option<&Value>) -> Vec<Self> {
        val.and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Self::from_json).collect())
            .unwrap_or_default()
    }
}

/// 按字符标量长度安全截断并在溢出时追加 `…`。
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let head: String = s.chars().take(max_chars - 1).collect();
    let trimmed =
        head.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
    cat2(trimmed, "…")
}

/// 提取首句简洁摘要。
pub fn first_clause(desc: &str, max_chars: usize) -> String {
    let trimmed = desc.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
    let cut = first_line
        .find(". ")
        .or_else(|| first_line.find('。'))
        .or_else(|| first_line.find(';'))
        .or_else(|| first_line.find('；'))
        .map(|idx| &first_line[..idx])
        .unwrap_or(first_line)
        .trim()
        .trim_end_matches('.');
    truncate_chars(cut, max_chars)
}

fn entry_group_label(entry: &CatalogItem) -> String {
    if let Some(explicit) = &entry.group_label {
        return explicit.clone();
    }
    if let Some(plugin_id) = &entry.plugin_id {
        return plugin_id
            .strip_prefix("tools-")
            .unwrap_or(plugin_id)
            .to_string();
    }
    if let Some(peer_id) = &entry.peer_id {
        return cat2("peer:", peer_id);
    }
    if let Some((server, _)) = entry.id.split_once("::") {
        return server.strip_prefix("mcp-").unwrap_or(server).to_string();
    }
    entry.name.clone()
}

/// 构造首行能力摘要（Pi 250 字符 `mcp_description` 预算）。
pub fn build_hub_summary_line(entries: &[CatalogItem], max_chars: usize) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.placeholder {
            let label = entry.description.trim();
            let item = if !label.is_empty() && !label.eq_ignore_ascii_case(&entry.name) {
                cat4(&entry.name, " (", &truncate_chars(label, 28), ")")
            } else {
                entry.name.clone()
            };
            parts.push(item);
        } else {
            let clause = first_clause(&entry.description, 34);
            if clause.is_empty() {
                parts.push(entry.name.clone());
            } else {
                parts.push(cat4(&entry.name, " (", &clause, ")"));
            }
        }
    }

    let prefix = "ZenPie MCP tools: ";
    let mut line = String::from(prefix);
    let mut line_chars = prefix.chars().count();
    let mut included = 0usize;
    for (idx, part) in parts.iter().enumerate() {
        let sep = if idx == 0 { "" } else { ", " };
        let sep_chars = sep.len();
        let remaining_after = parts.len().saturating_sub(idx + 1);
        let tail_reserve = if remaining_after > 0 {
            11 + u_str(remaining_after).len()
        } else {
            0
        };
        let part_chars = part.chars().count();
        if line_chars + sep_chars + part_chars + tail_reserve <= max_chars {
            line.push_str(sep);
            line.push_str(part);
            line_chars += sep_chars + part_chars;
            included += 1;
        } else {
            let bare = &entries[idx].name;
            let bare_chars = bare.chars().count();
            if line_chars + sep_chars + bare_chars + tail_reserve <= max_chars {
                line.push_str(sep);
                line.push_str(bare);
                line_chars += sep_chars + bare_chars;
                included += 1;
            } else {
                break;
            }
        }
    }
    if included == 0 {
        return truncate_chars(&cat2(prefix, &parts[0]), max_chars);
    }
    let omitted = parts.len().saturating_sub(included);
    if omitted > 0 {
        line.push_str(", and ");
        line.push_str(&u_str(omitted));
        line.push_str(" more");
    }
    truncate_chars(&line, max_chars)
}

fn build_catalog_details(entries: &[CatalogItem], max_chars: usize) -> String {
    if entries.is_empty() || max_chars == 0 {
        return String::new();
    }
    let mut groups: Vec<(String, Vec<&CatalogItem>)> = Vec::new();
    for entry in entries {
        let key = entry_group_label(entry);
        if let Some((_, list)) = groups.iter_mut().find(|(k, _)| k == &key) {
            list.push(entry);
        } else {
            groups.push((key, vec![entry]));
        }
    }
    crate::stable_sort_by(&mut groups, |a, b| a.0 > b.0);
    let mut lines: Vec<String> = Vec::new();
    for (group, items) in groups {
        let mut fragments = Vec::new();
        for item in items {
            if item.placeholder {
                let desc = first_clause(&item.description, 48);
                if desc.is_empty() {
                    fragments.push(cat2(&item.name, " (dynamic MCP server)"));
                } else {
                    fragments.push(cat4(&item.name, " (", &desc, ", dynamic MCP server)"));
                }
            } else {
                let clause = first_clause(&item.description, 56);
                let mode_tag = if item.load_mode == LoadMode::Dynamic {
                    " [on-demand]"
                } else {
                    ""
                };
                if clause.is_empty() {
                    fragments.push(cat2(&item.name, mode_tag));
                } else {
                    fragments.push(cat4(&item.name, mode_tag, ": ", &clause));
                }
            }
        }
        lines.push(cat4("- ", &group, ": ", &fragments.join("; ")));
    }
    let mut out = String::new();
    let mut out_chars = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        let sep = if idx == 0 { "" } else { "\n" };
        let sep_chars = sep.len();
        let line_chars = line.chars().count();
        if out_chars + sep_chars + line_chars <= max_chars {
            out.push_str(sep);
            out.push_str(line);
            out_chars += sep_chars + line_chars;
        } else {
            let rem = lines.len().saturating_sub(idx);
            let note = cat4(sep, "- ... and ", &u_str(rem), " more groups");
            if out_chars + note.chars().count() <= max_chars {
                out.push_str(&note);
            }
            break;
        }
    }
    out
}

fn compose_summary_with_budget(entries: &[CatalogItem], usage: &str, max_chars: usize) -> String {
    let summary_line = build_hub_summary_line(entries, HUB_LINE_MAX_CHARS);
    let fixed_len = summary_line.chars().count() + usage.chars().count() + 4;
    let detail_budget = max_chars.saturating_sub(fixed_len);
    let details = build_catalog_details(entries, detail_budget);
    let full = if details.is_empty() {
        cat3(&summary_line, "\n", usage)
    } else {
        cat4(&summary_line, "\n", usage, &cat2("\n", &details))
    };
    truncate_chars(&full, max_chars)
}

/// 构造 MCP `initialize.instructions`。
pub fn build_initialize_instructions(entries: &[CatalogItem]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let has_dynamic = entries.iter().any(|e| e.load_mode == LoadMode::Dynamic);
    let guidance = if has_dynamic {
        "On-demand tools are hidden from tools/list until discovered: call zenpie_find_tools(query) (or query=\"\" to list all) to load input schemas, then invoke them with zenpie_call_tool(name, arguments)."
    } else {
        "All enabled tools are declared directly in tools/list."
    };
    Some(compose_summary_with_budget(
        entries,
        guidance,
        INSTRUCTIONS_MAX_CHARS,
    ))
}

const META_TOOLS_TEMPLATE_JSON: &str = r#"[{"name":"zenpie_find_tools","description":"","inputSchema":{"type":"object","properties":{"query":{"type":"string","description":"Keywords describing the capability you need (e.g. \"image\", \"video\", \"web search\", \"github\"), or empty string \"\" to list all available on-demand tools."}},"required":["query"]}},{"name":"zenpie_call_tool","description":"","inputSchema":{"type":"object","properties":{"name":{"type":"string","description":"Exact tool name returned by zenpie_find_tools."},"arguments":{"type":"object","description":"JSON arguments matching the tool's inputSchema."}},"required":["name"]}}]"#;

/// 构造渐进式元工具 `zenpie_find_tools` 与 `zenpie_call_tool`。
pub fn build_meta_tools(dynamic_entries: &[CatalogItem]) -> Vec<Value> {
    if dynamic_entries.is_empty() {
        return Vec::new();
    }
    let find_desc = compose_summary_with_budget(
        dynamic_entries,
        "Search on-demand tools by English keyword (or pass empty query \"\" to list all) and retrieve their input schemas before calling zenpie_call_tool.",
        FIND_TOOLS_DESC_MAX_CHARS,
    );

    let example_names: Vec<&str> = dynamic_entries
        .iter()
        .filter(|e| !e.placeholder)
        .map(|e| e.name.as_str())
        .take(4)
        .collect();
    let call_desc = if example_names.is_empty() {
        "Invoke an on-demand tool discovered via zenpie_find_tools by its tool name and JSON arguments."
            .to_string()
    } else {
        cat3(
            "Invoke an on-demand tool discovered via zenpie_find_tools (e.g. ",
            &example_names.join(", "),
            ") with its JSON arguments.",
        )
    };

    static TEMPLATE: OnceLock<Vec<Value>> = OnceLock::new();
    let mut tools = TEMPLATE
        .get_or_init(|| {
            crate::parse_static_json(META_TOOLS_TEMPLATE_JSON)
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .clone();
    if let [t0, t1, ..] = tools.as_mut_slice() {
        set_field(t0, "description", Value::String(find_desc));
        set_field(t1, "description", Value::String(call_desc));
    }
    tools
}

fn stem_ascii_word(word: &str) -> String {
    let w = word.to_ascii_lowercase();
    if !w.is_ascii() || w.len() < 4 {
        return w;
    }
    for suffix in ["ations", "ation", "itions", "ition", "ments", "ment"] {
        if let Some(stem) = w.strip_suffix(suffix)
            && stem.len() >= 3
        {
            return stem.to_string();
        }
    }
    for suffix in ["ating", "ting", "ing", "ates", "ated", "ate", "ies"] {
        if let Some(stem) = w.strip_suffix(suffix)
            && stem.len() >= 3
        {
            return stem.to_string();
        }
    }
    for suffix in ["es", "ed", "s", "e"] {
        if let Some(stem) = w.strip_suffix(suffix)
            && stem.len() >= 3
        {
            return stem.to_string();
        }
    }
    w
}

fn split_identifier_words(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn expand_query_terms(query: &str) -> Vec<String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut terms: Vec<String> = Vec::new();
    for (cn, en_list) in CJK_SYNONYMS {
        if q.contains(cn) {
            for &en in *en_list {
                if !terms.iter().any(|t| t == en) {
                    terms.push(en.to_string());
                }
            }
        }
    }
    for raw in q.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        if raw.is_ascii() {
            if raw.len() == 1 || STOP_WORDS.contains(&raw) {
                continue;
            }
            if !terms.iter().any(|t| t == raw) {
                terms.push(raw.to_string());
            }
        } else if terms.is_empty() {
            terms.push(raw.to_string());
        }
    }
    terms
}

fn word_matches_corpus(term: &str, corpus_words: &[String], raw: &str) -> bool {
    if raw.contains(term) {
        return true;
    }
    let term_stem = stem_ascii_word(term);
    term_stem.len() >= 3
        && corpus_words.iter().any(|w| {
            stem_ascii_word(w) == term_stem
                || w.starts_with(&term_stem)
                || (w.len() >= 4 && term.starts_with(w.as_str()))
        })
}

/// 评估检索词与工具名/描述的匹配度（不相关返回 `None`）。
pub fn score_find_tools_query(query: &str, name: &str, description: &str) -> Option<u32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(1);
    }
    let name_low = name.to_ascii_lowercase();
    let desc_low = description.to_ascii_lowercase();
    if name_low == q {
        return Some(1_000);
    }
    let haystack = cat3(&name_low, " ", &desc_low);
    if haystack.contains(&q) {
        return Some(if name_low.contains(&q) { 500 } else { 250 });
    }

    let terms = expand_query_terms(&q);
    let name_words = split_identifier_words(&name_low);
    let desc_words = split_identifier_words(&desc_low);
    if terms.is_empty() {
        let raw_tokens = split_identifier_words(&q);
        if raw_tokens.is_empty() {
            return None;
        }
        let mut raw_score = 0u32;
        for tok in &raw_tokens {
            if name_words.iter().any(|w| w == tok) {
                raw_score += 20;
            } else if desc_words.iter().any(|w| w == tok) {
                raw_score += 5;
            }
        }
        return (raw_score > 0).then_some(raw_score);
    }

    let mut matched_terms = 0usize;
    let mut name_hits = 0usize;
    let mut score = 0u32;

    for term in &terms {
        let in_name = word_matches_corpus(term, &name_words, &name_low);
        let in_desc = !in_name && word_matches_corpus(term, &desc_words, &desc_low);
        if in_name {
            matched_terms += 1;
            name_hits += 1;
            score += 30;
        } else if in_desc {
            matched_terms += 1;
            score += 10;
        }
    }

    if matched_terms == 0 {
        return None;
    }

    let has_non_ascii_query = !q.is_ascii();
    let clears = matched_terms == terms.len()
        || (matched_terms * 3 >= terms.len() * 2 && (name_hits > 0 || matched_terms >= 2))
        || (has_non_ascii_query && name_hits > 0);
    clears.then_some(score)
}

#[inline(never)]
fn summary_item_json(e: &CatalogItem) -> Value {
    jobj!(
        "id": e.id.as_str(),
        "name": e.name.as_str(),
        "summary": first_clause(&e.description, 88),
    )
}

/// 零命中时构造紧凑目录摘要。
pub fn build_zero_hit_catalog_summary(dynamic_entries: &[CatalogItem]) -> Vec<Value> {
    dynamic_entries
        .iter()
        .take(24)
        .map(summary_item_json)
        .collect()
}

/// 容错解析可调用工具（精确 `name` → 精确 `id` → 忽略大小写 → 剥离常见客户端前缀且无歧义）。
pub fn resolve_callable_entry<'a>(
    entries: &'a [CatalogItem],
    requested: &str,
) -> Option<&'a CatalogItem> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = entries.iter().find(|e| e.name == trimmed) {
        return Some(exact);
    }
    if let Some(by_id) = entries.iter().find(|e| e.id == trimmed) {
        return Some(by_id);
    }
    if let Some(ci) = entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(trimmed))
    {
        return Some(ci);
    }
    let stripped = trimmed
        .strip_prefix("mcp__zenpie__")
        .or_else(|| trimmed.strip_prefix("zenpie__"))
        .or_else(|| {
            trimmed
                .strip_prefix(TOOL_PREFIX)
                .and_then(|rest| rest.split_once("::").map(|(_, tool)| tool))
        })?;
    let mut matches = entries
        .iter()
        .filter(|e| e.name.eq_ignore_ascii_case(stripped));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// `ui-decl#invoke-action("mcp-progressive-meta")` 实现。
pub fn progressive_meta_action(call: &Value) -> Value {
    let entries = CatalogItem::parse_list(call.get("entries"));
    let mode = str_of(call, "mode").trim();
    let dynamic_entries: Vec<CatalogItem> = entries
        .iter()
        .filter(|e| e.load_mode == LoadMode::Dynamic)
        .cloned()
        .collect();
    let want_init = mode.is_empty() || mode == "all" || mode == "initialize";
    let want_tools = mode.is_empty() || mode == "all" || mode == "tools_list";

    let summary_line = build_hub_summary_line(&entries, HUB_LINE_MAX_CHARS);
    let instructions = if want_init {
        build_initialize_instructions(&entries)
    } else {
        None
    };
    let dynamic_summary_line = if dynamic_entries.is_empty() {
        String::new()
    } else {
        build_hub_summary_line(&dynamic_entries, HUB_LINE_MAX_CHARS)
    };
    let meta_tools = if want_tools {
        build_meta_tools(&dynamic_entries)
    } else {
        Vec::new()
    };

    jobj!(
        "summary_line": summary_line,
        "instructions": crate::opt_str_val(instructions.as_deref()),
        "dynamic_summary_line": dynamic_summary_line,
        "meta_tools": meta_tools,
    )
}

/// `ui-decl#invoke-action("mcp-progressive-find")` 实现。
pub fn progressive_find_action(call: &Value) -> Value {
    let q = str_of(call, "query");
    let max_full_hits = call
        .get("max_full_hits")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n > 0)
        .unwrap_or(MAX_FULL_SCHEMA_HITS);
    let entries = CatalogItem::parse_list(call.get("entries"));
    let dynamic_entries: Vec<CatalogItem> = entries
        .into_iter()
        .filter(|e| !e.placeholder && e.load_mode == LoadMode::Dynamic)
        .collect();

    let mut scored: Vec<(u32, &CatalogItem)> = dynamic_entries
        .iter()
        .filter_map(|e| {
            let desc_with_kw = if e.keywords.is_empty() {
                std::borrow::Cow::Borrowed(e.description.as_str())
            } else {
                std::borrow::Cow::Owned(cat3(&e.description, " ", &e.keywords.join(" ")))
            };
            score_find_tools_query(q, &e.name, &desc_with_kw).map(|score| (score, e))
        })
        .collect();
    crate::stable_sort_by(&mut scored, |a, b| {
        b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)).is_gt()
    });

    let mut hits = Vec::new();
    let mut overflow = Vec::new();
    for (idx, (score, e)) in scored.into_iter().enumerate() {
        if q.trim().is_empty() || idx < max_full_hits {
            hits.push(jobj!("id": e.id.as_str(), "name": e.name.as_str(), "score": score));
        } else {
            overflow.push(summary_item_json(e));
        }
    }

    let (available_catalog, hint) = if hits.is_empty()
        && !q.trim().is_empty()
        && !dynamic_entries.is_empty()
    {
        (
            build_zero_hit_catalog_summary(&dynamic_entries),
            Some(cat3(
                "No exact match for `",
                q,
                "`. Available on-demand tools are listed in `available_catalog`; call zenpie_find_tools with an English keyword from `available_catalog` or empty query \"\" to load full schemas.",
            )),
        )
    } else {
        (Vec::new(), None)
    };

    jobj!(
        "hits": hits,
        "more": overflow,
        "available_catalog": available_catalog,
        "hint": crate::opt_str_val(hint.as_deref()),
    )
}

/// `ui-decl#invoke-action("mcp-progressive-resolve")` 实现。
pub fn progressive_resolve_action(call: &Value) -> Value {
    let requested = str_of(call, "requested");
    let entries = CatalogItem::parse_list(call.get("entries"));
    match resolve_callable_entry(&entries, requested) {
        Some(entry) => jobj!(
            "matched": true,
            "id": entry.id.as_str(),
            "name": entry.name.as_str(),
        ),
        None => jobj!(
            "matched": false,
            "id": Value::Null,
            "name": Value::Null,
        ),
    }
}
