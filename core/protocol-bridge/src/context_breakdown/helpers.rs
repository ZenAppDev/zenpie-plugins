//! 纯函数辅助解析器：工具读取识别、Shell 读取命令拆解、指令/技能区块边界定位。

use serde_json::Value;

use super::{raw_json_tokens, tokens_of};

pub(super) const READ_TOOLS: &[&str] = &[
    "Read",
    "read",
    "read_file",
    "ReadFile",
    "view",
    "View",
    "NotebookRead",
    "readFile",
    "open_file",
    "cat",
];

pub(super) const PATH_KEYS: &[&str] = &[
    "file_path",
    "path",
    "filePath",
    "target_file",
    "notebook_path",
    "file",
    "filename",
    "uri",
];

pub(super) const READ_CMDS: &[&str] = &["cat", "head", "tail", "nl", "bat", "less", "more"];
pub(super) const SKILLS_BLOCK_LEAD: &str = "The following skills provide specialized instructions";

#[derive(Debug, Clone)]
pub(super) struct ToolCallInfo {
    pub(super) name: String,
    pub(super) files: Vec<String>,
}

pub(super) fn is_read_tool(name: &str) -> bool {
    READ_TOOLS.contains(&name)
}

pub(super) fn user_says(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    !(t.starts_with("<system-reminder>")
        || t.starts_with("<environment_context>")
        || t.starts_with("<user_instructions>")
        || t.starts_with("<turn_aborted>")
        || t.starts_with("<user_shell_command>")
        || parse_codex_agents_header(t).is_some())
}

pub(super) fn content_has_user_utterance(content: Option<&Value>) -> bool {
    match content {
        Some(Value::String(s)) => user_says(s),
        Some(Value::Array(blocks)) => blocks.iter().any(|b| {
            let ty = b.get("type").and_then(Value::as_str);
            matches!(ty, Some("text" | "input_text") | None)
                && b.get("text").and_then(Value::as_str).is_some_and(user_says)
        }),
        _ => false,
    }
}

pub(super) fn parse_maybe_json_str(v: &Value) -> Option<Value> {
    let s = v.as_str()?.trim();
    if s.starts_with('{') {
        serde_json::from_str::<Value>(s).ok()
    } else {
        None
    }
}

pub(super) fn summarize_tool_result_content(content: Option<&Value>) -> (u64, String, usize) {
    match content {
        Some(Value::String(s)) => (tokens_of(s), s.clone(), 0),
        Some(Value::Array(blocks)) => {
            let mut toks = 0u64;
            let mut texts = Vec::new();
            let mut images = 0usize;
            for b in blocks {
                let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(ty, "image" | "image_url" | "input_image") {
                    images += 1;
                } else if let Some(t) = b.get("text").and_then(Value::as_str) {
                    toks = toks.saturating_add(tokens_of(t));
                    texts.push(t.to_string());
                } else {
                    toks = toks.saturating_add(raw_json_tokens(b));
                }
            }
            (toks, texts.join("\n"), images)
        }
        Some(other) if !other.is_null() => {
            let s = serde_json::to_string_pretty(other).unwrap_or_default();
            (raw_json_tokens(other), s, 0)
        }
        _ => (0, String::new(), 0),
    }
}

pub(super) fn classify_tool_call(name: &str, args: Option<&Value>) -> ToolCallInfo {
    let mut info = ToolCallInfo {
        name: name.to_string(),
        files: Vec::new(),
    };
    let Some(obj) = args.and_then(Value::as_object) else {
        return info;
    };
    if is_read_tool(name) {
        for &k in PATH_KEYS {
            if let Some(p) = obj
                .get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                info.files.push(p.to_string());
                return info;
            }
        }
    }
    let cmd = obj
        .get("command")
        .or_else(|| obj.get("cmd"))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Array(arr) => {
                let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                (!parts.is_empty()).then(|| parts.join(" "))
            }
            _ => None,
        });
    if let Some(cmd_str) = cmd {
        info.files = files_of_shell_command(&cmd_str);
    }
    info
}

