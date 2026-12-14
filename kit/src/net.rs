//! Pure-Rust network, hashing, URL safety, redirect protection, and bounded LRU storage helpers
//! shared by official MCP and tool plugins.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::without_headers;
pub use crate::{percent_decode, percent_encode, sha256_hex};
use serde_json::{Value, json};

/// Maximum allowed length for any externally returned URL.
pub const MAX_RESULT_URL_CHARS: usize = 8192;

/// Sensitive request headers stripped automatically if a redirect crosses origins.
const SENSITIVE_AUTH_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "x-subscription-token",
    "api-key",
    "cookie",
];

/// True if `c` is a Unicode bidi control, invisible zero-width character, or BOM.
pub fn is_bidi_or_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
    )
}

/// Strip ASCII control characters and bidi/invisible spoofing characters, clamping length.
pub fn clean_text(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_bidi_or_invisible(*c))
        .take(limit)
        .collect()
}

/// Minimal parsed HTTP(S) URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    /// Lowercase `"http"` or `"https"`.
    pub scheme: String,
    /// Host without IPv6 brackets (case preserved or normalized via `host_lower()`).
    pub host: String,
    /// True if `host` was bracketed IPv6.
    pub is_ipv6: bool,
    /// Explicit port if provided.
    pub port: Option<u16>,
    /// True if authority included `user[:pass]@`.
    pub has_userinfo: bool,
    /// Path (starting with `/` or empty) and optional `?query`, without `#fragment`.
    pub path_and_query: String,
    /// Fragment (without `#`), if present.
    pub fragment: Option<String>,
}

impl ParsedUrl {
    /// Effective TCP port (80 for http, 443 for https).
    pub fn effective_port(&self) -> u16 {
        self.port
            .unwrap_or(if self.scheme == "https" { 443 } else { 80 })
    }

    /// Lowercase host without trailing dot.
    pub fn host_lower(&self) -> String {
        self.host.to_ascii_lowercase().trim_end_matches('.').into()
    }

    /// Reconstruct `host[:port]` without userinfo.
    pub fn authority_no_userinfo(&self) -> String {
        let host_part = if self.is_ipv6 {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.port {
            Some(p) => format!("{host_part}:{p}"),
            None => host_part,
        }
    }

    /// True if two URLs share `(scheme, host, effective_port)`.
    pub fn same_origin(&self, other: &Self) -> bool {
        self.scheme == other.scheme
            && self.host.eq_ignore_ascii_case(&other.host)
            && self.effective_port() == other.effective_port()
    }
}

/// Parse an `http://` or `https://` URL strictly without external crates.
pub fn parse_http_url(raw: &str) -> Result<ParsedUrl, String> {
    if raw.is_empty()
        || raw
            .chars()
            .any(|c| c.is_control() || is_bidi_or_invisible(c) || c.is_whitespace())
    {
        return Err("URL 包含非法空白或控制字符".into());
    }
    let (scheme_raw, rest) = raw
        .split_once("://")
        .ok_or_else(|| "URL 缺少协议头".to_string())?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("只支持 http / https URL".into());
    }
    let (before_frag, fragment) = match rest.split_once('#') {
        Some((head, frag)) => (head, Some(frag.to_string())),
        None => (rest, None),
    };
    let split_idx = before_frag.find(['/', '?']).unwrap_or(before_frag.len());
    let authority = &before_frag[..split_idx];
    let path_and_query = before_frag[split_idx..].to_string();
    if authority.is_empty() {
        return Err("URL 缺少主机".into());
    }
    let (has_userinfo, host_port) = match authority.rsplit_once('@') {
        Some((_, hp)) => (true, hp),
        None => (false, authority),
    };
    let (host, is_ipv6, port_str) = if let Some(after_open) = host_port.strip_prefix('[') {
        let (v6, tail) = after_open
            .split_once(']')
            .ok_or_else(|| "IPv6 主机缺少右括号".to_string())?;
        let p = match tail {
            "" => None,
            t => Some(
                t.strip_prefix(':')
                    .ok_or_else(|| "IPv6 端口格式无效".to_string())?,
            ),
        };
        (v6.to_string(), true, p)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        if h.contains(':') {
            return Err("未加括号的 IPv6 地址无效".into());
        }
        (h.to_string(), false, Some(p))
    } else {
        (host_port.to_string(), false, None)
    };
    if host.is_empty() {
        return Err("URL 缺少主机".into());
    }
    if !is_ipv6 && host.bytes().any(|b| matches!(b, b'/' | b'\\' | b'?')) {
        return Err("URL 主机包含非法字符".into());
    }
    let port = match port_str {
        None | Some("") => None,
        Some(p) => {
            let parsed = p.parse::<u16>().map_err(|_| "URL 端口无效".to_string())?;
            if parsed == 0 {
                return Err("URL 端口不能为 0".into());
            }
            Some(parsed)
        }
    };
    Ok(ParsedUrl {
        scheme,
        host,
        is_ipv6,
        port,
        has_userinfo,
        path_and_query,
        fragment,
    })
}

