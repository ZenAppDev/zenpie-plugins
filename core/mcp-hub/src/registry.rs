//! Multi-source MCP Yellow Pages inside `core/mcp-hub`:
//! - **Curated** (`catalogs/mcp-curated.json` on GitHub with compile-time bundled offline fallback)
//! - **Official MCP Registry** (`https://registry.modelcontextprotocol.io/v0.1/servers`)
//! - **Glama MCP Directory** (`https://glama.ai/api/mcp/v1/servers`, optional `registry-glama` KeyPool)
//! - **Smithery Registry** (`https://api.smithery.ai/servers`, optional `registry-smithery` KeyPool)
//!
//! All caching (SWR, `If-None-Match` ETag revalidation, error cooldown, offline fallback, and
//! 64-entry LRU eviction) lives inside plugin `DirStorage` using host-injected `now_unix_secs`
//! (never calling `SystemTime::now()` on `wasm32-unknown-unknown`).

mod curated;
mod external;
mod fetch;
mod merge;
mod official;
#[cfg(test)]
mod tests;
#[cfg(target_arch = "wasm32")]
pub mod wasm;

use serde_json::Value;

use crate::net::{LruCache, sha256_hex};
use crate::{opt_str_val, parse_static_json};

pub use curated::{
    CuratedAuthMode, CuratedEntry, bundled_curated_entries, curated_matches_in,
    curated_meta_action, curated_preview_in, infer_listing_category, parse_curated_catalog,
};
pub use external::{
    glama_detail_url, glama_search_url, parse_glama_preview, parse_glama_search,
    parse_smithery_preview, parse_smithery_search, smithery_detail_url, smithery_search_url,
};
pub use fetch::{
    CachedGetParams, CachedSnap, OptionalKey, RegistryIo, cache_read, cached_get_json,
    execute_preview, execute_search,
};
pub use merge::{MultiCursor, matches_listing_query, merge_multi_source, rank_listings};
pub use official::{
    official_detail_url, official_search_url, parse_official_preview, parse_official_search,
    parse_remote_endpoint,
};

/// Remote curated catalog URL (updated independently from host releases).
pub const CURATED_CATALOG_URL: &str =
    "https://raw.githubusercontent.com/ZenAppDev/zenpie-plugins/main/catalogs/mcp-curated.json";
/// Compile-time offline fallback for the curated catalog (lives in plugin Wasm, never in host).
pub const BUNDLED_CURATED_JSON: &str =
    include_str!(concat!(env!("OUT_DIR"), "/mcp-curated.min.json"));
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

/// Supported curated MCP directory categories.
pub const CURATED_CATEGORIES: [&str; 6] = ["dev", "docs", "data", "design", "search", "ops"];

/// Validate whether `category` is one of [`CURATED_CATEGORIES`].
pub fn valid_curated_category(category: &str) -> bool {
    CURATED_CATEGORIES.contains(&category)
}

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
            other => Err(crate::cat3("不支持的 MCP 目录来源 `", other, "`")),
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
    pub category: Option<String>,
}

impl Listing {
    /// Serialize to `zenpie_api::mcp_registry::Listing` wire JSON.
    pub fn to_json(&self) -> Value {
        let mut obj = jobj!(
            "name": self.name.as_str(),
            "canonical_slug": canonical_mcp_slug(&self.name),
            "version": self.version.as_str(),
            "title": self.title.as_str(),
            "description": self.description.as_str(),
            "streamable_http": self.streamable_http,
        );
        if let Some(src) = &self.source {
            obj["source"] = Value::String(src.clone());
        }
        if let Some(attr) = &self.attribution {
            obj["attribution"] = Value::String(attr.clone());
        }
        if let Some(cat) = &self.category {
            obj["category"] = Value::String(cat.clone());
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
        jobj!(
            "items": self.items.iter().map(Listing::to_json).collect::<Vec<_>>(),
            "next_cursor": opt_str_val(self.next_cursor.as_deref()),
            "fetched_at": self.fetched_at,
            "stale": self.stale,
            "offline": self.offline,
        )
    }
}

/// HTTP header field requiring user input (`zenpie_api::mcp_registry::HeaderField`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderField {
    pub name: String,
    pub description: String,
    pub required: bool,
    pub bearer: bool,
    pub console_url: Option<String>,
}

