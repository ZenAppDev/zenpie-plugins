//! 联网搜索反射为 MCP 工具（07-websearch.md）：`web_search` / `fetch`。
//!
//! 设置（模块 `default`，与上游 MCP 服务共用同一份设置）：
//!
//! ```json
//! {
//!   "search": {
//!     "mix": false,
//!     "sources": [
//!       {"id": "anysearch", "kind": "anysearch", "pool": "anysearch", "mix": true},
//!       {"id": "tavily", "kind": "tavily", "pool": "tavily", "mix": true},
//!       {"id": "exa", "kind": "exa"},
//!       {"id": "brave", "kind": "brave"},
//!       {"id": "searx", "kind": "searxng", "base_url": "https://searx.example.org", "enabled": false}
//!     ]
//!   },
//!   "assignments": [
//!     {"id": "web_search", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"},
//!     {"id": "fetch", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"}
//!   ]
//! }
//! ```
//!
//! - **默认不可见**：没有分配记录的搜索工具谁也看不到（§5）；没有可用搜索源时工具也不出现；
//! - **多源 Mix 融合与去重**：开启 `search.mix = true` 或为 >=2 个搜索源设置 `"mix": true` 时，
//!   依次聚合多源结果，按名次轮转合并并用规范化 `canonical_page_key` 去重；
//! - **按状态码冷却**：`401/403` 冷却 10 分钟，`402` 与 Tavily `432/433` 冷却 1 小时，`429` 按
//!   `Retry-After` 钳制在 `30s..=10m`；
//! - **键哈希 LRU 缓存**：命中缓存 10 分钟，空结果上限 30 秒，最多保留 64 条；
//! - **安全防护**：结果 URL 经 `safe_result_url` 校验，重定向跨主机自动剥离鉴权头；
//! - **域名范围过滤**：支持 `allowed_domains` / `blocked_domains`（Tavily / Exa 走原生参数，其余源退化为 `site:` / `-site:` 并二次校验结果主机）。

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_decl::{Assignment, LoadMode, assignments_of};
use zenpie_plugins_kit::{header, join_url, key_outcome, retry_after_ms, str_of};

use crate::net::{
    LruCache, Store, canonical_page_key, clean_text, is_private_or_localhost_host, parse_http_url,
    percent_encode, safe_result_url,
};

/// 搜索工具 id（同时是 MCP 工具名）。
pub const WEB_SEARCH: &str = "web_search";
/// 抓取工具 id（同时是 MCP 工具名）。
pub const FETCH: &str = "fetch";
/// 全部内置搜索工具。
pub const TOOLS: [&str; 2] = [WEB_SEARCH, FETCH];

/// 单次 `web_search` 最多返回的结果数。
pub const MAX_RESULTS: u64 = 20;
/// AnySearch `/v1/search` 接受的 `max_results` 上限（1–10）。
pub const ANYSEARCH_MAX_RESULTS: u64 = 10;
/// 单条摘要最多字符数。
pub const MAX_SNIPPET_CHARS: usize = 500;
/// `fetch` 正文最多字符数，超出显式截断并标记 `truncated`。
pub const MAX_FETCH_CHARS: usize = 100_000;
/// 每次查询允许声明的域名过滤上限。
pub const MAX_DOMAIN_FILTERS: usize = 20;

/// 401/403 认证失败冷却时长（10 分钟）。
pub const AUTH_COOLDOWN_MS: u64 = 10 * 60 * 1000;
/// 402 与 Tavily 432/433 额度耗尽冷却时长（1 小时）。
pub const QUOTA_COOLDOWN_MS: u64 = 60 * 60 * 1000;
/// 429 限流冷却下限（30 秒）。
pub const RATE_LIMIT_MIN_MS: u64 = 30 * 1000;
/// 429 限流冷却上限（10 分钟）。
pub const RATE_LIMIT_MAX_MS: u64 = 10 * 60 * 1000;
/// 429 缺省冷却时长（60 秒）。
pub const RATE_LIMIT_DEFAULT_MS: u64 = 60 * 1000;

/// 非空搜索结果缓存 TTL（10 分钟）。
pub const SEARCH_CACHE_HIT_TTL_SECS: u64 = 10 * 60;
/// 空搜索结果缓存 TTL 上限（30 秒）。
pub const SEARCH_CACHE_EMPTY_TTL_SECS: u64 = 30;
/// 搜索结果 LRU 缓存容量。
pub const SEARCH_CACHE_MAX_ENTRIES: usize = 64;

/// 插件 `DirStorage` 内的搜索缓存命名空间。
pub const SEARCH_CACHE: LruCache = LruCache::new(
    "search.cache.idx.json",
    "search.c.",
    SEARCH_CACHE_MAX_ENTRIES,
);
/// 无池/匿名搜索源冷却表键名。
const COOLDOWN_STORAGE_KEY: &str = "search.cooldown.json";

/// 是否是内置搜索工具 id。
pub fn is_builtin(id: &str) -> bool {
    TOOLS.contains(&id)
}

/// 一个搜索源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// id。
    pub id: String,
    /// `anysearch` / `tavily` / `brave` / `exa` / `searxng`。
    pub kind: String,
    /// 基础地址。
    pub base_url: String,
    /// KeyPool 池名（`searxng` 默认无池；`anysearch` 可为 `None` 或未建池时匿名访问）。
    pub pool: Option<String>,
    /// 是否参与多源 Mix 融合。
    pub mix: bool,
}

impl Source {
    /// 是否提供 extract（正文抽取）接口，可用于 `fetch`。
    pub fn supports_extract(&self) -> bool {
        matches!(self.kind.as_str(), "anysearch" | "tavily" | "exa")
    }

    /// 未配置 KeyPool 时是否允许匿名无 Key 请求。
    pub fn allows_anonymous(&self) -> bool {
        matches!(self.kind.as_str(), "anysearch" | "searxng")
    }
}

/// 搜索域名范围约束（`allowed_domains` / `blocked_domains`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchScope {
    /// 允许命中的域名白名单（空表示不限）。
    pub allowed_domains: Vec<String>,
    /// 排除命中的域名黑名单。
    pub blocked_domains: Vec<String>,
}

impl SearchScope {
    /// 是否没有任何域名过滤条件。
    pub fn is_empty(&self) -> bool {
        self.allowed_domains.is_empty() && self.blocked_domains.is_empty()
    }

    /// 从工具调用参数中解析并规范化域名列表。
    pub fn from_args(args: &Value) -> Self {
        Self {
            allowed_domains: parse_domain_list(args.get("allowed_domains")),
            blocked_domains: parse_domain_list(args.get("blocked_domains")),
        }
    }
}

/// 规范化单个域名条目（去除协议、路径、端口与前导点，校验合法主机字符）。
pub fn normalize_domain(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
    {
        s = rest.to_string();
    }
    let host_port = s.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host_port
        .rsplit('@')
        .next()
        .unwrap_or_default()
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_matches('.');
    if host.is_empty()
        || host.len() > 253
        || !host.contains('.')
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        || host.contains("..")
    {
        return None;
    }
    Some(host.to_string())
}

fn parse_domain_list(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for item in arr.iter().take(MAX_DOMAIN_FILTERS) {
        if let Some(raw) = item.as_str()
            && let Some(dom) = normalize_domain(raw)
            && seen.insert(dom.clone())
        {
            out.push(dom);
        }
    }
    out
}

