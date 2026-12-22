//! Curated MCP catalog parsing, offline bundled fallback, matching, and preview generation.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde_json::Value;
use zenpie_plugins_kit::str_of;

use crate::net::{clean_text, validate_public_https_url};
use crate::{cat2, cat5, opt_str_val, parse_static_json, set_field, strs_to_json, u_str};

use super::{
    BUNDLED_CURATED_JSON, CURATED_VERSION, Endpoint, HeaderField, Listing, MAX_CURATED_SERVERS,
    Preview, SOURCE_CURATED, SOURCE_GLAMA, SOURCE_OFFICIAL, SOURCE_SMITHERY, safe_header,
    valid_curated_category, valid_official_record,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CuratedAuthMode {
    Keyless,
    Headers,
    OAuth,
}

impl CuratedAuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keyless => "keyless",
            Self::Headers => "headers",
            Self::OAuth => "oauth",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "keyless" | "none" => Some(Self::Keyless),
            "headers" | "header" | "api_key" => Some(Self::Headers),
            "oauth" | "oauth2" => Some(Self::OAuth),
            _ => None,
        }
    }

    pub fn is_oauth(self) -> bool {
        matches!(self, Self::OAuth)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuratedEntry {
    pub name: String,
    pub title: String,
    pub category: Option<String>,
    pub auth_mode: CuratedAuthMode,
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
        let mut hay = cat5(
            &self.name.to_ascii_lowercase(),
            " ",
            &self.title.to_ascii_lowercase(),
            " ",
            self.category.as_deref().unwrap_or_default(),
        );
        hay.push(' ');
        hay.push_str(&self.description.to_ascii_lowercase());
        hay.push(' ');
        hay.push_str(&self.url.to_ascii_lowercase());
        hay.push(' ');
        hay.push_str(&self.keywords.join(" ").to_ascii_lowercase());
        query.split_whitespace().all(|tok| hay.contains(tok))
    }

    pub fn preview(&self) -> Preview {
        let listing = self.listing();
        let endpoints = vec![Endpoint {
            url: self.url.clone(),
            host: self.host.clone(),
            headers: self.headers.clone(),
        }];
        Preview::build(listing, endpoints, Vec::new(), None).with_auth_mode(self.auth_mode)
    }
}

/// Validate and parse `catalogs/mcp-curated.json`.
pub fn parse_curated_catalog(body: &Value) -> Result<Vec<CuratedEntry>, String> {
    let version = body
        .get("schema_version")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    if version != 1 {
        return Err(cat2("不支持的精选 MCP 黄页版本 ", &u_str(version as usize)));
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
        let auth_mode = CuratedAuthMode::parse(str_of(raw, "auth_mode")).unwrap_or_else(|| {
            if headers.iter().any(|h| h.required) {
                CuratedAuthMode::Headers
            } else {
                CuratedAuthMode::Keyless
            }
        });
        out.push(CuratedEntry {
            name,
            title,
            category,
            auth_mode,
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

/// Parse compile-time bundled `catalogs/mcp-curated.json` once and cache in memory.
pub fn bundled_curated_slice() -> &'static [CuratedEntry] {
    static BUNDLED: OnceLock<Vec<CuratedEntry>> = OnceLock::new();
    BUNDLED.get_or_init(|| {
        serde_json::from_str::<Value>(BUNDLED_CURATED_JSON)
            .ok()
            .and_then(|v| parse_curated_catalog(&v).ok())
            .unwrap_or_default()
    })
}

/// Parse compile-time bundled `catalogs/mcp-curated.json` as offline fallback.
pub fn bundled_curated_entries() -> Vec<CuratedEntry> {
    bundled_curated_slice().to_vec()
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

const CATEGORY_DEFS: [(&str, &str); 7] = [
    ("all", "全部"),
    ("dev", "代码与 Git"),
    ("docs", "文档检索"),
    ("data", "数据库与云"),
    ("design", "设计与协作"),
    ("search", "搜索与网页"),
    ("ops", "运维监控"),
];

const CATEGORY_KEYWORD_RULES: [(&str, &[&str]); 5] = [
    (
        "design",
        &["figma", "canva", "sketch", "design", "设计", "画板", "图层"],
    ),
    (
        "search",
        &[
            "search",
            "exa",
            "tavily",
            "firecrawl",
            "brave",
            "scrape",
            "crawl",
            "搜索",
            "抓取",
        ],
    ),
    (
        "data",
        &[
            "postgres",
            "supabase",
            "neon",
            "mysql",
            "redis",
            "stripe",
            "posthog",
            "sql",
            "database",
            "数据库",
            "账单",
            "埋点",
        ],
    ),
    (
        "ops",
        &[
            "vercel", "sentry", "netlify", "grafana", "datadog", "docker", "k8s", "deploy", "部署",
            "监控", "告警", "运维",
        ],
    ),
    (
        "docs",
        &[
            "context7",
            "notion",
            "deepwiki",
            "wiki",
            "docs",
            "文档",
            "知识库",
        ],
    ),
];

const KEYLESS_DESC_HINTS: [&str; 3] = ["免密钥", "免鉴权", "keyless"];
const REQUIRED_DESC_HINTS: [&str; 4] = ["必填", "api key", "token", "密钥"];

fn lookup_curated_by_name_or_host<'a>(
    entries: &'a [CuratedEntry],
    name: &str,
    title_or_host: &str,
) -> Option<&'a CuratedEntry> {
    let n = name.trim().to_ascii_lowercase();
    let h = title_or_host.trim().to_ascii_lowercase();
    entries.iter().find(|e| {
        e.name.eq_ignore_ascii_case(&n)
            || (!n.is_empty() && n.contains(&e.host.to_ascii_lowercase()))
            || (!h.is_empty()
                && (e.host.eq_ignore_ascii_case(&h) || e.title.eq_ignore_ascii_case(&h)))
    })
}

#[inline(never)]
fn infer_category(
    known: Option<&CuratedEntry>,
    explicit: Option<&str>,
    name: &str,
    title: &str,
    description: &str,
) -> &'static str {
    if let Some(code) = explicit.map(|s| s.trim().to_ascii_lowercase())
        && let Some((canon, _)) = CATEGORY_DEFS
            .iter()
            .find(|(c, _)| *c == code && *c != "all")
    {
        return canon;
    }
    if let Some(known) = known
        && let Some(cat) = known.category.as_deref()
        && let Some((canon, _)) = CATEGORY_DEFS.iter().find(|(c, _)| *c == cat && *c != "all")
    {
        return canon;
    }
    let hay = cat5(
        &name.to_ascii_lowercase(),
        " ",
        &title.to_ascii_lowercase(),
        " ",
        &description.to_ascii_lowercase(),
    );
    for (cat, kws) in CATEGORY_KEYWORD_RULES {
        if kws.iter().any(|k| hay.contains(k)) {
            return cat;
        }
    }
    "dev"
}

fn category_label_for(code: &str) -> &'static str {
    CATEGORY_DEFS
        .iter()
        .find(|(c, _)| *c == code)
        .map_or("代码与 Git", |(_, label)| *label)
}

