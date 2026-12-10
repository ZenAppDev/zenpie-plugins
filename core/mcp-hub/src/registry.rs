//! Multi-source MCP Yellow Pages inside `core/mcp-hub`:
//! - **Curated** (`catalogs/mcp-curated.json` on GitHub with compile-time bundled offline fallback)
//! - **Official MCP Registry** (`https://registry.modelcontextprotocol.io/v0.1/servers`)
//! - **Glama MCP Directory** (`https://glama.ai/api/mcp/v1/servers`, optional `registry-glama` KeyPool)
//! - **Smithery Registry** (`https://api.smithery.ai/servers`, optional `registry-smithery` KeyPool)
//!
//! All caching (SWR, `If-None-Match` ETag revalidation, error cooldown, offline fallback, and
//! 64-entry LRU eviction) lives inside plugin `DirStorage` using host-injected `now_unix_secs`
//! (never calling `SystemTime::now()` on `wasm32-unknown-unknown`).

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_plugins_kit::{header, header_value, retry_after_ms, str_of};

use crate::net::{
    LruCache, Store, clean_text, percent_encode, sha256_hex, validate_public_https_url,
};

/// Remote curated catalog URL (updated independently from host releases).
pub const CURATED_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/ZenAppDev/zenpie-plugins/main/catalogs/mcp-curated.json";
/// Compile-time offline fallback for the curated catalog (lives in plugin Wasm, never in host).
pub const BUNDLED_CURATED_JSON: &str = include_str!("../../../catalogs/mcp-curated.json");
/// Official MCP Registry v0.1 endpoint.
pub const OFFICIAL_REGISTRY_URL: &str = "https://registry.modelcontextprotocol.io/v0.1/servers";
/// Glama MCP Directory v1 endpoint.
pub const GLAMA_API_URL: &str = "https://glama.ai/api/mcp/v1/servers";
/// Smithery Registry endpoint.
pub const SMITHERY_API_URL: &str = "https://api.smithery.ai/servers";

/// Curated catalog version sentinel.
pub const CURATED_VERSION: &str = "curated";
/// Glama fallback version sentinel when upstream omits explicit version.
pub const GLAMA_VERSION: &str = "glama";
/// Smithery fallback version sentinel when upstream omits explicit version.
pub const SMITHERY_VERSION: &str = "smithery";

/// Source identifiers.
pub const SOURCE_CURATED: &str = "curated";
pub const SOURCE_OFFICIAL: &str = "official";
pub const SOURCE_GLAMA: &str = "glama";
pub const SOURCE_SMITHERY: &str = "smithery";

/// Optional KeyPool names for authenticated yellow-pages sources.
pub const GLAMA_KEYPOOL: &str = "registry-glama";
pub const SMITHERY_KEYPOOL: &str = "registry-smithery";

/// Glama attribution fallback URL.
pub const GLAMA_ATTRIBUTION: &str = "https://glama.ai";
/// Smithery attribution URL.
pub const SMITHERY_ATTRIBUTION: &str = "https://smithery.ai";

/// Fresh TTL for search pages (15 minutes).
pub const SEARCH_TTL_SECS: u64 = 15 * 60;
/// Fresh TTL for server detail / curated catalog (60 minutes).
pub const DETAIL_TTL_SECS: u64 = 60 * 60;
/// Default cooldown after upstream failure (60 seconds).
pub const ERROR_COOLDOWN_SECS: u64 = 60;
/// Max curated entries accepted from remote JSON.
pub const MAX_CURATED_SERVERS: usize = 256;
/// Max cached yellow-pages responses stored in plugin `DirStorage`.
pub const CACHE_MAX_ENTRIES: usize = 64;

/// Bounded LRU cache namespace for yellow-pages responses.
pub const REGISTRY_CACHE: LruCache =
    LruCache::new("reg.cache.idx.json", "reg.c.", CACHE_MAX_ENTRIES);

/// Requested yellow-pages source filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFilter {
    /// Query all four sources and merge/deduplicate results.
    All,
    /// Query only curated servers.
    Curated,
    /// Query only Official MCP Registry.
    Official,
    /// Query only Glama MCP Directory.
    Glama,
    /// Query only Smithery Registry.
    Smithery,
}

impl SourceFilter {
    /// Parse `source` filter from `invoke-action` payload.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "all" => Ok(Self::All),
            SOURCE_CURATED => Ok(Self::Curated),
            SOURCE_OFFICIAL => Ok(Self::Official),
            SOURCE_GLAMA => Ok(Self::Glama),
            SOURCE_SMITHERY => Ok(Self::Smithery),
            other => Err(format!("不支持的 MCP 黄页来源 `{other}`")),
        }
    }
}

/// A yellow-pages listing (wire-compatible with `zenpie_api::mcp_registry::Listing`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub name: String,
    pub version: String,
    pub title: String,
    pub description: String,
    pub streamable_http: bool,
    pub source: Option<String>,
    pub attribution: Option<String>,
}

impl Listing {
    /// Serialize to `zenpie_api::mcp_registry::Listing` wire JSON.
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "name": self.name,
            "version": self.version,
            "title": self.title,
            "description": self.description,
            "streamable_http": self.streamable_http,
        });
        if let Some(src) = &self.source {
            obj["source"] = json!(src);
        }
        if let Some(attr) = &self.attribution {
            obj["attribution"] = json!(attr);
        }
        obj
    }
}

/// A paginated yellow-pages search response (`zenpie_api::mcp_registry::SearchPage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage {
    pub items: Vec<Listing>,
    pub next_cursor: Option<String>,
    pub fetched_at: Option<u64>,
    pub stale: bool,
    pub offline: bool,
}

impl SearchPage {
    /// Serialize to `zenpie_api::mcp_registry::SearchPage` wire JSON.
    pub fn to_json(&self) -> Value {
        json!({
            "items": self.items.iter().map(Listing::to_json).collect::<Vec<_>>(),
            "next_cursor": self.next_cursor,
            "fetched_at": self.fetched_at,
            "stale": self.stale,
            "offline": self.offline,
        })
    }
}

/// HTTP header field requiring user input (`zenpie_api::mcp_registry::HeaderField`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderField {
    pub name: String,
    pub description: String,
    pub required: bool,
    pub bearer: bool,
}

impl HeaderField {
    fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "required": self.required,
            "bearer": self.bearer,
        })
    }
}

/// Validated Streamable HTTP endpoint (`zenpie_api::mcp_registry::Endpoint`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub url: String,
    pub host: String,
    pub headers: Vec<HeaderField>,
}

impl Endpoint {
    fn to_json(&self) -> Value {
        json!({
            "url": self.url,
            "host": self.host,
            "headers": self.headers.iter().map(HeaderField::to_json).collect::<Vec<_>>(),
        })
    }
}

/// Pinned version preview (`zenpie_api::mcp_registry::Preview`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub listing: Listing,
    pub endpoints: Vec<Endpoint>,
    pub unavailable: Vec<String>,
    pub sha256: String,
    pub attribution: Option<String>,
}

impl Preview {
    /// Build a preview with deterministic canonical SHA-256 digest.
    pub fn build(
        listing: Listing,
        endpoints: Vec<Endpoint>,
        unavailable: Vec<String>,
        attribution: Option<String>,
    ) -> Self {
        let canonical = json!([
            listing.to_json(),
            endpoints.iter().map(Endpoint::to_json).collect::<Vec<_>>(),
            unavailable,
        ]);
        let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
        let sha256 = sha256_hex(&bytes);
        Self {
            listing,
            endpoints,
            unavailable,
            sha256,
            attribution,
        }
    }

    /// Serialize to `zenpie_api::mcp_registry::Preview` wire JSON.
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "listing": self.listing.to_json(),
            "endpoints": self.endpoints.iter().map(Endpoint::to_json).collect::<Vec<_>>(),
            "unavailable": self.unavailable,
            "sha256": self.sha256,
        });
        if let Some(attr) = &self.attribution {
            obj["attribution"] = json!(attr);
        }
        obj
    }
}

/// Capabilities metadata returned by `invoke-action("registry-capabilities")`.
pub fn capabilities_json() -> Value {
    json!({
        "registry_http": true,
        "registry_search": true,
        "sources": [SOURCE_CURATED, SOURCE_OFFICIAL, SOURCE_GLAMA, SOURCE_SMITHERY],
    })
}

/// Source descriptor list returned by `invoke-action("registry-sources")`
/// (wire-compatible with `Vec<zenpie_api::mcp_registry::SourceDescriptor>`).
pub fn sources_json(glama_configured: bool, smithery_configured: bool) -> Value {
    json!([
        {
            "id": SOURCE_CURATED,
            "label": "精选",
            "enabled": true,
            "auth_configured": false,
            "attribution": Value::Null,
        },
        {
            "id": SOURCE_OFFICIAL,
            "label": "Official",
            "enabled": true,
            "auth_configured": false,
            "attribution": Value::Null,
        },
        {
            "id": SOURCE_GLAMA,
            "label": "Glama",
            "enabled": true,
            "auth_configured": glama_configured,
            "attribution": GLAMA_ATTRIBUTION,
        },
        {
            "id": SOURCE_SMITHERY,
            "label": "Smithery",
            "enabled": true,
            "auth_configured": smithery_configured,
            "attribution": SMITHERY_ATTRIBUTION,
        },
    ])
}

/// Validate a safe non-reserved HTTP header name (RFC 9110 token subset, lowercase).
pub fn safe_header(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 {
        return false;
    }
    let valid_token = name.bytes().all(|b| {
        b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            )
    });
    valid_token
        && !matches!(
            name,
            "host"
                | "content-type"
                | "content-length"
                | "accept"
                | "connection"
                | "transfer-encoding"
                | "upgrade"
                | "te"
                | "trailer"
                | "keep-alive"
                | "proxy-connection"
                | "proxy-authorization"
                | "mcp-session-id"
                | "mcp-protocol-version"
        )
}

fn server_path_part(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
}

fn extended_path_part(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_+@".contains(&b))
}

/// Validate Official Registry `namespace/server` + explicit version (never `"latest"`).
pub fn valid_official_record(name: &str, version: &str) -> bool {
    let Some((namespace, server)) = name.split_once('/') else {
        return false;
    };
    server_path_part(namespace, 128)
        && server_path_part(server, 128)
        && server_path_part(version, 128)
        && version != "latest"
}