/// 为不支持原生域名参数的搜索源（AnySearch / Brave / SearXNG）将域名约束降级为 `site:` / `-site:` 查询语法。
pub fn apply_domain_operators(query: &str, scope: &SearchScope) -> String {
    if scope.is_empty() {
        return query.to_string();
    }
    let mut parts = vec![query.to_string()];
    if scope.allowed_domains.len() == 1 {
        parts.push(format!("site:{}", scope.allowed_domains[0]));
    } else if scope.allowed_domains.len() > 1 {
        let joined = scope
            .allowed_domains
            .iter()
            .map(|d| format!("site:{d}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        parts.push(format!("({joined})"));
    }
    for blocked in &scope.blocked_domains {
        parts.push(format!("-site:{blocked}"));
    }
    parts.join(" ")
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// 纵深校验结果 URL 主机是否满足 `allowed_domains` / `blocked_domains`。
pub fn matches_domain_scope(url: &str, scope: &SearchScope) -> bool {
    if scope.is_empty() {
        return true;
    }
    let Ok(parsed) = parse_http_url(url.trim()) else {
        return false;
    };
    let host = parsed.host_lower();
    if !scope.allowed_domains.is_empty()
        && !scope
            .allowed_domains
            .iter()
            .any(|d| host_matches_domain(&host, d))
    {
        return false;
    }
    if scope
        .blocked_domains
        .iter()
        .any(|d| host_matches_domain(&host, d))
    {
        return false;
    }
    true
}

fn default_base(kind: &str) -> &'static str {
    match kind {
        "anysearch" => "https://api.anysearch.com",
        "tavily" => "https://api.tavily.com",
        "brave" => "https://api.search.brave.com",
        "exa" => "https://api.exa.ai",
        _ => "",
    }
}

/// 拼装 AnySearch 端点 URL：兼容 `https://api.anysearch.com` 与带 `/v1` 后缀的自定义地址。
fn anysearch_url(base_url: &str, endpoint: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        join_url(trimmed, endpoint)
    } else {
        join_url(
            trimmed,
            &format!("/v1/{}", endpoint.trim_start_matches('/')),
        )
    }
}

/// 全局 Mix 开关是否开启（`search.mix == true`）。
pub fn global_mix_enabled(settings: &Value) -> bool {
    settings
        .pointer("/search/mix")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// 启用的搜索源（纯函数）。条目可以是对象，也可以是简写字符串（id 即类型，如 `"anysearch"`、`"tavily"`）。
pub fn sources(settings: &Value) -> Vec<Source> {
    let global_mix = global_mix_enabled(settings);
    settings
        .pointer("/search/sources")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    let obj = match s {
                        Value::String(id) => json!({"id": id}),
                        Value::Object(_) => s.clone(),
                        _ => return None,
                    };
                    if !obj.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
                        return None;
                    }
                    let id = obj.get("id")?.as_str()?.trim().to_string();
                    if id.is_empty() {
                        return None;
                    }
                    let kind = obj
                        .get("kind")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|k| !k.is_empty())
                        .unwrap_or(&id)
                        .to_ascii_lowercase();
                    let base_url = obj
                        .get("base_url")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .unwrap_or(default_base(&kind))
                        .to_string();
                    if base_url.is_empty() {
                        return None;
                    }
                    let pool = match obj.get("pool") {
                        Some(Value::Null) => None,
                        Some(Value::String(p)) => {
                            let p = p.trim();
                            (!p.is_empty()).then(|| p.to_string())
                        }
                        _ if kind == "searxng" => None,
                        _ => Some(id.clone()),
                    };
                    let mix = obj
                        .get("mix")
                        .and_then(Value::as_bool)
                        .unwrap_or(global_mix);
                    Some(Source {
                        id,
                        kind,
                        base_url,
                        pool,
                        mix,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 某个内置工具的分配；没有分配记录时为 `None`（默认不可见）。
pub fn assignment(settings: &Value, tool: &str) -> Option<Assignment> {
    assignments_of(settings).into_iter().find(|a| a.id == tool)
}

/// 对某个 Agent 可见的内置搜索工具及其加载模式。
pub fn visible_tools(settings: &Value, agent: Option<&str>) -> Vec<(&'static str, LoadMode)> {
    let list = sources(settings);
    TOOLS
        .iter()
        .filter(|tool| match **tool {
            WEB_SEARCH => !list.is_empty(),
            _ => list.iter().any(Source::supports_extract),
        })
        .filter_map(|tool| {
            let a = assignment(settings, tool)?;
            a.visible_to(agent).then_some((*tool, a.load_mode))
        })
        .collect()
}

/// 工具描述。
pub fn description(tool: &str) -> &'static str {
    match tool {
        WEB_SEARCH => {
            "Search the web (web_search) and return ranked results (title, url, snippet, source). Supports optional allowed_domains and blocked_domains filtering."
        }
        _ => {
            "Fetch a web page (web_fetch / fetch) through the search provider's extract API and return readable text."
        }
    }
}

/// 工具输入 Schema（07-websearch.md §2.1 + 域名范围过滤 + `count` 兼容别名）。
pub fn schema(tool: &str) -> Value {
    match tool {
        WEB_SEARCH => json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "minLength": 1},
                "max_results": {"type": "integer", "minimum": 1, "maximum": MAX_RESULTS},
                "count": {"type": "integer", "minimum": 1, "maximum": MAX_RESULTS},
                "allowed_domains": {
                    "type": "array",
                    "items": {"type": "string"},
                    "maxItems": MAX_DOMAIN_FILTERS
                },
                "blocked_domains": {
                    "type": "array",
                    "items": {"type": "string"},
                    "maxItems": MAX_DOMAIN_FILTERS
                }
            },
            "required": ["query"]
        }),
        _ => json!({"type": "object", "properties": {
            "url": {"type": "string", "format": "uri"}
        }, "required": ["url"]}),
    }
}

/// 目录条目（与上游 MCP 工具同形；`static` 直出 Schema，`dynamic` 命中后由 `load-tool-schema` 展开）。
pub fn entry(tool: &str, mode: LoadMode) -> Value {
    let mut e = json!({
        "id": tool,
        "name": tool,
        "description": description(tool),
        "load_mode": mode,
    });
    if mode == LoadMode::Static {
        e["input_schema"] = schema(tool);
    }
    e
}

/// URL 查询参数编码。
pub fn encode(s: &str) -> String {
    percent_encode(s)
}

/// 一次出站请求：`(method, url, headers, json body)`。
pub type Request = (String, String, Vec<Value>, Option<Value>);

fn auth_headers(kind: &str, secret: Option<&str>) -> Vec<Value> {
    let Some(k) = secret.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    match kind {
        "anysearch" | "tavily" => vec![header("authorization", &format!("Bearer {k}"))],
        "brave" => vec![header("x-subscription-token", k)],
        "exa" => vec![header("x-api-key", k)],
        _ => Vec::new(),
    }
}

/// 构造搜索请求（无域名过滤快捷入口）。
pub fn build_search(src: &Source, query: &str, max: u64, secret: Option<&str>) -> Request {
    build_search_scoped(src, query, max, secret, &SearchScope::default())
}

