//! Pure-Rust network, hashing, URL safety, redirect protection, and bounded LRU storage helpers
//! shared by [`crate::registry`] and [`crate::search`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde_json::{Value, json};
use zenpie_plugins_kit::without_headers;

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

/// Compute lowercase hex SHA-256 digest (FIPS 180-4, zero external dependencies).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, slot) in w[..16].iter_mut().enumerate() {
            let o = i * 4;
            *slot = u32::from_be_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for word in h {
        for byte in word.to_be_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// RFC 3986 percent-encoding for query params and path segments (including `/` -> `%2F`).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
    out
}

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

    /// Read a cached JSON value without mutating recency if absent.
    pub fn get(&self, store: &dyn Store, raw_key: &str, now_unix_secs: u64) -> Option<Value> {
        let key = self.storage_key(raw_key);
        let raw = store.read(&key)?;
        let val = serde_json::from_slice::<Value>(&raw).ok()?;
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
        Some(val)
    }

    /// Store a JSON value and evict least-recently-used entries beyond `max_entries`.
    pub fn put(&self, store: &dyn Store, raw_key: &str, val: &Value, now_unix_secs: u64) {
        let key = self.storage_key(raw_key);
        let bytes = serde_json::to_vec(val).unwrap_or_default();
        store.write(&key, &bytes);
        let mut idx = self.load_index(store);
        if let Some(entry) = idx.iter_mut().find(|(k, _)| k == &key) {
            entry.1 = now_unix_secs;
        } else {
            idx.push((key, now_unix_secs));
        }
        self.evict_and_save(store, idx);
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

/// Wasm-side [`Store`] backed by `host::storage_*` and redirect-safe HTTP wrapper.
#[cfg(target_arch = "wasm32")]
pub mod wasm {
    use super::*;
    use zenpie_plugin::PluginError;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::header_value;
    use zenpie_plugins_kit::wasm::http;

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
            headers.push(zenpie_plugins_kit::header(
                "content-type",
                "application/json",
            ));
        }
        headers.push(zenpie_plugins_kit::header("accept", "application/json"));
        let (status, h, raw) =
            http_follow(method, url, headers, bytes.as_deref(), timeout_ms, max_hops)?;
        let v = serde_json::from_slice(&raw)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
        Ok((status, h, v))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use zenpie_plugins_kit::{header, header_value};

    use super::*;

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
}
