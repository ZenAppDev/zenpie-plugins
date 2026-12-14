//! 协议感知上下文窗口构成分析器（8 分区 + 可选受控脱敏预览，纯 Rust 零正则依赖）。
//!
//! 归属 `core/protocol-bridge`，经 `inspect-inbound`（`ctx.include_context == true`）单次提取，
//! 供宿主注入观察者事件并交由 `observer-usage` 校准与展示，保证宿主零协议 AST 硬编码。

mod helpers;
mod protocols;

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::ir::ProtocolKind;

use helpers::{
    SKILLS_BLOCK_LEAD, ToolCallInfo, classify_tool_call, find_available_skills_open, harness_name,
    is_read_tool, memory_tag, parse_codex_agents_header, parse_contents_of_line,
    parse_instructions_from_line, parse_pi_instruction_line, pi_file_end,
};

/// 8 大标准分区展示顺序（不含由观察者校准阶段按需追加的 `upstream`）。
const INPUT_PART_ORDER: &[&str] = &[
    "system", "tools", "skills", "memory", "files", "results", "chat",
];

/// 单分区最多保留的独立条目数（超出部分合并为 `other` / `earlier`）。
const MAX_PART_ITEMS: usize = 24;
/// 单张内联图片的默认估算 Token（参考 Anthropic 1092×1092 标准）。
pub(super) const IMAGE_TOKENS: u64 = 1_600;
/// 单个预览片段最大字符数。
const MAX_PREVIEW_PIECE_CHARS: usize = 8_000;
/// 单次请求全部预览片段总字节预算（远低于宿主 1 MiB 易失存储单键上限）。
const MAX_TOTAL_PREVIEW_BYTES: usize = 256 * 1024;

const SKILLS_LIST_HEADER: &str = "The following skills are available for use with the Skill tool:";
const PI_CONTEXT_HEADER: &str = "# Project Context";

/// 快速文本 Token 估算：每 4 个 ASCII 字节约 1 Token，每个非 ASCII 字符（CJK 等）约 1 Token。
pub fn tokens_of(s: &str) -> u64 {
    let mut ascii: u64 = 0;
    let mut other: u64 = 0;
    for ch in s.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
    }
    ascii.div_ceil(4) + other
}

/// 零堆分配估算任意 JSON 值紧凑序列化后的 Token 数（每 4 字节约 1 Token）。
pub fn raw_json_tokens(v: &Value) -> u64 {
    struct CountingWriter(usize);
    impl std::io::Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut w = CountingWriter(0);
    let _ = serde_json::to_writer(&mut w, v);
    (w.0 as u64).div_ceil(4)
}

#[derive(Debug, Clone)]
struct ItemAcc {
    name: String,
    tag: String,
    n: u32,
    tokens: u64,
}

#[derive(Debug, Clone)]
pub(super) struct PieceAcc {
    role: String,
    name: String,
    text: String,
    size: u64,
}

pub(super) struct BreakdownBuilder {
    parts: BTreeMap<&'static str, BTreeMap<(String, String), ItemAcc>>,
    calls: BTreeMap<String, ToolCallInfo>,
    turn: u32,
    pub(super) held: bool,
    include_preview: bool,
    preview_bytes: usize,
    pieces: BTreeMap<(&'static str, String, String), Vec<PieceAcc>>,
}

impl BreakdownBuilder {
    fn new(include_preview: bool) -> Self {
        Self {
            parts: BTreeMap::new(),
            calls: BTreeMap::new(),
            turn: 0,
            held: false,
            include_preview,
            preview_bytes: 0,
            pieces: BTreeMap::new(),
        }
    }

