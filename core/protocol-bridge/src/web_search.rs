//! First-class WebSearch Canonical IR, line-buffered URL citation matcher (`LineCiter`),
//! emulation stand-in tool helpers, and synthetic search history replay sanitization.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};

use crate::ir::{CanonicalTool, ProtocolKind};

/// Prefix for synthetic server tool IDs minted by ZenPie's WebSearch emulation loop.
///
/// Distinct from Anthropic's native `srvtoolu_01...` base62 IDs so multi-turn history replay
/// can strip synthetic blocks cleanly without touching genuine upstream server tool turns.
pub const SYNTHETIC_SEARCH_ID_PREFIX: &str = "srvtoolu_zp_";

/// Default stand-in function tool name injected in `web_search_mode = "emulate"`.
pub const STANDIN_SEARCH_TOOL_NAME: &str = "web_search";

/// Fallback stand-in function tool name when the client already defines a `web_search` function tool.
pub const STANDIN_SEARCH_TOOL_FALLBACK_NAME: &str = "zenpie_web_search";

/// Maximum character length for Anthropic `web_search_result_location.cited_text`.
pub const MAX_CITED_TEXT_CHARS: usize = 150;

/// Approximate geographic user location attached to native web search tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CanonicalUserLocation {
    pub city: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
    pub timezone: Option<String>,
}

impl CanonicalUserLocation {
    pub fn is_empty(&self) -> bool {
        self.city.is_none()
            && self.region.is_none()
            && self.country.is_none()
            && self.timezone.is_none()
    }

    /// Parse flat Anthropic/Responses `user_location` OR nested OpenAI Chat `user_location.approximate`.
    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let src = obj
            .get("approximate")
            .and_then(Value::as_object)
            .unwrap_or(obj);
        let pick = |k: &str| {
            src.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let loc = Self {
            city: pick("city"),
            region: pick("region"),
            country: pick("country"),
            timezone: pick("timezone"),
        };
        (!loc.is_empty()).then_some(loc)
    }

    /// Encode as flat `{"type": "approximate", ...}` (Anthropic Messages & OpenAI Responses).
    pub fn to_flat_json(&self, include_timezone: bool) -> Value {
        let mut obj = Map::new();
        obj.insert("type".into(), json!("approximate"));
        if let Some(c) = &self.city {
            obj.insert("city".into(), json!(c));
        }
        if let Some(r) = &self.region {
            obj.insert("region".into(), json!(r));
        }
        if let Some(c) = &self.country {
            obj.insert("country".into(), json!(c));
        }
        if include_timezone && let Some(tz) = &self.timezone {
            obj.insert("timezone".into(), json!(tz));
        }
        Value::Object(obj)
    }

    /// Encode as nested `{"type": "approximate", "approximate": {...}}` (OpenAI Chat Completions).
    pub fn to_chat_json(&self) -> Value {
        let mut inner = Map::new();
        if let Some(c) = &self.city {
            inner.insert("city".into(), json!(c));
        }
        if let Some(r) = &self.region {
            inner.insert("region".into(), json!(r));
        }
        if let Some(c) = &self.country {
            inner.insert("country".into(), json!(c));
        }
        if let Some(tz) = &self.timezone {
            inner.insert("timezone".into(), json!(tz));
        }
        json!({
            "type": "approximate",
            "approximate": Value::Object(inner),
        })
    }
}

/// First-class canonical representation of a native web-search tool declaration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CanonicalWebSearch {
    /// Original protocol tool type/version (e.g. `web_search_20250305`, `web_search`, `google_search`).
    pub raw_version: Option<String>,
    pub max_uses: Option<u64>,
    pub allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub search_context_size: Option<String>,
    pub external_web_access: Option<bool>,
    pub user_location: Option<CanonicalUserLocation>,
}

impl CanonicalWebSearch {
    pub fn warning_name(&self) -> &str {
        self.raw_version
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("web_search")
    }