fn files_of_shell_command(raw: &str) -> Vec<String> {
    let mut cmd = raw.trim();
    for pre in ["bash -lc ", "bash -c ", "sh -c ", "zsh -lc "] {
        if let Some(rest) = cmd.strip_prefix(pre) {
            cmd = rest.trim().trim_matches(['"', '\'']);
        }
    }
    if cmd.contains(['|', ';', '&', '>', '<', '`', '$']) {
        if let Some(idx) = cmd.find("&&")
            && cmd.starts_with("cd ")
            && !cmd[idx + 2..].contains(['|', ';', '&', '>', '<', '`', '$'])
        {
            cmd = cmd[idx + 2..].trim();
        } else {
            return Vec::new();
        }
    }
    let fields: Vec<&str> = cmd.split_whitespace().collect();
    if fields.len() < 2 {
        return Vec::new();
    }
    let is_sed = fields[0] == "sed" && fields.contains(&"-n");
    if !READ_CMDS.contains(&fields[0]) && !is_sed {
        return Vec::new();
    }
    let mut files = Vec::new();
    let mut i = 1usize;
    while i < fields.len() {
        let arg = fields[i].trim_matches(['"', '\'']);
        if arg.starts_with('-') {
            if matches!(arg, "-n" | "-c") && !is_sed && i + 1 < fields.len() {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if is_sed
            && arg.ends_with('p')
            && arg.chars().any(|c| c.is_ascii_digit() || c == ',')
            && !arg.contains('/')
            && !arg.contains('.')
        {
            i += 1;
            continue;
        }
        if arg.parse::<i64>().is_ok() {
            i += 1;
            continue;
        }
        if !arg.is_empty() {
            files.push(arg.to_string());
        }
        i += 1;
    }
    files
}

pub(super) fn harness_name(text: &str, fallback: &str) -> String {
    let t = text.trim_start();
    if let Some(after_lt) = t.strip_prefix('<')
        && let Some(close) = after_lt.find('>')
        && close > 0
        && close <= 40
    {
        let tag = after_lt[..close].trim();
        if tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b' '))
        {
            return tag.to_string();
        }
    }
    if t.starts_with("# Environment") {
        return "environment".to_string();
    }
    fallback.to_string()
}

pub(super) fn memory_tag(path: &str, desc: &str) -> &'static str {
    let lower = desc.to_ascii_lowercase();
    if lower.contains("user's") || lower.contains("global") {
        return "user";
    }
    if lower.contains("local") {
        return "local";
    }
    if lower.contains("auto-memory") || lower.contains("memory") {
        return "memory";
    }
    if !desc.is_empty() {
        return "project";
    }
    if path.contains("/.claude/")
        || path.contains("/.codex/")
        || path.contains("/.config/")
        || path.contains("/.pi/")
    {
        return "user";
    }
    "project"
}

pub(super) fn parse_contents_of_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("Contents of ")?.trim_end();
    let without_colon = rest.strip_suffix(':')?;
    let open_paren = without_colon.rfind(" (")?;
    let close_paren = without_colon.ends_with(')');
    if !close_paren {
        return None;
    }
    let path = without_colon[..open_paren].trim();
    let desc = &without_colon[open_paren + 2..without_colon.len() - 1];
    (!path.is_empty()).then(|| (path.to_string(), desc.to_string()))
}

pub(super) fn parse_instructions_from_line(line: &str) -> Option<String> {
    let path = line.strip_prefix("Instructions from: ")?.trim();
    (!path.is_empty()).then(|| path.to_string())
}

pub(super) fn parse_pi_instruction_line(line: &str) -> Option<String> {
    let path = line.strip_prefix("## ")?.trim();
    let lower = path.to_ascii_lowercase();
    if (path.contains('/') || path.contains('\\'))
        && (lower.ends_with("/agents.md")
            || lower.ends_with("\\agents.md")
            || lower.ends_with("/claude.md")
            || lower.ends_with("\\claude.md"))
    {
        Some(path.to_string())
    } else {
        None
    }
}

pub(super) fn parse_codex_agents_header(text: &str) -> Option<(String, &'static str)> {
    let first_line = text.lines().next()?;
    let rest = first_line.strip_prefix("# ")?;
    let (file, dir) = rest.split_once(" instructions for ")?;
    if !file.to_ascii_lowercase().ends_with(".md") || dir.trim().is_empty() {
        return None;
    }
    let path = format!("{}/{}", dir.trim().trim_end_matches('/'), file.trim());
    Some((path, "project"))
}