fn private_v4(ip: Ipv4Addr) -> bool {
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        // 100.64.0.0/10 CGNAT
        || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64)
}

fn private_v6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || (seg & 0xFE00) == 0xFC00 // fc00::/7 ULA
        || (seg & 0xFFC0) == 0xFE80 // fe80::/10 link-local
        || ip.to_ipv4_mapped().is_some_and(private_v4)
}

/// True if `host` is localhost or a private/loopback/link-local IP literal.
pub fn is_private_or_localhost_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if trimmed.is_empty() || trimmed == "localhost" || trimmed.ends_with(".localhost") {
        return true;
    }
    match trimmed.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => private_v4(v4),
        Ok(IpAddr::V6(v6)) => private_v6(v6),
        Err(_) => false,
    }
}

/// Validate a search result URL (`http(s)` only, `<= 8192` chars, no control/bidi chars, no credentials).
pub fn safe_result_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_RESULT_URL_CHARS {
        return false;
    }
    match parse_http_url(trimmed) {
        Ok(parsed) => !parsed.has_userinfo && !parsed.host.is_empty(),
        Err(_) => false,
    }
}

/// True if `host` is a dangerous non-routable / cloud-metadata target:
/// `0.0.0.0`, `::`, `169.254.0.0/16` (cloud metadata / IPv4 link-local), `fe80::/10` (IPv6 link-local),
/// multicast, or broadcast (including IPv4-mapped IPv6 forms).
/// Allows public hosts, corporate/intranet domains, `localhost`, loopback (`127.0.0.0/8`, `::1`),
/// RFC1918 (`10/8`, `172.16/12`, `192.168/16`), CGNAT/Tailscale (`100.64/10`), and IPv6 ULA (`fc00::/7`).
pub fn is_forbidden_endpoint_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if trimmed.is_empty() {
        return true;
    }
    let forbidden_v4 = |ip: Ipv4Addr| {
        ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() || ip.is_broadcast()
    };
    match trimmed.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => forbidden_v4(v4),
        Ok(IpAddr::V6(v6)) => {
            let seg = v6.segments()[0];
            v6.is_unspecified()
                || v6.is_multicast()
                || (seg & 0xFFC0) == 0xFE80
                || v6.to_ipv4_mapped().is_some_and(forbidden_v4)
        }
        Err(_) => false,
    }
}