    pub fn to_meta_json(&self) -> Value {
        let mut obj = Map::new();
        if let Some(v) = &self.raw_version {
            obj.insert("raw_version".into(), json!(v));
        }
        if let Some(m) = self.max_uses {
            obj.insert("max_uses".into(), json!(m));
        }
        if !self.allowed_domains.is_empty() {
            obj.insert("allowed_domains".into(), json!(self.allowed_domains));
        }
        if !self.blocked_domains.is_empty() {
            obj.insert("blocked_domains".into(), json!(self.blocked_domains));
        }
        if let Some(s) = &self.search_context_size {
            obj.insert("search_context_size".into(), json!(s));
        }
        if let Some(e) = self.external_web_access {
            obj.insert("external_web_access".into(), json!(e));
        }
        if let Some(loc) = &self.user_location
            && !loc.is_empty()
        {
            obj.insert("user_location".into(), loc.to_flat_json(true));
        }
        Value::Object(obj)
    }

    pub fn from_meta_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        Some(Self {
            raw_version: obj
                .get("raw_version")
                .and_then(Value::as_str)
                .map(str::to_string),
            max_uses: obj.get("max_uses").and_then(Value::as_u64),
            allowed_domains: parse_string_list(obj.get("allowed_domains")),
            blocked_domains: parse_string_list(obj.get("blocked_domains")),
            search_context_size: obj
                .get("search_context_size")
                .and_then(Value::as_str)
                .map(str::to_string),
            external_web_access: obj.get("external_web_access").and_then(Value::as_bool),
            user_location: obj
                .get("user_location")
                .and_then(CanonicalUserLocation::from_json),
        })
    }
}

/// Normalized single web search result entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CanonicalSearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub page_age: Option<String>,
}

impl CanonicalSearchHit {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("title".into(), json!(self.title));
        obj.insert("url".into(), json!(self.url));
        obj.insert("snippet".into(), json!(self.snippet));
        if let Some(pa) = &self.page_age {
            obj.insert("page_age".into(), json!(pa));
        }
        Value::Object(obj)
    }

    pub fn from_json(v: &Value) -> Self {
        Self {
            title: v
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            url: v
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            snippet: v
                .get("snippet")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            page_age: v
                .get("page_age")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }
}

/// Normalized inline URL citation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CanonicalCitation {
    pub url: String,
    pub title: Option<String>,
    pub cited_text: String,
    pub start_index: Option<usize>,
    pub end_index: Option<usize>,
}

/// Target web search translation mode passed by host via `req_ctx.web_search_mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WebSearchMode {
    /// Translate native web search bidirectionally to target protocol's native tool syntax.
    #[default]
    Native,
    /// Strip native web search and inject a collision-safe stand-in function tool for host emulation.
    Emulate,
    /// Strip native web search with lossy warning (or 400 in strict mode).
    Drop,
}

impl WebSearchMode {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("emulate") => Self::Emulate,
            Some("drop" | "off" | "strip") => Self::Drop,
            _ => Self::Native,
        }
    }
}

/// Upstream provider quirks passed by host via `req_ctx.web_search_quirks`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebSearchQuirks {
    /// Omit `include: ["web_search_call.action.sources"]` on Responses (e.g. `api.x.ai`).
    pub omit_include_sources: bool,
    /// Volcengine Ark Responses: emit minimal `{"type":"web_search"}` tool (strip `filters`,
    /// `search_context_size`, `external_web_access`, `user_location.timezone`) and omit sources include.
    pub ark_minimal_tool: bool,
    /// OpenRouter Chat Completions: emit `plugins: [{"id":"web"}]` instead of `web_search_options`.
    pub openrouter_web_plugin: bool,
    /// DeepSeek Anthropic Messages: swap `web_search_20250305` on flash models to
    /// `deepseek_web_search` + `deepseek_read_url` and strip `output_config.effort`.
    pub deepseek_native_web_tools: bool,
}