pub(super) fn pi_file_end(chunk: &str) -> usize {
    let mut end = chunk.len();
    if let Some(j) = chunk.find(SKILLS_BLOCK_LEAD) {
        end = end.min(j);
    }
    if let Some(j) = find_available_skills_open(chunk) {
        end = end.min(j);
    }
    if let Some(j) = chunk.find("\nCurrent date: ") {
        end = end.min(j);
    }
    end
}

pub(super) fn find_available_skills_open(text: &str) -> Option<usize> {
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        if line.trim() == "<available_skills>" {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

const SECRET_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-or-",
    "sk-",
    "ksk_",
    "zpk_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "github_pat_",
    "AIza",
    "nvapi-",
    "gsk_",
    "xai-",
    "tvly-",
    "AKIA",
];

const SECRET_KV_KEYS: &[&str] = &[
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "api-key",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "client_secret",
];

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b'+' | b'=')
}

fn is_boundary_before(bytes: &[u8], i: usize) -> bool {
    i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'
}

fn scan_token_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() && is_token_byte(bytes[end]) {
        end += 1;
    }
    end
}

fn starts_with_ascii_ci(bytes: &[u8], i: usize, needle: &[u8]) -> bool {
    i + needle.len() <= bytes.len() && bytes[i..i + needle.len()].eq_ignore_ascii_case(needle)
}

/// 独立无正则词法脱敏，屏蔽预览文本中的 Bearer/Basic 令牌、敏感请求头/键值及常见 API Key 前缀。
pub(super) fn scrub_preview_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut copied = 0usize;

    while i < bytes.len() {
        if is_boundary_before(bytes, i) && starts_with_ascii_ci(bytes, i, b"bearer ") {
            let mut val_start = i + 7;
            while val_start < bytes.len() && bytes[val_start] == b' ' {
                val_start += 1;
            }
            let val_end = scan_token_end(bytes, val_start);
            if val_end.saturating_sub(val_start) >= 6 {
                out.push_str(&input[copied..val_start]);
                out.push_str("[REDACTED]");
                copied = val_end;
                i = val_end;
                continue;
            }
        }

        if is_boundary_before(bytes, i) {
            let mut matched_kv = None;
            for key in SECRET_KV_KEYS {
                if starts_with_ascii_ci(bytes, i, key.as_bytes()) {
                    let mut pos = i + key.len();
                    if pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'') {
                        pos += 1;
                    }
                    while pos < bytes.len() && bytes[pos] == b' ' {
                        pos += 1;
                    }
                    if pos < bytes.len() && matches!(bytes[pos], b':' | b'=') {
                        pos += 1;
                        while pos < bytes.len() && bytes[pos] == b' ' {
                            pos += 1;
                        }
                        if pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'') {
                            pos += 1;
                        }
                        if starts_with_ascii_ci(bytes, pos, b"bearer ") {
                            pos += 7;
                            while pos < bytes.len() && bytes[pos] == b' ' {
                                pos += 1;
                            }
                        } else if starts_with_ascii_ci(bytes, pos, b"basic ") {
                            pos += 6;
                            while pos < bytes.len() && bytes[pos] == b' ' {
                                pos += 1;
                            }
                        }
                        let val_end = scan_token_end(bytes, pos);
                        if val_end.saturating_sub(pos) >= 6 {
                            matched_kv = Some((pos, val_end));
                            break;
                        }
                    }
                }
            }
            if let Some((val_start, val_end)) = matched_kv {
                out.push_str(&input[copied..val_start]);
                out.push_str("[REDACTED]");
                copied = val_end;
                i = val_end;
                continue;
            }
        }

        if is_boundary_before(bytes, i) {
            let mut matched_pref = None;
            for pref in SECRET_PREFIXES {
                if i + pref.len() <= bytes.len() && &bytes[i..i + pref.len()] == pref.as_bytes() {
                    let val_end = scan_token_end(bytes, i);
                    if val_end - i >= pref.len() + 8 {
                        matched_pref = Some((pref.len(), val_end));
                        break;
                    }
                }
            }
            if let Some((plen, val_end)) = matched_pref {
                out.push_str(&input[copied..i + plen]);
                out.push_str("[REDACTED]");
                copied = val_end;
                i = val_end;
                continue;
            }
        }

        i += 1;
    }

    if copied == 0 {
        input.to_string()
    } else {
        out.push_str(&input[copied..]);
        out
    }
}