fn slug_core(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let mut s = out.trim_matches('-').to_string();
    loop {
        let next = if let Some(rest) = s.strip_prefix("mcp-") {
            rest.to_string()
        } else if let Some(rest) = s.strip_suffix("-mcp-server") {
            rest.to_string()
        } else if let Some(rest) = s.strip_suffix("-mcp") {
            rest.to_string()
        } else if let Some(rest) = s.strip_suffix("-server") {
            rest.to_string()
        } else {
            break;
        };
        let trimmed = next.trim_matches('-').to_string();
        if trimmed.is_empty() || trimmed == s {
            break;
        }
        s = trimmed;
    }
    s
}

fn is_generic_mcp_slug(slug: &str) -> bool {
    matches!(
        slug,
        "" | "mcp"
            | "server"
            | "remote"
            | "api"
            | "http"
            | "sse"
            | "docs"
            | "client"
            | "official"
            | "app"
    )
}

/// Extract canonical core identifier from server names like `io.github.upstash/context7`.
pub fn canonical_mcp_slug(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('@');
    if let Some((ns, tail)) = trimmed.rsplit_once('/') {
        let tail_core = slug_core(tail);
        if !is_generic_mcp_slug(&tail_core) {
            return tail_core;
        }
        let ns_tail = ns.rsplit('.').next().unwrap_or(ns);
        let ns_core = slug_core(ns_tail);
        if !is_generic_mcp_slug(&ns_core) {
            return ns_core;
        }
        return tail_core;
    }
    slug_core(trimmed)
}

/// Canonical deduplication key across yellow-pages sources (case-insensitive, ignores leading `@`).
fn dedup_name_key(name: &str) -> String {
    name.trim().trim_start_matches('@').to_ascii_lowercase()
}

// -----------------------------------------------------------------------------
// 1. Curated Catalog
// -----------------------------------------------------------------------------

/// A validated curated MCP server entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuratedEntry {
    pub name: String,
    pub title: String,
    pub description: String,
    pub url: String,
    pub host: String,
    pub headers: Vec<HeaderField>,
    pub keywords: Vec<String>,
}

impl CuratedEntry {
    /// Convert to listing.
    pub fn listing(&self) -> Listing {
        Listing {
            name: self.name.clone(),
            version: CURATED_VERSION.to_string(),
            title: self.title.clone(),
            description: self.description.clone(),
            streamable_http: true,
            source: Some(SOURCE_CURATED.to_string()),
            attribution: None,
        }
    }

    /// True if all whitespace-separated lowercase tokens appear in name/title/description/url/keywords.
    pub fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let hay = format!(
            "{} {} {} {} {}",
            self.name.to_ascii_lowercase(),
            self.title.to_ascii_lowercase(),
            self.description.to_ascii_lowercase(),
            self.url.to_ascii_lowercase(),
            self.keywords.join(" ").to_ascii_lowercase()
        );
        query.split_whitespace().all(|tok| hay.contains(tok))
    }

    /// Convert to verified preview.
    pub fn preview(&self) -> Preview {
        let listing = self.listing();
        let endpoints = vec![Endpoint {
            url: self.url.clone(),
            host: self.host.clone(),
            headers: self.headers.clone(),
        }];
        Preview::build(listing, endpoints, Vec::new(), None)
    }
}

/// Validate and parse `catalogs/mcp-curated.json`.
pub fn parse_curated_catalog(body: &Value) -> Result<Vec<CuratedEntry>, String> {
    let version = body
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if version != 1 {
        return Err(format!("不支持的精选 MCP 黄页版本 {version}"));
    }
    let servers = body
        .get("servers")
        .and_then(Value::as_array)
        .ok_or_else(|| "精选 MCP 黄页缺少 servers 数组".to_string())?;

    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in servers.iter().take(MAX_CURATED_SERVERS) {
        let name = str_of(raw, "name").trim().to_string();
        if !valid_official_record(&name, "1.0.0") || !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let url_raw = str_of(raw, "url").trim();
        let Some(parsed) = validate_public_https_url(url_raw, 2048) else {
            continue;
        };
        let declared_host = str_of(raw, "host").trim();
        if !declared_host.is_empty() && !declared_host.eq_ignore_ascii_case(&parsed.host) {
            continue;
        }
        let mut hdr_seen = BTreeSet::new();
        let mut headers = Vec::new();
        let mut headers_ok = true;
        if let Some(hdr_arr) = raw.get("headers").and_then(Value::as_array) {
            for h in hdr_arr.iter().take(16) {
                let hname = str_of(h, "name").trim().to_ascii_lowercase();
                if !safe_header(&hname) || !hdr_seen.insert(hname.clone()) {
                    headers_ok = false;
                    break;
                }
                headers.push(HeaderField {
                    name: hname,
                    description: clean_text(str_of(h, "description"), 240),
                    required: h.get("required").and_then(Value::as_bool).unwrap_or(false),
                    bearer: h.get("bearer").and_then(Value::as_bool).unwrap_or(false),
                });
            }
        }
        if !headers_ok {
            continue;
        }
        let title = clean_text(str_of(raw, "title").trim(), 120);
        if title.is_empty() {
            continue;
        }
        let description = clean_text(str_of(raw, "description").trim(), 360);
        let keywords = raw
            .get("keywords")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(24)
                    .filter_map(Value::as_str)
                    .map(|k| clean_text(k.trim(), 64).to_ascii_lowercase())
                    .filter(|k| !k.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        out.push(CuratedEntry {
            name,
            title,
            description,
            url: url_raw.to_string(),
            host: parsed.host,
            headers,
            keywords,
        });
    }
    if out.is_empty() {
        return Err("精选 MCP 黄页为空或全部条目未通过安全校验".into());
    }
    Ok(out)
}

/// Parse compile-time bundled `catalogs/mcp-curated.json` as offline fallback.
pub fn bundled_curated_entries() -> Vec<CuratedEntry> {
    serde_json::from_str::<Value>(BUNDLED_CURATED_JSON)
        .ok()
        .and_then(|v| parse_curated_catalog(&v).ok())
        .unwrap_or_default()
}

/// Match curated entries against normalized lowercase query.
pub fn curated_matches_in(entries: &[CuratedEntry], query: &str) -> Vec<Listing> {
    entries
        .iter()
        .filter(|s| s.matches(query))
        .map(CuratedEntry::listing)
        .collect()
}

/// Build curated preview if `name` matches.
pub fn curated_preview_in(entries: &[CuratedEntry], name: &str) -> Option<Preview> {
    entries
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(name))
        .map(CuratedEntry::preview)
}

// -----------------------------------------------------------------------------
// 2. Official MCP Registry
// -----------------------------------------------------------------------------

/// Build Official MCP Registry search URL.
pub fn official_search_url(query: &str, cursor: Option<&str>) -> String {
    let mut url = format!("{OFFICIAL_REGISTRY_URL}?limit=30&version=latest");
    if !query.is_empty() {
        url.push_str("&search=");
        url.push_str(&percent_encode(query));
    }
    if let Some(c) = cursor.filter(|c| !c.is_empty()) {
        url.push_str("&cursor=");
        url.push_str(&percent_encode(c));
    }
    url
}

/// Build Official MCP Registry pinned-version detail URL (percent-encoding `/` in `name`).
pub fn official_detail_url(name: &str, version: &str) -> Result<String, String> {
    if !valid_official_record(name, version) {
        return Err("请选择明确的 MCP 服务版本".into());
    }
    Ok(format!(
        "{OFFICIAL_REGISTRY_URL}/{}/versions/{}",
        percent_encode(name),
        percent_encode(version)
    ))
}

fn official_record_active(record: &Value) -> bool {
    record
        .pointer("/_meta/io.modelcontextprotocol.registry~1official/status")
        .and_then(Value::as_str)
        .is_none_or(|status| status == "active")
}

fn official_listing(record: &Value) -> Option<Listing> {
    if !official_record_active(record) {
        return None;
    }
    let server = record.get("server")?;
    let name = str_of(server, "name");
    let version = str_of(server, "version");
    if !valid_official_record(name, version) {
        return None;
    }
    let title_raw = server
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(name);
    let streamable_http = server
        .get("remotes")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|r| str_of(r, "type") == "streamable-http"));
    Some(Listing {
        name: name.to_string(),
        version: version.to_string(),
        title: clean_text(title_raw, 120),
        description: clean_text(str_of(server, "description"), 360),
        streamable_http,
        source: Some(SOURCE_OFFICIAL.to_string()),
        attribution: None,
    })
}

/// Parse Official MCP Registry search response.
pub fn parse_official_search(body: &Value) -> Result<(Vec<Listing>, Option<String>), String> {
    let servers = body
        .get("servers")
        .and_then(Value::as_array)
        .ok_or_else(|| "Official Registry 响应缺少 servers 数组".to_string())?;
    let items = servers.iter().filter_map(official_listing).collect();
    let next_cursor = body
        .pointer("/metadata/nextCursor")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty() && c.len() <= 1024)
        .map(str::to_string);
    Ok((items, next_cursor))
}