/// 构造带域名范围过滤的搜索请求：
/// - Tavily 原生使用 `include_domains` / `exclude_domains`
/// - Exa 原生使用 `includeDomains` / `excludeDomains`
/// - AnySearch / Brave / SearXNG 降级为 `site:` / `-site:` 查询语法
pub fn build_search_scoped(
    src: &Source,
    query: &str,
    max: u64,
    secret: Option<&str>,
    scope: &SearchScope,
) -> Request {
    let headers = auth_headers(&src.kind, secret);
    match src.kind.as_str() {
        "anysearch" => {
            let scoped_q = apply_domain_operators(query, scope);
            (
                "POST".into(),
                anysearch_url(&src.base_url, "/search"),
                headers,
                Some(json!({
                    "query": scoped_q,
                    "max_results": max.clamp(1, ANYSEARCH_MAX_RESULTS),
                })),
            )
        }
        "tavily" => {
            let mut body = json!({"query": query, "max_results": max});
            if !scope.allowed_domains.is_empty() {
                body["include_domains"] = json!(scope.allowed_domains);
            }
            if !scope.blocked_domains.is_empty() {
                body["exclude_domains"] = json!(scope.blocked_domains);
            }
            (
                "POST".into(),
                join_url(&src.base_url, "/search"),
                headers,
                Some(body),
            )
        }
        "brave" => {
            let scoped_q = apply_domain_operators(query, scope);
            (
                "GET".into(),
                format!(
                    "{}?q={}&count={max}",
                    join_url(&src.base_url, "/res/v1/web/search"),
                    encode(&scoped_q)
                ),
                headers,
                None,
            )
        }
        "exa" => {
            let mut body = json!({
                "query": query,
                "numResults": max,
                "contents": {"text": {"maxCharacters": MAX_SNIPPET_CHARS}},
            });
            if !scope.allowed_domains.is_empty() {
                body["includeDomains"] = json!(scope.allowed_domains);
            }
            if !scope.blocked_domains.is_empty() {
                body["excludeDomains"] = json!(scope.blocked_domains);
            }
            (
                "POST".into(),
                join_url(&src.base_url, "/search"),
                headers,
                Some(body),
            )
        }
        _ => {
            let scoped_q = apply_domain_operators(query, scope);
            (
                "GET".into(),
                format!(
                    "{}?q={}&format=json",
                    join_url(&src.base_url, "/search"),
                    encode(&scoped_q)
                ),
                headers,
                None,
            )
        }
    }
}

/// 构造正文抽取请求；不支持 extract 的源返回 `None`。
pub fn build_extract(src: &Source, url: &str, secret: Option<&str>) -> Option<Request> {
    let headers = auth_headers(&src.kind, secret);
    match src.kind.as_str() {
        "anysearch" => Some((
            "POST".into(),
            anysearch_url(&src.base_url, "/extract"),
            headers,
            Some(json!({"url": url})),
        )),
        "tavily" => Some((
            "POST".into(),
            join_url(&src.base_url, "/extract"),
            headers,
            Some(json!({"urls": [url]})),
        )),
        "exa" => Some((
            "POST".into(),
            join_url(&src.base_url, "/contents"),
            headers,
            Some(json!({"urls": [url], "text": true})),
        )),
        _ => None,
    }
}

fn clip(s: &str, max: usize) -> (String, bool) {
    let mut it = s.chars();
    let out: String = it.by_ref().take(max).collect();
    (out, it.next().is_some())
}

/// AnySearch 响应信封 `{"code": 0, "data": ...}` 业务错误检测（非零 `code` 视为上游错误）。
fn anysearch_envelope_error(body: &Value) -> Option<String> {
    let code = body.get("code")?.as_i64()?;
    (code != 0).then(|| format!("AnySearch 返回错误码 {code}"))
}

fn sanitize_hit(title: &str, url: &str, snippet_raw: &str) -> Option<Value> {
    let clean_url = url.trim();
    if !safe_result_url(clean_url) {
        return None;
    }
    let clean_title = clean_text(title.trim(), 240);
    let cleaned_snip = clean_text(snippet_raw, MAX_SNIPPET_CHARS * 2);
    let (snippet, _) = clip(&cleaned_snip, MAX_SNIPPET_CHARS);
    Some(json!({
        "title": clean_title,
        "url": clean_url,
        "snippet": snippet,
    }))
}

/// 校验并归一化各家搜索结果为 `[{title, url, snippet}]`（自动过滤非法/危险结果 URL）。
///
/// 对 AnySearch 严格检查响应信封（`code == 0` 且存在 `data.results` 或顶层 `results` 数组），
/// 避免把业务错误或畸形响应误判为空结果成功。
pub fn parse_search(kind: &str, body: &Value, max: usize) -> Result<Vec<Value>, String> {
    if kind == "anysearch" {
        if let Some(err) = anysearch_envelope_error(body) {
            return Err(err);
        }
        let list = body
            .pointer("/data/results")
            .or_else(|| body.get("results"))
            .and_then(Value::as_array)
            .ok_or_else(|| "AnySearch 搜索响应缺少 data.results 数组".to_string())?;
        return Ok(list
            .iter()
            .filter_map(|r| {
                let raw_snippet = {
                    let c = str_of(r, "content");
                    if c.is_empty() {
                        str_of(r, "snippet")
                    } else {
                        c
                    }
                };
                sanitize_hit(str_of(r, "title"), str_of(r, "url"), raw_snippet)
            })
            .take(max)
            .collect());
    }
    Ok(normalize(kind, body, max))
}

/// 归一化各家搜索结果为 `[{title, url, snippet}]`，自动过滤不安全 URL。
pub fn normalize(kind: &str, body: &Value, max: usize) -> Vec<Value> {
    if kind == "anysearch" {
        return parse_search(kind, body, max).unwrap_or_default();
    }
    let (list, snippet_key) = match kind {
        "brave" => (body.pointer("/web/results"), "description"),
        "exa" => (body.get("results"), "text"),
        _ => (body.get("results"), "content"),
    };
    list.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|r| {
                    sanitize_hit(str_of(r, "title"), str_of(r, "url"), str_of(r, snippet_key))
                })
                .take(max)
                .collect()
        })
        .unwrap_or_default()
}

