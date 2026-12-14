//! HTTP 重定向跟随与插件隔离存储 SWR 缓存（TTL / ETag / 限流冷却 / LRU 淘汰）。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::sha256_hex_prefix;

/// `skills.sh` 搜索结果的 Fresh TTL（15 分钟）。
pub const SEARCH_TTL_SECS: u64 = 15 * 60;
/// GitHub 提交 / 目录树元数据的 Fresh TTL（60 分钟）。
pub const DETAIL_TTL_SECS: u64 = 60 * 60;
/// 单个缓存条目的最大元数据字节数（2 MiB）。
const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
/// 插件存储中最多保留的缓存条目数（LRU 淘汰）。
pub const MAX_CACHE_ENTRIES: usize = 64;
/// 允许显式跟随的最大重定向跳数（宿主 `plugin_http_client` 默认 `max_redirects = 0`）。
const MAX_REDIRECT_HOPS: usize = 2;
/// 每次 HTTP 请求超时时间（毫秒）。
const HTTP_TIMEOUT_MS: u32 = 10_000;
/// 缓存索引存储键。
const CACHE_INDEX_KEY: &str = "skills.cache.idx.json";
/// 缓存条目存储键前缀。
const CACHE_ENTRY_PREFIX: &str = "skills.cache.";

/// 轻量 HTTP 响应。
#[derive(Debug, Clone)]
pub struct HttpResponse {
    /// HTTP 状态码。
    pub status: u16,
    /// 小写头名 → UTF-8 值。
    pub headers: Vec<(String, String)>,
    /// 原始响应体字节。
    pub body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// 出站 HTTP 抽象（wasm32 走 `host::http_send`，单测注入假实现）。
pub trait HttpClient {
    /// 发起单跳 GET 请求（不自动跟随重定向）。
    fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        timeout_ms: u32,
    ) -> Result<HttpResponse, PluginError>;
}

/// 隔离 KV 存储抽象（wasm32 走 `host::storage_*`，单测注入内存实现）。
pub trait CacheStore {
    /// 读取键。
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError>;
    /// 写入键。
    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError>;
    /// 删除键。
    fn delete(&self, key: &str) -> Result<(), PluginError>;
}

#[derive(Debug, Clone, Default)]
struct CacheEntry {
    body: Option<Value>,
    etag: Option<String>,
    fetched_at: u64,
    retry_at: u64,
}

impl CacheEntry {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let v: Value = serde_json::from_slice(bytes).ok()?;
        let obj = v.as_object()?;
        Some(Self {
            body: obj.get("body").cloned().filter(|b| !b.is_null()),
            etag: obj
                .get("etag")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            fetched_at: obj.get("fetched_at").and_then(Value::as_u64).unwrap_or(0),
            retry_at: obj.get("retry_at").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "body": self.body,
            "etag": self.etag,
            "fetched_at": self.fetched_at,
            "retry_at": self.retry_at,
        }))
        .unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub(super) struct SwrResult {
    pub(super) body: Value,
    pub(super) fetched_at: u64,
    pub(super) stale: bool,
    pub(super) offline: bool,
}

fn cache_key(url: &str) -> String {
    format!("{CACHE_ENTRY_PREFIX}{}.json", sha256_hex_prefix(url))
}

pub(super) fn load_index(store: &impl CacheStore) -> Vec<(String, u64)> {
    let Some(bytes) = store.read(CACHE_INDEX_KEY).ok().flatten() else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    val.as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let key = item.get("key")?.as_str()?.to_owned();
            let touched = item.get("touched_at").and_then(Value::as_u64).unwrap_or(0);
            Some((key, touched))
        })
        .collect()
}

fn save_index(store: &impl CacheStore, entries: &[(String, u64)]) {
    let arr: Vec<Value> = entries
        .iter()
        .map(|(k, t)| json!({"key": k, "touched_at": t}))
        .collect();
    if let Ok(bytes) = serde_json::to_vec(&arr) {
        let _ = store.write(CACHE_INDEX_KEY, &bytes);
    }
}

