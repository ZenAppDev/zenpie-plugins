//! Listing ranking, multi-source merging/deduplication, and composite pagination cursor.

use std::collections::BTreeSet;

use crate::net::percent_encode;

use super::{
    Listing, SOURCE_CURATED, SOURCE_GLAMA, SOURCE_OFFICIAL, SOURCE_SMITHERY, canonical_mcp_slug,
};

/// Canonical deduplication key across yellow-pages sources (case-insensitive, ignores leading `@`).
fn dedup_name_key(name: &str) -> String {
    name.trim().trim_start_matches('@').to_ascii_lowercase()
}

/// True if every whitespace-separated lowercase token appears in listing fields.
pub fn matches_listing_query(item: &Listing, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let name_low = item.name.to_ascii_lowercase();
    let title_low = item.title.to_ascii_lowercase();
    let desc_low = item.description.to_ascii_lowercase();
    let mut hay = String::with_capacity(name_low.len() + title_low.len() + desc_low.len() + 2);
    hay.push_str(&name_low);
    hay.push(' ');
    hay.push_str(&title_low);
    hay.push(' ');
    hay.push_str(&desc_low);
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
        let title_low = item.title.to_ascii_lowercase();
        let tail_low = item
            .name
            .rsplit('/')
            .next()
            .unwrap_or(&item.name)
            .to_ascii_lowercase();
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
                let mut upgraded = official.remove(pos);
                if upgraded.category.is_none() {
                    upgraded.category = c.category;
                }
                out.push(upgraded);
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
            parts.push(crate::cat2("o=", &percent_encode(o)));
        }
        if let Some(g) = self.glama.as_deref().filter(|s| !s.is_empty()) {
            parts.push(crate::cat2("g=", &percent_encode(g)));
        }
        if let Some(s) = self.smithery.as_deref().filter(|s| !s.is_empty()) {
            parts.push(crate::cat2("s=", &percent_encode(s)));
        }
        if parts.is_empty() {
            return None;
        }
        let encoded = crate::cat2("v1:", &parts.join("&"));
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