/// 多源 Mix 融合：按名次轮转合并各源结果，以规范化 `canonical_page_key` 去重，并截断至 `max`。
pub fn mixed_pages(lists: &[Vec<Value>], max: usize) -> Vec<Value> {
    let limit = max.clamp(1, MAX_RESULTS as usize);
    let max_depth = lists.iter().map(Vec::len).max().unwrap_or(0);
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(limit);
    for rank in 0..max_depth {
        for list in lists {
            if let Some(item) = list.get(rank) {
                let url = str_of(item, "url");
                if !safe_result_url(url) {
                    continue;
                }
                let key = canonical_page_key(url);
                if seen.insert(key) {
                    out.push(item.clone());
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// 归一化 extract 结果为 `{url, title, content, truncated, content_type}`；没抽到正文时为 `None`。
pub fn normalize_extract(kind: &str, body: &Value, requested: &str) -> Option<Value> {
    if kind == "anysearch" {
        if anysearch_envelope_error(body).is_some() {
            return None;
        }
        let data = body.get("data").filter(|v| v.is_object()).unwrap_or(body);
        let text = data
            .get("content")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())?;
        let (content, truncated) = clip(text, MAX_FETCH_CHARS);
        let url = data
            .get("url")
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
            .unwrap_or(requested);
        return Some(json!({
            "url": url,
            "title": str_of(data, "title"),
            "content": content,
            "truncated": truncated,
            "content_type": "text/plain",
        }));
    }
    let first = body.pointer("/results/0")?;
    let text = match kind {
        "exa" => first.get("text"),
        _ => first.get("raw_content"),
    }
    .and_then(Value::as_str)
    .filter(|t| !t.is_empty())?;
    let (content, truncated) = clip(text, MAX_FETCH_CHARS);
    let url = first
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or(requested);
    Some(json!({
        "url": url,
        "title": str_of(first, "title"),
        "content": content,
        "truncated": truncated,
        "content_type": "text/plain",
    }))
}

/// 判断 KeyPool 领 Key 失败时是否应降级为匿名无 Key 访问：
/// 仅对支持匿名访问的源（如 `anysearch`）且错误为 `invalid-input`（尚未建立 KeyPool）放行；
/// 已建池但池内 Key 全部冷却（`quota-exhausted`）或失效（`needs-reauth`）时绝不静默跳过。
pub fn should_fallback_anonymous(src: &Source, acquire_error_code: &str) -> bool {
    src.allows_anonymous() && acquire_error_code == "invalid-input"
}

/// 将 429 `Retry-After` 钳制在 `30s..=10m`（缺失时取 60 秒）。
pub fn clamp_rate_limit_ms(retry_after_ms: Option<u64>) -> u64 {
    retry_after_ms
        .unwrap_or(RATE_LIMIT_DEFAULT_MS)
        .clamp(RATE_LIMIT_MIN_MS, RATE_LIMIT_MAX_MS)
}

/// 搜索源按厂商与状态码映射为 KeyPool 回报 `(outcome, retry_after_ms)`：
/// - `401/403` -> 10m 冷却（`rate-limited`, 600s）
/// - `402` 与 Tavily `432/433` -> 1h 冷却（`rate-limited`, 3600s）
/// - `429` -> `Retry-After` 钳制在 `30s..=10m`
/// - `5xx` -> `transient-error`
pub fn search_key_outcome_for(
    kind: &str,
    status: u16,
    retry_after_ms: Option<u64>,
) -> (&'static str, Option<u64>) {
    match status {
        401 | 403 => ("rate-limited", Some(AUTH_COOLDOWN_MS)),
        402 => ("rate-limited", Some(QUOTA_COOLDOWN_MS)),
        432 | 433 if kind == "tavily" => ("rate-limited", Some(QUOTA_COOLDOWN_MS)),
        429 => ("rate-limited", Some(clamp_rate_limit_ms(retry_after_ms))),
        _ => key_outcome(status, retry_after_ms),
    }
}

/// 通用状态码映射（向后兼容入口）。
pub fn search_key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    search_key_outcome_for("", status, retry_after_ms)
}

/// 上游状态是否值得换下一个源（含 Tavily `432/433` 额度超限）。
pub fn retryable_for(kind: &str, status: u16) -> bool {
    matches!(status, 401 | 402 | 403 | 408 | 429)
        || (kind == "tavily" && matches!(status, 432 | 433))
        || status >= 500
}

/// 通用可重试判定（向后兼容入口）。
pub fn retryable(status: u16) -> bool {
    retryable_for("", status)
}

/// 按厂商与状态码映射 WIT 错误码。
pub fn error_code_for(kind: &str, status: u16) -> &'static str {
    match status {
        402 | 429 => "quota-exhausted",
        432 | 433 if kind == "tavily" => "quota-exhausted",
        401 | 403 => "unauthorized",
        408 => "timeout",
        400..=499 => "invalid-input",
        _ => "internal",
    }
}

/// 通用错误码映射（向后兼容入口）。
pub fn error_code(status: u16) -> &'static str {
    error_code_for("", status)
}

/// 校验 `fetch` 目标：只允许 `http(s)`，拒绝 `localhost` 与私网 / 回环 / 链路本地 IP 字面量。
///
/// 正文由搜索服务商代抓，插件本身不连目标；这里在交给服务商前先挡掉明显的内网探测。
pub fn check_fetch_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    let parsed = parse_http_url(trimmed)?;
    let host = parsed.host_lower();
    if host == "localhost" || host.ends_with(".localhost") {
        return Err("不允许抓取本机地址".into());
    }
    if is_private_or_localhost_host(&parsed.host) {
        return Err("不允许抓取私网、回环或链路本地地址".into());
    }
    Ok(())
}

/// 设置页里的搜索源表格行。
pub fn describe_rows(settings: &Value) -> Vec<Value> {
    sources(settings)
        .iter()
        .map(|s| {
            let cap = match (s.supports_extract(), s.mix) {
                (true, true) => "search + fetch (mix)",
                (true, false) => "search + fetch",
                (false, true) => "search (mix)",
                (false, false) => "search",
            };
            json!([
                s.id,
                s.kind,
                s.pool.clone().unwrap_or_else(|| "—".into()),
                cap,
            ])
        })
        .collect()
}

// -----------------------------------------------------------------------------
// 缓存与无池冷却（纯函数 + Store 抽象，原生目标全覆盖单测）
// -----------------------------------------------------------------------------

/// 构造键哈希缓存键（仅基于规范化查询、结果数、域名过滤与启用的源配置，绝不含明文密钥）。
pub fn search_cache_key(
    query: &str,
    max: u64,
    scope: &SearchScope,
    list: &[Source],
    mix_active: bool,
) -> String {
    let norm_q = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut allowed = scope.allowed_domains.clone();
    allowed.sort();
    let mut blocked = scope.blocked_domains.clone();
    blocked.sort();
    let src_sig: Vec<Value> = list
        .iter()
        .map(|s| json!([s.id, s.kind, s.base_url, s.mix]))
        .collect();
    json!({
        "q": norm_q,
        "max": max,
        "allow": allowed,
        "block": blocked,
        "mix": mix_active,
        "sources": src_sig,
    })
    .to_string()
}

/// 从缓存读取搜索结果：非空命中 TTL 10 分钟，空结果 TTL 30 秒。
pub fn read_search_cache(store: &dyn Store, cache_key: &str, now_unix_secs: u64) -> Option<Value> {
    if now_unix_secs == 0 {
        return None;
    }
    let rec = SEARCH_CACHE.get(store, cache_key, now_unix_secs)?;
    let cached_at = rec.get("cached_at").and_then(Value::as_u64)?;
    let payload = rec.get("payload")?.clone();
    let empty = payload
        .get("results")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    let ttl = if empty {
        SEARCH_CACHE_EMPTY_TTL_SECS
    } else {
        SEARCH_CACHE_HIT_TTL_SECS
    };
    if now_unix_secs.saturating_sub(cached_at) < ttl {
        Some(payload)
    } else {
        None
    }
}

/// 写入搜索缓存。
pub fn write_search_cache(store: &dyn Store, cache_key: &str, payload: &Value, now_unix_secs: u64) {
    if now_unix_secs == 0 {
        return;
    }
    SEARCH_CACHE.put(
        store,
        cache_key,
        &json!({"cached_at": now_unix_secs, "payload": payload}),
        now_unix_secs,
    );
}