    pub(super) fn add(
        &mut self,
        kind: &'static str,
        name: &str,
        tag: &str,
        tokens: u64,
        piece: Option<PieceAcc>,
    ) {
        if tokens == 0 {
            return;
        }
        let clean_name = if name.trim().is_empty() {
            "unknown"
        } else {
            name.trim()
        };
        let key = (tag.to_string(), clean_name.to_string());
        let entry = self
            .parts
            .entry(kind)
            .or_default()
            .entry(key.clone())
            .or_insert_with(|| ItemAcc {
                name: clean_name.to_string(),
                tag: tag.to_string(),
                n: 0,
                tokens: 0,
            });
        entry.n = entry.n.saturating_add(1);
        entry.tokens = entry.tokens.saturating_add(tokens);

        if self.include_preview
            && let Some(mut pc) = piece
            && self.preview_bytes < MAX_TOTAL_PREVIEW_BYTES
        {
            if pc.role != "sealed" && !pc.text.is_empty() {
                pc.text = helpers::scrub_preview_secrets(&pc.text);
            }
            if pc.text.chars().count() > MAX_PREVIEW_PIECE_CHARS {
                let total_bytes = pc.text.len() as u64;
                let truncated: String = pc.text.chars().take(MAX_PREVIEW_PIECE_CHARS).collect();
                pc.text = format!("{truncated}\n…[已截断，原长 {total_bytes} 字节]");
                pc.size = pc.size.max(total_bytes);
            }
            let added = pc.text.len() + pc.name.len() + pc.role.len() + 32;
            if self.preview_bytes.saturating_add(added) <= MAX_TOTAL_PREVIEW_BYTES {
                self.preview_bytes += added;
                self.pieces
                    .entry((kind, key.0, key.1))
                    .or_default()
                    .push(pc);
            }
        }
    }

    pub(super) fn text_piece(&self, role: &str, name: &str, text: &str) -> Option<PieceAcc> {
        self.include_preview.then(|| PieceAcc {
            role: role.to_string(),
            name: name.to_string(),
            text: text.to_string(),
            size: text.len() as u64,
        })
    }

    pub(super) fn json_piece(&self, role: &str, name: &str, val: &Value) -> Option<PieceAcc> {
        self.include_preview.then(|| {
            let text = serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string());
            let size = text.len() as u64;
            PieceAcc {
                role: role.to_string(),
                name: name.to_string(),
                text,
                size,
            }
        })
    }

    pub(super) fn sealed_piece(&self, size: u64) -> Option<PieceAcc> {
        self.include_preview.then(|| PieceAcc {
            role: "sealed".to_string(),
            name: String::new(),
            text: String::new(),
            size,
        })
    }

    pub(super) fn add_chat(&mut self, tokens: u64, piece: Option<PieceAcc>) {
        if self.turn == 0 {
            self.turn = 1;
        }
        let turn_name = self.turn.to_string();
        self.add("chat", &turn_name, "turn", tokens, piece);
    }

    pub(super) fn new_turn(&mut self) {
        self.turn = self.turn.saturating_add(1);
    }

    pub(super) fn add_tool_def(&mut self, name: &str, def: &Value) {
        let tokens = raw_json_tokens(def);
        let piece = self.json_piece("tool", name, def);
        if let Some(rest) = name.strip_prefix("mcp__") {
            let server = rest
                .split_once("__")
                .map(|(srv, _)| srv)
                .filter(|s| !s.is_empty())
                .unwrap_or(rest);
            self.add("tools", server, "mcp", tokens, piece);
        } else {
            self.add("tools", name, "", tokens, piece);
        }
    }

    pub(super) fn record_tool_call(&mut self, call_id: &str, name: &str, args: Option<&Value>) {
        if call_id.is_empty() {
            return;
        }
        let info = classify_tool_call(name, args);
        self.calls.insert(call_id.to_string(), info);
    }