/// Parse an Official-format remote object into a validated Streamable HTTP [`Endpoint`].
pub fn parse_remote_endpoint(remote: &Value) -> Option<Endpoint> {
    let kind = str_of(remote, "type").to_ascii_lowercase();
    if kind != "streamable-http" && kind != "http" {
        return None;
    }
    let url_raw = str_of(remote, "url").trim();
    if url_raw.len() > 2048 || url_raw.contains(['{', '}']) {
        return None;
    }
    if let Some(vars) = remote.get("variables")
        && !vars.is_null()
        && vars.as_object().is_none_or(|m| !m.is_empty())
    {
        return None;
    }
    let parsed = validate_public_https_url(url_raw, 2048)?;
    let headers_val = remote.get("headers").and_then(Value::as_array);
    if headers_val.is_some_and(|h| h.len() > 16) {
        return None;
    }
    let mut seen = BTreeSet::new();
    let mut headers = Vec::new();
    if let Some(hdrs) = headers_val {
        for h in hdrs {
            let name = str_of(h, "name").trim().to_ascii_lowercase();
            if !safe_header(&name) || !seen.insert(name.clone()) {
                return None;
            }
            let desc = str_of(h, "description");
            let val_tpl = h.get("value").and_then(Value::as_str);
            let required = h
                .get("isRequired")
                .or_else(|| h.get("required"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let explicit_bearer = h.get("bearer").and_then(Value::as_bool);
            let bearer = explicit_bearer.unwrap_or_else(|| {
                val_tpl.is_some_and(|v| v.starts_with("Bearer {") && v.ends_with('}'))
                    || (name == "authorization"
                        && val_tpl.is_none()
                        && !desc.to_ascii_lowercase().contains("basic"))
            });
            headers.push(HeaderField {
                name,
                description: clean_text(desc, 240),
                required,
                bearer,
            });
        }
    }
    Some(Endpoint {
        url: url_raw.to_string(),
        host: parsed.host,
        headers,
    })
}

/// Parse Official MCP Registry detail response into a verified [`Preview`].
pub fn parse_official_preview(
    expected_name: &str,
    expected_version: &str,
    body: &Value,
) -> Result<Preview, String> {
    let listing = official_listing(body)
        .filter(|l| l.name == expected_name && l.version == expected_version)
        .ok_or_else(|| "服务已停用，或 Registry 返回了其他版本".to_string())?;
    let server = &body["server"];
    let mut unavailable = BTreeSet::new();
    let mut endpoints = Vec::new();
    let mut urls = BTreeSet::new();
    if let Some(remotes) = server.get("remotes").and_then(Value::as_array) {
        for remote in remotes {
            let kind = str_of(remote, "type");
            if kind == "streamable-http" {
                if let Some(ep) = parse_remote_endpoint(remote) {
                    if urls.insert(ep.url.clone()) {
                        endpoints.push(ep);
                    }
                } else {
                    unavailable.insert("需配置 URL 变量或不符合 HTTPS 接入要求的端点".to_string());
                }
            } else {
                unavailable.insert(match kind {
                    "sse" => "旧版 SSE 传输".to_string(),
                    _ => "未识别的远程传输".to_string(),
                });
            }
        }
    }
    if server
        .get("packages")
        .and_then(Value::as_array)
        .is_some_and(|p| !p.is_empty())
    {
        unavailable.insert("本机 stdio 安装包".to_string());
    }
    Ok(Preview::build(
        listing,
        endpoints,
        unavailable.into_iter().collect(),
        None,
    ))
}

// -----------------------------------------------------------------------------
// 3. Glama MCP Directory
// -----------------------------------------------------------------------------

/// Build Glama MCP Directory search URL.
pub fn glama_search_url(query: &str, cursor: Option<&str>) -> String {
    let mut url = format!("{GLAMA_API_URL}?first=30");
    if !query.is_empty() {
        url.push_str("&query=");
        url.push_str(&percent_encode(query));
    }
    if let Some(c) = cursor.filter(|c| !c.is_empty()) {
        url.push_str("&after=");
        url.push_str(&percent_encode(c));
    }
    url
}

/// Build Glama detail URL (`/{namespace}/{slug}` or `/{id}`).
pub fn glama_detail_url(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if let Some((ns, slug)) = trimmed.split_once('/') {
        if !extended_path_part(ns, 128) || !extended_path_part(slug, 128) {
            return Err("Glama 服务标识不合法".into());
        }
        Ok(format!(
            "{GLAMA_API_URL}/{}/{}",
            percent_encode(ns),
            percent_encode(slug)
        ))
    } else if extended_path_part(trimmed, 128) {
        Ok(format!("{GLAMA_API_URL}/{}", percent_encode(trimmed)))
    } else {
        Err("Glama 服务标识不合法".into())
    }
}

fn glama_attribution(item: &Value) -> String {
    let candidate = str_of(item, "url").trim();
    if validate_public_https_url(candidate, 512)
        .is_some_and(|p| p.host_lower() == "glama.ai" || p.host_lower().ends_with(".glama.ai"))
    {
        candidate.to_string()
    } else {
        GLAMA_ATTRIBUTION.to_string()
    }
}

fn extract_glama_endpoints(item: &Value) -> Vec<Endpoint> {
    let mut endpoints = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(remotes) = item.get("remotes").and_then(Value::as_array) {
        for r in remotes {
            if let Some(ep) = parse_remote_endpoint(r)
                && seen.insert(ep.url.clone())
            {
                endpoints.push(ep);
            }
        }
    }
    for key in ["mcpUrl", "remoteUrl", "deploymentUrl", "endpoint"] {
        let raw = str_of(item, key).trim();
        if raw.is_empty() || raw.contains(['{', '}']) {
            continue;
        }
        if let Some(parsed) = validate_public_https_url(raw, 2048)
            && seen.insert(raw.to_string())
        {
            endpoints.push(Endpoint {
                url: raw.to_string(),
                host: parsed.host,
                headers: Vec::new(),
            });
        }
    }
    endpoints
}

fn glama_listing_from_item(item: &Value) -> Option<Listing> {
    let ns = str_of(item, "namespace").trim();
    let slug = str_of(item, "slug").trim();
    let id = str_of(item, "id").trim();
    let name = if !ns.is_empty() && !slug.is_empty() {
        format!("{ns}/{slug}")
    } else if !id.is_empty() {
        id.to_string()
    } else {
        return None;
    };
    if name.len() > 256 || name.contains("..") {
        return None;
    }
    let version = {
        let v = str_of(item, "version").trim();
        if v.is_empty() || v.len() > 128 {
            GLAMA_VERSION.to_string()
        } else {
            v.to_string()
        }
    };
    let title_raw = {
        let n = str_of(item, "name").trim();
        if !n.is_empty() {
            n
        } else if !slug.is_empty() {
            slug
        } else {
            name.as_str()
        }
    };
    let title = clean_text(title_raw, 120);
    let endpoints = extract_glama_endpoints(item);
    let streamable_http = !endpoints.is_empty();
    let attr = glama_attribution(item);
    Some(Listing {
        name,
        version,
        title,
        description: clean_text(str_of(item, "description"), 360),
        streamable_http,
        source: Some(SOURCE_GLAMA.to_string()),
        attribution: Some(attr),
    })
}

/// Parse Glama MCP Directory search response.
pub fn parse_glama_search(body: &Value) -> Result<(Vec<Listing>, Option<String>), String> {
    let servers = body
        .get("servers")
        .and_then(Value::as_array)
        .ok_or_else(|| "Glama 响应缺少 servers 数组".to_string())?;
    let items = servers.iter().filter_map(glama_listing_from_item).collect();
    let has_next = body
        .pointer("/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let next_cursor = if has_next {
        body.pointer("/pageInfo/endCursor")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty() && c.len() <= 1024)
            .map(str::to_string)
    } else {
        None
    };
    Ok((items, next_cursor))
}

/// Parse Glama server detail response into a verified [`Preview`].
pub fn parse_glama_preview(
    expected_name: &str,
    expected_version: &str,
    body: &Value,
) -> Result<Preview, String> {
    let item = body.get("server").filter(|v| v.is_object()).unwrap_or(body);
    let mut listing =
        glama_listing_from_item(item).ok_or_else(|| "Glama 返回了无效的服务详情".to_string())?;
    if !expected_name.trim().is_empty() {
        listing.name = expected_name.trim().to_string();
    }
    if !expected_version.trim().is_empty() {
        listing.version = expected_version.trim().to_string();
    }
    let endpoints = extract_glama_endpoints(item);
    listing.streamable_http = !endpoints.is_empty();
    let mut unavailable = Vec::new();
    if endpoints.is_empty() {
        unavailable
            .push("该服务在 Glama 上未公开免配置 Streamable HTTP 端点（可能为本机 stdio）".into());
    }
    let attr = listing.attribution.clone();
    Ok(Preview::build(listing, endpoints, unavailable, attr))
}

// -----------------------------------------------------------------------------
// 4. Smithery Registry
// -----------------------------------------------------------------------------

/// Build Smithery Registry search URL.
pub fn smithery_search_url(query: &str, cursor: Option<&str>) -> String {
    let mut url = format!("{SMITHERY_API_URL}?pageSize=30");
    if !query.is_empty() {
        url.push_str("&q=");
        url.push_str(&percent_encode(query));
    }
    if let Some(page) = cursor
        .and_then(|c| c.parse::<u32>().ok())
        .filter(|&p| p >= 2)
    {
        url.push_str(&format!("&page={page}"));
    }
    url
}

/// Build Smithery detail URL (`/{encoded_qualified_name}`).
pub fn smithery_detail_url(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("Smithery 服务标识不合法".into());
    }
    Ok(format!("{SMITHERY_API_URL}/{}", percent_encode(trimmed)))
}

fn extract_smithery_endpoints(item: &Value) -> (Vec<Endpoint>, Vec<String>) {
    let mut endpoints = Vec::new();
    let mut unavailable = BTreeSet::new();
    let mut seen = BTreeSet::new();

    if let Some(conns) = item.get("connections").and_then(Value::as_array) {
        for c in conns {
            let kind = str_of(c, "type").to_ascii_lowercase();
            let raw_url = {
                let d = str_of(c, "deploymentUrl").trim();
                if d.is_empty() {
                    str_of(c, "url").trim()
                } else {
                    d
                }
            };
            match kind.as_str() {
                "http" | "streamable-http" => {
                    if !raw_url.is_empty() && !raw_url.contains(['{', '}']) {
                        if let Some(parsed) = validate_public_https_url(raw_url, 2048) {
                            if seen.insert(raw_url.to_string()) {
                                let mut headers = Vec::new();
                                if let Some(hdrs) = c.get("headers").and_then(Value::as_array) {
                                    let mut hseen = BTreeSet::new();
                                    for h in hdrs.iter().take(16) {
                                        let hname = str_of(h, "name").trim().to_ascii_lowercase();
                                        if safe_header(&hname) && hseen.insert(hname.clone()) {
                                            headers.push(HeaderField {
                                                name: hname.clone(),
                                                description: clean_text(
                                                    str_of(h, "description"),
                                                    240,
                                                ),
                                                required: h
                                                    .get("required")
                                                    .or_else(|| h.get("isRequired"))
                                                    .and_then(Value::as_bool)
                                                    .unwrap_or(false),
                                                bearer: h
                                                    .get("bearer")
                                                    .and_then(Value::as_bool)
                                                    .unwrap_or(hname == "authorization"),
                                            });
                                        }
                                    }
                                }
                                endpoints.push(Endpoint {
                                    url: raw_url.to_string(),
                                    host: parsed.host,
                                    headers,
                                });
                            }
                        } else {
                            unavailable.insert("不符合 HTTPS 接入要求的远程端点".into());
                        }
                    } else {
                        unavailable.insert("需配置 URL 变量的远程端点".into());
                    }
                }
                "sse" => {
                    unavailable.insert("旧版 SSE 传输".into());
                }
                "stdio" => {
                    unavailable.insert("本机 stdio 安装包".into());
                }
                _ => {
                    unavailable.insert("未识别的远程传输".into());
                }
            }
        }
    }

    // Fallback to top-level deploymentUrl when `connections` is omitted in list/detail records.
    if endpoints.is_empty() {
        let top_url = str_of(item, "deploymentUrl").trim();
        if !top_url.is_empty()
            && !top_url.contains(['{', '}'])
            && let Some(parsed) = validate_public_https_url(top_url, 2048)
            && seen.insert(top_url.to_string())
        {
            endpoints.push(Endpoint {
                url: top_url.to_string(),
                host: parsed.host,
                headers: Vec::new(),
            });
        }
    }

    (endpoints, unavailable.into_iter().collect())
}

