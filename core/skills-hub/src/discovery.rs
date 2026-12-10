//! Skills 黄页搜索（`skills.sh`）与 GitHub 仓库固定提交发现。
//!
//! 缓存全部保存在插件隔离存储（`DirStorage`）中，由宿主注入 `now_unix_secs` 驱动 Fresh TTL、
//! ETag 条件请求、限流冷却（`retry_at`）与 LRU 淘汰（最多 64 条），严禁在 `wasm32` 上调用系统时钟。
//! 原始文件正文（`raw.githubusercontent.com`）不经过本插件，交由宿主 `zenpie-agent` 直接按固定提交拉取并审阅。

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zenpie_plugin::PluginError;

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
struct SwrResult {
    body: Value,
    fetched_at: u64,
    stale: bool,
    offline: bool,
}

fn sha256_hex_prefix(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn cache_key(url: &str) -> String {
    format!("{CACHE_ENTRY_PREFIX}{}.json", sha256_hex_prefix(url))
}

fn load_index(store: &impl CacheStore) -> Vec<(String, u64)> {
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

fn http_get_with_redirects(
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

#[allow(clippy::too_many_arguments)]
fn cache_sync(
    store: &impl CacheStore,
    http: &impl HttpClient,
    url: &str,
    allowed_hosts: &[&str],
    ttl: u64,
    cache_only: bool,
    force: bool,
    now: u64,
    validate: impl Fn(&Value) -> Result<(), PluginError>,
) -> Result<Option<SwrResult>, PluginError> {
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

    let mut req_headers: Vec<(&str, &str)> = vec![
        ("accept", "application/json"),
        ("user-agent", "zenpie-skills-hub/1.2.0"),
    ];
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

/// 百分号编码（RFC 3986 非保留字符直接保留）。
fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
        )
}

/// 拒绝可在任一支持平台解释为路径穿越、设备名或 NTFS 数据流的名称。
pub fn portable_part(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 255
        || value.ends_with(['.', ' '])
        || value.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || value.chars().any(hidden)
    {
        return false;
    }
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

/// 校验多段 POSIX 相对路径。
pub fn portable_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 1024 && path.split('/').all(portable_part)
}

/// 校验 40 位十六进制 Git 提交 / 树 SHA。
pub fn is_commit_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn decode_segment(segment: &str) -> Result<String, PluginError> {
    let mut remaining = segment.as_bytes();
    let mut bytes = Vec::with_capacity(remaining.len());
    while let Some((&first, tail)) = remaining.split_first() {
        if first == b'%' {
            let encoded = tail
                .get(..2)
                .and_then(|n| std::str::from_utf8(n).ok())
                .and_then(|n| u8::from_str_radix(n, 16).ok())
                .ok_or_else(|| PluginError::invalid_input("GitHub 地址的转义无效"))?;
            bytes.push(encoded);
            remaining = &tail[2..];
        } else {
            bytes.push(first);
            remaining = tail;
        }
    }
    let value = String::from_utf8(bytes)
        .map_err(|e| PluginError::invalid_input(format!("GitHub 地址编码无效：{e}")))?;
    if !portable_part(&value) {
        return Err(PluginError::invalid_input("GitHub 地址包含非移植路径"));
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Repository {
    owner: String,
    repo: String,
    tree: Vec<String>,
}

impl Repository {
    fn parse(input: &str) -> Result<Self, PluginError> {
        let input = input.trim();
        if input.len() > 2048 {
            return Err(PluginError::invalid_input("GitHub 地址过长"));
        }
        let (path, is_url) = if let Some(path) = input.strip_prefix("https://github.com/") {
            (path.trim_end_matches('/'), true)
        } else {
            (input, false)
        };
        let parts: Vec<_> = path.split('/').collect();
        let [owner, repo, rest @ ..] = parts.as_slice() else {
            return Err(PluginError::invalid_input(
                "请输入 GitHub owner/repo 或仓库链接",
            ));
        };
        let repo = if is_url {
            repo.strip_suffix(".git").unwrap_or(repo)
        } else {
            repo
        };
        let valid = |s: &str| {
            portable_part(s)
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if !valid(owner) || !valid(repo) {
            return Err(PluginError::invalid_input("GitHub 仓库地址无效"));
        }
        let tree = match rest {
            [] => vec![],
            ["tree", branch @ ..] if is_url && !branch.is_empty() && branch.len() <= 16 => branch
                .iter()
                .map(|s| decode_segment(s))
                .collect::<Result<_, _>>()?,
            _ => {
                return Err(PluginError::invalid_input(
                    "请输入 GitHub 仓库或其 /tree/ 目录链接",
                ));
            }
        };
        Ok(Self {
            owner: (*owner).to_owned(),
            repo: repo.to_owned(),
            tree,
        })
    }

    fn api_url(&self, tail: &[&str], query: Option<&str>) -> String {
        let mut out = format!(
            "https://api.github.com/repos/{}/{}",
            percent_encode(&self.owner),
            percent_encode(&self.repo)
        );
        for seg in tail {
            out.push('/');
            out.push_str(&percent_encode(seg));
        }
        if let Some(q) = query {
            out.push('?');
            out.push_str(q);
        }
        out
    }

    fn web_url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.repo)
    }
}

fn skills_search_url(query: &str) -> Result<Option<String>, PluginError> {
    let normalized = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if normalized.len() > 256 {
        return Err(PluginError::invalid_input("搜索词过长"));
    }
    if normalized.chars().count() < 2 {
        return Ok(None);
    }
    Ok(Some(format!(
        "https://skills.sh/api/search?q={}&limit=24",
        percent_encode(&normalized)
    )))
}

fn parse_skills_sh_items(body: &Value) -> Result<Vec<Value>, PluginError> {
    let arr = body
        .get("skills")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::internal("skills.sh 响应缺少 skills 数组"))?;
    let mut items = Vec::new();
    for raw in arr {
        let Some(name) = raw.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(source) = raw.get("source").and_then(Value::as_str) else {
            continue;
        };
        let Some(skill_id) = raw
            .get("skillId")
            .or_else(|| raw.get("skill_id"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if Repository::parse(source).is_ok() && portable_part(skill_id) && name.len() <= 256 {
            items.push(json!({
                "name": name,
                "source": source,
                "skill_id": skill_id,
            }));
        }
    }
    Ok(items)
}

fn extract_commit_and_tree(val: &Value) -> Result<(String, String), PluginError> {
    let sha = val
        .get("sha")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let tree_sha = val
        .get("commit")
        .and_then(|c| c.get("tree"))
        .and_then(|t| t.get("sha"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !is_commit_sha(&sha) || !is_commit_sha(&tree_sha) {
        return Err(PluginError::internal("GitHub 未返回完整提交与目录树 SHA"));
    }
    Ok((sha, tree_sha))
}

fn resolve_commit(
    store: &impl CacheStore,
    http: &impl HttpClient,
    repo: &Repository,
    now: u64,
) -> Result<(String, String, String), PluginError> {
    const ALLOWED: &[&str] = &["api.github.com"];
    if repo.tree.is_empty() {
        let url = repo.api_url(&["commits"], Some("per_page=1"));
        let res = cache_sync(
            store,
            http,
            &url,
            ALLOWED,
            DETAIL_TTL_SECS,
            false,
            false,
            now,
            |body| {
                let first = body
                    .as_array()
                    .and_then(|a| a.first())
                    .ok_or_else(|| PluginError::internal("仓库尚无提交"))?;
                extract_commit_and_tree(first).map(|_| ())
            },
        )?
        .ok_or_else(|| PluginError::internal("仓库尚无提交"))?;
        let first = res
            .body
            .as_array()
            .and_then(|a| a.first())
            .ok_or_else(|| PluginError::internal("仓库尚无提交"))?;
        let (sha, tree_sha) = extract_commit_and_tree(first)?;
        return Ok((sha, tree_sha, String::new()));
    }

    if is_commit_sha(&repo.tree[0]) {
        let ref_sha = &repo.tree[0];
        let url = repo.api_url(&["commits", ref_sha], None);
        let res = cache_sync(
            store,
            http,
            &url,
            ALLOWED,
            DETAIL_TTL_SECS,
            false,
            false,
            now,
            |body| {
                let (sha, _) = extract_commit_and_tree(body)?;
                if !sha.eq_ignore_ascii_case(ref_sha) {
                    return Err(PluginError::internal("GitHub 返回了其他提交"));
                }
                Ok(())
            },
        )?
        .ok_or_else(|| PluginError::internal("GitHub 未返回提交信息"))?;
        let (sha, tree_sha) = extract_commit_and_tree(&res.body)?;
        return Ok((sha, tree_sha, repo.tree[1..].join("/")));
    }

    let count = repo.tree.len();
    let req_headers = [
        ("accept", "application/json"),
        ("user-agent", "zenpie-skills-hub/1.2.0"),
    ];
    for i in (1..=count).rev() {
        let branch = repo.tree[..i].join("/");
        let url = repo.api_url(&["commits", &branch], None);
        let resp = http_get_with_redirects(http, &url, &req_headers, ALLOWED)?;
        if matches!(resp.status, 404 | 422) {
            continue;
        }
        if !(200..=299).contains(&resp.status) {
            return Err(PluginError::internal(format!(
                "GitHub 查询分支提交失败（HTTP {}）",
                resp.status
            )));
        }
        let body: Value = serde_json::from_slice(&resp.body)
            .map_err(|e| PluginError::internal(format!("GitHub 提交响应解析失败：{e}")))?;
        let (sha, tree_sha) = extract_commit_and_tree(&body)?;
        return Ok((sha, tree_sha, repo.tree[i..].join("/")));
    }
    Err(PluginError::invalid_input(
        "GitHub 找不到该分支、标签或提交",
    ))
}

fn skills_search(
    args: &Value,
    http: &impl HttpClient,
    store: &impl CacheStore,
) -> Result<Value, PluginError> {
    let source = args
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("skills_sh");
    if source != "skills_sh" {
        return Err(PluginError::invalid_input(format!(
            "不支持的 Skills 搜索源 `{source}`"
        )));
    }
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let cache_only = args
        .get("cache_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let now = args
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let Some(url) = skills_search_url(query)? else {
        return Ok(Value::Null);
    };
    let Some(res) = cache_sync(
        store,
        http,
        &url,
        &["skills.sh"],
        SEARCH_TTL_SECS,
        cache_only,
        force,
        now,
        |body| parse_skills_sh_items(body).map(|_| ()),
    )?
    else {
        return Ok(Value::Null);
    };
    let items = parse_skills_sh_items(&res.body)?;
    Ok(json!({
        "items": items,
        "fetched_at": res.fetched_at,
        "stale": res.stale,
        "offline": res.offline,
    }))
}

fn skills_discover(
    args: &Value,
    http: &impl HttpClient,
    store: &impl CacheStore,
) -> Result<Value, PluginError> {
    let input = args
        .get("repository")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let skill = args
        .get("skill")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let now = args
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let repo = Repository::parse(input)?;
    let (commit_sha, tree_sha, subpath) = resolve_commit(store, http, &repo, now)?;
    let tree_url = repo.api_url(&["git", "trees", &tree_sha], Some("recursive=1"));
    let tree_res = cache_sync(
        store,
        http,
        &tree_url,
        &["api.github.com"],
        DETAIL_TTL_SECS,
        false,
        false,
        now,
        |body| {
            if body
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return Err(PluginError::internal("GitHub 返回的目录树被截断"));
            }
            if !body.get("tree").is_some_and(Value::is_array) {
                return Err(PluginError::internal("GitHub 目录树缺少 tree 数组"));
            }
            Ok(())
        },
    )?
    .ok_or_else(|| PluginError::internal("GitHub 未返回目录树"))?;

    let raw_entries = tree_res
        .body
        .get("tree")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::internal("GitHub 目录树格式无效"))?;

    let mut candidate_paths: Vec<String> = raw_entries
        .iter()
        .filter_map(|entry| {
            let kind = entry.get("type")?.as_str()?;
            let mode = entry.get("mode")?.as_str()?;
            let path = entry.get("path")?.as_str()?;
            if kind != "blob" || !matches!(mode, "100644" | "100755") || !portable_path(path) {
                return None;
            }
            let (parent, basename) = path.rsplit_once('/').unwrap_or(("", path));
            (basename == "SKILL.md"
                && (subpath.is_empty()
                    || parent == subpath
                    || parent
                        .strip_prefix(&subpath)
                        .is_some_and(|p| p.starts_with('/'))))
            .then(|| parent.to_owned())
        })
        .collect();
    candidate_paths.sort_unstable();
    candidate_paths.dedup();

    if let Some(name) = skill {
        let matches: Vec<_> = candidate_paths
            .iter()
            .filter(|path| path.rsplit('/').next() == Some(name))
            .cloned()
            .collect();
        if !matches.is_empty() {
            candidate_paths = matches;
        }
    }

    if candidate_paths.is_empty() {
        return Err(PluginError::invalid_input(
            "该路径下未找到普通文件 SKILL.md",
        ));
    }

    let mut candidates = Vec::with_capacity(candidate_paths.len());
    for cand in candidate_paths {
        let prefix = if cand.is_empty() {
            String::new()
        } else {
            format!("{cand}/")
        };
        let mut blobs = Vec::new();
        for entry in raw_entries {
            let Some(path) = entry.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Some(rel) = path.strip_prefix(&prefix) else {
                continue;
            };
            let kind = entry
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if kind == "tree" {
                continue;
            }
            let mode = entry
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let size = entry.get("size").and_then(Value::as_u64);
            blobs.push(json!({
                "path": rel,
                "size": size,
                "executable": mode == "100755",
                "mode": mode,
                "kind": kind,
            }));
        }
        candidates.push(json!({
            "subpath": cand,
            "blobs": blobs,
        }));
    }

    Ok(json!({
        "owner": repo.owner,
        "repo": repo.repo,
        "repository_url": repo.web_url(),
        "commit_sha": commit_sha,
        "from_skills_sh": skill.is_some(),
        "candidates": candidates,
    }))
}

/// 统一分发 `ui-decl::invoke-action`（纯函数入口，便于原生单测与 Wasm 共用）。
pub fn invoke_action_with(
    args: &Value,
    http: &impl HttpClient,
    store: &impl CacheStore,
) -> Result<Value, PluginError> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match action {
        "skills-capabilities" => Ok(json!({
            "skills_search": true,
            "sources": ["skills_sh", "github"],
        })),
        "skills-search" => skills_search(args, http, store),
        "skills-discover" => skills_discover(args, http, store),
        _ => Err(PluginError::unsupported(format!(
            "skills-hub 不支持界面动作 `{action}`"
        ))),
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmHttpClient;

#[cfg(target_arch = "wasm32")]
impl HttpClient for WasmHttpClient {
    fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        timeout_ms: u32,
    ) -> Result<HttpResponse, PluginError> {
        let wit_headers: Vec<Value> = headers
            .iter()
            .map(|(k, v)| zenpie_plugins_kit::header(k, v))
            .collect();
        let (status, raw_headers, body) =
            zenpie_plugins_kit::wasm::http("GET", url, wit_headers, None, timeout_ms)?;
        let decoded_headers = raw_headers
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|h| {
                let name = h.get("name")?.as_str()?.to_ascii_lowercase();
                let raw = zenpie_plugins_kit::b64_decode(h.get("value")?.as_str()?)?;
                let val = String::from_utf8(raw).ok()?;
                Some((name, val))
            })
            .collect();
        Ok(HttpResponse {
            status,
            headers: decoded_headers,
            body,
        })
    }
}

#[cfg(target_arch = "wasm32")]
struct WasmCacheStore;

#[cfg(target_arch = "wasm32")]
impl CacheStore for WasmCacheStore {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        zenpie_plugin::guest::host::storage_read(key)
    }

    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        zenpie_plugin::guest::host::storage_write(key, data)
    }

    fn delete(&self, key: &str) -> Result<(), PluginError> {
        zenpie_plugin::guest::host::storage_delete(key)
    }
}

/// Wasm 侧 `ui-decl::invoke-action` 入口。
#[cfg(target_arch = "wasm32")]
pub fn invoke_action_wasm(args: &Value) -> Result<Value, PluginError> {
    invoke_action_with(args, &WasmHttpClient, &WasmCacheStore)
}

#[cfg(not(target_arch = "wasm32"))]
struct NoopHttp;

#[cfg(not(target_arch = "wasm32"))]
impl HttpClient for NoopHttp {
    fn get(
        &self,
        _url: &str,
        _headers: &[(&str, &str)],
        _timeout_ms: u32,
    ) -> Result<HttpResponse, PluginError> {
        Err(PluginError::unsupported("原生目标不支持宿主 HTTP 探测"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct NoopStore;

#[cfg(not(target_arch = "wasm32"))]
impl CacheStore for NoopStore {
    fn read(&self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        Ok(None)
    }
    fn write(&self, _key: &str, _data: &[u8]) -> Result<(), PluginError> {
        Ok(())
    }
    fn delete(&self, _key: &str) -> Result<(), PluginError> {
        Ok(())
    }
}

/// 非 wasm32 占位入口（用于 rlib 编译与纯能力查询）。
#[cfg(not(target_arch = "wasm32"))]
pub fn invoke_action_wasm(args: &Value) -> Result<Value, PluginError> {
    invoke_action_with(args, &NoopHttp, &NoopStore)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, VecDeque};

    use super::*;

    struct MemoryStore {
        kv: RefCell<BTreeMap<String, Vec<u8>>>,
    }

    impl MemoryStore {
        fn new() -> Self {
            Self {
                kv: RefCell::new(BTreeMap::new()),
            }
        }
    }

    impl CacheStore for MemoryStore {
        fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            Ok(self.kv.borrow().get(key).cloned())
        }

        fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
            self.kv.borrow_mut().insert(key.to_owned(), data.to_vec());
            Ok(())
        }

        fn delete(&self, key: &str) -> Result<(), PluginError> {
            self.kv.borrow_mut().remove(key);
            Ok(())
        }
    }

    type RecordedCall = (String, Vec<(String, String)>);
    type Responder = Box<dyn Fn(&str, &[(&str, &str)]) -> Result<HttpResponse, PluginError>>;

    struct MockHttp {
        calls: RefCell<Vec<RecordedCall>>,
        queue: RefCell<VecDeque<Responder>>,
    }

    impl MockHttp {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                queue: RefCell::new(VecDeque::new()),
            }
        }

        fn push_json(&self, status: u16, headers: Vec<(&str, &str)>, body: Value) {
            let hdrs: Vec<(String, String)> = headers
                .into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
                .collect();
            let bytes = serde_json::to_vec(&body).expect("json");
            self.queue.borrow_mut().push_back(Box::new(move |_, _| {
                Ok(HttpResponse {
                    status,
                    headers: hdrs.clone(),
                    body: bytes.clone(),
                })
            }));
        }

        fn push_status(&self, status: u16, headers: Vec<(&str, &str)>) {
            let hdrs: Vec<(String, String)> = headers
                .into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
                .collect();
            self.queue.borrow_mut().push_back(Box::new(move |_, _| {
                Ok(HttpResponse {
                    status,
                    headers: hdrs.clone(),
                    body: Vec::new(),
                })
            }));
        }

        fn push_err(&self, msg: &str) {
            let msg = msg.to_owned();
            self.queue.borrow_mut().push_back(Box::new(move |_, _| {
                Err(PluginError::internal(msg.clone()))
            }));
        }

        fn call_count(&self) -> usize {
            self.calls.borrow().len()
        }
    }

    impl HttpClient for MockHttp {
        fn get(
            &self,
            url: &str,
            headers: &[(&str, &str)],
            _timeout_ms: u32,
        ) -> Result<HttpResponse, PluginError> {
            self.calls.borrow_mut().push((
                url.to_owned(),
                headers
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            ));
            let next = self
                .queue
                .borrow_mut()
                .pop_front()
                .ok_or_else(|| PluginError::internal(format!("unexpected HTTP call: {url}")))?;
            next(url, headers)
        }
    }

    #[test]
    fn skills_capabilities_declares_search_and_sources() {
        let http = MockHttp::new();
        let store = MemoryStore::new();
        let out = invoke_action_with(&json!({"action": "skills-capabilities"}), &http, &store)
            .expect("capabilities");
        assert_eq!(out["skills_search"], true);
        assert_eq!(out["sources"], json!(["skills_sh", "github"]));
        assert_eq!(http.call_count(), 0);
    }

    #[test]
    fn skills_search_fresh_hit_etag_304_rate_limit_and_offline_fallback() {
        let http = MockHttp::new();
        let store = MemoryStore::new();

        // 1. Short query returns Null with zero HTTP calls.
        let short = invoke_action_with(
            &json!({"action": "skills-search", "query": "a", "now_unix_secs": 1000}),
            &http,
            &store,
        )
        .expect("short query");
        assert!(short.is_null());
        assert_eq!(http.call_count(), 0);

        // 2. Cache-only miss returns Null with zero HTTP calls.
        let miss = invoke_action_with(
            &json!({"action": "skills-search", "query": "pdf", "cache_only": true, "now_unix_secs": 1000}),
            &http,
            &store,
        )
        .expect("cache miss");
        assert!(miss.is_null());
        assert_eq!(http.call_count(), 0);

        // 3. Initial fetch filters invalid entries and caches ETag.
        http.push_json(
            200,
            vec![("etag", "\"v1\"")],
            json!({
                "skills": [
                    {"name": "PDF Helper", "source": "example/skills", "skillId": "pdf"},
                    {"name": "Bad Path", "source": "example/skills", "skillId": "../evil"},
                    {"name": "Bad Repo", "source": "https://evil.invalid/a/b", "skillId": "bad"}
                ]
            }),
        );
        let first = invoke_action_with(
            &json!({"action": "skills-search", "query": "  PDF ", "now_unix_secs": 1000}),
            &http,
            &store,
        )
        .expect("first search");
        assert_eq!(http.call_count(), 1);
        assert_eq!(
            http.calls.borrow()[0].0,
            "https://skills.sh/api/search?q=pdf&limit=24"
        );
        assert_eq!(first["items"].as_array().expect("items").len(), 1);
        assert_eq!(first["items"][0]["skill_id"], "pdf");
        assert_eq!(first["fetched_at"], 1000);
        assert_eq!(first["stale"], false);
        assert_eq!(first["offline"], false);

        // 4. Fresh TTL hit does zero network calls.
        let cached = invoke_action_with(
            &json!({"action": "skills-search", "query": "pdf", "now_unix_secs": 1200}),
            &http,
            &store,
        )
        .expect("fresh hit");
        assert_eq!(http.call_count(), 1);
        assert_eq!(cached["stale"], false);

        // 5. Force refresh sends If-None-Match and accepts 304 Not Modified.
        http.push_status(304, vec![]);
        let revalidated = invoke_action_with(
            &json!({"action": "skills-search", "query": "pdf", "force": true, "now_unix_secs": 2000}),
            &http,
            &store,
        )
        .expect("304 revalidate");
        assert_eq!(http.call_count(), 2);
        assert!(
            http.calls.borrow()[1]
                .1
                .iter()
                .any(|(k, v)| k == "if-none-match" && v == "\"v1\"")
        );
        assert_eq!(revalidated["fetched_at"], 2000);
        assert_eq!(revalidated["offline"], false);
        assert_eq!(revalidated["items"][0]["skill_id"], "pdf");

        // 6. Rate-limit (429) falls back to cached body (offline=true) and respects cooldown window.
        http.push_status(429, vec![("retry-after", "120")]);
        let limited = invoke_action_with(
            &json!({"action": "skills-search", "query": "pdf", "force": true, "now_unix_secs": 3000}),
            &http,
            &store,
        )
        .expect("429 fallback");
        assert_eq!(http.call_count(), 3);
        assert_eq!(limited["offline"], true);
        assert_eq!(limited["items"][0]["skill_id"], "pdf");

        // During cooldown (3050 < 3120), zero network calls and offline fallback returned.
        let cooled = invoke_action_with(
            &json!({"action": "skills-search", "query": "pdf", "force": true, "now_unix_secs": 3050}),
            &http,
            &store,
        )
        .expect("cooldown fallback");
        assert_eq!(http.call_count(), 3);
        assert_eq!(cooled["offline"], true);

        // 7. Network error after cooldown falls back to cached body.
        http.push_err("connection reset");
        let net_err = invoke_action_with(
            &json!({"action": "skills-search", "query": "pdf", "force": true, "now_unix_secs": 3200}),
            &http,
            &store,
        )
        .expect("network error fallback");
        assert_eq!(http.call_count(), 4);
        assert_eq!(net_err["offline"], true);
    }

    #[test]
    fn skills_search_follows_same_host_redirect_and_rejects_cross_host() {
        let http = MockHttp::new();
        let store = MemoryStore::new();

        http.push_status(302, vec![("location", "/api/search?q=rust&limit=24")]);
        http.push_json(
            200,
            vec![],
            json!({"skills": [{"name": "Rust", "source": "acme/skills", "skillId": "rust"}]}),
        );
        let ok = invoke_action_with(
            &json!({"action": "skills-search", "query": "rust", "now_unix_secs": 100}),
            &http,
            &store,
        )
        .expect("same-host redirect");
        assert_eq!(http.call_count(), 2);
        assert_eq!(ok["items"][0]["skill_id"], "rust");

        // Cross-host redirect must be refused cleanly.
        http.push_status(302, vec![("location", "https://evil.invalid/steal")]);
        let err = invoke_action_with(
            &json!({"action": "skills-search", "query": "evil", "now_unix_secs": 100}),
            &http,
            &store,
        )
        .expect_err("cross-host redirect blocked");
        assert!(err.message.contains("跨主机重定向"));
    }

    #[test]
    fn skills_cache_evicts_lru_entries_beyond_64() {
        let http = MockHttp::new();
        let store = MemoryStore::new();
        for i in 0..70u64 {
            http.push_json(200, vec![], json!({"skills": []}));
            invoke_action_with(
                &json!({"action": "skills-search", "query": format!("q{i:02}"), "now_unix_secs": 1000 + i}),
                &http,
                &store,
            )
            .expect("search");
        }
        let idx = load_index(&store);
        assert_eq!(idx.len(), MAX_CACHE_ENTRIES);
        // Entry keys in KV store = 64 entries + 1 index key.
        assert_eq!(store.kv.borrow().len(), MAX_CACHE_ENTRIES + 1);
    }

    #[test]
    fn skills_discover_parses_repo_urls_branches_commits_and_preserves_symlink_mode() {
        let http = MockHttp::new();
        let store = MemoryStore::new();
        let commit_sha = "a".repeat(40);
        let tree_sha = "b".repeat(40);

        // Reject evil host & traversal paths before any HTTP call.
        assert!(
            invoke_action_with(
                &json!({"action": "skills-discover", "repository": "https://github.com.evil.invalid/a/b", "now_unix_secs": 100}),
                &http,
                &store,
            )
            .is_err()
        );
        assert!(
            invoke_action_with(
                &json!({"action": "skills-discover", "repository": "https://github.com/a/b/tree/main/%2e%2e", "now_unix_secs": 100}),
                &http,
                &store,
            )
            .is_err()
        );
        assert_eq!(http.call_count(), 0);

        // Branch with slash (`release/v1`) + subpath (`skills`), with one regular skill and one containing a symlink.
        // First probe `release/v1/skills` -> 404; second probe `release/v1` -> 200.
        http.push_status(404, vec![]);
        http.push_json(
            200,
            vec![],
            json!({"sha": commit_sha, "commit": {"tree": {"sha": tree_sha}}}),
        );
        http.push_json(
            200,
            vec![],
            json!({
                "truncated": false,
                "tree": [
                    {"path": "skills/demo/SKILL.md", "mode": "100644", "type": "blob", "size": 42},
                    {"path": "skills/demo/scripts/run.sh", "mode": "100755", "type": "blob", "size": 15},
                    {"path": "skills/sym/SKILL.md", "mode": "100644", "type": "blob", "size": 20},
                    {"path": "skills/sym/link.md", "mode": "120000", "type": "blob", "size": 9}
                ]
            }),
        );

        let out = invoke_action_with(
            &json!({
                "action": "skills-discover",
                "repository": "https://github.com/example/skills/tree/release/v1/skills",
                "now_unix_secs": 500
            }),
            &http,
            &store,
        )
        .expect("discover");
        assert_eq!(out["owner"], "example");
        assert_eq!(out["repo"], "skills");
        assert_eq!(out["repository_url"], "https://github.com/example/skills");
        assert_eq!(out["commit_sha"], commit_sha);
        assert_eq!(out["from_skills_sh"], false);

        let cands = out["candidates"].as_array().expect("candidates");
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0]["subpath"], "skills/demo");
        assert_eq!(cands[0]["blobs"][0]["path"], "SKILL.md");
        assert_eq!(cands[0]["blobs"][1]["executable"], true);
        assert_eq!(cands[1]["subpath"], "skills/sym");
        assert_eq!(cands[1]["blobs"][1]["mode"], "120000");

        // Truncated tree must be rejected.
        let c2 = "c".repeat(40);
        let t2 = "d".repeat(40);
        http.push_json(
            200,
            vec![],
            json!([{"sha": c2, "commit": {"tree": {"sha": t2}}}]),
        );
        http.push_json(200, vec![], json!({"truncated": true, "tree": []}));
        let err = invoke_action_with(
            &json!({"action": "skills-discover", "repository": "example/huge", "now_unix_secs": 500}),
            &http,
            &store,
        )
        .expect_err("truncated rejected");
        assert!(err.message.contains("截断"));
    }
}
