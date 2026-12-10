//! First-class WebSearch Canonical IR, line-buffered URL citation matcher (`LineCiter`),
//! emulation stand-in tool helpers, and synthetic search history replay sanitization.

use std::collections::BTreeSet;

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

/// Construct the canonical stand-in function tool injected when `web_search_mode == Emulate`.
pub fn build_standin_search_tool(name: String, cfg: &CanonicalWebSearch) -> CanonicalTool {
    let mut desc = String::from(
        "Search the web. Returns what the pages found say, with their URLs. Cite the URLs you use.",
    );
    if !cfg.allowed_domains.is_empty() {
        desc.push_str(" Allowed domains: ");
        desc.push_str(&cfg.allowed_domains.join(", "));
        desc.push('.');
    } else if !cfg.blocked_domains.is_empty() {
        desc.push_str(" Excluded domains: ");
        desc.push_str(&cfg.blocked_domains.join(", "));
        desc.push('.');
    }
    CanonicalTool {
        name,
        description: Some(desc),
        parameters: json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Search query to look up on the web."
                },
                "count": {
                    "type": "integer",
                    "description": "Number of search results to return (1-20)."
                },
                "allowed_domains": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of domains to restrict results to."
                },
                "blocked_domains": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of domains to exclude from results."
                }
            },
            "required": ["query"]
        }),
        strict: None,
        responses_shape: None,
    }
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
pub fn sanitize_synthetic_search_history(proto: ProtocolKind, body: &mut Value) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    match proto {
        ProtocolKind::Anthropic => {
            let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) else {
                return;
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
                    strip_synthetic_citations_in_message(msg);
                }
                return;
            }
            messages.retain_mut(|msg| {
                strip_synthetic_citations_in_message(msg);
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
                !(orig_len > 0 && blocks.is_empty())
            });
        }
        ProtocolKind::OpenAiResponses => {
            if let Some(items) = obj.get_mut("input").and_then(Value::as_array_mut) {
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
            }
        }
        ProtocolKind::OpenAiChat | ProtocolKind::Gemini => {}
    }
}

fn strip_synthetic_citations_in_message(msg: &mut Value) {
    let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for b in blocks.iter_mut() {
        let Some(bobj) = b.as_object_mut() else {
            continue;
        };
        if bobj.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let remove_field =
            if let Some(cits) = bobj.get_mut("citations").and_then(Value::as_array_mut) {
                cits.retain(|c| {
                    !(c.get("type").and_then(Value::as_str) == Some("web_search_result_location")
                        && c.get("encrypted_index")
                            .and_then(Value::as_str)
                            .is_some_and(str::is_empty))
                });
                cits.is_empty()
            } else {
                false
            };
        if remove_field {
            bobj.remove("citations");
        }
    }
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
    pending: String,
    offset: usize,
}

impl LineCiter {
    pub fn is_armed(&self) -> bool {
        !self.hits.is_empty()
    }

    pub fn arm(&mut self, hits: &[CanonicalSearchHit]) {
        for hit in hits {
            if hit.url.trim().is_empty() {
                continue;
            }
            let key = canonical_url_key(&hit.url);
            if !self
                .hits
                .iter()
                .any(|existing| canonical_url_key(&existing.url) == key)
            {
                self.hits.push(hit.clone());
            }
        }
    }