impl WebSearchQuirks {
    pub fn from_ctx(ctx: &Value) -> Self {
        let mut q = Self::default();
        let Some(arr) = ctx.get("web_search_quirks").and_then(Value::as_array) else {
            return q;
        };
        for item in arr {
            let Some(tag) = item.as_str() else {
                continue;
            };
            match tag.trim().to_ascii_lowercase().as_str() {
                "omit_include_sources" => q.omit_include_sources = true,
                "ark_minimal_tool" => {
                    q.ark_minimal_tool = true;
                    q.omit_include_sources = true;
                }
                "openrouter_web_plugin" => q.openrouter_web_plugin = true,
                "deepseek_native_web_tools" => q.deepseek_native_web_tools = true,
                _ => {}
            }
        }
        q
    }
}

/// Whether `model` is a DeepSeek flash model that uses `deepseek_web_search` + `deepseek_read_url`
/// on Anthropic Messages (and drops `output_config.effort` to avoid degraded firing).
pub fn is_deepseek_flash_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    bare == "deepseek-flash"
        || bare.starts_with("deepseek-flash-")
        || bare.starts_with("deepseek-v4.1-flash")
        || bare.starts_with("deepseek-v4-flash")
}

/// Parse a JSON string array into deduplicated non-empty trimmed strings.
pub fn parse_string_list(v: Option<&Value>) -> Vec<String> {
    let Some(arr) = v.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty())
            && !out.iter().any(|existing: &String| existing == s)
        {
            out.push(s.to_string());
        }
    }
    out
}

/// Whether an Anthropic tool `type` string denotes a native web-search tool version.
pub fn is_anthropic_web_search_type(ty: &str) -> bool {
    matches!(
        ty,
        "web_search_20250305"
            | "web_search_20260209"
            | "web_search_20260318"
            | "deepseek_web_search"
    ) || ty.starts_with("web_search_")
}

/// Whether an OpenAI Responses tool `type` string denotes a native web-search tool version.
pub fn is_responses_web_search_type(ty: &str) -> bool {
    matches!(
        ty,
        "web_search"
            | "web_search_2025_08_26"
            | "web_search_preview"
            | "web_search_preview_2025_03_11"
    ) || ty.starts_with("web_search_")
}

/// Pick a collision-safe stand-in function tool name for emulated WebSearch.
pub fn pick_standin_search_tool_name(existing_tools: &[CanonicalTool]) -> String {
    let collides = |candidate: &str| existing_tools.iter().any(|t| t.name == candidate);
    if !collides(STANDIN_SEARCH_TOOL_NAME) {
        return STANDIN_SEARCH_TOOL_NAME.to_string();
    }
    if !collides(STANDIN_SEARCH_TOOL_FALLBACK_NAME) {
        return STANDIN_SEARCH_TOOL_FALLBACK_NAME.to_string();
    }
    for n in 2..=64 {
        let candidate = format!("{STANDIN_SEARCH_TOOL_FALLBACK_NAME}_{n}");
        if !collides(&candidate) {
            return candidate;
        }
    }
    STANDIN_SEARCH_TOOL_FALLBACK_NAME.to_string()
}

const STANDIN_SCHEMA_JSON: &str = r#"{"type":"object","properties":{"query":{"type":"string","description":"Search query to look up on the web."},"count":{"type":"integer","minimum":1,"maximum":20,"description":"Number of search results to return (1-20)."},"allowed_domains":{"type":"array","items":{"type":"string"},"description":"Optional list of domains to restrict results to."},"blocked_domains":{"type":"array","items":{"type":"string"},"description":"Optional list of domains to exclude from results."}},"required":["query"]}"#;

/// Cached stand-in web-search JSON Schema shared across cross-protocol and same-protocol emulation.
pub(crate) fn standin_search_tool_schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| serde_json::from_str(STANDIN_SCHEMA_JSON).unwrap_or(Value::Null))
}