    pub(super) fn add_tool_result(
        &mut self,
        call_id: &str,
        fallback_name: &str,
        tokens: u64,
        text: &str,
    ) {
        let info = self
            .calls
            .get(call_id)
            .cloned()
            .unwrap_or_else(|| ToolCallInfo {
                name: if fallback_name.is_empty() {
                    "tool".to_string()
                } else {
                    fallback_name.to_string()
                },
                files: Vec::new(),
            });
        if !info.files.is_empty() {
            let count = info.files.len() as u64;
            let each = tokens / count;
            let rem = tokens - each * count;
            let tag = if is_read_tool(&info.name) {
                "read"
            } else {
                "shell"
            };
            for (i, path) in info.files.iter().enumerate() {
                let share = if i == 0 { each + rem } else { each };
                let pc = self.text_piece("result", &info.name, text);
                self.add("files", path, tag, share, pc);
            }
            return;
        }
        let pc = self.text_piece("result", &info.name, text);
        self.add("results", &info.name, "result", tokens, pc);
    }

    pub(super) fn add_system_text(&mut self, text: &str, fallback_name: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed.starts_with("x-anthropic-billing-header") {
            let pc = self.text_piece("system", "", trimmed);
            self.add("system", "billing", "", tokens_of(trimmed), pc);
            return;
        }
        let after_skills = self.split_skills(text, "system");
        let after_mem = self.split_memory(&after_skills);
        let rest = after_mem.trim();
        if rest.is_empty() {
            return;
        }
        if rest.starts_with("<skills_instructions>") {
            let pc = self.text_piece("system", "", rest);
            self.add("skills", "skills", "skills", tokens_of(rest), pc);
            return;
        }
        let name = harness_name(rest, fallback_name);
        let pc = self.text_piece("system", "", rest);
        self.add("system", &name, "", tokens_of(rest), pc);
    }