    pub fn hits(&self) -> &[CanonicalSearchHit] {
        &self.hits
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
        while let Some(nl) = self.pending.find('\n') {
            let line: String = self.pending.drain(..=nl).collect();
            let cits = self.match_line(&line, self.offset);
            self.offset += line.len();
            out.push((line, cits));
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

    fn match_line(&self, line: &str, base_offset: usize) -> Vec<CanonicalCitation> {
        if line.trim().is_empty() || self.hits.is_empty() {
            return Vec::new();
        }
        let lower_line = line.to_ascii_lowercase();
        let mut matched = Vec::new();
        let mut seen_urls = BTreeSet::new();
        for hit in &self.hits {
            let url_trim = hit.url.trim();
            if url_trim.is_empty() {
                continue;
            }
            let key = canonical_url_key(url_trim);
            let needle_exact = url_trim.trim_end_matches('/').to_ascii_lowercase();
            let found_pos = lower_line
                .find(&needle_exact)
                .or_else(|| lower_line.find(&key));
            if let Some(pos) = found_pos
                && seen_urls.insert(key)
            {
                let cited = clip_chars(line.trim(), MAX_CITED_TEXT_CHARS);
                let match_len = if lower_line[pos..].starts_with(&needle_exact) {
                    needle_exact.len()
                } else {
                    url_trim.len().min(line.len().saturating_sub(pos))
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
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        ir::{CanonicalStreamEvent, FinishReason, ProtocolKind, RequestMeta},
        translate_request_pure, translate_response_non_stream_pure, translate_response_stream_pure,
    };

    #[test]
    fn cross_protocol_native_web_search_all_four_protocols() {
        let anth_req = serde_json::to_vec(&json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 512,
            "messages": [{"role": "user", "content": "latest rust release"}],
            "tools": [{
                "type": "web_search_20250305",
                "name": "web_search",
                "max_uses": 3,
                "allowed_domains": ["rust-lang.org"],
                "user_location": {
                    "type": "approximate",
                    "city": "Tokyo",
                    "country": "JP",
                    "timezone": "Asia/Tokyo"
                }
            }]
        }))
        .unwrap();

        // 1. Anthropic -> OpenAI Responses (default includes sources)
        let out_resp = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "openai_responses",
                "inbound_model": "claude-sonnet-4-6",
                "upstream_model": "gpt-5.2"
            }),
            &json!([]),
            &anth_req,
        )
        .unwrap();
        let resp_body: Value = serde_json::from_slice(&out_resp.body).unwrap();
        assert_eq!(resp_body["tools"][0]["type"], "web_search");
        assert_eq!(
            resp_body["tools"][0]["filters"]["allowed_domains"],
            json!(["rust-lang.org"])
        );
        assert_eq!(resp_body["tools"][0]["user_location"]["city"], "Tokyo");
        assert!(
            resp_body["include"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "web_search_call.action.sources")
        );

        // 2. Anthropic -> OpenAI Responses with xAI quirk (`omit_include_sources`)
        let out_xai = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "openai_responses",
                "inbound_model": "claude-sonnet-4-6",
                "upstream_model": "grok-4",
                "web_search_quirks": ["omit_include_sources"]
            }),
            &json!([]),
            &anth_req,
        )
        .unwrap();
        let xai_body: Value = serde_json::from_slice(&out_xai.body).unwrap();
        assert_eq!(xai_body["tools"][0]["type"], "web_search");
        assert!(xai_body.get("include").is_none());

        // 3. Anthropic -> OpenAI Responses with Volcengine Ark quirk (`ark_minimal_tool`)
        let out_ark = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "openai_responses",
                "inbound_model": "claude-sonnet-4-6",
                "upstream_model": "doubao-seed-2.0",
                "web_search_quirks": ["ark_minimal_tool"]
            }),
            &json!([]),
            &anth_req,
        )
        .unwrap();
        let ark_body: Value = serde_json::from_slice(&out_ark.body).unwrap();
        assert_eq!(ark_body["tools"][0]["type"], "web_search");
        assert!(ark_body["tools"][0].get("filters").is_none());
        assert!(
            ark_body["tools"][0]["user_location"]
                .get("timezone")
                .is_none()
        );
        assert!(ark_body.get("include").is_none());

        // 4. Anthropic -> OpenAI Chat (standard web_search_options w/ nested approximate)
        let out_chat = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "openai_chat",
                "inbound_model": "claude-sonnet-4-6",
                "upstream_model": "gpt-4o-search-preview"
            }),
            &json!([]),
            &anth_req,
        )
        .unwrap();
        let chat_body: Value = serde_json::from_slice(&out_chat.body).unwrap();
        assert_eq!(
            chat_body["web_search_options"]["user_location"]["approximate"]["city"],
            "Tokyo"
        );

        // 5. Anthropic -> OpenAI Chat with OpenRouter quirk (`openrouter_web_plugin`)
        let out_or = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "openai_chat",
                "inbound_model": "claude-sonnet-4-6",
                "upstream_model": "openai/gpt-4o",
                "web_search_quirks": ["openrouter_web_plugin"]
            }),
            &json!([]),
            &anth_req,
        )
        .unwrap();
        let or_body: Value = serde_json::from_slice(&out_or.body).unwrap();
        assert_eq!(or_body["plugins"][0]["id"], "web");
        assert!(or_body.get("web_search_options").is_none());

        // 6. Anthropic -> Gemini (no function tools -> emits googleSearch)
        let out_gm = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "gemini",
                "inbound_model": "claude-sonnet-4-6",
                "upstream_model": "gemini-2.5-pro"
            }),
            &json!([]),
            &anth_req,
        )
        .unwrap();
        let gm_body: Value = serde_json::from_slice(&out_gm.body).unwrap();
        assert_eq!(gm_body["tools"], json!([{"googleSearch": {}}]));

        // 7. Anthropic + function tools -> Gemini (must NOT mix googleSearch with functionDeclarations)
        let anth_mixed = serde_json::to_vec(&json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 512,
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "web_search_20250305", "name": "web_search"},
                {"name": "read_file", "input_schema": {"type": "object", "properties": {"p": {"type": "string"}}}}
            ]
        }))
        .unwrap();
        let out_gm_mixed = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "gemini",
                "inbound_model": "claude-sonnet-4-6",
                "upstream_model": "gemini-2.5-pro"
            }),
            &json!([]),
            &anth_mixed,
        )
        .unwrap();
        let gm_mixed_body: Value = serde_json::from_slice(&out_gm_mixed.body).unwrap();
        assert!(
            gm_mixed_body["tools"][0]
                .get("functionDeclarations")
                .is_some()
        );
        assert!(gm_mixed_body["tools"][0].get("googleSearch").is_none());
        assert!(
            out_gm_mixed
                .warnings
                .iter()
                .any(|w| w == "dropped:hosted_tool:google_search_with_functions")
        );
    }

    #[test]
    fn deepseek_flash_quirk_swaps_tools_and_strips_effort() {
        let req = serde_json::to_vec(&json!({
            "model": "deepseek-v4.1-flash",
            "max_tokens": 1024,
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "high"},
            "messages": [{"role": "user", "content": "search news"}],
            "tools": [{"type": "web_search_20250305", "name": "web_search"}]
        }))
        .unwrap();
        let out = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "anthropic",
                "inbound_model": "deepseek-v4.1-flash",
                "upstream_model": "deepseek-v4.1-flash",
                "web_search_mode": "native",
                "web_search_quirks": ["deepseek_native_web_tools"]
            }),
            &json!([]),
            &req,
        )
        .unwrap();
        let body: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(body["tools"][0]["type"], "deepseek_web_search");
        assert_eq!(body["tools"][1]["type"], "deepseek_read_url");
        assert!(body.pointer("/output_config/effort").is_none());
    }

    #[test]
    fn emulate_mode_works_same_protocol_and_handles_name_collision() {
        let req = serde_json::to_vec(&json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 256,
            "messages": [{"role": "user", "content": "latest news"}],
            "tools": [
                {"type": "web_search_20250305", "name": "web_search", "max_uses": 4, "allowed_domains": ["example.com"]},
                {"name": "web_search", "input_schema": {"type": "object", "properties": {"q": {"type": "string"}}}}
            ]
        }))
        .unwrap();
        let out = translate_request_pure(
            &json!({
                "from_protocol": "anthropic",
                "to_protocol": "anthropic",
                "inbound_model": "claude-sonnet-4-6",
                "upstream_model": "glm-5",
                "web_search_mode": "emulate"
            }),
            &json!([]),
            &req,
        )
        .unwrap();
        let body: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(out.meta["emulated_search_tool"], "zenpie_web_search");
        assert_eq!(out.meta["emulated_search_config"]["max_uses"], 4);
        assert_eq!(
            out.meta["emulated_search_config"]["allowed_domains"],
            json!(["example.com"])
        );
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert!(tools.iter().any(|t| t["name"] == "zenpie_web_search"));
        assert!(
            !tools
                .iter()
                .any(|t| t.get("type") == Some(&json!("web_search_20250305")))
        );
    }

    #[test]
    fn synthetic_history_sanitization_strips_own_cards_and_client_rewrites() {
        let mut anth = json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 100,
            "messages": [
                {"role": "user", "content": "hello"},
                {
                    "role": "assistant",
                    "content": [
                        {"type": "server_tool_use", "id": "srvtoolu_zp_abc123", "name": "web_search", "input": {"query": "rust"}},
                        {"type": "web_search_tool_result", "tool_use_id": "srvtoolu_zp_abc123", "content": []},
                        {"type": "server_tool_use", "id": "srvtoolu_01native99", "name": "web_search", "input": {"query": "real"}},
                        {"type": "text", "text": "answer", "citations": [
                            {"type": "web_search_result_location", "url": "https://a.test", "encrypted_index": "", "cited_text": "a"},
                            {"type": "web_search_result_location", "url": "https://b.test", "encrypted_index": "REAL_ENC", "cited_text": "b"}
                        ]}
                    ]
                },
                {
                    "role": "assistant",
                    "content": [
                        {"type": "tool_use", "id": "srvtoolu_zp_kelivo", "name": "web_search", "input": {"query": "x"}}
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "srvtoolu_zp_kelivo", "content": "res"}
                    ]
                },
                {"role": "user", "content": "follow up"}
            ]
        });
        sanitize_synthetic_search_history(ProtocolKind::Anthropic, &mut anth);
        let msgs = anth["messages"].as_array().unwrap();
        // Empty Kelivo synthetic turns were dropped cleanly, leaving user -> assistant -> user.
        assert_eq!(msgs.len(), 3);
        let blocks = msgs[1]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["id"], "srvtoolu_01native99");
        assert_eq!(blocks[1]["citations"].as_array().unwrap().len(), 1);
        assert_eq!(blocks[1]["citations"][0]["encrypted_index"], "REAL_ENC");
    }

    #[test]
    fn responses_web_search_sse_translates_to_anthropic_cards_and_citations() {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_ws1\",\"model\":\"gpt-5.2\"}}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"ws_1\",\"type\":\"web_search_call\",\"status\":\"completed\",\"action\":{\"type\":\"search\",\"query\":\"rust 1.90\",\"sources\":[{\"type\":\"url\",\"url\":\"https://blog.rust-lang.org/2026/rust\",\"title\":\"Rust Blog\"}]}}}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"output_index\":1,\"content_index\":0,\"delta\":\"See https://blog.rust-lang.org/2026/rust for details.\\n\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ws1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":20}}}\n\n"
        );
        let frames = translate_response_stream_pure(
            &json!({
                "from_protocol": "openai_responses",
                "to_protocol": "anthropic",
                "inbound_model": "claude-sonnet-4-6",
                "stream": true,
                "request_meta": {"inbound_model": "claude-sonnet-4-6", "response_id": "msg_ws1"}
            }),
            &[sse.as_bytes()],
        )
        .unwrap();
        let joined: String = frames
            .iter()
            .map(|f| String::from_utf8_lossy(f).into_owned())
            .collect();
        assert!(joined.contains("\"type\":\"server_tool_use\""), "{joined}");
        assert!(
            joined.contains("\"type\":\"web_search_tool_result\""),
            "{joined}"
        );
        assert!(joined.contains("\"type\":\"citations_delta\""), "{joined}");
        assert!(joined.contains("\"web_search_requests\":1"), "{joined}");
    }

    #[test]
    fn gemini_grounding_translates_non_stream_to_responses_and_chat() {
        let gm_resp = serde_json::to_vec(&json!({
            "responseId": "gm_1",
            "modelVersion": "gemini-2.5-pro",
            "candidates": [{
                "index": 0,
                "content": {
                    "role": "model",
                    "parts": [{"text": "Found at https://docs.rs/zenpie today."}]
                },
                "groundingMetadata": {
                    "webSearchQueries": ["zenpie docs"],
                    "groundingChunks": [{"web": {"uri": "https://docs.rs/zenpie", "title": "ZenPie Docs"}}]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 12}
        }))
        .unwrap();

        let (resp_bytes, _) = translate_response_non_stream_pure(
            &json!({
                "from_protocol": "gemini",
                "to_protocol": "openai_responses",
                "inbound_model": "gpt-5.2",
                "request_meta": {"inbound_model": "gpt-5.2"}
            }),
            200,
            &gm_resp,
        )
        .unwrap();
        let resp_val: Value = serde_json::from_slice(&resp_bytes).unwrap();
        assert_eq!(resp_val["output"][0]["type"], "web_search_call");
        assert_eq!(resp_val["output"][0]["action"]["query"], "zenpie docs");
        assert_eq!(
            resp_val["output"][1]["content"][0]["annotations"][0]["url"],
            "https://docs.rs/zenpie"
        );

        let (chat_bytes, _) = translate_response_non_stream_pure(
            &json!({
                "from_protocol": "gemini",
                "to_protocol": "openai_chat",
                "inbound_model": "gpt-4o",
                "request_meta": {"inbound_model": "gpt-4o"}
            }),
            200,
            &gm_resp,
        )
        .unwrap();
        let chat_val: Value = serde_json::from_slice(&chat_bytes).unwrap();
        assert_eq!(
            chat_val["choices"][0]["message"]["annotations"][0]["url_citation"]["url"],
            "https://docs.rs/zenpie"
        );
    }

    #[test]
    fn line_citer_buffers_only_when_armed_and_clips_cited_text() {
        let mut citer = LineCiter::default();
        assert!(!citer.is_armed());
        let passthrough = citer.feed("no search yet");
        assert_eq!(passthrough.len(), 1);
        assert_eq!(passthrough[0].0, "no search yet");
        assert!(passthrough[0].1.is_empty());

        citer.arm(&[CanonicalSearchHit {
            title: "Rust".into(),
            url: "https://www.rust-lang.org/".into(),
            snippet: String::new(),
            page_age: None,
        }]);
        assert!(citer.is_armed());
        assert!(citer.feed("Check https://www.rust-lang.org").is_empty());
        let flushed = citer.flush().unwrap();
        assert_eq!(flushed.1.len(), 1);
        assert_eq!(flushed.1[0].url, "https://www.rust-lang.org/");
        assert!(flushed.1[0].cited_text.chars().count() <= MAX_CITED_TEXT_CHARS);

        // Sanity-check StreamEncoder::encode_event compiles cleanly with WebSearch + Finish
        let mut enc =
            crate::codecs::StreamEncoder::new(ProtocolKind::Gemini, RequestMeta::default());
        let _ = enc.encode_event(CanonicalStreamEvent::WebSearch {
            id: "ws_1".into(),
            query: "rust".into(),
            hits: vec![],
            error_code: None,
        });
        let done = enc.encode_event(CanonicalStreamEvent::Finish {
            reason: FinishReason::Stop,
            usage: None,
        });
        assert!(!done.is_empty());
    }
}