/// Validate a user-configured HTTP(S) endpoint URL (allows both `http://` and `https://`,
/// including `localhost`, loopback, corporate domains, RFC1918, CGNAT/Tailscale, and IPv6 ULA;
/// rejects `{...}` placeholders, `#fragment`, inline `user:pass@`, and non-routable/metadata IPs).
pub fn validate_user_http_url(raw: &str, max_len: usize, label: &str) -> Result<ParsedUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(format!("{label}不能为空且长度不超过 {max_len}"));
    }
    if trimmed.contains(['{', '}']) {
        return Err(format!("{label}不能包含未替换的占位符 `{{...}}`"));
    }
    let parsed = parse_http_url(trimmed).map_err(|e| format!("{label}无效：{e}"))?;
    if !matches!(parsed.scheme.as_str(), "https" | "http") {
        return Err(format!("{label}仅支持 http:// 或 https:// 协议"));
    }
    if parsed.fragment.is_some() {
        return Err(format!("{label}不能包含 `#` 片段"));
    }
    if parsed.has_userinfo {
        return Err(format!("{label}不能包含内联用户名或密码，请使用加密请求头"));
    }
    let host = parsed.host_lower();
    if host.is_empty() {
        return Err(format!("{label}缺少主机名"));
    }
    if is_forbidden_endpoint_host(&host) {
        return Err(format!(
            "{label}不允许指向 0.0.0.0、组播或链路本地/云元数据地址（169.254.0.0/16、fe80::/10）"
        ));
    }
    Ok(parsed)
}

/// Validate a public HTTPS endpoint URL (no fragment, no userinfo, no localhost/private IP).
pub fn validate_public_https_url(raw: &str, max_len: usize) -> Option<ParsedUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return None;
    }
    let parsed = parse_http_url(trimmed).ok()?;
    if parsed.scheme != "https"
        || parsed.has_userinfo
        || parsed.fragment.is_some()
        || is_private_or_localhost_host(&parsed.host)
    {
        return None;
    }
    Some(parsed)
}

/// Canonical URL key for search deduplication:
/// lowercase host, `http` == `https`, omit default port, strip `#fragment` and trailing `/`.
pub fn canonical_page_key(url: &str) -> String {
    let trimmed = url.trim();
    let Ok(parsed) = parse_http_url(trimmed) else {
        return trimmed.to_ascii_lowercase();
    };
    let host = parsed.host_lower();
    let default_port = if parsed.scheme == "https" { 443 } else { 80 };
    let port_suffix = match parsed.port {
        Some(p) if p != default_port => format!(":{p}"),
        _ => String::new(),
    };
    let (path, query) = match parsed.path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (parsed.path_and_query.as_str(), None),
    };
    let trimmed_path = path.trim_end_matches('/');
    let mut key = String::with_capacity(host.len() + trimmed_path.len() + 16);
    key.push_str(&host);
    key.push_str(&port_suffix);
    key.push_str(trimmed_path);
    if let Some(q) = query
        && !q.is_empty()
    {
        key.push('?');
        key.push_str(q);
    }
    key
}

/// Resolve an HTTP `Location` redirect target against `current_url`.
///
/// Rejects HTTPS -> HTTP scheme downgrades and returns `(resolved_url, same_origin)`.
pub fn resolve_redirect(current_url: &str, location: &str) -> Result<(String, bool), String> {
    let cur = parse_http_url(current_url)?;
    let loc = location.trim();
    if loc.is_empty()
        || loc.chars().count() > MAX_RESULT_URL_CHARS
        || loc
            .chars()
            .any(|c| c.is_control() || is_bidi_or_invisible(c) || c.is_whitespace())
    {
        return Err("重定向 Location 无效".into());
    }
    let resolved = if loc.len() >= 7
        && (loc[..7].eq_ignore_ascii_case("http://")
            || (loc.len() >= 8 && loc[..8].eq_ignore_ascii_case("https://")))
    {
        loc.to_string()
    } else if loc.starts_with("//") {
        format!("{}:{loc}", cur.scheme)
    } else if loc.starts_with('/') {
        format!("{}://{}{loc}", cur.scheme, cur.authority_no_userinfo())
    } else {
        let cur_path = cur
            .path_and_query
            .split_once('?')
            .map_or(cur.path_and_query.as_str(), |(p, _)| p);
        let dir = match cur_path.rfind('/') {
            Some(idx) => &cur_path[..=idx],
            None => "/",
        };
        format!("{}://{}{dir}{loc}", cur.scheme, cur.authority_no_userinfo())
    };
    let next = parse_http_url(&resolved)?;
    if cur.scheme == "https" && next.scheme != "https" {
        return Err("拒绝从 HTTPS 降级重定向到 HTTP".into());
    }
    let same_origin = cur.same_origin(&next);
    Ok((resolved, same_origin))
}

