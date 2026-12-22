//! `tools-web-search`：ZenPie 联网搜索与正文抽取工具插件（`tools` 多例槽位）。
//!
//! 导出标准 `Slot::Tools` 三方法契约（`discover-tools` / `load-tool-schema` / `call-tool`），
//! 由网关经 `mcp-hub` 反射为 `/mcp` 工具（`web_search` / `fetch`），并导出完整 `ui-decl`
//! `ConfigSchema`（含加密 `KeyPool` 与 `AllowHosts`），彻底消除桌面端与网关侧的搜索引擎硬编码。

pub mod exec;
pub mod providers;
pub mod telemetry;
#[cfg(test)]
mod tests;
pub mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::net::{parse_http_url, percent_encode};

pub use exec::{
    SearchFailure, SearchIo, SearchOutcome, execute_search, is_source_cooling,
    record_source_cooldown,
};
pub use providers::{
    build_extract, build_search, build_search_scoped, check_fetch_url, effective_search_status,
    error_code_for, mixed_pages, normalize, normalize_extract, parse_search, retryable_for,
    search_key_outcome_for, should_fallback_anonymous,
};
pub use telemetry::{
    CALL_STATS_STORAGE_KEY, CallContextInfo, META_TELEMETRY, SearchCallRecord, SearchCallStats,
    apply_call_record, attach_telemetry, build_telemetry, load_call_stats, source_of,
};
pub use ui::{describe_ui, source_specs_json};

/// 搜索工具名。
pub const WEB_SEARCH: &str = "web_search";
/// 抓取工具名。
pub const FETCH: &str = "fetch";
/// 全部导出工具名。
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

/// 单个搜索源配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// 源 id。
    pub id: String,
    /// `anysearch` / `tavily` / `brave` / `exa` / `firecrawl` / `you` / `deepseek` /
    /// `ollama` / `volcengine` / `wsa` / `tinyfish` / `jina` / `contextdev` / `searxng`。
    pub kind: String,
    /// 基础地址。
    pub base_url: String,
    /// KeyPool 池名（`searxng` 默认无池；`anysearch` 未建池时可匿名访问）。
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
        matches!(
            self.kind.as_str(),
            "anysearch" | "searxng" | "you" | "contextdev"
        )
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

/// 各类搜索源的默认 API 地址。
pub fn default_base(kind: &str) -> &'static str {
    match kind {
        "anysearch" => "https://api.anysearch.com",
        "tavily" => "https://api.tavily.com",
        "brave" => "https://api.search.brave.com",
        "exa" => "https://api.exa.ai",
        "firecrawl" => "https://api.firecrawl.dev",
        "you" => "https://ydc-index.io",
        "deepseek" => "https://api.deepseek.com",
        "ollama" => "https://ollama.com",
        "volcengine" => "https://open.feedcoopapi.com",
        "wsa" => "https://api.wsa.cloud.tencent.com",
        "tinyfish" => "https://api.search.tinyfish.ai",
        "jina" => "https://s.jina.ai",
        "contextdev" => "https://api.context.dev",
        _ => "",
    }
}