/// Format the stand-in web-search tool description including optional domain filters.
pub(crate) fn standin_search_tool_description(
    allowed_domains: &[String],
    blocked_domains: &[String],
) -> String {
    let mut desc = String::from(
        "Search the web. Returns what the pages found say, with their URLs. Cite the URLs you use.",
    );
    if !allowed_domains.is_empty() {
        desc.push_str(" Allowed domains: ");
        desc.push_str(&allowed_domains.join(", "));
        desc.push('.');
    } else if !blocked_domains.is_empty() {
        desc.push_str(" Excluded domains: ");
        desc.push_str(&blocked_domains.join(", "));
        desc.push('.');
    }
    desc
}

/// Construct the canonical stand-in function tool injected when `web_search_mode == Emulate`.
pub fn build_standin_search_tool(name: String, cfg: &CanonicalWebSearch) -> CanonicalTool {
    CanonicalTool {
        name,
        description: Some(standin_search_tool_description(
            &cfg.allowed_domains,
            &cfg.blocked_domains,
        )),
        parameters: standin_search_tool_schema().clone(),
        strict: None,
        responses_shape: None,
    }
}

/// Parse raw MCP/tool search output (JSON `{results:[...]}` or MCP `CallToolResult` or Markdown/text)
/// into structured `CanonicalSearchHit` entries so the host does not need ad-hoc search parsers.
#[inline(never)]
pub fn parse_raw_search_tool_result(raw: &Value) -> Vec<CanonicalSearchHit> {
    if let Some(arr) = raw.get("results").and_then(Value::as_array) {
        return parse_hits_array(arr);
    }
    if let Some(arr) = raw.as_array() {
        return parse_hits_array(arr);
    }
    let text = if let Some(s) = raw.as_str() {
        s.to_string()
    } else if let Some(content) = raw.get("content").and_then(Value::as_array) {
        content
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        return Vec::new();
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
    {
        let hits = if let Some(arr) = parsed.get("results").and_then(Value::as_array) {
            parse_hits_array(arr)
        } else if let Some(arr) = parsed.as_array() {
            parse_hits_array(arr)
        } else {
            Vec::new()
        };
        if !hits.is_empty() {
            return hits;
        }
    }
    parse_text_search_hits(trimmed)
}

fn parse_hits_array(arr: &[Value]) -> Vec<CanonicalSearchHit> {
    let mut hits = Vec::new();
    let mut seen = BTreeSet::new();
    for item in arr {
        let hit = CanonicalSearchHit::from_json(item);
        let url = hit.url.trim();
        if !url.is_empty() && seen.insert(canonical_url_key(url)) {
            hits.push(hit);
        }
    }
    hits
}

fn parse_text_search_hits(text: &str) -> Vec<CanonicalSearchHit> {
    let mut hits = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cur_title = String::new();
    let mut cur_url = String::new();
    let mut cur_snippet = String::new();

    let flush_cur = |hits: &mut Vec<CanonicalSearchHit>,
                     seen: &mut BTreeSet<String>,
                     title: &mut String,
                     url: &mut String,
                     snippet: &mut String| {
        let u = url.trim();
        if !u.is_empty() && seen.insert(canonical_url_key(u)) {
            hits.push(CanonicalSearchHit {
                title: std::mem::take(title),
                url: u.to_string(),
                snippet: std::mem::take(snippet),
                page_age: None,
            });
        } else {
            title.clear();
            snippet.clear();
        }
        url.clear();
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush_cur(
                &mut hits,
                &mut seen,
                &mut cur_title,
                &mut cur_url,
                &mut cur_snippet,
            );
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = strip_ci_prefix(line, &lower, "title:") {
            flush_cur(
                &mut hits,
                &mut seen,
                &mut cur_title,
                &mut cur_url,
                &mut cur_snippet,
            );
            cur_title = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = strip_ci_prefix(line, &lower, "url:") {
            cur_url = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = strip_ci_prefix(line, &lower, "snippet:") {
            cur_snippet = rest.trim().to_string();
            continue;
        }
        // Markdown `[title](https://...)`
        if let Some((title, url)) = extract_markdown_link(line)
            && seen.insert(canonical_url_key(url))
        {
            hits.push(CanonicalSearchHit {
                title: title.to_string(),
                url: url.to_string(),
                snippet: String::new(),
                page_age: None,
            });
        }
    }
    flush_cur(
        &mut hits,
        &mut seen,
        &mut cur_title,
        &mut cur_url,
        &mut cur_snippet,
    );
    hits
}

fn strip_ci_prefix<'a>(line: &'a str, lower: &str, prefix: &str) -> Option<&'a str> {
    lower.starts_with(prefix).then(|| &line[prefix.len()..])
}

fn extract_markdown_link(line: &str) -> Option<(&str, &str)> {
    let open_b = line.find('[')?;
    let close_b = line[open_b + 1..].find("](")? + open_b + 1;
    let url_start = close_b + 2;
    let close_p = line[url_start..].find(')')? + url_start;
    let title = line[open_b + 1..close_b].trim();
    let url = line[url_start..close_p].trim();
    (url.starts_with("http://") || url.starts_with("https://")).then_some((title, url))
}

/// Whether a server tool / tool call ID was synthetically minted by ZenPie's WebSearch emulation.
pub fn is_synthetic_search_id(id: &str) -> bool {
    id.starts_with(SYNTHETIC_SEARCH_ID_PREFIX) || id.starts_with("ws_zp_")
}

/// Strip ZenPie's synthetic WebSearch cards (`srvtoolu_zp_*` / `ws_zp_*`) from inbound request
/// conversation history before forwarding to native upstreams (`ownCardsOut` + `withoutSearchCalls`).
///
/// Handles:
/// - Anthropic `messages[]`: removes `server_tool_use`, `web_search_tool_result`,
///   `web_fetch_tool_result`, AND client-rewritten `tool_use`/`tool_result` blocks carrying
///   synthetic `srvtoolu_zp_*` IDs; strips synthetic `citations` with empty `encrypted_index`
///   from `text` blocks; drops messages whose content becomes empty.
/// - OpenAI Responses `input[]`: removes synthetic `web_search_call` items (`ws_zp_*` / `srvtoolu_zp_*`)
///   and synthetic `function_call`/`function_call_output` pairs if any carry `srvtoolu_zp_*`.
#[inline(never)]
pub fn sanitize_synthetic_search_history(proto: ProtocolKind, body: &mut Value) -> bool {
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    match proto {
        ProtocolKind::Anthropic => {
            let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) else {
                return false;
            };
            let mut stripped_ids: BTreeSet<String> = BTreeSet::new();
            for msg in messages.iter() {
                if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                    for b in blocks {
                        let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
                        if matches!(ty, "server_tool_use" | "tool_use")
                            && let Some(id) = b.get("id").and_then(Value::as_str)
                            && is_synthetic_search_id(id)
                        {
                            stripped_ids.insert(id.to_string());
                        }
                        if matches!(
                            ty,
                            "web_search_tool_result" | "web_fetch_tool_result" | "tool_result"
                        ) && let Some(tid) = b.get("tool_use_id").and_then(Value::as_str)
                            && is_synthetic_search_id(tid)
                        {
                            stripped_ids.insert(tid.to_string());
                        }
                    }
                }
            }
            if stripped_ids.is_empty() {
                // Still strip synthetic empty-encrypted_index citations if present.
                for msg in messages.iter_mut() {
                    if strip_synthetic_citations_in_message(msg) {
                        changed = true;
                    }
                }
                return changed;
            }
            let before_msgs = messages.len();
            messages.retain_mut(|msg| {
                if strip_synthetic_citations_in_message(msg) {
                    changed = true;
                }
                let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                    return true;
                };
                let orig_len = blocks.len();
                blocks.retain(|b| {
                    let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
                    match ty {
                        "server_tool_use" | "tool_use" => !b
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| stripped_ids.contains(id)),
                        "web_search_tool_result" | "web_fetch_tool_result" | "tool_result" => !b
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| stripped_ids.contains(id)),
                        _ => true,
                    }
                });
                if blocks.len() != orig_len {
                    changed = true;
                }
                !(orig_len > 0 && blocks.is_empty())
            });
            if messages.len() != before_msgs {
                changed = true;
            }
        }
        ProtocolKind::OpenAiResponses => {
            if let Some(items) = obj.get_mut("input").and_then(Value::as_array_mut) {
                let before = items.len();
                items.retain(|item| {
                    let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                    match ty {
                        "web_search_call" => !item
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(is_synthetic_search_id),
                        "function_call" | "function_call_output" => !item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .is_some_and(is_synthetic_search_id),
                        _ => true,
                    }
                });
                if items.len() != before {
                    changed = true;
                }
            }
        }
        ProtocolKind::OpenAiChat | ProtocolKind::Gemini => {}
    }
    changed
}