fn touch_lru(store: &impl CacheStore, key: &str, now: u64) {
    let mut idx = load_index(store);
    idx.retain(|(k, _)| k != key);
    idx.push((key.to_owned(), now));
    if idx.len() > MAX_CACHE_ENTRIES {
        idx.sort_by_key(|(_, ts)| *ts);
        let overflow = idx.len() - MAX_CACHE_ENTRIES;
        let evicted: Vec<String> = idx.drain(..overflow).map(|(k, _)| k).collect();
        for old_key in evicted {
            if old_key != key {
                let _ = store.delete(&old_key);
            }
        }
    }
    save_index(store, &idx);
}

fn load_entry(store: &impl CacheStore, key: &str) -> CacheEntry {
    store
        .read(key)
        .ok()
        .flatten()
        .and_then(|b| CacheEntry::from_bytes(&b))
        .unwrap_or_default()
}

fn save_entry(store: &impl CacheStore, key: &str, entry: &CacheEntry, now: u64) {
    if store.write(key, &entry.to_bytes()).is_ok() {
        touch_lru(store, key, now);
    }
}

/// 解析 `https://<host>[:port][/path]` 中的 host（小写、不含端口）。
fn parse_https_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next()?;
    if host.is_empty() {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

/// 解析重定向 `Location`（支持同源相对路径与同白名单 `https://` 绝对地址）。
fn resolve_redirect(
    current_url: &str,
    location: &str,
    allowed_hosts: &[&str],
) -> Result<String, PluginError> {
    let loc = location.trim();
    if loc.is_empty() || loc.chars().any(char::is_control) {
        return Err(PluginError::internal("上游返回了无效的重定向目标"));
    }
    let next = if loc.starts_with('/') && !loc.starts_with("//") {
        let host = parse_https_host(current_url)
            .ok_or_else(|| PluginError::internal("当前请求 URL 无效"))?;
        format!("https://{host}{loc}")
    } else if loc.starts_with("https://") {
        loc.to_owned()
    } else {
        return Err(PluginError::internal("拒绝非 HTTPS 重定向目标"));
    };
    let next_host =
        parse_https_host(&next).ok_or_else(|| PluginError::internal("重定向目标缺少有效主机名"))?;
    if !allowed_hosts
        .iter()
        .any(|h| h.eq_ignore_ascii_case(&next_host))
    {
        return Err(PluginError::new(
            "capability-denied",
            format!("拒绝跨主机重定向至 `{next_host}`"),
        ));
    }
    Ok(next)
}

pub(super) fn http_get_with_redirects(
    http: &impl HttpClient,
    url: &str,
    headers: &[(&str, &str)],
    allowed_hosts: &[&str],
) -> Result<HttpResponse, PluginError> {
    let mut current = url.to_owned();
    for hop in 0..=MAX_REDIRECT_HOPS {
        let resp = http.get(&current, headers, HTTP_TIMEOUT_MS)?;
        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            if hop == MAX_REDIRECT_HOPS {
                return Err(PluginError::internal("上游重定向次数超过限制"));
            }
            let location = resp
                .header("location")
                .ok_or_else(|| PluginError::internal("上游重定向缺少 Location 响应头"))?;
            current = resolve_redirect(&current, location, allowed_hosts)?;
            continue;
        }
        if resp.body.len() > MAX_METADATA_BYTES {
            return Err(PluginError::internal("上游响应超过 2 MiB 上限"));
        }
        return Ok(resp);
    }
    Err(PluginError::internal("上游重定向次数超过限制"))
}

fn rate_limit_reset(resp: &HttpResponse, now: u64) -> u64 {
    resp.header("x-ratelimit-reset")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| {
            resp.header("retry-after")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|secs| now.saturating_add(secs))
        })
        .filter(|until| *until > now)
        .unwrap_or_else(|| now.saturating_add(60))
}

pub(super) struct CacheSyncParams<'a> {
    pub(super) url: &'a str,
    pub(super) allowed_hosts: &'a [&'a str],
    pub(super) ttl: u64,
    pub(super) cache_only: bool,
    pub(super) force: bool,
    pub(super) now: u64,
}