fn load_cooldowns(store: &dyn Store) -> serde_json::Map<String, Value> {
    store
        .read(COOLDOWN_STORAGE_KEY)
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// 检查无 KeyPool 源是否正处于插件侧冷却期。
pub fn is_source_cooling(store: &dyn Store, source_id: &str, now_unix_secs: u64) -> bool {
    if now_unix_secs == 0 {
        return false;
    }
    load_cooldowns(store)
        .get(source_id)
        .and_then(Value::as_u64)
        .is_some_and(|until| until > now_unix_secs)
}

/// 为无 KeyPool 源记录冷却截止时间（自动清理已过期条目）。
pub fn record_source_cooldown(
    store: &dyn Store,
    source_id: &str,
    cooldown_ms: u64,
    now_unix_secs: u64,
) {
    if now_unix_secs == 0 || cooldown_ms == 0 {
        return;
    }
    let mut map = load_cooldowns(store);
    map.retain(|_, v| v.as_u64().is_some_and(|u| u > now_unix_secs));
    let secs = cooldown_ms.div_ceil(1000);
    map.insert(
        source_id.to_string(),
        json!(now_unix_secs.saturating_add(secs)),
    );
    let bytes = serde_json::to_vec(&Value::Object(map)).unwrap_or_default();
    store.write(COOLDOWN_STORAGE_KEY, &bytes);
}

/// 可测试的搜索 I/O 抽象（Wasm 侧绑定 `DirStore` + `http_json_follow` + `KeyPool`）。
pub trait SearchIo {
    fn store(&self) -> &dyn Store;
    fn acquire_key(&self, pool: &str) -> Result<(String, String), (String, String)>;
    fn report_key(&self, pool: &str, key_id: &str, outcome: &str, retry_after_ms: Option<u64>);
    fn http_json(
        &self,
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
    ) -> Result<(u16, Value, Value), String>;
}

/// 面向单源执行一次搜索请求并返回规范化且经过域名过滤的结果列表。
fn run_single_source(
    io: &dyn SearchIo,
    src: &Source,
    query: &str,
    max: u64,
    scope: &SearchScope,
    now_unix_secs: u64,
) -> Result<Vec<Value>, (&'static str, String, bool)> {
    // 无池/匿名源检查插件侧冷却
    if src.pool.is_none() && is_source_cooling(io.store(), &src.id, now_unix_secs) {
        return Err(("quota-exhausted", format!("{}: 处于冷却期", src.id), true));
    }
    let lease = match &src.pool {
        Some(p) => match io.acquire_key(p) {
            Ok(l) => Some((p.clone(), l)),
            Err((code, _)) if should_fallback_anonymous(src, &code) => {
                if is_source_cooling(io.store(), &src.id, now_unix_secs) {
                    return Err(("quota-exhausted", format!("{}: 处于冷却期", src.id), true));
                }
                None
            }
            Err((_, msg)) => {
                return Err(("quota-exhausted", format!("{}: {msg}", src.id), true));
            }
        },
        None => None,
    };
    let (method, url, headers, body) = build_search_scoped(
        src,
        query,
        max,
        lease.as_ref().map(|(_, (_, s))| s.as_str()),
        scope,
    );
    let report = |status: u16, h: &Value| {
        let (o, r) = search_key_outcome_for(&src.kind, status, retry_after_ms(h));
        if let Some((pool, (key_id, _))) = &lease {
            io.report_key(pool, key_id, o, r);
        } else if o == "rate-limited"
            && let Some(ms) = r
        {
            record_source_cooldown(io.store(), &src.id, ms, now_unix_secs);
        }
    };
    match io.http_json(&method, &url, headers, body.as_ref(), 15_000) {
        Ok((status, h, v)) if status < 400 => {
            report(status, &h);
            match parse_search(&src.kind, &v, max as usize) {
                Ok(mut hits) => {
                    if !scope.is_empty() {
                        hits.retain(|hit| matches_domain_scope(str_of(hit, "url"), scope));
                    }
                    Ok(hits)
                }
                Err(msg) => Err(("internal", format!("{}: {msg}", src.id), true)),
            }
        }
        Ok((status, h, _)) => {
            report(status, &h);
            let msg = format!("{} 返回 {status}", src.id);
            Err((
                error_code_for(&src.kind, status),
                msg,
                retryable_for(&src.kind, status),
            ))
        }
        Err(msg) => {
            report(503, &Value::Null);
            Err(("internal", format!("{}: {msg}", src.id), true))
        }
    }
}

/// 完整执行 `web_search`（含缓存、域名过滤、Mix 融合去重与按状态码冷却）。
pub fn execute_search(
    io: &dyn SearchIo,
    settings: &Value,
    args: &Value,
    now_unix_secs: u64,
) -> Result<Value, (&'static str, String)> {
    let query = str_of(args, "query").trim().to_string();
    if query.is_empty() {
        return Err(("invalid-input", "query 不能为空".into()));
    }
    let max = args
        .get("max_results")
        .or_else(|| args.get("count"))
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, MAX_RESULTS);
    let scope = SearchScope::from_args(args);
    let list = sources(settings);
    if list.is_empty() {
        return Err(("unsupported", "尚未配置任何搜索源".into()));
    }

    let mix_sources: Vec<Source> = list.iter().filter(|s| s.mix).cloned().collect();
    let mix_active = mix_sources.len() >= 2;
    let cache_key = search_cache_key(&query, max, &scope, &list, mix_active);
    if let Some(cached) = read_search_cache(io.store(), &cache_key, now_unix_secs) {
        return Ok(cached);
    }

    let mut failures: Vec<String> = Vec::new();
    let mut last_code = "internal";

    if mix_active {
        let mut lists: Vec<Vec<Value>> = Vec::new();
        let mut ok_sources: Vec<String> = Vec::new();
        for src in &mix_sources {
            match run_single_source(io, src, &query, max, &scope, now_unix_secs) {
                Ok(hits) => {
                    ok_sources.push(src.id.clone());
                    lists.push(hits);
                }
                Err((code, msg, _)) => {
                    failures.push(msg);
                    last_code = code;
                }
            }
        }
        if !ok_sources.is_empty() {
            let results = mixed_pages(&lists, max as usize);
            let source_label = if ok_sources.len() == 1 {
                ok_sources[0].clone()
            } else {
                format!("mix:{}", ok_sources.join("+"))
            };
            let out = json!({
                "source": source_label,
                "sources": ok_sources,
                "query": query,
                "results": results,
            });
            write_search_cache(io.store(), &cache_key, &out, now_unix_secs);
            return Ok(out);
        }
        // 所有 Mix 源均失败时，继续回退到未标记 Mix 的其余源
        for src in list.iter().filter(|s| !s.mix) {
            match run_single_source(io, src, &query, max, &scope, now_unix_secs) {
                Ok(hits) => {
                    let out = json!({"source": src.id, "query": query, "results": hits});
                    write_search_cache(io.store(), &cache_key, &out, now_unix_secs);
                    return Ok(out);
                }
                Err((code, msg, can_retry)) => {
                    if !can_retry {
                        return Err((code, msg));
                    }
                    failures.push(msg);
                    last_code = code;
                }
            }
        }
        return Err((
            last_code,
            format!("全部搜索源均失败：{}", failures.join("；")),
        ));
    }

    for src in &list {
        match run_single_source(io, src, &query, max, &scope, now_unix_secs) {
            Ok(hits) => {
                let out = json!({"source": src.id, "query": query, "results": hits});
                write_search_cache(io.store(), &cache_key, &out, now_unix_secs);
                return Ok(out);
            }
            Err((code, msg, can_retry)) => {
                if !can_retry {
                    return Err((code, msg));
                }
                failures.push(msg);
                last_code = code;
            }
        }
    }

    Err((
        last_code,
        format!("全部搜索源均失败：{}", failures.join("；")),
    ))
}

