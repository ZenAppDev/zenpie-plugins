//! Official MCP Registry URL builders and response parsers.

use std::collections::BTreeSet;

use serde_json::Value;
use zenpie_plugins_kit::str_of;

use crate::net::{clean_text, percent_encode, validate_public_https_url};
use crate::{cat2, cat5};

use super::{
    Endpoint, HeaderField, Listing, OFFICIAL_REGISTRY_URL, Preview, SOURCE_OFFICIAL, safe_header,
    valid_official_record,
};

/// Build Official MCP Registry search URL.
pub fn official_search_url(query: &str, cursor: Option<&str>) -> String {
    let mut url = cat2(OFFICIAL_REGISTRY_URL, "?limit=30&version=latest");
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
    Ok(cat5(
        OFFICIAL_REGISTRY_URL,
        "/",
        &percent_encode(name),
        "/versions/",
        &percent_encode(version),
    ))
}

fn official_record_active(record: &Value) -> bool {
    record
        .pointer("/_meta/io.modelcontextprotocol.registry~1official/status")
        .and_then(Value::as_str)
        .is_none_or(|status| status == "active")
}

fn is_streamable_http_kind(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("streamable-http") || kind.eq_ignore_ascii_case("http")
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
        .is_some_and(|arr| {
            arr.iter()
                .any(|r| is_streamable_http_kind(str_of(r, "type")))
        });
    Some(Listing {
        name: name.to_string(),
        version: version.to_string(),
        title: clean_text(title_raw, 120),
        description: clean_text(str_of(server, "description"), 360),
        streamable_http,
        source: Some(SOURCE_OFFICIAL.to_string()),
        attribution: None,
        category: None,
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
                console_url: None,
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
            if is_streamable_http_kind(kind) {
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