/// 全局 Mix 开关是否开启（兼容 `mix` 与旧结构 `search.mix`）。
pub fn global_mix_enabled(settings: &Value) -> bool {
    settings
        .get("mix")
        .or_else(|| settings.pointer("/search/mix"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn parse_structured_sources(arr: &[Value], global_mix: bool) -> Vec<Source> {
    arr.iter()
        .filter_map(|s| {
            let obj = match s {
                Value::String(id) => json!({"id": id}),
                Value::Object(_) => s.clone(),
                _ => return None,
            };
            if !obj.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
                return None;
            }
            let kind_raw = obj
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_ascii_lowercase);
            let id_raw = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let (id, kind) = match (id_raw, kind_raw) {
                (Some(id), Some(kind)) => (id, kind),
                (Some(id), None) => {
                    let kind = id.to_ascii_lowercase();
                    (id, kind)
                }
                (None, Some(kind)) => (kind.clone(), kind),
                (None, None) => return None,
            };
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
}

const FLAT_SOURCE_PRESETS: [(&str, bool); 14] = [
    ("anysearch", true),
    ("tavily", true),
    ("exa", true),
    ("brave", true),
    ("firecrawl", true),
    ("you", true),
    ("deepseek", true),
    ("ollama", true),
    ("volcengine", true),
    ("wsa", true),
    ("tinyfish", true),
    ("jina", true),
    ("contextdev", true),
    ("searxng", false),
];

fn has_flat_source_toggles(settings: &Value) -> bool {
    FLAT_SOURCE_PRESETS.iter().any(|(kind, _)| {
        settings
            .get(format!("{kind}_enabled"))
            .is_some_and(Value::is_boolean)
    })
}

fn parse_flat_sources(settings: &Value, global_mix: bool) -> Vec<Source> {
    let mut out = Vec::new();
    for (kind, has_pool) in FLAT_SOURCE_PRESETS {
        let enabled = settings
            .get(format!("{kind}_enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !enabled {
            continue;
        }
        let base_url = settings
            .get(format!("{kind}_base_url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .unwrap_or(default_base(kind))
            .to_string();
        if base_url.is_empty() {
            continue;
        }
        let pool = has_pool.then(|| kind.to_string());
        out.push(Source {
            id: kind.to_string(),
            kind: kind.to_string(),
            base_url,
            pool,
            mix: global_mix,
        });
    }
    out
}

/// 解析已启用的搜索源列表（同时兼容结构化 `sources` / `search.sources` 数组与扁平 `ui-decl` 表单字段）。
///
/// 优先级规则：
/// - 若设置中显式存在任意扁平 `*_enabled` 布尔字段（用户已通过声明式配置表单保存过开关），
///   则以扁平字段为准，避免残留的旧版 `sources` 数组静默遮蔽或覆盖表单修改；
/// - 否则依次检查非空顶层 `sources` 与旧版 `search.sources`。
pub fn sources(settings: &Value) -> Vec<Source> {
    let global_mix = global_mix_enabled(settings);
    if has_flat_source_toggles(settings) {
        return parse_flat_sources(settings, global_mix);
    }

    let structured_arr = settings
        .get("sources")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .or_else(|| {
            settings
                .pointer("/search/sources")
                .and_then(Value::as_array)
                .filter(|arr| !arr.is_empty())
        });
    if let Some(arr) = structured_arr {
        return parse_structured_sources(arr, global_mix);
    }

    Vec::new()
}

/// URL 查询参数编码。
pub fn encode(s: &str) -> String {
    percent_encode(s)
}

/// 单个工具的展示标题。
pub fn tool_title(tool: &str) -> &'static str {
    match tool {
        WEB_SEARCH => "Web Search",
        _ => "Fetch Web Page",
    }
}

/// 工具描述。
pub fn tool_description(tool: &str) -> &'static str {
    match tool {
        WEB_SEARCH => {
            "Search the web and return ranked results (title, url, snippet, source). Supports optional allowed_domains and blocked_domains filtering."
        }
        _ => {
            "Fetch a web page through an extract-capable search provider and return readable text."
        }
    }
}

/// 工具检索关键词（供 `mcp-hub` 渐进式发现与宿主工具目录检索使用）。
pub fn tool_keywords(tool: &str) -> &'static [&'static str] {
    match tool {
        WEB_SEARCH => &[
            "search", "web", "internet", "online", "query", "lookup", "news", "搜索", "联网",
            "网页", "检索", "实时",
        ],
        _ => &[
            "fetch", "url", "webpage", "read", "extract", "scrape", "article", "抓取", "网页",
            "正文", "读取",
        ],
    }
}

/// 工具输入 JSON Schema。
pub fn tool_schema(tool: &str) -> Value {
    match tool {
        WEB_SEARCH => json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "minLength": 1, "description": "Search query string."},
                "max_results": {"type": "integer", "minimum": 1, "maximum": MAX_RESULTS, "description": "Maximum number of results (1-20, default 5)."},
                "count": {"type": "integer", "minimum": 1, "maximum": MAX_RESULTS, "description": "Compatibility alias for max_results."},
                "allowed_domains": {
                    "type": "array",
                    "items": {"type": "string"},
                    "maxItems": MAX_DOMAIN_FILTERS,
                    "description": "Only return results from these domains."
                },
                "blocked_domains": {
                    "type": "array",
                    "items": {"type": "string"},
                    "maxItems": MAX_DOMAIN_FILTERS,
                    "description": "Exclude results from these domains."
                }
            },
            "required": ["query"]
        }),
        _ => json!({
            "type": "object",
            "properties": {
                "url": {"type": "string", "format": "uri", "description": "Public http(s) URL to extract readable text from."}
            },
            "required": ["url"]
        }),
    }
}

/// 工具注解。
pub fn tool_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "openWorldHint": true,
    })
}

/// 构造单个标准 `Slot::Tools` 工具描述对象。
pub fn tool_descriptor(tool: &str) -> Result<Value, PluginError> {
    if !TOOLS.contains(&tool) {
        return Err(PluginError::invalid_input(format!("未知工具 `{tool}`")));
    }
    Ok(json!({
        "name": tool,
        "title": tool_title(tool),
        "description": tool_description(tool),
        "input_schema": tool_schema(tool),
        "annotations": tool_annotations(),
        "category": "search",
        "category_label": "联网搜索",
        "keywords": tool_keywords(tool),
    }))
}

/// `tools#discover-tools` 返回值：`{"plugin_description": ..., "category_label": ..., "tools": [...]}`。
pub fn discover_tools_response() -> Value {
    let tools: Vec<Value> = TOOLS
        .iter()
        .filter_map(|t| tool_descriptor(t).ok())
        .collect();
    json!({
        "plugin_description": "联网搜索与网页正文抓取，支持 AnySearch、Tavily、Brave、Exa、Firecrawl、You.com、DeepSeek、Ollama、豆包搜索（火山引擎）、腾讯云元宝搜索、TinyFish、Jina、Context.dev 与 SearXNG 多源回退和混合融合。",
        "category_label": "联网搜索",
        "tools": tools,
    })
}

pub use zenpie_plugins_kit::{mcp_error_result, mcp_text_result};

zenpie_plugin::abi_section!("tools-plugin");
zenpie_plugin::export!("tools", "discover-tools", discover_tools);
zenpie_plugin::export!("tools", "load-tool-schema", load_tool_schema);
zenpie_plugin::export!("tools", "call-tool", call_tool);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", invoke_action);

#[cfg(target_arch = "wasm32")]
use wasm::{call_tool, discover_tools, invoke_action, load_tool_schema, ui_describe};

#[cfg(not(target_arch = "wasm32"))]
fn discover_tools(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn load_tool_schema(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call_tool(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn invoke_action(_: Value) -> Option<Value> {
    None
}