#[inline(never)]
fn strip_synthetic_citations_in_message(msg: &mut Value) -> bool {
    let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for b in blocks.iter_mut() {
        let Some(bobj) = b.as_object_mut() else {
            continue;
        };
        if bobj.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let remove_field =
            if let Some(cits) = bobj.get_mut("citations").and_then(Value::as_array_mut) {
                let before = cits.len();
                cits.retain(|c| {
                    !(c.get("type").and_then(Value::as_str) == Some("web_search_result_location")
                        && c.get("encrypted_index")
                            .and_then(Value::as_str)
                            .is_some_and(str::is_empty))
                });
                if cits.len() != before {
                    changed = true;
                }
                cits.is_empty()
            } else {
                false
            };
        if remove_field {
            bobj.remove("citations");
            changed = true;
        }
    }
    changed
}

/// Clip `text` to at most `max_chars` Unicode scalar values.
pub fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}

/// Normalize a URL string for citation matching (lowercase scheme/host, ignore `http` vs `https`,
/// strip fragment and trailing `/`).
pub fn canonical_url_key(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let without_frag = without_scheme
        .split_once('#')
        .map_or(without_scheme, |(head, _)| head);
    let trimmed_slash = without_frag.trim_end_matches('/');
    if let Some((host, rest)) = trimmed_slash.split_once('/') {
        format!("{}/{}", host.to_ascii_lowercase(), rest)
    } else {
        trimmed_slash.to_ascii_lowercase()
    }
}

