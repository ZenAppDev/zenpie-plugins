//! Shared pure helpers for agent plugins: thinking-level clamping, HTTP MCP entry
//! generation, Pi-family model base entries, and JSONC/TOML private MCP server detection.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::{
    Entry, Gateway, ResolvedModel, clamp_thinking_level, clamp_token_limits, entry,
    has_reasoning_effort,
};

/// Active non-off thinking effort tiers shared by Pi-family agents (`pi`, `omp`).
pub const ACTIVE_THINKING_EFFORTS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// Standard owned key path for agents storing ZenPie MCP under `mcpServers.zenpie`.
pub const MCP_SERVERS_OWNED: &[&[&str]] = &[&["mcpServers", "zenpie"]];

/// Return active thinking efforts supported by a model in canonical linear order.
pub fn active_thinking_efforts(efforts: &[String]) -> Vec<&'static str> {
    ACTIVE_THINKING_EFFORTS
        .into_iter()
        .filter(|lvl| has_reasoning_effort(efforts, lvl))
        .collect()
}

/// Return full supported thinking levels (`off` + active efforts) for a model.
pub fn supported_thinking_levels(efforts: &[String]) -> Vec<&'static str> {
    let mut levels = Vec::with_capacity(ACTIVE_THINKING_EFFORTS.len() + 1);
    if has_reasoning_effort(efforts, "none") || has_reasoning_effort(efforts, "off") {
        levels.push("off");
    }
    levels.extend(active_thinking_efforts(efforts));
    levels
}

/// Normalize and clamp a desired thinking level against a model's declared efforts.
pub fn clamp_agent_thinking_level(
    raw: &str,
    efforts: &[String],
    allow_auto: bool,
) -> Option<&'static str> {
    let desired = match raw.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => "off",
        "minimal" => "minimal",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" => "xhigh",
        "max" => "max",
        "auto" if allow_auto => return Some("auto"),
        _ => return None,
    };
    if efforts.is_empty() {
        return Some(desired);
    }
    let supported = supported_thinking_levels(efforts);
    if supported.is_empty() {
        return None;
    }
    clamp_thinking_level(desired, &supported)
}

/// Build HTTP MCP server entries at `mcpServers` (`full_takeover`) or `mcpServers.zenpie` (`merge`).
pub fn http_mcp_server_entries(
    gw: &Gateway,
    description: Option<&str>,
    escape_val: Option<fn(&str) -> String>,
) -> Vec<Entry> {
    if !gw.sync_mcp {
        return Vec::new();
    }
    let fmt = |s: &str| escape_val.map_or_else(|| s.to_string(), |f| f(s));
    let mut server = json!({
        "type": "http",
        "url": fmt(&gw.mcp),
    });
    if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
        server["description"] = json!(fmt(desc));
    }
    if let Some(b) = gw.bearer() {
        server["headers"] = json!({"Authorization": fmt(&b)});
    }
    if gw.full_takeover {
        vec![entry(&["mcpServers"], json!({"zenpie": server}))]
    } else {
        vec![entry(&["mcpServers", "zenpie"], server)]
    }
}

/// Build the shared Pi/OMP model entry base (`id`, optional `name`, `input`, clamped `contextWindow`/`maxTokens`).
pub fn build_pi_family_model_base(
    m: &ResolvedModel,
    default_output_cap: u64,
) -> Map<String, Value> {
    let mut item = Map::new();
    item.insert("id".into(), json!(m.id));
    if m.label != m.id {
        item.insert("name".into(), json!(m.label));
    }
    let input = if m.supports_images == Some(false) {
        json!(["text"])
    } else {
        json!(["text", "image"])
    };
    item.insert("input".into(), input);
    let (ctx, out) = clamp_token_limits(m.max_tokens, m.max_output_tokens, default_output_cap);
    if let Some(c) = ctx {
        item.insert("contextWindow".into(), json!(c));
    }
    if let Some(o) = out {
        item.insert("maxTokens".into(), json!(o));
    }
    item
}