#[cfg(target_arch = "wasm32")]
pub mod wasm {
    use super::*;
    use zenpie_plugin::PluginError;
    use zenpie_plugin::guest::host;

    use crate::net::wasm::{DirStore, http_json_follow};

    struct WasmSearchIo {
        store: DirStore,
    }

    impl SearchIo for WasmSearchIo {
        fn store(&self) -> &dyn Store {
            &self.store
        }

        fn acquire_key(&self, pool: &str) -> Result<(String, String), (String, String)> {
            host::keypool_acquire(pool).map_err(|e| (e.code, e.message))
        }

        fn report_key(&self, pool: &str, key_id: &str, outcome: &str, retry_after_ms: Option<u64>) {
            host::keypool_report(pool, key_id, outcome, retry_after_ms);
        }

        fn http_json(
            &self,
            method: &str,
            url: &str,
            headers: Vec<Value>,
            body: Option<&Value>,
            timeout_ms: u32,
        ) -> Result<(u16, Value, Value), String> {
            http_json_follow(method, url, headers, body, timeout_ms, 2).map_err(|e| e.message)
        }
    }

    /// `web_search`。
    pub fn run_search(
        settings: &Value,
        args: &Value,
        now_unix_secs: u64,
    ) -> Result<Value, PluginError> {
        let io = WasmSearchIo { store: DirStore };
        execute_search(&io, settings, args, now_unix_secs)
            .map_err(|(code, msg)| PluginError::new(code, msg))
    }

