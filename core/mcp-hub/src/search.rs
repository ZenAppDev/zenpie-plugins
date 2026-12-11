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

mod exec;
mod providers;
#[cfg(test)]
mod tests;
#[cfg(target_arch = "wasm32")]
pub mod wasm;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_decl::{Assignment, LoadMode, assignments_of};

use crate::net::{parse_http_url, percent_encode};

pub use exec::{
    SEARCH_CACHE, SearchIo, execute_search, is_source_cooling, read_search_cache,
    record_source_cooldown, search_cache_key, write_search_cache,
};
pub use providers::{
    Request, build_extract, build_search, build_search_scoped, check_fetch_url,
    clamp_rate_limit_ms, error_code, error_code_for, mixed_pages, normalize, normalize_extract,
    parse_search, retryable, retryable_for, search_key_outcome, search_key_outcome_for,
    should_fallback_anonymous,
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

/// 解析 `settings.search.mcp_tool`（格式 `"<server_id>::<tool_name>"`）。
pub fn mcp_tool(settings: &Value) -> Option<(String, String)> {
    let raw = settings
        .pointer("/search/mcp_tool")
        .and_then(Value::as_str)?;
    let (server_id, tool_name) = raw.split_once("::")?;
    let server_id = server_id.trim();
    let tool_name = tool_name.trim();
    if server_id.is_empty()
        || tool_name.is_empty()
        || is_builtin(server_id)
        || server_id.starts_with(crate::PEER_PREFIX)
    {
        return None;
    }
    Some((server_id.to_string(), tool_name.to_string()))
}

/// 解析 `settings.search.mcp_tool` 并匹配已配置的上游 MCP 服务。
pub fn resolve_mcp_tool(settings: &Value) -> Option<(crate::Server, String)> {
    let (server_id, tool_name) = mcp_tool(settings)?;
    let server = crate::servers(settings)
        .into_iter()
        .find(|s| s.id == server_id)?;
    Some((server, tool_name))
}

/// 某个内置工具的分配；没有分配记录时为 `None`（默认不可见）。
pub fn assignment(settings: &Value, tool: &str) -> Option<Assignment> {
    assignments_of(settings).into_iter().find(|a| a.id == tool)
}

/// 推理管线内部调用 `web_search` 的准入判定（`ctx.from_inference == true`）：
/// 只要 `web_search` 分配未显式禁用（`enabled: false`），且（无 Agent 身份 / 未配置分配记录 / 对当前 Agent 可见）即放行。
pub fn can_run_from_inference(settings: &Value, agent: Option<&str>) -> bool {
    match assignment(settings, WEB_SEARCH) {
        None => true,
        Some(a) => a.enabled && (agent.is_none() || a.visible_to(agent)),
    }
}

/// 对某个 Agent 可见的内置搜索工具及其加载模式。
pub fn visible_tools(settings: &Value, agent: Option<&str>) -> Vec<(&'static str, LoadMode)> {
    let list = sources(settings);
    let has_mcp_tool = resolve_mcp_tool(settings).is_some();
    TOOLS
        .iter()
        .filter(|tool| match **tool {
            WEB_SEARCH => !list.is_empty() || has_mcp_tool,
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

/// 设置页里的搜索源表格行。
pub fn describe_rows(settings: &Value) -> Vec<Value> {
    let list = sources(settings);
    let mut rows: Vec<Value> = list
        .iter()
        .map(|s| {
            let cap = match (s.supports_extract(), s.mix) {
                (true, true) => "网页搜索 + 正文抓取（多源合并）",
                (true, false) => "网页搜索 + 正文抓取",
                (false, true) => "网页搜索（多源合并）",
                (false, false) => "网页搜索",
            };
            json!([
                s.id,
                s.kind,
                s.pool.clone().unwrap_or_else(|| "—".into()),
                cap,
            ])
        })
        .collect();
    if let Some((server, tool)) = resolve_mcp_tool(settings) {
        let cap = if list.is_empty() {
            "第三方 MCP 搜索代理"
        } else {
            "第三方 MCP 搜索回退"
        };
        rows.push(json!([
            format!("{}::{tool}", server.id),
            "mcp_tool",
            server.auth_pool.unwrap_or_else(|| "—".into()),
            cap,
        ]));
    }
    rows
}