    pub(super) fn add_user_text(&mut self, text: &str) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return false;
        }
        if trimmed.starts_with("<system-reminder>") {
            let after_skills = self.split_skills(trimmed, "user");
            let after_mem = self.split_memory(&after_skills);
            let inner = after_mem
                .trim()
                .strip_prefix("<system-reminder>")
                .unwrap_or(after_mem.trim());
            let inner = inner
                .strip_suffix("</system-reminder>")
                .unwrap_or(inner)
                .trim();
            if !inner.is_empty() {
                let pc = self.text_piece("user", "", inner);
                self.add("memory", "reminders", "reminder", tokens_of(inner), pc);
            }
            return false;
        }
        if let Some((path, tag)) = parse_codex_agents_header(trimmed) {
            let pc = self.text_piece("user", "", trimmed);
            self.add("memory", &path, tag, tokens_of(trimmed), pc);
            return false;
        }
        if trimmed.starts_with("<environment_context>")
            || trimmed.starts_with("<user_instructions>")
            || trimmed.starts_with("<turn_aborted>")
            || trimmed.starts_with("<user_shell_command>")
        {
            let name = harness_name(trimmed, "context");
            let pc = self.text_piece("user", "", trimmed);
            self.add("system", &name, "", tokens_of(trimmed), pc);
            return false;
        }
        let lower_head: String = trimmed
            .chars()
            .take(128)
            .collect::<String>()
            .to_ascii_lowercase();
        if lower_head.starts_with("<compact_instructions>")
            || lower_head.starts_with("<context-compaction>")
            || lower_head.contains("summary of the conversation so far")
        {
            let pc = self.text_piece("user", "", trimmed);
            self.add("chat", "compacted", "compacted", tokens_of(trimmed), pc);
            return false;
        }
        let pc = self.text_piece("user", "", text);
        self.add_chat(tokens_of(text), pc);
        true
    }

    /// 拆出系统/提醒文本中嵌入的指令文件（`CLAUDE.md` / `AGENTS.md`）。
    fn split_memory(&mut self, text: &str) -> String {
        let mut sections: Vec<(usize, String, String, bool)> = Vec::new();
        let has_pi_header = text.contains(PI_CONTEXT_HEADER);
        let mut offset = 0usize;
        for line in text.split_inclusive('\n') {
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if let Some((path, desc)) = parse_contents_of_line(trimmed) {
                sections.push((offset, path, desc, false));
            } else if let Some(path) = parse_instructions_from_line(trimmed) {
                sections.push((offset, path, String::new(), false));
            } else if has_pi_header && let Some(path) = parse_pi_instruction_line(trimmed) {
                sections.push((offset, path, String::new(), true));
            }
            offset += line.len();
        }
        if sections.is_empty() {
            return text.to_string();
        }
        let mut rest = String::with_capacity(text.len());
        rest.push_str(&text[..sections[0].0]);
        for i in 0..sections.len() {
            let start = sections[i].0;
            let end = sections.get(i + 1).map_or(text.len(), |s| s.0);
            let mut chunk = &text[start..end];
            if let Some(close_idx) = chunk.find("</system-reminder>") {
                rest.push_str(&chunk[close_idx..]);
                chunk = &chunk[..close_idx];
            }
            if sections[i].3 {
                let cut = pi_file_end(chunk);
                if cut < chunk.len() {
                    rest.push('\n');
                    rest.push_str(chunk[cut..].trim_start_matches('\n'));
                    chunk = &chunk[..cut];
                }
            }
            let tag = memory_tag(&sections[i].1, &sections[i].2);
            let pc = self.text_piece("", "", chunk);
            self.add("memory", &sections[i].1, tag, tokens_of(chunk), pc);
        }
        rest
    }

    /// 拆出技能清单块（`<available_skills>` 与 Claude Code 技能列表）。
    fn split_skills(&mut self, text: &str, role: &str) -> String {
        let step1 = self.split_skills_list(text, role);
        self.split_skills_block(&step1, role)
    }

    fn split_skills_list(&mut self, text: &str, role: &str) -> String {
        let Some(at) = text.find(SKILLS_LIST_HEADER) else {
            return text.to_string();
        };
        let body = &text[at + SKILLS_LIST_HEADER.len()..];
        let trimmed_lead = body.trim_start_matches('\n');
        let lead_newlines = body.len() - trimmed_lead.len();
        let end = match trimmed_lead.find("\n\n") {
            Some(j) => at + SKILLS_LIST_HEADER.len() + lead_newlines + j,
            None => text.len(),
        };
        let list = &text[at..end];
        let pc = self.text_piece(role, "", list);
        self.add("skills", "skills", "skills", tokens_of(list), pc);
        format!("{}{}", &text[..at], text[end..].trim_start_matches('\n'))
    }

    fn split_skills_block(&mut self, text: &str, role: &str) -> String {
        let mut current = text.to_string();
        while let Some(open) = find_available_skills_open(&current) {
            let Some(rel_close) = current[open..].find("</available_skills>") else {
                break;
            };
            let end = open + rel_close + "</available_skills>".len();
            let before = current[..open].trim_end_matches('\n');
            let lead_start = before.rfind("\n\n").map_or(0, |p| p + 2);
            let at = if before[lead_start..].starts_with(SKILLS_BLOCK_LEAD) {
                lead_start
            } else {
                open
            };
            let slice = current[at..end].to_string();
            let pc = self.text_piece(role, "", &slice);
            self.add("skills", "skills", "skills", tokens_of(&slice), pc);
            let head = current[..at].trim_end_matches('\n');
            let tail = current[end..].trim_start_matches('\n');
            current = match (head.is_empty(), tail.is_empty()) {
                (true, _) => tail.to_string(),
                (_, true) => head.to_string(),
                (false, false) => format!("{head}\n\n{tail}"),
            };
        }
        current
    }

    fn finish(self) -> Value {
        let mut total_tokens: u64 = 0;
        let mut parts_json = Vec::new();
        for &kind in INPUT_PART_ORDER {
            let Some(map) = self.parts.get(kind) else {
                continue;
            };
            if map.is_empty() {
                continue;
            }
            let mut part_tokens: u64 = 0;
            let mut items: Vec<ItemAcc> = map
                .values()
                .map(|it| {
                    part_tokens = part_tokens.saturating_add(it.tokens);
                    let mut c = it.clone();
                    if !matches!(c.tag.as_str(), "mcp" | "namespace" | "result") || c.n <= 1 {
                        c.n = 0;
                    }
                    c
                })
                .collect();

            if kind == "chat" {
                items.sort_by(|a, b| {
                    let xa = a.name.parse::<u64>().ok();
                    let xb = b.name.parse::<u64>().ok();
                    match (xa, xb) {
                        (Some(x), Some(y)) => x.cmp(&y),
                        (None, Some(_)) => std::cmp::Ordering::Less,
                        (Some(_), None) => std::cmp::Ordering::Greater,
                        (None, None) => a.name.cmp(&b.name),
                    }
                });
                if items.len() > MAX_PART_ITEMS {
                    let cut = items.len() - MAX_PART_ITEMS + 1;
                    let sum: u64 = items[..cut].iter().map(|i| i.tokens).sum();
                    let earlier = ItemAcc {
                        name: "earlier".into(),
                        tag: "turns".into(),
                        n: cut as u32,
                        tokens: sum,
                    };
                    let mut folded = Vec::with_capacity(MAX_PART_ITEMS);
                    folded.push(earlier);
                    folded.extend(items.drain(cut..));
                    items = folded;
                }
            } else {
                items.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
                if items.len() > MAX_PART_ITEMS {
                    let rest_n = (items.len() - MAX_PART_ITEMS + 1) as u32;
                    let sum: u64 = items[MAX_PART_ITEMS - 1..].iter().map(|i| i.tokens).sum();
                    items.truncate(MAX_PART_ITEMS - 1);
                    items.push(ItemAcc {
                        name: "other".into(),
                        tag: "more".into(),
                        n: rest_n,
                        tokens: sum,
                    });
                }
            }

            let items_json: Vec<Value> = items
                .into_iter()
                .map(|it| {
                    let mut obj = serde_json::Map::new();
                    obj.insert("name".into(), Value::String(it.name));
                    if !it.tag.is_empty() {
                        obj.insert("tag".into(), Value::String(it.tag));
                    }
                    if it.n > 0 {
                        obj.insert("n".into(), Value::from(it.n));
                    }
                    obj.insert("tokens".into(), Value::from(it.tokens));
                    Value::Object(obj)
                })
                .collect();

            total_tokens = total_tokens.saturating_add(part_tokens);
            parts_json.push(json!({
                "kind": kind,
                "tokens": part_tokens,
                "items": items_json,
            }));
        }

        let breakdown = json!({
            "tokens": total_tokens,
            "counted": false,
            "held": self.held,
            "turns": self.turn,
            "parts": parts_json,
        });

        let preview_sections: Vec<Value> = if self.include_preview {
            self.pieces
                .into_iter()
                .map(|((kind, tag, item_name), pcs)| {
                    let pcs_json: Vec<Value> = pcs
                        .into_iter()
                        .map(|pc| {
                            json!({
                                "role": pc.role,
                                "name": pc.name,
                                "text": pc.text,
                                "size": pc.size,
                            })
                        })
                        .collect();
                    json!({
                        "kind": kind,
                        "item_name": item_name,
                        "tag": tag,
                        "pieces": pcs_json,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };

        json!({
            "context_breakdown": breakdown,
            "preview_sections": preview_sections,
        })
    }
}

/// 从任意四种入站协议请求体提取 8 分区 `context_breakdown` 与可选的 `preview_sections`。
#[inline(never)]
pub fn extract_context_breakdown(
    protocol: ProtocolKind,
    request: &Value,
    include_preview: bool,
) -> Value {
    let mut b = BreakdownBuilder::new(include_preview);
    match protocol {
        ProtocolKind::Anthropic => b.parse_anthropic(request),
        ProtocolKind::OpenAiChat => b.parse_openai_chat(request),
        ProtocolKind::OpenAiResponses => b.parse_openai_responses(request),
        ProtocolKind::Gemini => b.parse_gemini(request),
    }
    b.finish()
}

#[cfg(test)]
mod tests;