/// Line-buffered URL citation matcher modeled on `yetone/magpie/internal/gateway/search_cite.go`.
///
/// - When no search hits have been armed, passes text straight through with zero buffering.
/// - Once armed with search hits, buffers text until newline (`\n`) so each line can be matched
///   against returned hit URLs and emitted alongside structured `CanonicalCitation` records.
#[derive(Debug, Default, Clone)]
pub struct LineCiter {
    hits: Vec<CanonicalSearchHit>,
    indexed: Vec<(String, String)>,
    pending: String,
    offset: usize,
}

impl LineCiter {
    pub fn from_state(hits: Vec<CanonicalSearchHit>, pending: String, offset: usize) -> Self {
        let indexed = hits
            .iter()
            .map(|h| {
                let trimmed = h.url.trim();
                (
                    canonical_url_key(trimmed),
                    trimmed.trim_end_matches('/').to_ascii_lowercase(),
                )
            })
            .collect();
        Self {
            hits,
            indexed,
            pending,
            offset,
        }
    }

    pub fn is_armed(&self) -> bool {
        !self.hits.is_empty()
    }

    pub fn arm(&mut self, hits: &[CanonicalSearchHit]) {
        for hit in hits {
            let trimmed = hit.url.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = canonical_url_key(trimmed);
            if !self.indexed.iter().any(|(existing, _)| *existing == key) {
                let needle_exact = trimmed.trim_end_matches('/').to_ascii_lowercase();
                self.hits.push(hit.clone());
                self.indexed.push((key, needle_exact));
            }
        }
    }