impl HeaderField {
    fn to_json(&self) -> Value {
        let mut obj = jobj!(
            "name": self.name.as_str(),
            "description": self.description.as_str(),
            "required": self.required,
            "bearer": self.bearer,
        );
        if let Some(url) = &self.console_url {
            obj["console_url"] = Value::String(url.clone());
        }
        obj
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
        jobj!(
            "url": self.url.as_str(),
            "host": self.host.as_str(),
            "headers": self.headers.iter().map(HeaderField::to_json).collect::<Vec<_>>(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub listing: Listing,
    pub endpoints: Vec<Endpoint>,
    pub unavailable: Vec<String>,
    pub sha256: String,
    pub attribution: Option<String>,
    pub auth_mode: Option<String>,
}

impl Preview {
    pub fn build(
        listing: Listing,
        endpoints: Vec<Endpoint>,
        unavailable: Vec<String>,
        attribution: Option<String>,
    ) -> Self {
        let canonical = Value::Array(vec![
            listing.to_json(),
            Value::Array(endpoints.iter().map(Endpoint::to_json).collect()),
            Value::Array(unavailable.iter().cloned().map(Value::String).collect()),
        ]);
        let bytes = crate::to_json_bytes(&canonical);
        let sha256 = sha256_hex(&bytes);
        Self {
            listing,
            endpoints,
            unavailable,
            sha256,
            attribution,
            auth_mode: None,
        }
    }

    pub fn with_auth_mode(mut self, mode: CuratedAuthMode) -> Self {
        self.auth_mode = Some(mode.as_str().to_string());
        self
    }

    pub fn to_json(&self) -> Value {
        let mut obj = jobj!(
            "listing": self.listing.to_json(),
            "endpoints": self.endpoints.iter().map(Endpoint::to_json).collect::<Vec<_>>(),
            "unavailable": self.unavailable.iter().cloned().map(Value::String).collect::<Vec<_>>(),
            "sha256": self.sha256.as_str(),
        );
        if let Some(attr) = &self.attribution {
            obj["attribution"] = Value::String(attr.clone());
        }
        if let Some(mode) = &self.auth_mode {
            obj["auth_mode"] = Value::String(mode.clone());
            obj["oauth_supported"] = Value::Bool(mode == "oauth");
        }
        obj
    }
}

/// Capabilities metadata returned by `invoke-action("registry-capabilities")`.
pub fn capabilities_json() -> Value {
    parse_static_json(
        r#"{"registry_http":true,"registry_search":true,"sources":["curated","official","glama","smithery"]}"#,
    )
}

/// Source descriptor list returned by `invoke-action("registry-sources")`
/// (wire-compatible with `Vec<zenpie_api::mcp_registry::SourceDescriptor>`).
pub fn sources_json(glama_configured: bool, smithery_configured: bool) -> Value {
    let mut out = parse_static_json(
        r#"[
  {"id":"curated","label":"精选","enabled":true,"auth_configured":false,"attribution":null},
  {"id":"official","label":"官方目录","enabled":true,"auth_configured":false,"attribution":null},
  {"id":"glama","label":"Glama","enabled":true,"auth_configured":false,"attribution":"https://glama.ai"},
  {"id":"smithery","label":"Smithery","enabled":true,"auth_configured":false,"attribution":"https://smithery.ai"}
]"#,
    );
    if let Some(arr) = out.as_array_mut() {
        arr[2]["auth_configured"] = Value::Bool(glama_configured);
        arr[3]["auth_configured"] = Value::Bool(smithery_configured);
    }
    out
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

pub fn is_generic_mcp_slug(slug: &str) -> bool {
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