/// Strip sensitive auth headers whenever a redirect changes origin.
pub fn headers_for_redirect(headers: &[Value], same_origin: bool) -> Vec<Value> {
    if same_origin {
        headers.to_vec()
    } else {
        without_headers(&Value::Array(headers.to_vec()), SENSITIVE_AUTH_HEADERS)
    }
}

/// Key-value storage abstraction so plugin caches and cooldown maps can be unit-tested natively.
pub trait Store {
    /// Read raw bytes for `key`, or `None` if absent.
    fn read(&self, key: &str) -> Option<Vec<u8>>;
    /// Write raw bytes for `key`.
    fn write(&self, key: &str, data: &[u8]);
    /// Delete `key` if present.
    fn delete(&self, key: &str);
}

/// In-memory [`Store`] implementation for native unit tests.
#[derive(Default)]
pub struct MemStore(RefCell<BTreeMap<String, Vec<u8>>>);

impl MemStore {
    /// Create an empty in-memory store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of stored keys (for test assertions).
    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    /// True if no keys are stored.
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }
}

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

/// Bounded LRU JSON cache backed by [`Store`] (strictly `[A-Za-z0-9._-]` keys <= 40 bytes).
pub struct LruCache {
    index_key: &'static str,
    item_prefix: &'static str,
    max_entries: usize,
}

impl LruCache {
    /// Construct a bounded cache namespace.
    pub const fn new(
        index_key: &'static str,
        item_prefix: &'static str,
        max_entries: usize,
    ) -> Self {
        Self {
            index_key,
            item_prefix,
            max_entries,
        }
    }

    /// Derive a safe storage key for `raw_key`.
    pub fn storage_key(&self, raw_key: &str) -> String {
        let hash = sha256_hex(raw_key.as_bytes());
        format!("{}{}.json", self.item_prefix, &hash[..24])
    }