    pub fn hits(&self) -> &[CanonicalSearchHit] {
        &self.hits
    }

    pub fn pending(&self) -> &str {
        &self.pending
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn to_json(&self) -> Value {
        json!({
            "hits": self.hits.iter().map(CanonicalSearchHit::to_json).collect::<Vec<_>>(),
            "pending": self.pending,
            "offset": self.offset,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let hits = v
            .get("hits")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(CanonicalSearchHit::from_json).collect())
            .unwrap_or_default();
        let pending = v
            .get("pending")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let offset = v.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        Self::from_state(hits, pending, offset)
    }

    /// Feed incremental text and return zero or more `(chunk_text, citations_for_chunk)` slices.
    pub fn feed(&mut self, delta: &str) -> Vec<(String, Vec<CanonicalCitation>)> {
        if delta.is_empty() {
            return Vec::new();
        }
        if !self.is_armed() {
            self.offset += delta.len();
            return vec![(delta.to_string(), Vec::new())];
        }
        self.pending.push_str(delta);
        let mut out = Vec::new();
        let mut cursor = 0usize;
        while let Some(rel) = self.pending[cursor..].find('\n') {
            let end = cursor + rel + 1;
            let line = &self.pending[cursor..end];
            let cits = self.match_line(line, self.offset);
            self.offset += line.len();
            out.push((line.to_string(), cits));
            cursor = end;
        }
        if cursor > 0 {
            self.pending.drain(..cursor);
        }
        out
    }

    /// Flush any remaining buffered partial line on block stop or stream finish.
    pub fn flush(&mut self) -> Option<(String, Vec<CanonicalCitation>)> {
        if self.pending.is_empty() {
            return None;
        }
        let line = std::mem::take(&mut self.pending);
        let cits = self.match_line(&line, self.offset);
        self.offset += line.len();
        Some((line, cits))
    }

    #[inline(never)]
    fn match_line(&self, line: &str, base_offset: usize) -> Vec<CanonicalCitation> {
        if line.trim().is_empty() || self.hits.is_empty() {
            return Vec::new();
        }
        let lower_line = line.to_ascii_lowercase();
        let mut matched = Vec::new();
        let mut seen_urls = BTreeSet::new();
        for (hit, (key, needle_exact)) in self.hits.iter().zip(self.indexed.iter()) {
            let url_trim = hit.url.trim();
            if url_trim.is_empty() {
                continue;
            }
            let found_pos = lower_line
                .find(needle_exact.as_str())
                .or_else(|| lower_line.find(key.as_str()));
            if let Some(pos) = found_pos
                && seen_urls.insert(key.as_str())
            {
                let cited = clip_chars(line.trim(), MAX_CITED_TEXT_CHARS);
                let match_len = if lower_line[pos..].starts_with(needle_exact.as_str()) {
                    needle_exact.len()
                } else {
                    key.len().min(line.len().saturating_sub(pos))
                };
                matched.push(CanonicalCitation {
                    url: url_trim.to_string(),
                    title: (!hit.title.trim().is_empty()).then(|| hit.title.trim().to_string()),
                    cited_text: cited,
                    start_index: Some(base_offset + pos),
                    end_index: Some(base_offset + pos + match_len),
                });
            }
        }
        matched
    }
}

/// Match citations across a complete non-streaming text block against known search hits.
pub fn match_text_citations(text: &str, hits: &[CanonicalSearchHit]) -> Vec<CanonicalCitation> {
    if hits.is_empty() || text.trim().is_empty() {
        return Vec::new();
    }
    let mut citer = LineCiter::default();
    citer.arm(hits);
    let mut all = Vec::new();
    for (_, cits) in citer.feed(text) {
        all.extend(cits);
    }
    if let Some((_, cits)) = citer.flush() {
        all.extend(cits);
    }
    all
}

#[cfg(test)]
mod tests;