pub(super) fn cache_sync(
    store: &impl CacheStore,
    http: &impl HttpClient,
    params: &CacheSyncParams<'_>,
    validate: impl Fn(&Value) -> Result<(), PluginError>,
) -> Result<Option<SwrResult>, PluginError> {
    let CacheSyncParams {
        url,
        allowed_hosts,
        ttl,
        cache_only,
        force,
        now,
    } = *params;
    let key = cache_key(url);
    let mut entry = load_entry(store, &key);
    if entry
        .body
        .as_ref()
        .is_some_and(|body| validate(body).is_err())
    {
        entry = CacheEntry::default();
    }

    if cache_only {
        return Ok(entry.body.map(|body| SwrResult {
            body,
            fetched_at: entry.fetched_at,
            stale: now.saturating_sub(entry.fetched_at) >= ttl,
            offline: false,
        }));
    }

    if entry.body.is_some() && !force && now.saturating_sub(entry.fetched_at) < ttl {
        touch_lru(store, &key, now);
        return Ok(entry.body.map(|body| SwrResult {
            body,
            fetched_at: entry.fetched_at,
            stale: false,
            offline: false,
        }));
    }

    if now < entry.retry_at {
        if let Some(body) = entry.body {
            return Ok(Some(SwrResult {
                body,
                fetched_at: entry.fetched_at,
                stale: now.saturating_sub(entry.fetched_at) >= ttl,
                offline: true,
            }));
        }
        return Err(PluginError::new(
            "rate-limited",
            format!("上游接口触发限流，请于 {} 秒后重试", entry.retry_at - now),
        ));
    }

    let ua = format!("zenpie-skills-hub/{}", crate::PLUGIN_VERSION);
    let mut req_headers: Vec<(&str, &str)> =
        vec![("accept", "application/json"), ("user-agent", ua.as_str())];
    let etag_owned = entry.etag.clone();
    if let Some(etag) = etag_owned.as_deref() {
        req_headers.push(("if-none-match", etag));
    }

    type FetchResult = Result<Option<(Value, Option<String>)>, (PluginError, Option<u64>)>;

    let fetched = (|| -> FetchResult {
        let resp = http_get_with_redirects(http, url, &req_headers, allowed_hosts)
            .map_err(|e| (e, None))?;
        if resp.status == 304 && entry.body.is_some() {
            return Ok(None);
        }
        if matches!(resp.status, 403 | 429) {
            let until = rate_limit_reset(&resp, now);
            return Err((
                PluginError::new("rate-limited", format!("上游返回限流状态 {}", resp.status)),
                Some(until),
            ));
        }
        if !(200..=299).contains(&resp.status) {
            return Err((
                PluginError::internal(format!("上游返回异常状态码 {}", resp.status)),
                None,
            ));
        }
        let body: Value = serde_json::from_slice(&resp.body).map_err(|e| {
            (
                PluginError::internal(format!("上游 JSON 解析失败：{e}")),
                None,
            )
        })?;
        validate(&body).map_err(|e| (e, None))?;
        let etag = resp.header("etag").map(ToOwned::to_owned);
        Ok(Some((body, etag)))
    })();

    match fetched {
        Ok(updated) => {
            if let Some((body, etag)) = updated {
                entry.body = Some(body);
                entry.etag = etag;
            }
            entry.fetched_at = now;
            entry.retry_at = 0;
            save_entry(store, &key, &entry, now);
            let body = entry
                .body
                .ok_or_else(|| PluginError::internal("响应为空"))?;
            Ok(Some(SwrResult {
                body,
                fetched_at: entry.fetched_at,
                stale: false,
                offline: false,
            }))
        }
        Err((err, rate_limit_until)) => {
            if let Some(until) = rate_limit_until {
                entry.retry_at = until;
                save_entry(store, &key, &entry, now);
            }
            if let Some(body) = entry.body {
                Ok(Some(SwrResult {
                    body,
                    fetched_at: entry.fetched_at,
                    stale: now.saturating_sub(entry.fetched_at) >= ttl,
                    offline: true,
                }))
            } else {
                Err(err)
            }
        }
    }
}