fn source_badge_for(source: Option<&str>) -> Option<&'static str> {
    match source?.trim().to_ascii_lowercase().as_str() {
        SOURCE_CURATED => Some("官方精选"),
        SOURCE_OFFICIAL => Some("Official Registry"),
        SOURCE_GLAMA => Some("Glama"),
        SOURCE_SMITHERY => Some("Smithery"),
        _ => None,
    }
}

pub fn infer_listing_category(curated: &[CuratedEntry], item: &Listing) -> &'static str {
    let known = lookup_curated_by_name_or_host(curated, &item.name, &item.title);
    infer_category(
        known,
        item.category.as_deref(),
        &item.name,
        &item.title,
        &item.description,
    )
}

#[inline(never)]
fn infer_auth_badge(
    known: Option<&CuratedEntry>,
    explicit_headers: Option<&Value>,
    description: &str,
) -> (&'static str, &'static str, bool, bool, &'static str) {
    if let Some(known) = known
        && known.auth_mode.is_oauth()
    {
        return (
            "oauth",
            "OAuth 登录",
            !known.headers.is_empty(),
            true,
            "oauth",
        );
    }
    if let Some(arr) = explicit_headers.and_then(Value::as_array) {
        let req = arr
            .iter()
            .any(|h| h.get("required").and_then(Value::as_bool).unwrap_or(false));
        if req {
            return ("required_key", "需密钥", false, false, "headers");
        }
        return ("keyless", "免密钥", !arr.is_empty(), false, "keyless");
    }
    if let Some(known) = known {
        let req = known.headers.iter().any(|h| h.required);
        if req {
            return ("required_key", "需密钥", false, false, "headers");
        }
        return (
            "keyless",
            "免密钥",
            !known.headers.is_empty(),
            false,
            known.auth_mode.as_str(),
        );
    }
    let desc = description.to_ascii_lowercase();
    if KEYLESS_DESC_HINTS.iter().any(|k| desc.contains(k)) {
        ("keyless", "免密钥", false, false, "keyless")
    } else if REQUIRED_DESC_HINTS.iter().any(|k| desc.contains(k)) {
        ("required_key", "需密钥", false, false, "headers")
    } else {
        ("keyless", "免密钥", false, false, "keyless")
    }
}

fn header_to_json(h: &HeaderField) -> Value {
    let mut obj = jobj!(
        "name": h.name.as_str(),
        "description": h.description.as_str(),
        "required": h.required,
        "bearer": h.bearer,
    );
    if let Some(url) = &h.console_url {
        set_field(&mut obj, "console_url", Value::String(url.clone()));
    }
    obj
}

