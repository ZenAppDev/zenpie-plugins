//! Glama MCP Directory and Smithery Registry URL builders and response parsers.

use std::collections::BTreeSet;

use serde_json::Value;
use zenpie_plugins_kit::str_of;

use crate::net::{clean_text, percent_encode, validate_public_https_url};

use super::official::parse_remote_endpoint;
use super::{
    Endpoint, GLAMA_API_URL, GLAMA_ATTRIBUTION, GLAMA_VERSION, HeaderField, Listing, Preview,
    SMITHERY_API_URL, SMITHERY_ATTRIBUTION, SMITHERY_VERSION, SOURCE_GLAMA, SOURCE_SMITHERY,
    extended_path_part, safe_header,
};

// -----------------------------------------------------------------------------
// Glama MCP Directory
// -----------------------------------------------------------------------------

/// Build Glama MCP Directory search URL.
pub fn glama_search_url(query: &str, cursor: Option<&str>) -> String {
    let mut url = crate::cat2(GLAMA_API_URL, "?first=30");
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
        Ok(crate::cat5(
            GLAMA_API_URL,
            "/",
            &percent_encode(ns),
            "/",
            &percent_encode(slug),
        ))
    } else if extended_path_part(trimmed, 128) {
        Ok(crate::cat3(GLAMA_API_URL, "/", &percent_encode(trimmed)))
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
        crate::cat3(ns, "/", slug)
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
        category: None,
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
// Smithery Registry
// -----------------------------------------------------------------------------

/// Build Smithery Registry search URL.
pub fn smithery_search_url(query: &str, cursor: Option<&str>) -> String {
    let mut url = crate::cat2(SMITHERY_API_URL, "?pageSize=30");
    if !query.is_empty() {
        url.push_str("&q=");
        url.push_str(&percent_encode(query));
    }
    if let Some(page) = cursor
        .and_then(|c| c.parse::<u32>().ok())
        .filter(|&p| p >= 2)
    {
        url.push_str("&page=");
        url.push_str(&crate::u_str(page as usize));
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
    Ok(crate::cat3(SMITHERY_API_URL, "/", &percent_encode(trimmed)))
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
                                                console_url: None,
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
        category: None,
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