fn smithery_listing_from_item(item: &Value) -> Option<Listing> {
    let name = {
        let qn = str_of(item, "qualifiedName").trim();
        if qn.is_empty() {
            str_of(item, "name").trim()
        } else {
            qn
        }
    };
    if name.is_empty() || name.len() > 256 || name.contains("..") {
        return None;
    }
    let version = {
        let v = str_of(item, "version").trim();
        if v.is_empty() || v.len() > 128 {
            SMITHERY_VERSION.to_string()
        } else {
            v.to_string()
        }
    };
    let title_raw = {
        let d = str_of(item, "displayName").trim();
        if d.is_empty() { name } else { d }
    };
    let (endpoints, _) = extract_smithery_endpoints(item);
    let streamable_http =
        !endpoints.is_empty() || item.get("remote").and_then(Value::as_bool).unwrap_or(false);
    Some(Listing {
        name: name.to_string(),
        version,
        title: clean_text(title_raw, 120),
        description: clean_text(str_of(item, "description"), 360),
        streamable_http,
        source: Some(SOURCE_SMITHERY.to_string()),
        attribution: Some(SMITHERY_ATTRIBUTION.to_string()),
    })
}

/// Parse Smithery Registry search response.
pub fn parse_smithery_search(body: &Value) -> Result<(Vec<Listing>, Option<String>), String> {
    let servers = body
        .get("servers")
        .and_then(Value::as_array)
        .ok_or_else(|| "Smithery 响应缺少 servers 数组".to_string())?;
    let items = servers
        .iter()
        .filter_map(smithery_listing_from_item)
        .collect();
    let next_cursor = if let Some(pg) = body.get("pagination") {
        let cur = pg.get("currentPage").and_then(Value::as_u64).unwrap_or(1);
        let total = pg.get("totalPages").and_then(Value::as_u64).unwrap_or(1);
        (cur < total).then(|| (cur + 1).to_string())
    } else {
        body.get("nextCursor")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty() && c.len() <= 1024)
            .map(str::to_string)
    };
    Ok((items, next_cursor))
}

/// Parse Smithery server detail response into a verified [`Preview`].
pub fn parse_smithery_preview(
    expected_name: &str,
    expected_version: &str,
    body: &Value,
) -> Result<Preview, String> {
    let item = body.get("server").filter(|v| v.is_object()).unwrap_or(body);
    let mut listing = smithery_listing_from_item(item)
        .ok_or_else(|| "Smithery 返回了无效的服务详情".to_string())?;
    if !expected_name.trim().is_empty() {
        listing.name = expected_name.trim().to_string();
    }
    if !expected_version.trim().is_empty() {
        listing.version = expected_version.trim().to_string();
    }
    let (endpoints, mut unavailable) = extract_smithery_endpoints(item);
    listing.streamable_http = !endpoints.is_empty();
    if endpoints.is_empty() && unavailable.is_empty() {
        unavailable.push("该服务在 Smithery 上未公开可直接接入的 Streamable HTTP 端点".into());
    }
    let attr = listing.attribution.clone();
    Ok(Preview::build(listing, endpoints, unavailable, attr))
}

// -----------------------------------------------------------------------------
// 5. Ranking, Multi-Source Merging & Composite Cursor
// -----------------------------------------------------------------------------

/// True if every whitespace-separated lowercase token appears in listing fields.
pub fn matches_listing_query(item: &Listing, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {}",
        item.name.to_lowercase(),
        item.title.to_lowercase(),
        item.description.to_lowercase()
    );
    query.split_whitespace().all(|tok| hay.contains(tok))
}

fn source_priority(source: Option<&str>) -> u8 {
    match source {
        Some(SOURCE_CURATED) => 0,
        Some(SOURCE_OFFICIAL) => 1,
        Some(SOURCE_GLAMA) => 2,
        Some(SOURCE_SMITHERY) => 3,
        _ => 4,
    }
}

/// Rank listings by exact slug/title match, substring match, Streamable HTTP support, and source priority.
pub fn rank_listings(items: &mut [Listing], query: &str) {
    if query.is_empty() {
        items.sort_by_key(|item| {
            (
                !item.streamable_http,
                source_priority(item.source.as_deref()),
            )
        });
        return;
    }
    items.sort_by_key(|item| {
        let slug = canonical_mcp_slug(&item.name);
        let title_low = item.title.to_lowercase();
        let tail_low = item
            .name
            .rsplit('/')
            .next()
            .unwrap_or(&item.name)
            .to_lowercase();
        let tier = if slug == query || title_low == query {
            0u8
        } else if title_low.contains(query) || tail_low.contains(query) {
            1u8
        } else {
            2u8
        };
        (
            tier,
            !item.streamable_http,
            source_priority(item.source.as_deref()),
        )
    });
}

/// Merge and deduplicate curated + remote listings across all 4 sources.
///
/// On the first page, curated matches stay pinned at the top; if Official MCP Registry returned
/// the same server with `streamable_http == true`, the pinned entry upgrades to Official's versioned
/// record (preserving existing ZenPie UX).
pub fn merge_multi_source(
    curated: Vec<Listing>,
    mut official: Vec<Listing>,
    glama: Vec<Listing>,
    smithery: Vec<Listing>,
    query: &str,
    is_first_page: bool,
) -> Vec<Listing> {
    rank_listings(&mut official, query);
    let mut rest = Vec::with_capacity(official.len() + glama.len() + smithery.len());
    let mut out = Vec::with_capacity(curated.len() + rest.capacity());
    let mut seen = BTreeSet::new();

    if is_first_page {
        for c in curated {
            let key = dedup_name_key(&c.name);
            if !seen.insert(key) {
                continue;
            }
            if let Some(pos) = official.iter().position(|r| {
                dedup_name_key(&r.name) == dedup_name_key(&c.name) && r.streamable_http
            }) {
                out.push(official.remove(pos));
            } else {
                out.push(c);
            }
        }
    }

    rest.extend(official);
    rest.extend(glama);
    rest.extend(smithery);
    rank_listings(&mut rest, query);

    for item in rest {
        let key = dedup_name_key(&item.name);
        if seen.insert(key) {
            out.push(item);
        }
    }
    out
}

/// Composite pagination cursor for `source = "all"`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MultiCursor {
    pub official: Option<String>,
    pub glama: Option<String>,
    pub smithery: Option<String>,
}

impl MultiCursor {
    /// Encode non-empty per-source cursors into a compact string (`<= 1024` bytes).
    pub fn encode(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(o) = self.official.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("o={}", percent_encode(o)));
        }
        if let Some(g) = self.glama.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("g={}", percent_encode(g)));
        }
        if let Some(s) = self.smithery.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("s={}", percent_encode(s)));
        }
        if parts.is_empty() {
            return None;
        }
        let encoded = format!("v1:{}", parts.join("&"));
        (encoded.len() <= 1024).then_some(encoded)
    }

    /// Decode a composite cursor (or treat a legacy raw cursor as Official Registry cursor).
    pub fn decode(raw: &str) -> Self {
        let Some(body) = raw.strip_prefix("v1:") else {
            return Self {
                official: (!raw.is_empty()).then(|| raw.to_string()),
                ..Self::default()
            };
        };
        let mut out = Self::default();
        for pair in body.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && let Some(decoded) = percent_decode(v)
                && !decoded.is_empty()
            {
                match k {
                    "o" => out.official = Some(decoded),
                    "g" => out.glama = Some(decoded),
                    "s" => out.smithery = Some(decoded),
                    _ => {}
                }
            }
        }
        out
    }
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

// -----------------------------------------------------------------------------
// 6. SWR + ETag + Cooldown Cached Fetch Engine (Testable Natively!)
// -----------------------------------------------------------------------------

/// Result of a cached or live JSON fetch.
#[derive(Debug, Clone)]
pub struct CachedSnap {
    pub body: Value,
    pub fetched_at: u64,
    pub stale: bool,
    pub offline: bool,
}

/// Optional KeyPool lease status returned by [`RegistryIo::acquire_optional_key`].
#[derive(Debug, Clone)]
pub enum OptionalKey {
    /// KeyPool does not exist (use anonymous request).
    Unconfigured,
    /// Successfully leased `(key_id, secret)`.
    Leased { key_id: String, secret: String },
    /// Pool exists but all keys are exhausted/cooling.
    Unavailable(String),
}

/// Abstract I/O for yellow-pages fetching so all 4 sources and SWR caching can be tested natively.
pub trait RegistryIo {
    /// Storage backend (`DirStorage` on Wasm, in-memory map in tests).
    fn store(&self) -> &dyn Store;
    /// Issue a GET request with headers (handling bounded safe redirects on Wasm).
    fn http_get(&self, url: &str, headers: Vec<Value>) -> Result<(u16, Value, Vec<u8>), String>;
    /// Acquire an optional KeyPool lease (returns `Unconfigured` if pool doesn't exist).
    fn acquire_optional_key(&self, pool: &str) -> OptionalKey;
    /// Report a KeyPool lease outcome.
    fn report_key(&self, pool: &str, key_id: &str, status: u16, resp_headers: &Value);
    /// True if a KeyPool is configured and currently has at least one usable key.
    fn is_pool_configured(&self, pool: &str) -> bool;
}

/// Read an existing cached snapshot without network I/O.
pub fn cache_read(
    store: &dyn Store,
    cache_key: &str,
    ttl_secs: u64,
    now_unix_secs: u64,
) -> Option<CachedSnap> {
    let entry = REGISTRY_CACHE.get(store, cache_key, now_unix_secs)?;
    let body = entry.get("body")?.clone();
    if body.is_null() {
        return None;
    }
    let fetched_at = entry.get("fetched_at").and_then(Value::as_u64).unwrap_or(0);
    let stale = now_unix_secs == 0 || now_unix_secs.saturating_sub(fetched_at) >= ttl_secs;
    Some(CachedSnap {
        body,
        fetched_at,
        stale,
        offline: false,
    })
}