    /// 按源顺序回退执行正文抓取（带跨主机重定向密钥剥离保护）。
    pub fn run_fetch(settings: &Value, args: &Value) -> Result<Value, PluginError> {
        let url = str_of(args, "url").trim().to_string();
        check_fetch_url(&url).map_err(PluginError::invalid_input)?;
        let list: Vec<Source> = sources(settings)
            .into_iter()
            .filter(Source::supports_extract)
            .collect();
        if list.is_empty() {
            return Err(PluginError::unsupported(
                "fetch 需要启用支持 extract 的搜索源（AnySearch / Tavily / Exa）",
            ));
        }
        let mut failures: Vec<String> = Vec::new();
        let mut last_code = "internal";
        for src in &list {
            let lease = match &src.pool {
                Some(p) => match host::keypool_acquire(p) {
                    Ok(l) => Some((p.clone(), l)),
                    Err(e) if should_fallback_anonymous(src, &e.code) => None,
                    Err(e) => {
                        failures.push(format!("{}: {}", src.id, e.message));
                        last_code = "quota-exhausted";
                        continue;
                    }
                },
                None => None,
            };
            let Some((method, req_url, headers, body)) =
                build_extract(src, &url, lease.as_ref().map(|(_, (_, s))| s.as_str()))
            else {
                continue;
            };
            let report = |status: u16, h: &Value| {
                if let Some((pool, (key_id, _))) = &lease {
                    let (o, r) = search_key_outcome_for(&src.kind, status, retry_after_ms(h));
                    host::keypool_report(pool, key_id, o, r);
                }
            };
            match http_json_follow(&method, &req_url, headers, body.as_ref(), 30_000, 2) {
                Ok((status, h, v)) if status < 400 => {
                    report(status, &h);
                    if let Some(mut out) = normalize_extract(&src.kind, &v, &url) {
                        out["source"] = json!(src.id);
                        return Ok(out);
                    }
                    failures.push(format!("{}: extract 未返回正文", src.id));
                    last_code = "internal";
                }
                Ok((status, h, _)) => {
                    report(status, &h);
                    let msg = format!("{} 返回 {status}", src.id);
                    if !retryable_for(&src.kind, status) {
                        return Err(PluginError::new(error_code_for(&src.kind, status), msg));
                    }
                    failures.push(msg);
                    last_code = error_code_for(&src.kind, status);
                }
                Err(e) => {
                    report(503, &Value::Null);
                    failures.push(format!("{}: {}", src.id, e.message));
                    last_code = "internal";
                }
            }
        }
        Err(PluginError::new(
            last_code,
            format!("全部搜索源均失败：{}", failures.join("；")),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;
    use zenpie_plugins_kit::header_value;

    type MockSearchResp = Result<(u16, Value, Value), String>;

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

    struct MockSearchIo {
        store: MemStore,
        responses: RefCell<Vec<MockSearchResp>>,
        calls: RefCell<Vec<String>>,
        reports: RefCell<Vec<(String, String, Option<u64>)>>,
        pools: BTreeMap<String, String>,
    }

    impl MockSearchIo {
        fn new() -> Self {
            Self {
                store: MemStore::default(),
                responses: RefCell::new(Vec::new()),
                calls: RefCell::new(Vec::new()),
                reports: RefCell::new(Vec::new()),
                pools: BTreeMap::new(),
            }
        }

        fn push(&self, resp: MockSearchResp) {
            self.responses.borrow_mut().push(resp);
        }
    }

    impl SearchIo for MockSearchIo {
        fn store(&self) -> &dyn Store {
            &self.store
        }

        fn acquire_key(&self, pool: &str) -> Result<(String, String), (String, String)> {
            match self.pools.get(pool) {
                Some(sec) => Ok(("k1".into(), sec.clone())),
                None => Err(("invalid-input".into(), format!("no pool {pool}"))),
            }
        }

        fn report_key(
            &self,
            pool: &str,
            _key_id: &str,
            outcome: &str,
            retry_after_ms: Option<u64>,
        ) {
            self.reports
                .borrow_mut()
                .push((pool.to_string(), outcome.to_string(), retry_after_ms));
        }

        fn http_json(
            &self,
            _method: &str,
            url: &str,
            _headers: Vec<Value>,
            _body: Option<&Value>,
            _timeout_ms: u32,
        ) -> MockSearchResp {
            self.calls.borrow_mut().push(url.to_string());
            let mut q = self.responses.borrow_mut();
            if q.is_empty() {
                return Err(format!("unexpected call {url}"));
            }
            q.remove(0)
        }
    }

    fn settings() -> Value {
        json!({
            "search": {"sources": [
                {"id": "anysearch", "kind": "anysearch"},
                {"id": "tavily", "kind": "tavily"},
                {"id": "off", "kind": "brave", "enabled": false},
                {"id": "searx", "kind": "searxng", "base_url": "http://127.0.0.1:8888"},
                "exa"
            ]},
            "assignments": [
                {"id": "web_search", "targets": {"mode": "specific", "agents": ["claude", "codex"]}, "load_mode": "dynamic"},
                {"id": "fetch", "targets": {"mode": "specific", "agents": ["claude"]}}
            ]
        })
    }

    #[test]
    fn sources_defaults_disabled_and_shorthand() {
        let list = sources(&settings());
        assert_eq!(
            list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["anysearch", "tavily", "searx", "exa"]
        );
        assert_eq!(list[0].base_url, "https://api.anysearch.com");
        assert_eq!(list[0].pool.as_deref(), Some("anysearch"));
        assert!(list[0].supports_extract() && list[0].allows_anonymous());
        assert_eq!(list[1].base_url, "https://api.tavily.com");
        assert_eq!(list[1].pool.as_deref(), Some("tavily"));
        assert!(!list[1].allows_anonymous());
        assert_eq!(list[2].pool, None, "searxng 不需要 Key");
        assert_eq!(list[3].kind, "exa", "字符串简写：id 即类型");
        assert!(list[1].supports_extract() && list[3].supports_extract());
        assert!(!list[2].supports_extract());

        let anon = sources(&json!({"search": {"sources": [
            "anysearch",
            {"id": "as_anon", "kind": "anysearch", "pool": null}
        ]}}));
        assert_eq!(anon.len(), 2);
        assert_eq!(anon[1].pool, None, "显式 pool: null 走零 Key 匿名模式");
        assert!(
            sources(&json!({"search": {"sources": [{"id": "x", "kind": "custom"}]}})).is_empty()
        );
    }

    #[test]
    fn tools_are_hidden_by_default_and_follow_assignments() {
        let s = settings();
        assert_eq!(
            visible_tools(&s, Some("claude")),
            [(WEB_SEARCH, LoadMode::Dynamic), (FETCH, LoadMode::Static)]
        );
        assert_eq!(
            visible_tools(&s, Some("codex")),
            [(WEB_SEARCH, LoadMode::Dynamic)]
        );
        assert!(visible_tools(&s, Some("pi")).is_empty());
        assert!(visible_tools(&s, None).is_empty());
        let bare = json!({"search": settings()["search"].clone()});
        assert!(visible_tools(&bare, Some("claude")).is_empty());
    }

    #[test]
    fn entries_and_schema_expose_domain_scoping_and_count_alias() {
        let st = entry(WEB_SEARCH, LoadMode::Static);
        assert_eq!(st["name"], "web_search");
        assert_eq!(st["input_schema"]["required"], json!(["query"]));
        assert!(
            st["input_schema"]["properties"]
                .get("allowed_domains")
                .is_some()
        );
        assert!(
            st["input_schema"]["properties"]
                .get("blocked_domains")
                .is_some()
        );
        assert!(st["input_schema"]["properties"].get("count").is_some());
        assert!(
            entry(FETCH, LoadMode::Dynamic)
                .get("input_schema")
                .is_none()
        );
        assert!(is_builtin("fetch") && !is_builtin("ctx7::fetch"));
    }

    #[test]
    fn domain_scoping_uses_native_params_for_tavily_exa_and_site_operators_elsewhere() {
        let scope = SearchScope::from_args(&json!({
            "allowed_domains": ["https://Docs.Rust-Lang.org/book", "crates.io"],
            "blocked_domains": ["spam.example.com"]
        }));
        assert_eq!(scope.allowed_domains, ["docs.rust-lang.org", "crates.io"]);
        assert_eq!(scope.blocked_domains, ["spam.example.com"]);

        let mk = |kind: &str| Source {
            id: kind.into(),
            kind: kind.into(),
            base_url: default_base(kind).into(),
            pool: Some(kind.into()),
            mix: false,
        };

        // Tavily native include_domains / exclude_domains
        let (_, _, _, tv_body) = build_search_scoped(&mk("tavily"), "async", 5, Some("k"), &scope);
        let tv = tv_body.expect("tavily body");
        assert_eq!(tv["query"], "async");
        assert_eq!(
            tv["include_domains"],
            json!(["docs.rust-lang.org", "crates.io"])
        );
        assert_eq!(tv["exclude_domains"], json!(["spam.example.com"]));

        // Exa native includeDomains / excludeDomains
        let (_, _, _, ex_body) = build_search_scoped(&mk("exa"), "async", 5, Some("k"), &scope);
        let ex = ex_body.expect("exa body");
        assert_eq!(
            ex["includeDomains"],
            json!(["docs.rust-lang.org", "crates.io"])
        );
        assert_eq!(ex["excludeDomains"], json!(["spam.example.com"]));

        // AnySearch & Brave degrade to site: / -site: operators
        let (_, _, _, as_body) = build_search_scoped(&mk("anysearch"), "async", 5, None, &scope);
        assert_eq!(
            as_body.expect("as")["query"],
            "async (site:docs.rust-lang.org OR site:crates.io) -site:spam.example.com"
        );
        let (_, brave_url, _, _) =
            build_search_scoped(&mk("brave"), "async", 3, Some("bk"), &scope);
        assert!(brave_url.contains("site%3Adocs.rust-lang.org"));
        assert!(brave_url.contains("-site%3Aspam.example.com"));

        // Post-filter defense-in-depth
        assert!(matches_domain_scope(
            "https://docs.rust-lang.org/std/",
            &scope
        ));
        assert!(matches_domain_scope(
            "https://sub.crates.io/crates/serde",
            &scope
        ));
        assert!(!matches_domain_scope("https://spam.example.com/x", &scope));
        assert!(!matches_domain_scope("https://other.org/y", &scope));
    }

    #[test]
    fn anysearch_search_extract_auth_and_zero_key_behavior() {
        let src = Source {
            id: "anysearch".into(),
            kind: "anysearch".into(),
            base_url: default_base("anysearch").into(),
            pool: Some("anysearch".into()),
            mix: false,
        };
        let (m, url, h, body) = build_search(&src, "rust wasm", 20, Some("as_sk_demo"));
        assert_eq!(
            (m.as_str(), url.as_str()),
            ("POST", "https://api.anysearch.com/v1/search")
        );
        assert_eq!(
            header_value(&Value::Array(h), "authorization").as_deref(),
            Some("Bearer as_sk_demo")
        );
        assert_eq!(body, Some(json!({"query": "rust wasm", "max_results": 10})));

        let parsed = parse_search(
            "anysearch",
            &json!({
                "code": 0,
                "data": {
                    "results": [
                        {"title": "T1", "url": "https://a.example", "content": "body text"},
                        {"title": "Bad", "url": "javascript:alert(1)", "content": "xss"},
                        {"title": "Creds", "url": "https://u:p@b.example/x", "content": "bad"},
                        {"title": "T2", "url": "https://b.example", "snippet": "short snippet"}
                    ]
                }
            }),
            5,
        )
        .expect("anysearch results");
        assert_eq!(
            parsed,
            vec![
                json!({"title": "T1", "url": "https://a.example", "snippet": "body text"}),
                json!({"title": "T2", "url": "https://b.example", "snippet": "short snippet"}),
            ],
            "unsafe URLs are stripped during parsing"
        );
        assert!(
            parse_search(
                "anysearch",
                &json!({"code": 1001, "data": {"results": []}}),
                5
            )
            .is_err()
        );

        let long = "文".repeat(MAX_FETCH_CHARS + 5);
        let ext = normalize_extract(
            "anysearch",
            &json!({"code": 0, "data": {"url": "https://final.example", "title": "Doc", "content": long}}),
            "https://orig.example",
        )
        .expect("anysearch extract");
        assert_eq!(ext["url"], "https://final.example");
        assert_eq!(ext["truncated"], true);
        assert_eq!(
            ext["content"].as_str().expect("content").chars().count(),
            MAX_FETCH_CHARS
        );
        let tav_ext = normalize_extract(
            "tavily",
            &json!({"results": [{"url": "https://t.example", "title": "T", "raw_content": "hello"}]}),
            "https://orig.example",
        )
        .expect("tavily extract");
        assert_eq!(tav_ext["content"], "hello");
        let exa_ext = normalize_extract(
            "exa",
            &json!({"results": [{"title": "E", "text": "body"}]}),
            "https://e.example",
        )
        .expect("exa extract");
        assert_eq!(exa_ext["url"], "https://e.example");
        assert_eq!(exa_ext["content"], "body");
    }

    #[test]
    fn mix_mode_round_robin_dedup_and_lru_cache_ttl() {
        let s = json!({
            "search": {
                "mix": true,
                "sources": [
                    {"id": "as1", "kind": "anysearch", "pool": null},
                    {"id": "tv1", "kind": "tavily", "pool": "tavily"}
                ]
            }
        });
        let mut io = MockSearchIo::new();
        io.pools.insert("tavily".into(), "tv-key".into());
        // Source 1 hits (contains duplicate of source 2 with http + trailing slash + fragment)
        io.push(Ok((
            200,
            json!([]),
            json!({"code": 0, "data": {"results": [
                {"title": "A1", "url": "https://Example.COM/doc/#sec", "content": "from as"},
                {"title": "A2", "url": "https://a2.example/page", "content": "a2"}
            ]}}),
        )));
        // Source 2 hits
        io.push(Ok((
            200,
            json!([]),
            json!({"results": [
                {"title": "T1-dup", "url": "http://example.com/doc/", "content": "dup"},
                {"title": "T2", "url": "https://t2.example/page", "content": "t2"}
            ]}),
        )));

        let out = execute_search(&io, &s, &json!({"query": "rust", "count": 5}), 1000)
            .expect("mix search");
        assert_eq!(out["source"], "mix:as1+tv1");
        let urls: Vec<&str> = out["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|r| str_of(r, "url"))
            .collect();
        assert_eq!(
            urls,
            [
                "https://Example.COM/doc/#sec",
                "https://a2.example/page",
                "https://t2.example/page"
            ],
            "canonical_page_key deduplicates http/https + case + trailing slash + fragment"
        );
        assert_eq!(io.calls.borrow().len(), 2);

        // Cache hit within 10 minutes (now = 1500 < 1000 + 600) -> 0 new HTTP calls!
        let cached = execute_search(
            &io,
            &s,
            &json!({"query": "  RUST  ", "max_results": 5}),
            1500,
        )
        .expect("cached hit");
        assert_eq!(cached["results"], out["results"]);
        assert_eq!(io.calls.borrow().len(), 2);

        // Empty result is cached for only 30 seconds!
        let single_cfg =
            json!({"search": {"sources": [{"id": "as1", "kind": "anysearch", "pool": null}]}});
        io.push(Ok((
            200,
            json!([]),
            json!({"code": 0, "data": {"results": []}}),
        )));
        let empty1 = execute_search(&io, &single_cfg, &json!({"query": "nothing"}), 2000)
            .expect("empty search");
        assert!(empty1["results"].as_array().expect("arr").is_empty());
        assert_eq!(io.calls.borrow().len(), 3);

        // At 2020 (< 30s) -> served from cache
        let _ = execute_search(&io, &single_cfg, &json!({"query": "nothing"}), 2020).expect("hit");
        assert_eq!(io.calls.borrow().len(), 3);

        // At 2031 (> 30s) -> cache expired, hits network again!
        io.push(Ok((
            200,
            json!([]),
            json!({"code": 0, "data": {"results": [{"title": "Found", "url": "https://ok.example", "content": "now"}]}}),
        )));
        let found = execute_search(&io, &single_cfg, &json!({"query": "nothing"}), 2031)
            .expect("refreshed");
        assert_eq!(found["results"].as_array().expect("arr").len(), 1);
        assert_eq!(io.calls.borrow().len(), 4);
    }

    #[test]
    fn retry_policy_and_per_status_keypool_cooldowns() {
        for s in [401, 402, 403, 408, 429, 500, 503] {
            assert!(retryable(s), "{s}");
        }
        assert!(retryable_for("tavily", 432));
        assert!(retryable_for("tavily", 433));
        assert!(!retryable_for("brave", 432));
        assert_eq!(error_code_for("tavily", 432), "quota-exhausted");
        assert_eq!(error_code_for("tavily", 433), "quota-exhausted");
        for s in [400, 404, 422] {
            assert!(!retryable(s), "{s}");
        }
        // Per-status cooldown durations: 401/403 -> 10m, 402 & Tavily 432/433 -> 1h, 429 -> 30s..10m
        assert_eq!(
            search_key_outcome(401, None),
            ("rate-limited", Some(AUTH_COOLDOWN_MS))
        );
        assert_eq!(
            search_key_outcome(403, None),
            ("rate-limited", Some(AUTH_COOLDOWN_MS))
        );
        assert_eq!(
            search_key_outcome(402, None),
            ("rate-limited", Some(QUOTA_COOLDOWN_MS))
        );
        assert_eq!(
            search_key_outcome_for("tavily", 432, None),
            ("rate-limited", Some(QUOTA_COOLDOWN_MS))
        );
        assert_eq!(
            search_key_outcome_for("tavily", 433, None),
            ("rate-limited", Some(QUOTA_COOLDOWN_MS))
        );
        assert_eq!(
            search_key_outcome(429, Some(3_000)),
            ("rate-limited", Some(RATE_LIMIT_MIN_MS)),
            "429 Retry-After clamped up to 30s min"
        );
        assert_eq!(
            search_key_outcome(429, Some(999_000)),
            ("rate-limited", Some(RATE_LIMIT_MAX_MS)),
            "429 Retry-After clamped down to 10m max"
        );
        assert_eq!(
            search_key_outcome(429, Some(120_000)),
            ("rate-limited", Some(120_000))
        );
        assert_eq!(search_key_outcome(503, None), ("transient-error", None));
        assert_eq!(search_key_outcome(422, None), ("ok", None));
    }

    #[test]
    fn keyless_source_respects_storage_cooldown_on_429() {
        let cfg = json!({
            "search": {
                "sources": [
                    {"id": "as_free", "kind": "anysearch", "pool": null},
                    {"id": "searx", "kind": "searxng", "base_url": "https://searx.example"}
                ]
            }
        });
        let io = MockSearchIo::new();
        io.push(Ok((429, json!([header("retry-after", "120")]), json!({}))));
        io.push(Ok((
            200,
            json!([]),
            json!({"results": [{"title": "S", "url": "https://s.example/1", "content": "ok"}]}),
        )));

        let r1 = execute_search(&io, &cfg, &json!({"query": "q1"}), 5000).expect("fallback");
        assert_eq!(r1["source"], "searx");
        assert_eq!(io.calls.borrow().len(), 2);

        // Next call during as_free cooldown (5050 < 5120) skips as_free directly!
        io.push(Ok((
            200,
            json!([]),
            json!({"results": [{"title": "S2", "url": "https://s.example/2", "content": "ok"}]}),
        )));
        let r2 = execute_search(&io, &cfg, &json!({"query": "q2"}), 5050).expect("skip cooling");
        assert_eq!(r2["source"], "searx");
        assert_eq!(
            io.calls.borrow().len(),
            3,
            "as_free was skipped while cooling"
        );
    }

    #[test]
    fn fetch_url_guard() {
        for ok in [
            "https://example.com/a?b#c",
            "http://news.example.org",
            "https://user@host.io:8443/x",
            "https://8.8.8.8/",
        ] {
            assert!(check_fetch_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "ftp://example.com",
            "file:///etc/passwd",
            "https://",
            "http://localhost:8080",
            "http://api.localhost/",
            "http://127.0.0.1/",
            "http://10.1.2.3/",
            "http://192.168.0.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://evil@127.0.0.1/",
        ] {
            assert!(check_fetch_url(bad).is_err(), "{bad}");
        }
    }
}