/// Strip JSONC comments (`//`, `/* ... */`) and trailing commas outside string literals.
fn strip_jsonc(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut no_comments = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let ch = raw[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if in_string {
            no_comments.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += ch_len;
            continue;
        }
        if ch == '"' {
            in_string = true;
            no_comments.push('"');
            i += 1;
            continue;
        }
        if raw[i..].starts_with("//") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if raw[i..].starts_with("/*") {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        no_comments.push(ch);
        i += ch_len;
    }

    let stripped = no_comments.as_str();
    let sbytes = stripped.as_bytes();
    let mut out = String::with_capacity(stripped.len());
    let mut j = 0usize;
    in_string = false;
    escaped = false;
    while j < sbytes.len() {
        let ch = stripped[j..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            j += ch_len;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push('"');
            j += 1;
            continue;
        }
        if ch == ',' {
            let mut k = j + 1;
            while k < sbytes.len() && sbytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < sbytes.len() && matches!(sbytes[k], b'}' | b']') {
                j += 1;
                continue;
            }
        }
        out.push(ch);
        j += ch_len;
    }
    out
}

fn push_mcp_map_keys(out: &mut BTreeSet<String>, val: Option<&Value>, skip_servers_key: bool) {
    let Some(map) = val.and_then(Value::as_object) else {
        return;
    };
    for (name, entry) in map {
        if name.eq_ignore_ascii_case("zenpie") || (skip_servers_key && name == "servers") {
            continue;
        }
        if entry.is_object() && !name.trim().is_empty() {
            out.insert(name.clone());
        }
    }
}

fn unquote_toml_ident(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        return t[1..t.len() - 1].to_string();
    }
    t.to_string()
}

fn parse_toml_header_server(header: &str) -> Option<String> {
    let rest = header.strip_prefix("mcp_servers")?.trim_start();
    let rest = rest.strip_prefix('.')?.trim_start();
    if rest.is_empty() {
        return None;
    }
    let name = if let Some(q @ ('"' | '\'')) = rest.chars().next() {
        let inner = &rest[1..];
        let end = inner.find(q)?;
        inner[..end].to_string()
    } else {
        let seg = rest.split('.').next()?.trim();
        unquote_toml_ident(seg)
    };
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("zenpie") {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 解析 JSON / JSONC 文本（自动去除 `//`、`/* ... */` 注释与尾逗号）。
pub fn parse_jsonc(raw: &str) -> Option<Value> {
    let clean = strip_jsonc(raw);
    serde_json::from_str::<Value>(&clean).ok()
}

/// Extract non-`zenpie` private MCP server names from a native JSONC or TOML config file.
pub fn extract_private_mcp_servers(format: &str, raw: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    match format.trim().to_ascii_lowercase().as_str() {
        "json" | "jsonc" => {
            let Some(doc) = parse_jsonc(raw) else {
                return Vec::new();
            };
            push_mcp_map_keys(&mut out, doc.get("mcpServers"), false);
            push_mcp_map_keys(&mut out, doc.get("context_servers"), false);
            if let Some(mcp) = doc.get("mcp") {
                push_mcp_map_keys(&mut out, mcp.get("servers"), false);
                push_mcp_map_keys(&mut out, Some(mcp), true);
            }
        }
        "toml" => {
            for line in raw.lines() {
                let trimmed = line.trim();
                if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
                    continue;
                }
                let Some(end) = trimmed.rfind(']') else {
                    continue;
                };
                let after = trimmed[end + 1..].trim();
                if !after.is_empty() && !after.starts_with('#') {
                    continue;
                }
                let header = trimmed[1..end].trim();
                if let Some(name) = parse_toml_header_server(header) {
                    out.insert(name);
                }
            }
        }
        _ => {}
    }
    out.into_iter().collect()
}