/// Parameters for [`cached_get_json`].
pub struct CachedGetParams<'a> {
    pub cache_key: &'a str,
    pub url: &'a str,
    pub ttl_secs: u64,
    pub cache_only: bool,
    pub force: bool,
    pub now_unix_secs: u64,
    pub auth_pool: Option<&'a str>,
}

/// Perform SWR + `If-None-Match` ETag + cooldown-aware JSON fetch backed by `DirStorage`.
pub fn cached_get_json(
    io: &dyn RegistryIo,
    params: &CachedGetParams<'_>,
) -> Result<Option<CachedSnap>, (Option<u16>, String)> {
    let CachedGetParams {
        cache_key,
        url,
        ttl_secs,
        cache_only,
        force,
        now_unix_secs,
        auth_pool,
    } = *params;
    let store = io.store();
    let existing = REGISTRY_CACHE.get(store, cache_key, now_unix_secs);
    let cached_body = existing
        .as_ref()
        .and_then(|e| e.get("body"))
        .filter(|b| !b.is_null())
        .cloned();
    let cached_etag = existing
        .as_ref()
        .and_then(|e| e.get("etag"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let fetched_at = existing
        .as_ref()
        .and_then(|e| e.get("fetched_at"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let retry_at = existing
        .as_ref()
        .and_then(|e| e.get("retry_at"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let is_fresh = cached_body.is_some()
        && now_unix_secs > 0
        && now_unix_secs.saturating_sub(fetched_at) < ttl_secs;
    if cache_only {
        return Ok(cached_body.map(|body| CachedSnap {
            body,
            fetched_at,
            stale: !is_fresh,
            offline: false,
        }));
    }
    if !force && is_fresh {
        return Ok(cached_body.map(|body| CachedSnap {
            body,
            fetched_at,
            stale: false,
            offline: false,
        }));
    }
    if !force && now_unix_secs > 0 && retry_at > now_unix_secs {
        if let Some(body) = cached_body {
            return Ok(Some(CachedSnap {
                body,
                fetched_at,
                stale: true,
                offline: true,
            }));
        }
        return Err((None, "上游处于冷却期，请稍后重试或点击强制刷新".into()));
    }

    let mut req_headers = vec![
        header("accept", "application/json"),
        header("user-agent", "zenpie-mcp-hub/1.2.0"),
    ];
    if let Some(etag) = &cached_etag {
        req_headers.push(header("if-none-match", etag));
    }

    let lease = match auth_pool {
        Some(pool) => match io.acquire_optional_key(pool) {
            OptionalKey::Leased { key_id, secret } => {
                req_headers.push(header("authorization", &format!("Bearer {secret}")));
                Some((pool, key_id))
            }
            OptionalKey::Unconfigured => None,
            OptionalKey::Unavailable(msg) => {
                if let Some(body) = cached_body {
                    return Ok(Some(CachedSnap {
                        body,
                        fetched_at,
                        stale: true,
                        offline: true,
                    }));
                }
                return Err((Some(401), msg));
            }
        },
        None => None,
    };

    let persist_cooldown = |cooldown_secs: u64| {
        if now_unix_secs == 0 {
            return;
        }
        let next_retry = now_unix_secs.saturating_add(cooldown_secs);
        let record = json!({
            "url": url,
            "etag": cached_etag,
            "fetched_at": fetched_at,
            "retry_at": next_retry,
            "body": cached_body.clone().unwrap_or(Value::Null),
        });
        REGISTRY_CACHE.put(store, cache_key, &record, now_unix_secs);
    };

    match io.http_get(url, req_headers) {
        Ok((304, resp_h, _)) => {
            if let Some((pool, key_id)) = &lease {
                io.report_key(pool, key_id, 304, &resp_h);
            }
            let new_etag = header_value(&resp_h, "etag").or(cached_etag);
            if let Some(body) = cached_body {
                let record = json!({
                    "url": url,
                    "etag": new_etag,
                    "fetched_at": now_unix_secs,
                    "retry_at": 0,
                    "body": body,
                });
                REGISTRY_CACHE.put(store, cache_key, &record, now_unix_secs);
                return Ok(Some(CachedSnap {
                    body,
                    fetched_at: now_unix_secs,
                    stale: false,
                    offline: false,
                }));
            }
            Err((Some(304), "上游返回 304 但本地无缓存正文".into()))
        }
        Ok((status, resp_h, raw)) if (200..300).contains(&status) => {
            if let Some((pool, key_id)) = &lease {
                io.report_key(pool, key_id, status, &resp_h);
            }
            let body: Value = serde_json::from_slice(&raw)
                .map_err(|e| (Some(status), format!("上游返回非法 JSON：{e}")))?;
            let new_etag = header_value(&resp_h, "etag");
            let record = json!({
                "url": url,
                "etag": new_etag,
                "fetched_at": now_unix_secs,
                "retry_at": 0,
                "body": body,
            });
            REGISTRY_CACHE.put(store, cache_key, &record, now_unix_secs);
            Ok(Some(CachedSnap {
                body,
                fetched_at: now_unix_secs,
                stale: false,
                offline: false,
            }))
        }
        Ok((status, resp_h, _)) => {
            if let Some((pool, key_id)) = &lease {
                io.report_key(pool, key_id, status, &resp_h);
            }
            let cooldown_secs = retry_after_ms(&resp_h)
                .map(|ms| (ms / 1000).clamp(30, 600))
                .unwrap_or(ERROR_COOLDOWN_SECS);
            persist_cooldown(cooldown_secs);
            if let Some(body) = cached_body {
                return Ok(Some(CachedSnap {
                    body,
                    fetched_at,
                    stale: true,
                    offline: true,
                }));
            }
            Err((Some(status), format!("上游返回 HTTP {status}")))
        }
        Err(err) => {
            if let Some((pool, key_id)) = &lease {
                io.report_key(pool, key_id, 503, &Value::Null);
            }
            persist_cooldown(ERROR_COOLDOWN_SECS);
            if let Some(body) = cached_body {
                return Ok(Some(CachedSnap {
                    body,
                    fetched_at,
                    stale: true,
                    offline: true,
                }));
            }
            Err((None, err))
        }
    }
}

fn load_curated_entries(
    io: &dyn RegistryIo,
    cache_only: bool,
    force: bool,
    now_unix_secs: u64,
) -> Vec<CuratedEntry> {
    let key = format!("curated:{CURATED_CATALOG_URL}");
    match cached_get_json(
        io,
        &CachedGetParams {
            cache_key: &key,
            url: CURATED_CATALOG_URL,
            ttl_secs: DETAIL_TTL_SECS,
            cache_only,
            force,
            now_unix_secs,
            auth_pool: None,
        },
    ) {
        Ok(Some(snap)) => {
            parse_curated_catalog(&snap.body).unwrap_or_else(|_| bundled_curated_entries())
        }
        _ => bundled_curated_entries(),
    }
}

/// Execute `invoke-action("registry-search")` across the selected source(s).
pub fn execute_search(io: &dyn RegistryIo, args: &Value) -> Result<SearchPage, String> {
    let raw_query = str_of(args, "query");
    let query = raw_query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let cursor = args
        .get("cursor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if query.len() > 256 || cursor.is_some_and(|c| c.len() > 1024) {
        return Err("搜索词或游标过长".into());
    }
    let filter = SourceFilter::parse(args.get("source").and_then(Value::as_str))?;
    let cache_only = args
        .get("cache_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let now = args
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    // 1. Curated-only fast path.
    if filter == SourceFilter::Curated {
        let entries = load_curated_entries(io, cache_only, force, now);
        return Ok(SearchPage {
            items: curated_matches_in(&entries, &query),
            next_cursor: None,
            fetched_at: (now > 0).then_some(now),
            stale: false,
            offline: false,
        });
    }

    let is_first_page = cursor.is_none();
    let multi_cursor = match (filter, cursor) {
        (SourceFilter::All, Some(c)) => MultiCursor::decode(c),
        (SourceFilter::Official, Some(c)) => MultiCursor {
            official: Some(c.to_string()),
            ..MultiCursor::default()
        },
        (SourceFilter::Glama, Some(c)) => MultiCursor {
            glama: Some(c.to_string()),
            ..MultiCursor::default()
        },
        (SourceFilter::Smithery, Some(c)) => MultiCursor {
            smithery: Some(c.to_string()),
            ..MultiCursor::default()
        },
        _ => MultiCursor::default(),
    };

    let want_official = matches!(filter, SourceFilter::All | SourceFilter::Official)
        && (is_first_page || multi_cursor.official.is_some());
    let want_glama = matches!(filter, SourceFilter::All | SourceFilter::Glama)
        && (is_first_page || multi_cursor.glama.is_some());
    let want_smithery = matches!(filter, SourceFilter::All | SourceFilter::Smithery)
        && (is_first_page || multi_cursor.smithery.is_some());

    // Official MCP Registry rejects < 3 non-whitespace characters with HTTP 422.
    let official_rejects_short =
        !query.is_empty() && query.chars().filter(|c| !c.is_whitespace()).count() < 3;

    let curated = if filter == SourceFilter::All && is_first_page {
        let entries = load_curated_entries(io, cache_only || official_rejects_short, force, now);
        curated_matches_in(&entries, &query)
    } else {
        Vec::new()
    };

    let mut fetched_at: Option<u64> = None;
    let mut any_stale = false;
    let mut any_offline = false;
    let mut any_remote_ok = false;
    let mut last_err: Option<String> = None;

    // 2. Official MCP Registry
    let mut official_items = Vec::new();
    let mut official_next = None;
    if want_official {
        let url = official_search_url(
            if official_rejects_short { "" } else { &query },
            if official_rejects_short {
                None
            } else {
                multi_cursor.official.as_deref()
            },
        );
        let key = format!("official:{url}");
        let snap_res = if cache_only || official_rejects_short {
            let direct = cache_read(io.store(), &key, SEARCH_TTL_SECS, now);
            let fallback = direct.or_else(|| {
                if !is_first_page || query.is_empty() {
                    return None;
                }
                let empty_key = format!("official:{}", official_search_url("", None));
                cache_read(io.store(), &empty_key, SEARCH_TTL_SECS, now)
            });
            Ok(fallback)
        } else {
            cached_get_json(
                io,
                &CachedGetParams {
                    cache_key: &key,
                    url: &url,
                    ttl_secs: SEARCH_TTL_SECS,
                    cache_only: false,
                    force,
                    now_unix_secs: now,
                    auth_pool: None,
                },
            )
        };
        match snap_res {
            Ok(Some(snap)) => match parse_official_search(&snap.body) {
                Ok((mut items, mut next)) => {
                    if official_rejects_short {
                        items.retain(|i| matches_listing_query(i, &query));
                        next = None;
                    }
                    official_items = items;
                    official_next = next;
                    fetched_at =
                        Some(fetched_at.map_or(snap.fetched_at, |t| t.max(snap.fetched_at)));
                    any_stale |= snap.stale;
                    any_offline |= snap.offline;
                    any_remote_ok = true;
                }
                Err(e) => last_err = Some(e),
            },
            Ok(None) => {
                any_remote_ok = true;
            }
            Err((_, e)) => last_err = Some(format!("Official Registry 不可用：{e}")),
        }
    }

    // 3. Glama MCP Directory
    let mut glama_items = Vec::new();
    let mut glama_next = None;
    if want_glama {
        let url = glama_search_url(&query, multi_cursor.glama.as_deref());
        let key = format!("glama:{url}");
        match cached_get_json(
            io,
            &CachedGetParams {
                cache_key: &key,
                url: &url,
                ttl_secs: SEARCH_TTL_SECS,
                cache_only,
                force,
                now_unix_secs: now,
                auth_pool: Some(GLAMA_KEYPOOL),
            },
        ) {
            Ok(Some(snap)) => match parse_glama_search(&snap.body) {
                Ok((items, next)) => {
                    glama_items = items;
                    glama_next = next;
                    fetched_at =
                        Some(fetched_at.map_or(snap.fetched_at, |t| t.max(snap.fetched_at)));
                    any_stale |= snap.stale;
                    any_offline |= snap.offline;
                    any_remote_ok = true;
                }
                Err(e) => {
                    if filter == SourceFilter::Glama {
                        last_err = Some(e);
                    }
                }
            },
            Ok(None) => {
                if filter == SourceFilter::Glama {
                    any_remote_ok = true;
                }
            }
            Err((status, e)) => {
                if filter == SourceFilter::Glama {
                    let hint = if matches!(status, Some(401 | 403)) {
                        format!(
                            "Glama MCP 目录需要 API Key：请在 KeyPool `{GLAMA_KEYPOOL}` 中配置 Glama Token（{e}）"
                        )
                    } else {
                        format!("Glama MCP 目录不可用：{e}")
                    };
                    last_err = Some(hint);
                }
            }
        }
    }

    // 4. Smithery Registry
    let mut smithery_items = Vec::new();
    let mut smithery_next = None;
    if want_smithery {
        let url = smithery_search_url(&query, multi_cursor.smithery.as_deref());
        let key = format!("smithery:{url}");
        match cached_get_json(
            io,
            &CachedGetParams {
                cache_key: &key,
                url: &url,
                ttl_secs: SEARCH_TTL_SECS,
                cache_only,
                force,
                now_unix_secs: now,
                auth_pool: Some(SMITHERY_KEYPOOL),
            },
        ) {
            Ok(Some(snap)) => match parse_smithery_search(&snap.body) {
                Ok((items, next)) => {
                    smithery_items = items;
                    smithery_next = next;
                    fetched_at =
                        Some(fetched_at.map_or(snap.fetched_at, |t| t.max(snap.fetched_at)));
                    any_stale |= snap.stale;
                    any_offline |= snap.offline;
                    any_remote_ok = true;
                }
                Err(e) => {
                    if filter == SourceFilter::Smithery {
                        last_err = Some(e);
                    }
                }
            },
            Ok(None) => {
                if filter == SourceFilter::Smithery {
                    any_remote_ok = true;
                }
            }
            Err((status, e)) => {
                if filter == SourceFilter::Smithery {
                    let hint = match status {
                        Some(401 | 403) => format!(
                            "Smithery 目录需要 API Key：请在 KeyPool `{SMITHERY_KEYPOOL}` 中配置 Token（{e}）"
                        ),
                        Some(404 | 410) => {
                            format!("Smithery API 当前已不可用或下线（{e}）")
                        }
                        _ => format!("Smithery 目录不可用：{e}"),
                    };
                    last_err = Some(hint);
                }
            }
        }
    }

    let items = merge_multi_source(
        curated,
        official_items,
        glama_items,
        smithery_items,
        &query,
        is_first_page,
    );

    if !any_remote_ok {
        if !items.is_empty() {
            return Ok(SearchPage {
                items,
                next_cursor: None,
                fetched_at: (now > 0).then_some(now),
                stale: true,
                offline: true,
            });
        }
        return Err(last_err.unwrap_or_else(|| "MCP 黄页暂时不可用".into()));
    }

    let next_cursor = match filter {
        SourceFilter::All => MultiCursor {
            official: official_next,
            glama: glama_next,
            smithery: smithery_next,
        }
        .encode(),
        SourceFilter::Official => official_next,
        SourceFilter::Glama => glama_next,
        SourceFilter::Smithery => smithery_next,
        SourceFilter::Curated => None,
    };

    Ok(SearchPage {
        items,
        next_cursor,
        fetched_at: fetched_at.or_else(|| (now > 0).then_some(now)),
        stale: any_stale,
        offline: any_offline,
    })
}

/// Execute `invoke-action("registry-preview")` for a pinned server record.
pub fn execute_preview(io: &dyn RegistryIo, args: &Value) -> Result<Preview, String> {
    let name = str_of(args, "name").trim();
    let version = str_of(args, "version").trim();
    let source = args
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let now = args
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_only = args
        .get("cache_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);

    if name.is_empty() {
        return Err("服务名不能为空".into());
    }

    let effective_source = match source.as_deref() {
        Some(SOURCE_CURATED) => SOURCE_CURATED,
        Some(SOURCE_GLAMA) => SOURCE_GLAMA,
        Some(SOURCE_SMITHERY) => SOURCE_SMITHERY,
        Some(SOURCE_OFFICIAL) => SOURCE_OFFICIAL,
        None | Some("all") => match version {
            CURATED_VERSION => SOURCE_CURATED,
            GLAMA_VERSION => SOURCE_GLAMA,
            SMITHERY_VERSION => SOURCE_SMITHERY,
            _ => SOURCE_OFFICIAL,
        },
        Some(other) => return Err(format!("不支持的 MCP 黄页来源 `{other}`")),
    };

    match effective_source {
        SOURCE_CURATED => {
            let entries = load_curated_entries(io, cache_only, force, now);
            curated_preview_in(&entries, name)
                .ok_or_else(|| format!("精选黄页中未找到服务 `{name}`"))
        }
        SOURCE_GLAMA => {
            let url = glama_detail_url(name)?;
            let key = format!("glama-detail:{url}");
            let snap = cached_get_json(
                io,
                &CachedGetParams {
                    cache_key: &key,
                    url: &url,
                    ttl_secs: DETAIL_TTL_SECS,
                    cache_only,
                    force,
                    now_unix_secs: now,
                    auth_pool: Some(GLAMA_KEYPOOL),
                },
            )
            .map_err(|(status, e)| {
                if matches!(status, Some(401 | 403)) {
                    format!("Glama 详情需要配置 KeyPool `{GLAMA_KEYPOOL}`（{e}）")
                } else {
                    format!("读取 Glama 服务详情失败：{e}")
                }
            })?
            .ok_or_else(|| "未找到 Glama 服务详情缓存".to_string())?;
            parse_glama_preview(name, version, &snap.body)
        }
        SOURCE_SMITHERY => {
            let url = smithery_detail_url(name)?;
            let key = format!("smithery-detail:{url}");
            let snap = cached_get_json(
                io,
                &CachedGetParams {
                    cache_key: &key,
                    url: &url,
                    ttl_secs: DETAIL_TTL_SECS,
                    cache_only,
                    force,
                    now_unix_secs: now,
                    auth_pool: Some(SMITHERY_KEYPOOL),
                },
            )
            .map_err(|(status, e)| match status {
                Some(401 | 403) => {
                    format!("Smithery 详情需要配置 KeyPool `{SMITHERY_KEYPOOL}`（{e}）")
                }
                _ => format!("读取 Smithery 服务详情失败：{e}"),
            })?
            .ok_or_else(|| "未找到 Smithery 服务详情缓存".to_string())?;
            parse_smithery_preview(name, version, &snap.body)
        }
        _ => {
            let url = official_detail_url(name, version)?;
            let key = format!("official-detail:{url}");
            let snap = cached_get_json(
                io,
                &CachedGetParams {
                    cache_key: &key,
                    url: &url,
                    ttl_secs: DETAIL_TTL_SECS,
                    cache_only,
                    force,
                    now_unix_secs: now,
                    auth_pool: None,
                },
            )
            .map_err(|(_, e)| format!("读取 Official Registry 服务详情失败：{e}"))?
            .ok_or_else(|| "未找到 Official Registry 服务详情缓存".to_string())?;
            parse_official_preview(name, version, &snap.body)
        }
    }
}

/// Wasm runtime binding for [`RegistryIo`].
#[cfg(target_arch = "wasm32")]
pub mod wasm {
    use super::*;
    use zenpie_plugin::PluginError;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::key_outcome;

    use crate::net::wasm::{DirStore, http_follow};

    struct WasmRegistryIo {
        store: DirStore,
    }

    impl RegistryIo for WasmRegistryIo {
        fn store(&self) -> &dyn Store {
            &self.store
        }

        fn http_get(
            &self,
            url: &str,
            headers: Vec<Value>,
        ) -> Result<(u16, Value, Vec<u8>), String> {
            http_follow("GET", url, headers, None, 15_000, 2).map_err(|e| e.message)
        }

        fn acquire_optional_key(&self, pool: &str) -> OptionalKey {
            match host::keypool_acquire(pool) {
                Ok((key_id, secret)) => OptionalKey::Leased { key_id, secret },
                Err(e) if e.code == "invalid-input" => OptionalKey::Unconfigured,
                Err(e) => OptionalKey::Unavailable(e.message),
            }
        }

        fn report_key(&self, pool: &str, key_id: &str, status: u16, resp_headers: &Value) {
            let (outcome, retry_after) = key_outcome(status, retry_after_ms(resp_headers));
            host::keypool_report(pool, key_id, outcome, retry_after);
        }

        fn is_pool_configured(&self, pool: &str) -> bool {
            match host::keypool_acquire(pool) {
                Ok((key_id, _)) => {
                    host::keypool_report(pool, &key_id, "ok", None);
                    true
                }
                Err(e) => e.code != "invalid-input",
            }
        }
    }

    /// Handle `invoke-action("registry-sources")`.
    pub fn sources_info() -> Result<Value, PluginError> {
        let io = WasmRegistryIo { store: DirStore };
        Ok(sources_json(
            io.is_pool_configured(GLAMA_KEYPOOL),
            io.is_pool_configured(SMITHERY_KEYPOOL),
        ))
    }

    /// Handle `invoke-action("registry-search")`.
    pub fn search(args: &Value) -> Result<Value, PluginError> {
        let io = WasmRegistryIo { store: DirStore };
        execute_search(&io, args)
            .map(|p| p.to_json())
            .map_err(PluginError::internal)
    }

    /// Handle `invoke-action("registry-preview")`.
    pub fn preview(args: &Value) -> Result<Value, PluginError> {
        let io = WasmRegistryIo { store: DirStore };
        execute_preview(&io, args)
            .map(|p| p.to_json())
            .map_err(PluginError::internal)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    type MockResp = Result<(u16, Value, Vec<u8>), String>;

    #[derive(Default)]
    struct MemStore(RefCell<BTreeMap<String, Vec<u8>>>);

    impl Store for MemStore {
        fn read(&self, key: &str) -> Option<Vec<u8>> {
            self.0.borrow().get(key).cloned()
        }

        fn write(&self, key: &str, data: &[u8]) {
            self.0.borrow_mut().insert(key.to_string(), data.to_vec());
        }

        fn delete(&self, key: &str) {
            self.0.borrow_mut().remove(key);
        }
    }

    struct MockIo {
        store: MemStore,
        responses: RefCell<BTreeMap<String, Vec<MockResp>>>,
        requests: RefCell<Vec<(String, Vec<Value>)>>,
        keys: BTreeMap<String, String>,
    }

    impl MockIo {
        fn new() -> Self {
            Self {
                store: MemStore::default(),
                responses: RefCell::new(BTreeMap::new()),
                requests: RefCell::new(Vec::new()),
                keys: BTreeMap::new(),
            }
        }

        fn push_json(&self, url: &str, status: u16, headers: Value, body: Value) {
            self.responses
                .borrow_mut()
                .entry(url.to_string())
                .or_default()
                .push(Ok((
                    status,
                    headers,
                    serde_json::to_vec(&body).unwrap_or_default(),
                )));
        }

        fn push_status(&self, url: &str, status: u16, headers: Value) {
            self.responses
                .borrow_mut()
                .entry(url.to_string())
                .or_default()
                .push(Ok((status, headers, Vec::new())));
        }

        fn push_err(&self, url: &str, err: &str) {
            self.responses
                .borrow_mut()
                .entry(url.to_string())
                .or_default()
                .push(Err(err.to_string()));
        }
    }

    impl RegistryIo for MockIo {
        fn store(&self) -> &dyn Store {
            &self.store
        }

        fn http_get(&self, url: &str, headers: Vec<Value>) -> MockResp {
            self.requests.borrow_mut().push((url.to_string(), headers));
            let mut map = self.responses.borrow_mut();
            if let Some(q) = map.get_mut(url)
                && !q.is_empty()
            {
                return q.remove(0);
            }
            Err(format!("unexpected request to {url}"))
        }

        fn acquire_optional_key(&self, pool: &str) -> OptionalKey {
            match self.keys.get(pool) {
                Some(secret) => OptionalKey::Leased {
                    key_id: "k1".into(),
                    secret: secret.clone(),
                },
                None => OptionalKey::Unconfigured,
            }
        }

        fn report_key(&self, _pool: &str, _key_id: &str, _status: u16, _resp_headers: &Value) {}

        fn is_pool_configured(&self, pool: &str) -> bool {
            self.keys.contains_key(pool)
        }
    }

    #[test]
    fn bundled_curated_catalog_matches_short_queries_and_ranks_github_first() {
        let entries = bundled_curated_entries();
        assert!(entries.len() >= 12);
        assert!(
            curated_matches_in(&entries, "gh")
                .iter()
                .any(|l| l.name == "io.github.github/github-mcp-server")
        );
        assert!(
            curated_matches_in(&entries, "db")
                .iter()
                .any(|l| l.name == "com.supabase/mcp")
        );
        assert!(
            curated_matches_in(&entries, "ai")
                .iter()
                .any(|l| l.name == "ai.exa/exa")
        );

        let noise = vec![
            Listing {
                name: "io.github.000takahashi/menzei-check".into(),
                version: "1.0.0".into(),
                title: "Menzei Check".into(),
                description: "unrelated".into(),
                streamable_http: true,
                source: Some(SOURCE_OFFICIAL.into()),
                attribution: None,
            },
            Listing {
                name: "ai.smithery/random-github".into(),
                version: "0.1.0".into(),
                title: "Random".into(),
                description: "stdio only".into(),
                streamable_http: false,
                source: Some(SOURCE_OFFICIAL.into()),
                attribution: None,
            },
        ];
        let merged = merge_multi_source(
            curated_matches_in(&entries, "github"),
            noise,
            Vec::new(),
            Vec::new(),
            "github",
            true,
        );
        assert_eq!(merged[0].name, "io.github.github/github-mcp-server");
        assert!(merged[0].streamable_http);

        let gh_preview =
            curated_preview_in(&entries, "io.github.github/github-mcp-server").expect("preview");
        assert_eq!(
            gh_preview.endpoints[0].url,
            "https://api.githubcopilot.com/mcp/"
        );
        assert!(gh_preview.endpoints[0].headers[0].bearer);
    }

    #[test]
    fn parse_curated_catalog_validates_https_host_and_headers() {
        let valid = json!({
            "schema_version": 1,
            "servers": [
                {
                    "name": "io.example/docs-mcp",
                    "title": "Example Docs",
                    "description": "Official docs",
                    "url": "https://mcp.example.com/mcp",
                    "host": "mcp.example.com",
                    "headers": [
                        {"name": "Authorization", "description": "API Key", "required": true, "bearer": true}
                    ],
                    "keywords": ["Docs", "Example"]
                },
                {
                    "name": "io.bad/plain-http",
                    "title": "Plain HTTP",
                    "url": "http://mcp.example.com/mcp",
                    "host": "mcp.example.com"
                },
                {
                    "name": "io.bad/host-mismatch",
                    "title": "Mismatch",
                    "url": "https://a.example.com/mcp",
                    "host": "b.example.com"
                },
                {
                    "name": "io.bad/localhost",
                    "title": "Localhost",
                    "url": "https://localhost/mcp",
                    "host": "localhost"
                },
                {
                    "name": "io.bad/reserved-header",
                    "title": "Bad Header",
                    "url": "https://safe.example.com/mcp",
                    "host": "safe.example.com",
                    "headers": [{"name": "Host", "description": "bad"}]
                }
            ]
        });
        let entries = parse_curated_catalog(&valid).expect("valid curated catalog");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "io.example/docs-mcp");
        assert_eq!(entries[0].headers[0].name, "authorization");
        assert_eq!(entries[0].keywords, vec!["docs", "example"]);
        assert!(parse_curated_catalog(&json!({"schema_version": 2, "servers": []})).is_err());
        assert!(parse_curated_catalog(&json!({"schema_version": 1, "servers": []})).is_err());
    }

    #[test]
    fn official_preview_binds_version_and_keeps_only_public_https_endpoints() {
        let name = "io.github.example/docs";
        let version = "1.2.3";
        let detail = official_detail_url(name, version).expect("detail url");
        assert!(detail.ends_with("io.github.example%2Fdocs/versions/1.2.3"));
        let mut body = json!({
            "server": {
                "name": name,
                "version": version,
                "title": "Example Docs",
                "remotes": [
                    {"type": "streamable-http", "url": "https://example.com/mcp", "headers": [{"name": "X-Docs-Key", "isSecret": true, "isRequired": true}]},
                    {"type": "streamable-http", "url": "https://[::ffff:127.0.0.1]/mcp"},
                    {"type": "streamable-http", "url": "https://{tenant}.example.com/mcp"},
                    {"type": "sse", "url": "https://example.com/sse"}
                ],
                "packages": [{"registryType": "npm", "identifier": "example"}]
            }
        });
        let review = parse_official_preview(name, version, &body).expect("preview");
        assert_eq!(review.endpoints.len(), 1);
        assert!(review.endpoints[0].headers[0].required);
        assert_eq!(review.unavailable.len(), 3);
        assert_eq!(review.listing.source.as_deref(), Some(SOURCE_OFFICIAL));

        body["server"]["remotes"][0]["url"] = json!("https://example.org/mcp");
        let review2 = parse_official_preview(name, version, &body).expect("changed");
        assert_ne!(review.sha256, review2.sha256);

        body["server"]["version"] = json!("1.2.4");
        assert!(parse_official_preview(name, version, &body).is_err());
    }

    #[test]
    fn glama_and_smithery_parsers_extract_endpoints_attribution_and_cursors() {
        let glama_body = json!({
            "servers": [
                {
                    "id": "uuid-1",
                    "name": "Playwright MCP",
                    "namespace": "microsoft",
                    "slug": "playwright-mcp",
                    "description": "Browser automation",
                    "url": "https://glama.ai/mcp/servers/@microsoft/playwright-mcp",
                    "mcpUrl": "https://mcp.playwright.dev/mcp"
                },
                {
                    "id": "uuid-2",
                    "name": "Local Only",
                    "namespace": "acme",
                    "slug": "local-stdio",
                    "description": "Runs locally",
                    "url": "https://glama.ai/mcp/servers/@acme/local-stdio"
                }
            ],
            "pageInfo": {
                "hasNextPage": true,
                "endCursor": "glama-cur-1"
            }
        });
        let (g_items, g_next) = parse_glama_search(&glama_body).expect("glama search");
        assert_eq!(g_items.len(), 2);
        assert_eq!(g_items[0].name, "microsoft/playwright-mcp");
        assert_eq!(g_items[0].source.as_deref(), Some(SOURCE_GLAMA));
        assert_eq!(
            g_items[0].attribution.as_deref(),
            Some("https://glama.ai/mcp/servers/@microsoft/playwright-mcp")
        );
        assert!(g_items[0].streamable_http);
        assert!(!g_items[1].streamable_http);
        assert_eq!(g_next.as_deref(), Some("glama-cur-1"));

        let g_prev = parse_glama_preview(
            "microsoft/playwright-mcp",
            GLAMA_VERSION,
            &glama_body["servers"][0],
        )
        .expect("glama preview");
        assert_eq!(g_prev.endpoints[0].url, "https://mcp.playwright.dev/mcp");
        assert_eq!(
            g_prev.attribution.as_deref(),
            Some("https://glama.ai/mcp/servers/@microsoft/playwright-mcp")
        );

        let smithery_body = json!({
            "servers": [
                {
                    "qualifiedName": "@smithery-ai/google-maps",
                    "displayName": "Google Maps",
                    "description": "Maps tools",
                    "remote": true,
                    "connections": [
                        {
                            "type": "http",
                            "deploymentUrl": "https://maps.example.com/mcp",
                            "headers": [{"name": "X-Maps-Key", "required": true}]
                        }
                    ]
                }
            ],
            "pagination": {"currentPage": 1, "pageSize": 30, "totalPages": 3, "totalCount": 75}
        });
        let (s_items, s_next) = parse_smithery_search(&smithery_body).expect("smithery search");
        assert_eq!(s_items.len(), 1);
        assert_eq!(s_items[0].name, "@smithery-ai/google-maps");
        assert_eq!(s_items[0].source.as_deref(), Some(SOURCE_SMITHERY));
        assert_eq!(
            s_items[0].attribution.as_deref(),
            Some(SMITHERY_ATTRIBUTION)
        );
        assert!(s_items[0].streamable_http);
        assert_eq!(s_next.as_deref(), Some("2"));

        let s_prev = parse_smithery_preview(
            "@smithery-ai/google-maps",
            SMITHERY_VERSION,
            &smithery_body["servers"][0],
        )
        .expect("smithery preview");
        assert_eq!(s_prev.endpoints[0].url, "https://maps.example.com/mcp");
        assert_eq!(s_prev.endpoints[0].headers[0].name, "x-maps-key");
    }

    #[test]
    fn swr_etag_304_cooldown_and_offline_fallback_work_in_storage() {
        let io = MockIo::new();
        let url = official_search_url("docs", None);
        let first_body = json!({
            "servers": [{
                "server": {
                    "name": "io.example/docs",
                    "version": "1.0.0",
                    "title": "Docs",
                    "description": "Docs MCP",
                    "remotes": [{"type": "streamable-http", "url": "https://docs.example.com/mcp"}]
                }
            }]
        });
        io.push_json(
            &url,
            200,
            json!([header("etag", "\"v1\"")]),
            first_body.clone(),
        );
        // 1. Live fetch populates cache
        let p1 = execute_search(
            &io,
            &json!({"query": "docs", "source": "official", "now_unix_secs": 1000}),
        )
        .expect("initial fetch");
        assert_eq!(p1.items.len(), 1);
        assert!(!p1.stale && !p1.offline);
        assert_eq!(io.requests.borrow().len(), 1);

        // 2. Within Fresh TTL (15m) -> served from cache without HTTP call
        let p2 = execute_search(
            &io,
            &json!({"query": "docs", "source": "official", "now_unix_secs": 1200}),
        )
        .expect("fresh hit");
        assert_eq!(p2.items.len(), 1);
        assert_eq!(io.requests.borrow().len(), 1);

        // 3. Past Fresh TTL -> sends If-None-Match and refreshes on 304
        io.push_status(&url, 304, json!([header("etag", "\"v1\"")]));
        let p3 = execute_search(
            &io,
            &json!({"query": "docs", "source": "official", "now_unix_secs": 2000}),
        )
        .expect("304 refresh");
        assert_eq!(p3.items.len(), 1);
        assert!(!p3.stale && !p3.offline);
        assert_eq!(p3.fetched_at, Some(2000));
        assert_eq!(
            header_value(
                &Value::Array(io.requests.borrow()[1].1.clone()),
                "if-none-match"
            )
            .as_deref(),
            Some("\"v1\"")
        );

        // 4. Past Fresh TTL again + network failure -> returns stale offline cache & sets cooldown
        io.push_err(&url, "dns timeout");
        let p4 = execute_search(
            &io,
            &json!({"query": "docs", "source": "official", "now_unix_secs": 3000}),
        )
        .expect("offline fallback");
        assert_eq!(p4.items.len(), 1);
        assert!(p4.stale && p4.offline);
        assert_eq!(io.requests.borrow().len(), 3);

        // 5. During cooldown (3000 + 30 < 3060) -> skips HTTP and serves offline cache
        let p5 = execute_search(
            &io,
            &json!({"query": "docs", "source": "official", "now_unix_secs": 3030}),
        )
        .expect("cooldown hit");
        assert!(p5.stale && p5.offline);
        assert_eq!(io.requests.borrow().len(), 3);
    }

    #[test]
    fn all_sources_gracefully_skips_401_optional_sources_and_deduplicates() {
        let io = MockIo::new();
        io.push_err(CURATED_CATALOG_URL, "offline");
        let off_url = official_search_url("github", None);
        io.push_json(
            &off_url,
            200,
            json!([]),
            json!({
                "servers": [{
                    "server": {
                        "name": "io.github.github/github-mcp-server",
                        "version": "2.0.0",
                        "title": "GitHub Official",
                        "description": "Official",
                        "remotes": [{"type": "streamable-http", "url": "https://api.githubcopilot.com/mcp/"}]
                    }
                }],
                "metadata": {"nextCursor": "off-2"}
            }),
        );
        // Glama returns 401 (no key configured), Smithery returns 410 -> both skipped gracefully in "all"
        io.push_status(&glama_search_url("github", None), 401, json!([]));
        io.push_status(&smithery_search_url("github", None), 410, json!([]));

        let page = execute_search(
            &io,
            &json!({"query": "github", "source": "all", "now_unix_secs": 5000}),
        )
        .expect("all search succeeds");
        assert_eq!(page.items[0].name, "io.github.github/github-mcp-server");
        assert_eq!(
            page.items[0].version, "2.0.0",
            "pinned curated entry upgrades to Official versioned record"
        );
        assert_eq!(
            page.items
                .iter()
                .filter(|i| i.name == "io.github.github/github-mcp-server")
                .count(),
            1,
            "deduplicated across curated and official"
        );
        let decoded = MultiCursor::decode(page.next_cursor.as_deref().expect("composite cursor"));
        assert_eq!(decoded.official.as_deref(), Some("off-2"));

        // Explicitly querying Glama alone with 401 surfaces clear KeyPool hint.
        io.push_status(&glama_search_url("github", None), 401, json!([]));
        let glama_err = execute_search(
            &io,
            &json!({"query": "github", "source": "glama", "force": true, "now_unix_secs": 5001}),
        )
        .unwrap_err();
        assert!(glama_err.contains(GLAMA_KEYPOOL));
    }

    #[test]
    fn capabilities_sources_wire_contract_and_preview_routing() {
        let caps = capabilities_json();
        assert_eq!(caps["registry_http"], true);
        assert_eq!(caps["registry_search"], true);
        assert_eq!(
            caps["sources"],
            json!(["curated", "official", "glama", "smithery"])
        );

        let srcs = sources_json(true, false);
        let arr = srcs.as_array().expect("Vec<SourceDescriptor> array");
        assert_eq!(arr.len(), 4);
        assert_eq!(arr[2]["id"], "glama");
        assert_eq!(arr[2]["auth_configured"], true);
        assert_eq!(arr[2]["attribution"], GLAMA_ATTRIBUTION);
        assert_eq!(arr[3]["id"], "smithery");
        assert_eq!(arr[3]["auth_configured"], false);

        // MultiCursor round-trip across all 3 remote sources.
        let mc = MultiCursor {
            official: Some("off/1+2".into()),
            glama: Some("glama=cur".into()),
            smithery: Some("3".into()),
        };
        let encoded = mc.encode().expect("encoded");
        assert_eq!(MultiCursor::decode(&encoded), mc);

        // Preview routing across curated, glama, smithery, and official.
        let io = MockIo::new();
        io.push_err(CURATED_CATALOG_URL, "offline");
        let curated_prev = execute_preview(
            &io,
            &json!({
                "name": "io.github.upstash/context7",
                "version": CURATED_VERSION,
                "now_unix_secs": 9000
            }),
        )
        .expect("curated preview");
        assert_eq!(curated_prev.listing.source.as_deref(), Some(SOURCE_CURATED));
        assert_eq!(curated_prev.endpoints[0].host, "mcp.context7.com");

        let g_url = glama_detail_url("microsoft/playwright-mcp").expect("glama url");
        io.push_json(
            &g_url,
            200,
            json!([]),
            json!({
                "namespace": "microsoft",
                "slug": "playwright-mcp",
                "name": "Playwright",
                "url": "https://glama.ai/mcp/servers/@microsoft/playwright-mcp",
                "mcpUrl": "https://mcp.playwright.dev/mcp"
            }),
        );
        let glama_prev = execute_preview(
            &io,
            &json!({
                "name": "microsoft/playwright-mcp",
                "version": GLAMA_VERSION,
                "source": "glama",
                "now_unix_secs": 9000
            }),
        )
        .expect("glama preview");
        assert_eq!(glama_prev.listing.source.as_deref(), Some(SOURCE_GLAMA));
        assert_eq!(glama_prev.endpoints[0].host, "mcp.playwright.dev");

        let s_url = smithery_detail_url("@smithery-ai/google-maps").expect("smithery url");
        io.push_json(
            &s_url,
            200,
            json!([]),
            json!({
                "qualifiedName": "@smithery-ai/google-maps",
                "displayName": "Google Maps",
                "connections": [{"type": "http", "deploymentUrl": "https://maps.example.com/mcp"}]
            }),
        );
        let smithery_prev = execute_preview(
            &io,
            &json!({
                "name": "@smithery-ai/google-maps",
                "version": SMITHERY_VERSION,
                "source": "smithery",
                "now_unix_secs": 9000
            }),
        )
        .expect("smithery preview");
        assert_eq!(
            smithery_prev.listing.source.as_deref(),
            Some(SOURCE_SMITHERY)
        );
        assert_eq!(smithery_prev.endpoints[0].host, "maps.example.com");
    }
}