    fn load_index(&self, store: &dyn Store) -> Vec<(String, u64)> {
        let Some(raw) = store.read(self.index_key) else {
            return Vec::new();
        };
        let Ok(v) = serde_json::from_slice::<Value>(&raw) else {
            return Vec::new();
        };
        v.get("entries")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let k = item.get("k")?.as_str()?.to_string();
                        let ts = item.get("ts").and_then(Value::as_u64).unwrap_or(0);
                        Some((k, ts))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn save_index(&self, store: &dyn Store, entries: &[(String, u64)]) {
        let list: Vec<Value> = entries
            .iter()
            .map(|(k, ts)| json!({"k": k, "ts": ts}))
            .collect();
        let bytes = serde_json::to_vec(&json!({"entries": list})).unwrap_or_default();
        store.write(self.index_key, &bytes);
    }

    /// Read raw cached bytes without mutating recency if absent.
    pub fn get_bytes(
        &self,
        store: &dyn Store,
        raw_key: &str,
        now_unix_secs: u64,
    ) -> Option<Vec<u8>> {
        let key = self.storage_key(raw_key);
        let raw = store.read(&key)?;
        if now_unix_secs > 0 {
            let mut idx = self.load_index(store);
            if let Some(entry) = idx.iter_mut().find(|(k, _)| k == &key) {
                if entry.1 != now_unix_secs {
                    entry.1 = now_unix_secs;
                    self.save_index(store, &idx);
                }
            } else {
                idx.push((key, now_unix_secs));
                self.evict_and_save(store, idx);
            }
        }
        Some(raw)
    }

    /// Store raw bytes and evict least-recently-used entries beyond `max_entries`.
    pub fn put_bytes(&self, store: &dyn Store, raw_key: &str, data: &[u8], now_unix_secs: u64) {
        let key = self.storage_key(raw_key);
        store.write(&key, data);
        let mut idx = self.load_index(store);
        if let Some(entry) = idx.iter_mut().find(|(k, _)| k == &key) {
            entry.1 = now_unix_secs;
        } else {
            idx.push((key, now_unix_secs));
        }
        self.evict_and_save(store, idx);
    }

    /// Read a cached JSON value without mutating recency if absent.
    pub fn get(&self, store: &dyn Store, raw_key: &str, now_unix_secs: u64) -> Option<Value> {
        let raw = self.get_bytes(store, raw_key, now_unix_secs)?;
        serde_json::from_slice::<Value>(&raw).ok()
    }

    /// Store a JSON value and evict least-recently-used entries beyond `max_entries`.
    pub fn put(&self, store: &dyn Store, raw_key: &str, val: &Value, now_unix_secs: u64) {
        let bytes = serde_json::to_vec(val).unwrap_or_default();
        self.put_bytes(store, raw_key, &bytes, now_unix_secs);
    }

    fn evict_and_save(&self, store: &dyn Store, mut idx: Vec<(String, u64)>) {
        if idx.len() > self.max_entries {
            // Sort ascending by last-used timestamp so oldest entries sit at the front.
            idx.sort_by_key(|(_, ts)| *ts);
            let excess = idx.len() - self.max_entries;
            for (old_key, _) in idx.drain(..excess) {
                store.delete(&old_key);
            }
        }
        self.save_index(store, &idx);
    }
}

/// Response returned by an upstream fetch callback for [`swr_cached_get_json`].
#[derive(Debug, Clone)]
pub enum SwrHttpReply {
    /// HTTP 304 Not Modified (optionally carrying a refreshed ETag).
    NotModified { etag: Option<String> },
    /// HTTP 200 OK with parsed JSON body and optional ETag.
    Ok { body: Value, etag: Option<String> },
    /// Upstream HTTP or transport error (falls back to stale cache if present, else records cooldown).
    Err { message: String },
}

/// Outcome of [`swr_cached_get_json`].
#[derive(Debug, Clone)]
pub struct SwrCacheResult {
    /// Cached or freshly fetched JSON payload.
    pub body: Value,
    /// True if served from local cache without a fresh 200 body.
    pub from_cache: bool,
    /// True if served from expired cache due to upstream error / cooldown.
    pub stale: bool,
    /// Warning message if upstream refresh failed while stale data was returned.
    pub warning: Option<String>,
}

/// Timing and refresh policy for [`swr_cached_get_json`].
#[derive(Debug, Clone, Copy)]
pub struct SwrPolicy {
    pub now_unix_secs: u64,
    pub ttl_secs: u64,
    pub cooldown_secs: u64,
    pub force_refresh: bool,
}

/// Stale-while-revalidate + ETag/304 + failure cooldown JSON cache backed by [`LruCache`].
pub fn swr_cached_get_json(
    cache: &LruCache,
    store: &dyn Store,
    cache_key: &str,
    policy: SwrPolicy,
    fetch: impl FnOnce(Option<&str>) -> SwrHttpReply,
) -> Result<SwrCacheResult, String> {
    let SwrPolicy {
        now_unix_secs,
        ttl_secs,
        cooldown_secs,
        force_refresh,
    } = policy;
    let existing = cache.get(store, cache_key, now_unix_secs);
    let cached_at = existing
        .as_ref()
        .and_then(|v| v.get("cached_at"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_etag = existing
        .as_ref()
        .and_then(|v| v.get("etag"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let cached_body = existing.as_ref().and_then(|v| v.get("body")).cloned();
    let failed_at = existing
        .as_ref()
        .and_then(|v| v.get("failed_at"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let last_err = existing
        .as_ref()
        .and_then(|v| v.get("last_error"))
        .and_then(Value::as_str)
        .map(str::to_string);

    if !force_refresh
        && now_unix_secs > 0
        && let Some(ref body) = cached_body
        && cached_at > 0
        && now_unix_secs.saturating_sub(cached_at) < ttl_secs
    {
        return Ok(SwrCacheResult {
            body: body.clone(),
            from_cache: true,
            stale: false,
            warning: None,
        });
    }

    if !force_refresh
        && now_unix_secs > 0
        && failed_at > 0
        && now_unix_secs.saturating_sub(failed_at) < cooldown_secs
    {
        if let Some(body) = cached_body {
            return Ok(SwrCacheResult {
                body,
                from_cache: true,
                stale: true,
                warning: last_err,
            });
        }
        return Err(last_err.unwrap_or_else(|| "上游请求处于失败冷却期".into()));
    }

    let send_etag = cached_body.as_ref().and(cached_etag.as_deref());
    match fetch(send_etag) {
        SwrHttpReply::NotModified { etag } => {
            if let Some(body) = cached_body {
                let next_etag = etag.or(cached_etag);
                cache.put(
                    store,
                    cache_key,
                    &json!({
                        "cached_at": now_unix_secs,
                        "etag": next_etag,
                        "body": body,
                    }),
                    now_unix_secs,
                );
                Ok(SwrCacheResult {
                    body,
                    from_cache: true,
                    stale: false,
                    warning: None,
                })
            } else {
                Err("上游返回 304 但本地无缓存内容".into())
            }
        }
        SwrHttpReply::Ok { body, etag } => {
            cache.put(
                store,
                cache_key,
                &json!({
                    "cached_at": now_unix_secs,
                    "etag": etag,
                    "body": body,
                }),
                now_unix_secs,
            );
            Ok(SwrCacheResult {
                body,
                from_cache: false,
                stale: false,
                warning: None,
            })
        }
        SwrHttpReply::Err { message } => {
            let mut rec = json!({
                "cached_at": cached_at,
                "etag": cached_etag,
                "failed_at": now_unix_secs,
                "last_error": message,
            });
            if let Some(ref body) = cached_body {
                rec["body"] = body.clone();
            }
            cache.put(store, cache_key, &rec, now_unix_secs);
            if let Some(body) = cached_body {
                Ok(SwrCacheResult {
                    body,
                    from_cache: true,
                    stale: true,
                    warning: Some(message),
                })
            } else {
                Err(message)
            }
        }
    }
}

/// Wasm-side [`Store`] backed by `host::storage_*` and redirect-safe HTTP wrapper.
#[cfg(target_arch = "wasm32")]
pub mod wasm {
    use super::*;
    use crate::header_value;
    use crate::wasm::http;
    use zenpie_plugin::PluginError;
    use zenpie_plugin::guest::host;

    /// Plugin `DirStorage` implementation of [`Store`].
    #[derive(Debug, Clone, Copy, Default)]
    pub struct DirStore;

    impl Store for DirStore {
        fn read(&self, key: &str) -> Option<Vec<u8>> {
            host::storage_read(key).ok().flatten()
        }

        fn write(&self, key: &str, data: &[u8]) {
            let _ = host::storage_write(key, data);
        }

        fn delete(&self, key: &str) {
            let _ = host::storage_delete(key);
        }
    }

    /// Execute an HTTP request with explicit bounded redirect handling (`max_hops`, typically 2).
    ///
    /// Because the host disables automatic redirects (`max_redirects = 0`), this helper follows
    /// `301`/`302`/`303`/`307`/`308` explicitly while rejecting HTTPS->HTTP downgrades and
    /// stripping auth headers if the redirect crosses origins.
    pub fn http_follow(
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&[u8]>,
        timeout_ms: u32,
        max_hops: usize,
    ) -> Result<(u16, Value, Vec<u8>), PluginError> {
        let mut cur_method = method.to_string();
        let mut cur_url = url.to_string();
        let mut cur_headers = headers;
        let mut cur_body = body.map(<[u8]>::to_vec);

        for hop in 0..=max_hops {
            let (status, resp_headers, raw) = http(
                &cur_method,
                &cur_url,
                cur_headers.clone(),
                cur_body.as_deref(),
                timeout_ms,
            )?;
            let is_redirect = matches!(status, 301 | 302 | 303 | 307 | 308);
            if !is_redirect || hop == max_hops {
                return Ok((status, resp_headers, raw));
            }
            let Some(location) = header_value(&resp_headers, "location") else {
                return Ok((status, resp_headers, raw));
            };
            let (next_url, same_origin) =
                resolve_redirect(&cur_url, &location).map_err(PluginError::internal)?;
            cur_headers = headers_for_redirect(&cur_headers, same_origin);
            if status == 303
                || ((status == 301 || status == 302) && cur_method.eq_ignore_ascii_case("POST"))
            {
                cur_method = "GET".to_string();
                cur_body = None;
                cur_headers = without_headers(&Value::Array(cur_headers), &["content-type"]);
            }
            cur_url = next_url;
        }
        Err(PluginError::internal("重定向次数超过上限"))
    }

    /// Send a JSON HTTP request with cross-host redirect protection and parse response as JSON.
    pub fn http_json_follow(
        method: &str,
        url: &str,
        mut headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
        max_hops: usize,
    ) -> Result<(u16, Value, Value), PluginError> {
        let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        if bytes.is_some() {
            headers.push(crate::header("content-type", "application/json"));
        }
        headers.push(crate::header("accept", "application/json"));
        let (status, h, raw) =
            http_follow(method, url, headers, bytes.as_deref(), timeout_ms, max_hops)?;
        let v = serde_json::from_slice(&raw)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
        Ok((status, h, v))
    }
}

/// Host `DirStorage` optimistic CAS header (`\x00ZPCAS01` + 8-byte little-endian version).
pub const CAS_MAGIC: &[u8; 8] = b"\x00ZPCAS01";

/// Unpack optional CAS-framed storage bytes into `(version, payload)`.
pub fn cas_unpack(raw: &[u8]) -> (u64, &[u8]) {
    if raw.len() >= 16 && &raw[..8] == CAS_MAGIC {
        let mut ver = [0u8; 8];
        ver.copy_from_slice(&raw[8..16]);
        (u64::from_le_bytes(ver), &raw[16..])
    } else {
        (0, raw)
    }
}

/// Frame `payload` with the expected CAS `version` for `host::storage_write`.
pub fn cas_pack(expected_version: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + payload.len());
    out.extend_from_slice(CAS_MAGIC);
    out.extend_from_slice(&expected_version.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use crate::{header, header_value};

    use super::*;

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn safe_result_url_rejects_schemes_credentials_bidi_and_oversized() {
        for ok in [
            "https://example.com/path?a=1#frag",
            "http://docs.rs/serde/latest",
            "https://[2606:4700:4700::1111]/dns",
        ] {
            assert!(safe_result_url(ok), "should allow {ok}");
        }
        let too_long = format!("https://example.com/{}", "a".repeat(MAX_RESULT_URL_CHARS));
        for bad in [
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "ftp://example.com/a",
            "https://user:pass@example.com/secret",
            "https://user@example.com/",
            "https://example.com/foo\nbar",
            "https://example.com/foo\u{202e}bar",
            "https://example.com/foo\u{200b}bar",
            "https://",
            &too_long,
        ] {
            assert!(!safe_result_url(bad), "should reject {bad:?}");
        }
    }

    #[test]
    fn canonical_page_key_normalizes_scheme_host_fragment_and_trailing_slash() {
        assert_eq!(
            canonical_page_key("https://Example.COM/docs/rust/#intro"),
            "example.com/docs/rust"
        );
        assert_eq!(
            canonical_page_key("http://example.com:80/docs/rust/"),
            "example.com/docs/rust"
        );
        assert_eq!(
            canonical_page_key("https://example.com:443/"),
            "example.com"
        );
        assert_eq!(
            canonical_page_key("https://example.com:8443/a/?q=1#x"),
            "example.com:8443/a?q=1"
        );
    }

    #[test]
    fn redirect_resolution_blocks_https_downgrade_and_strips_cross_host_auth() {
        let (u1, same1) =
            resolve_redirect("https://api.example.com/v1/a", "/v2/b").expect("rel redirect");
        assert_eq!(u1, "https://api.example.com/v2/b");
        assert!(same1);

        let (u2, same2) =
            resolve_redirect("https://api.example.com/v1/a", "https://cdn.other.com/file")
                .expect("cross host");
        assert_eq!(u2, "https://cdn.other.com/file");
        assert!(!same2);

        assert!(
            resolve_redirect(
                "https://api.example.com/v1/a",
                "http://api.example.com/v1/a"
            )
            .is_err(),
            "HTTPS -> HTTP downgrade must be rejected"
        );

        let hdrs = vec![
            header("Authorization", "Bearer secret-1"),
            header("X-API-Key", "secret-2"),
            header("X-Subscription-Token", "secret-3"),
            header("Accept", "application/json"),
        ];
        let kept = headers_for_redirect(&hdrs, true);
        assert_eq!(kept.len(), 4);
        let stripped = headers_for_redirect(&hdrs, false);
        assert_eq!(stripped.len(), 1);
        assert_eq!(
            header_value(&Value::Array(stripped), "accept").as_deref(),
            Some("application/json")
        );
    }

    #[test]
    fn lru_cache_evicts_oldest_entries_above_capacity() {
        let store = MemStore::default();
        let cache = LruCache::new("test.idx.json", "test.c.", 2);
        cache.put(&store, "k1", &json!({"v": 1}), 100);
        cache.put(&store, "k2", &json!({"v": 2}), 200);
        // Touch k1 at ts=300 so k2 becomes the oldest entry.
        assert_eq!(cache.get(&store, "k1", 300), Some(json!({"v": 1})));
        cache.put(&store, "k3", &json!({"v": 3}), 400);
        assert_eq!(cache.get(&store, "k1", 401), Some(json!({"v": 1})));
        assert_eq!(cache.get(&store, "k2", 401), None, "k2 should be evicted");
        assert_eq!(cache.get(&store, "k3", 401), Some(json!({"v": 3})));
    }

    #[test]
    fn user_http_url_allows_intranet_and_localhost_but_blocks_metadata_and_credentials() {
        for ok in [
            "http://localhost:8787/mcp",
            "http://127.0.0.1:4318",
            "http://[::1]:8080/mcp",
            "http://192.168.1.10:8080/mcp",
            "http://10.0.0.5:4318/v1/traces",
            "http://172.16.2.4:9093/hook",
            "http://100.64.0.12:8080/mcp",
            "http://[fd00::1]:8080/mcp",
            "http://mcp.corp.internal/mcp",
            "https://hooks.example.com/budget",
        ] {
            assert!(
                validate_user_http_url(ok, 2048, "端点").is_ok(),
                "should allow: {ok}"
            );
        }
        for bad in [
            "http://169.254.169.254/latest/meta-data",
            "http://[::ffff:169.254.169.254]/latest",
            "http://0.0.0.0:8080/mcp",
            "http://[::]:8080/mcp",
            "http://[fe80::1]/mcp",
            "http://224.0.0.1/mcp",
            "https://user:pass@mcp.example.com/mcp",
            "http://mcp.example.com/mcp#frag",
            "http://mcp.example.com/{tenant}/mcp",
            "ftp://mcp.example.com/mcp",
        ] {
            assert!(
                validate_user_http_url(bad, 2048, "端点").is_err(),
                "should reject: {bad}"
            );
        }
    }
}
