//! Curated MCP catalog parsing, offline bundled fallback, matching, and preview generation.

use std::collections::BTreeSet;

use serde_json::Value;
use zenpie_plugins_kit::str_of;

use crate::net::{clean_text, validate_public_https_url};

use super::{
    BUNDLED_CURATED_JSON, CURATED_VERSION, Endpoint, HeaderField, Listing, MAX_CURATED_SERVERS,
    Preview, SOURCE_CURATED, safe_header, valid_curated_category, valid_official_record,
};

/// A validated curated MCP server entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuratedEntry {
    pub name: String,
    pub title: String,
    pub category: Option<String>,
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
            category: self.category.clone(),
        }
    }

    /// True if all whitespace-separated lowercase tokens appear in name/title/category/description/url/keywords.
    pub fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let hay = format!(
            "{} {} {} {} {} {}",
            self.name.to_ascii_lowercase(),
            self.title.to_ascii_lowercase(),
            self.category.as_deref().unwrap_or_default(),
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
                let console_url_raw = str_of(h, "console_url").trim();
                let console_url = if console_url_raw.is_empty() {
                    None
                } else {
                    validate_public_https_url(console_url_raw, 1024)
                        .map(|_| console_url_raw.to_string())
                };
                headers.push(HeaderField {
                    name: hname,
                    description: clean_text(str_of(h, "description"), 240),
                    required: h.get("required").and_then(Value::as_bool).unwrap_or(false),
                    bearer: h.get("bearer").and_then(Value::as_bool).unwrap_or(false),
                    console_url,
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
        let category_raw = str_of(raw, "category").trim().to_ascii_lowercase();
        let category = (!category_raw.is_empty() && valid_curated_category(&category_raw))
            .then_some(category_raw);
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
            category,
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