#[inline(never)]
fn curated_entry_meta_json(e: &CuratedEntry) -> Value {
    let oauth_supported = e.auth_mode.is_oauth();
    let required_key = e.headers.iter().any(|h| h.required);
    let optional_key_available = !required_key && !e.headers.is_empty();
    let (auth_badge, auth_pill_label) = if oauth_supported {
        ("oauth", "OAuth 登录")
    } else if required_key {
        ("required_key", "需密钥")
    } else {
        ("keyless", "免密钥")
    };
    let console_url = e.headers.iter().find_map(|h| h.console_url.as_deref());
    jobj!(
        "name": e.name.as_str(),
        "title": e.title.as_str(),
        "category": opt_str_val(e.category.as_deref()),
        "auth_mode": e.auth_mode.as_str(),
        "description": e.description.as_str(),
        "url": e.url.as_str(),
        "host": e.host.as_str(),
        "keywords": strs_to_json(&e.keywords),
        "required_key": required_key,
        "optional_key_available": optional_key_available,
        "oauth_supported": oauth_supported,
        "auth_badge": auth_badge,
        "auth_pill_label": auth_pill_label,
        "console_url": opt_str_val(console_url),
        "headers": e.headers.iter().map(header_to_json).collect::<Vec<_>>(),
    )
}

#[inline(never)]
fn enrich_listing_meta_json(curated: &[CuratedEntry], item: &Value) -> Value {
    let name = str_of(item, "name");
    let title = str_of(item, "title");
    let description = str_of(item, "description");
    let explicit_cat = item.get("category").and_then(Value::as_str);
    let known = lookup_curated_by_name_or_host(curated, name, title);
    let cat = infer_category(known, explicit_cat, name, title, description);
    let (badge, pill, optional_key, oauth_supported, auth_mode) =
        infer_auth_badge(known, item.get("headers"), description);
    let console_url = known.and_then(|e| e.headers.iter().find_map(|h| h.console_url.as_deref()));
    let src = item.get("source").and_then(Value::as_str);
    jobj!(
        "name": name,
        "category": cat,
        "category_label": category_label_for(cat),
        "auth_mode": auth_mode,
        "oauth_supported": oauth_supported,
        "auth_badge": badge,
        "auth_pill_label": pill,
        "optional_key_available": optional_key,
        "source_badge": opt_str_val(source_badge_for(src)),
        "console_url": opt_str_val(console_url),
    )
}

const CURATED_SOURCES_STATIC: &str = r#"[{"id":"all","label":"全部","badge_label":null,"preview_hint":null,"optional_key_pool":null,"optional_key_label":null,"attribution":null},{"id":"curated","label":"官方精选","badge_label":"官方精选","preview_hint":"curated","optional_key_pool":null,"optional_key_label":null,"attribution":null},{"id":"official","label":"Official Registry","badge_label":"Official Registry","preview_hint":"official","optional_key_pool":null,"optional_key_label":null,"attribution":null},{"id":"glama","label":"Glama","badge_label":"Glama","preview_hint":"glama","optional_key_pool":"registry-glama","optional_key_label":"Glama 目录搜索密钥","attribution":"https://glama.ai"},{"id":"smithery","label":"Smithery","badge_label":"Smithery","preview_hint":"smithery","optional_key_pool":"registry-smithery","optional_key_label":"Smithery 目录搜索密钥","attribution":"https://smithery.ai"}]"#;

fn curated_meta_base() -> &'static Value {
    static BASE: OnceLock<Value> = OnceLock::new();
    BASE.get_or_init(|| {
        let categories: Vec<Value> = CATEGORY_DEFS
            .iter()
            .map(|(code, label)| jobj!("code": *code, "label": *label))
            .collect();
        let rules: Vec<Value> = CATEGORY_KEYWORD_RULES
            .iter()
            .map(|(cat, kws)| {
                jobj!(
                    "category": *cat,
                    "keywords": Value::Array(kws.iter().map(|k| Value::String((*k).to_string())).collect()),
                )
            })
            .collect();
        let curated = bundled_curated_slice();
        let entries: Vec<Value> = curated.iter().map(curated_entry_meta_json).collect();
        jobj!(
            "schema_version": 1u64,
            "sources": parse_static_json(CURATED_SOURCES_STATIC),
            "categories": categories,
            "category_rules": jobj!("default_category": "dev", "rules": rules),
            "auth_badge_rules": jobj!(
                "keyless_label": "免密钥",
                "required_label": "需密钥",
                "keyless_hints": Value::Array(KEYLESS_DESC_HINTS.iter().map(|s| Value::String((*s).to_string())).collect()),
                "required_hints": Value::Array(REQUIRED_DESC_HINTS.iter().map(|s| Value::String((*s).to_string())).collect()),
            ),
            "entries": entries,
        )
    })
}

/// Build `ui-decl#invoke-action("mcp-curated-meta")` response directly from bundled `mcp-curated.json`.
/// Optionally enriches caller-supplied `listings` with category, auth badge, source badge, and console URL.
pub fn curated_meta_action(call: &Value) -> Value {
    let mut out = curated_meta_base().clone();

    if let Some(listings) = call.get("listings").and_then(Value::as_array) {
        let curated = bundled_curated_slice();
        let mut enriched = Vec::with_capacity(listings.len());
        for item in listings {
            enriched.push(enrich_listing_meta_json(curated, item));
        }
        set_field(&mut out, "enriched_listings", Value::Array(enriched));
    }

    out
}
