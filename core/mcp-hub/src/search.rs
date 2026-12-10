//! 联网搜索反射为 MCP 工具（07-websearch.md）：`web_search` / `fetch`。
//!
//! 设置（模块 `default`，与上游 MCP 服务共用同一份设置）：
//!
//! ```json
//! {
//!   "search": {
//!     "sources": [
//!       {"id": "anysearch", "kind": "anysearch", "pool": "anysearch"},
//!       {"id": "tavily", "kind": "tavily", "pool": "tavily"},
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
//! - **跨源回退**：按 `sources` 顺序尝试，仅对传输失败、`401/403`（Key 失效）、`402`（额度耗尽）、`408`、`429`
//!   与 `5xx` 换下一个源；其余 `4xx`（参数或配置错误）立即失败，不盲目重试（§7）；
//! - **单源多 Key**：每个源从宿主 KeyPool（`pool`，缺省同源 id）领 Key，冷却 / 摘除由宿主完成；
//!   `anysearch` 在未配置 KeyPool 或显式 `"pool": null` 时自动走匿名访问（不发 `Authorization`），
//!   但若已配置 KeyPool 且池内 Key 全部失效或冷却则不静默降级；
//! - **`fetch` 由搜索服务商的 extract 接口代抓**（AnySearch `/v1/extract`、Tavily `/extract`、Exa `/contents`）：
//!   插件从不直连目标网页，因此不需要也不引入「用户运行期授权任意主机」；目标 URL 仍先做 scheme 与私网 / 回环字面量校验。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde_json::{Value, json};
use zenpie_decl::{Assignment, LoadMode, assignments_of};
use zenpie_plugins_kit::{header, join_url, key_outcome, str_of};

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

/// 启用的搜索源（纯函数）。条目可以是对象，也可以是简写字符串（id 即类型，如 `"anysearch"`、`"tavily"`）。
pub fn sources(settings: &Value) -> Vec<Source> {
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
                    Some(Source {
                        id,
                        kind,
                        base_url,
                        pool,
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
            "Search the web (web_search) and return ranked results (title, url, snippet, source)."
        }
        _ => {
            "Fetch a web page (web_fetch / fetch) through the search provider's extract API and return readable text."
        }
    }
}

/// 工具输入 Schema（07-websearch.md §2.1）。
pub fn schema(tool: &str) -> Value {
    match tool {
        WEB_SEARCH => json!({"type": "object", "properties": {
            "query": {"type": "string", "minLength": 1},
            "max_results": {"type": "integer", "minimum": 1, "maximum": MAX_RESULTS}
        }, "required": ["query"]}),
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
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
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

/// 构造搜索请求。
pub fn build_search(src: &Source, query: &str, max: u64, secret: Option<&str>) -> Request {
    let headers = auth_headers(&src.kind, secret);
    match src.kind.as_str() {
        "anysearch" => (
            "POST".into(),
            anysearch_url(&src.base_url, "/search"),
            headers,
            Some(json!({"query": query, "max_results": max.clamp(1, ANYSEARCH_MAX_RESULTS)})),
        ),
        "tavily" => (
            "POST".into(),
            join_url(&src.base_url, "/search"),
            headers,
            Some(json!({"query": query, "max_results": max})),
        ),
        "brave" => (
            "GET".into(),
            format!(
                "{}?q={}&count={max}",
                join_url(&src.base_url, "/res/v1/web/search"),
                encode(query)
            ),
            headers,
            None,
        ),
        "exa" => (
            "POST".into(),
            join_url(&src.base_url, "/search"),
            headers,
            Some(json!({"query": query, "numResults": max,
                        "contents": {"text": {"maxCharacters": MAX_SNIPPET_CHARS}}})),
        ),
        _ => (
            "GET".into(),
            format!(
                "{}?q={}&format=json",
                join_url(&src.base_url, "/search"),
                encode(query)
            ),
            headers,
            None,
        ),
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

/// 校验并归一化各家搜索结果为 `[{title, url, snippet}]`。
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
            .take(max)
            .map(|r| {
                let raw_snippet = {
                    let c = str_of(r, "content");
                    if c.is_empty() {
                        str_of(r, "snippet")
                    } else {
                        c
                    }
                };
                let (snippet, _) = clip(raw_snippet, MAX_SNIPPET_CHARS);
                json!({"title": str_of(r, "title"), "url": str_of(r, "url"), "snippet": snippet})
            })
            .collect());
    }
    Ok(normalize(kind, body, max))
}

/// 归一化各家搜索结果为 `[{title, url, snippet}]`。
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
                .take(max)
                .map(|r| {
                    let (snippet, _) = clip(str_of(r, snippet_key), MAX_SNIPPET_CHARS);
                    json!({"title": str_of(r, "title"), "url": str_of(r, "url"), "snippet": snippet})
                })
                .collect()
        })
        .unwrap_or_default()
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

/// 搜索源响应状态 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// 除通用规则外，将 `402`（如 AnySearch 账户额度用尽）映射为 `rate-limited`，触发该 Key 冷却换下一把 Key。
pub fn search_key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    if status == 402 {
        ("rate-limited", retry_after_ms)
    } else {
        key_outcome(status, retry_after_ms)
    }
}

/// 上游状态是否值得换下一个源（§7：仅网络抖动、限流、额度用尽、超时、5xx 与 Key 失效）。
pub fn retryable(status: u16) -> bool {
    matches!(status, 401 | 402 | 403 | 408 | 429) || status >= 500
}

/// 状态码对应的 WIT 错误码。
pub fn error_code(status: u16) -> &'static str {
    match status {
        402 | 429 => "quota-exhausted",
        401 | 403 => "unauthorized",
        408 => "timeout",
        400..=499 => "invalid-input",
        _ => "internal",
    }
}

fn private_v4(ip: Ipv4Addr) -> bool {
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        // 100.64.0.0/10 运营商级 NAT
        || (ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64)
}

fn private_v6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments()[0];
    ip.is_loopback()
        || ip.is_unspecified()
        || (seg & 0xFE00) == 0xFC00 // fc00::/7 唯一本地
        || (seg & 0xFFC0) == 0xFE80 // fe80::/10 链路本地
        || ip.to_ipv4_mapped().is_some_and(private_v4)
}

/// 校验 `fetch` 目标：只允许 `http(s)`，拒绝 `localhost` 与私网 / 回环 / 链路本地 IP 字面量。
///
/// 正文由搜索服务商代抓，插件本身不连目标；这里在交给服务商前先挡掉明显的内网探测。
pub fn check_fetch_url(url: &str) -> Result<(), String> {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or_else(|| "只支持 http / https URL".to_string())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or_default()
    };
    if host.is_empty() {
        return Err("URL 缺少主机".into());
    }
    let host = host.trim_end_matches('.');
    if host == "localhost" || host.ends_with(".localhost") {
        return Err("不允许抓取本机地址".into());
    }
    let private = match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => private_v4(v4),
        Ok(IpAddr::V6(v6)) => private_v6(v6),
        Err(_) => false,
    };
    if private {
        return Err("不允许抓取私网、回环或链路本地地址".into());
    }
    Ok(())
}

/// 设置页里的搜索源表格行。
pub fn describe_rows(settings: &Value) -> Vec<Value> {
    sources(settings)
        .iter()
        .map(|s| {
            json!([
                s.id,
                s.kind,
                s.pool.clone().unwrap_or_else(|| "—".into()),
                if s.supports_extract() {
                    "search + fetch"
                } else {
                    "search"
                }
            ])
        })
        .collect()
}

#[cfg(target_arch = "wasm32")]
pub mod wasm {
    use super::*;
    use zenpie_plugin::PluginError;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::retry_after_ms;
    use zenpie_plugins_kit::wasm::http_json;

    /// 按源顺序回退执行：`build` 构造请求（返回 `None` 表示该源不适用），`parse` 把 2xx 响应转成结果。
    fn with_fallback(
        list: &[Source],
        timeout_ms: u32,
        build: impl Fn(&Source, Option<&str>) -> Option<Request>,
        parse: impl Fn(&Source, &Value) -> Result<Value, PluginError>,
    ) -> Result<Value, PluginError> {
        let mut failures: Vec<String> = Vec::new();
        let mut last_code = "internal";
        for src in list {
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
            let Some((method, url, headers, body)) =
                build(src, lease.as_ref().map(|(_, (_, s))| s.as_str()))
            else {
                continue;
            };
            let report = |status: u16, h: &Value| {
                if let Some((pool, (key_id, _))) = &lease {
                    let (o, r) = search_key_outcome(status, retry_after_ms(h));
                    host::keypool_report(pool, key_id, o, r);
                }
            };
            match http_json(&method, &url, headers, body.as_ref(), timeout_ms) {
                Ok((status, h, v)) if status < 400 => {
                    report(status, &h);
                    match parse(src, &v) {
                        Ok(out) => return Ok(out),
                        Err(e) => {
                            failures.push(format!("{}: {}", src.id, e.message));
                            last_code = "internal";
                        }
                    }
                }
                Ok((status, h, _)) => {
                    report(status, &h);
                    let msg = format!("{} 返回 {status}", src.id);
                    if !retryable(status) {
                        return Err(PluginError::new(error_code(status), msg));
                    }
                    failures.push(msg);
                    last_code = error_code(status);
                }
                Err(e) => {
                    report(503, &Value::Null);
                    failures.push(format!("{}: {}", src.id, e.message));
                    last_code = "internal";
                }
            }
        }
        // 全源失败：聚合原因，不返回空成功（§7）
        Err(PluginError::new(
            last_code,
            format!("全部搜索源均失败：{}", failures.join("；")),
        ))
    }

    /// `web_search`。
    pub fn run_search(settings: &Value, args: &Value) -> Result<Value, PluginError> {
        let query = str_of(args, "query").trim().to_string();
        if query.is_empty() {
            return Err(PluginError::invalid_input("query 不能为空"));
        }
        let max = args
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .clamp(1, MAX_RESULTS);
        let list = sources(settings);
        if list.is_empty() {
            return Err(PluginError::unsupported("尚未配置任何搜索源"));
        }
        with_fallback(
            &list,
            15_000,
            |src, secret| Some(build_search(src, &query, max, secret)),
            |src, v| {
                let results =
                    parse_search(&src.kind, v, max as usize).map_err(PluginError::internal)?;
                Ok(json!({"source": src.id, "query": query, "results": results}))
            },
        )
    }

    /// `fetch`：交给支持 extract 的搜索服务商代抓。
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
        with_fallback(
            &list,
            30_000,
            |src, secret| build_extract(src, &url, secret),
            |src, v| {
                normalize_extract(&src.kind, v, &url)
                    .map(|mut out| {
                        out["source"] = json!(src.id);
                        out
                    })
                    .ok_or_else(|| PluginError::internal("extract 未返回正文"))
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::header_value;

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

        // 字符串简写与显式匿名 pool: null
        let anon = sources(&json!({"search": {"sources": [
            "anysearch",
            {"id": "as_anon", "kind": "anysearch", "pool": null}
        ]}}));
        assert_eq!(anon.len(), 2);
        assert_eq!(anon[0].base_url, "https://api.anysearch.com");
        assert_eq!(anon[0].pool.as_deref(), Some("anysearch"));
        assert_eq!(anon[1].pool, None, "显式 pool: null 走零 Key 匿名模式");

        assert!(
            sources(&json!({"search": {"sources": [{"id": "x", "kind": "custom"}]}})).is_empty(),
            "未知类型且无 base_url 的源被忽略"
        );
        let normalized = sources(&json!({"search": {"sources": [
            {"id": "  my-exa  ", "kind": "  Exa  ", "base_url": "   "},
            {"id": "   ", "kind": "tavily"}
        ]}}));
        assert_eq!(normalized.len(), 1);
        assert_eq!(normalized[0].id, "my-exa");
        assert_eq!(normalized[0].kind, "exa");
        assert_eq!(normalized[0].base_url, "https://api.exa.ai");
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
        assert!(
            visible_tools(&s, None).is_empty(),
            "未绑定 Agent 只看得到全局条目"
        );
        // 没有分配记录：默认不可见
        let bare = json!({"search": settings()["search"].clone()});
        assert!(visible_tools(&bare, Some("claude")).is_empty());
        // 仅启用 anysearch 时，web_search 与 fetch 均可用
        let mut only_anysearch = settings();
        only_anysearch["search"]["sources"] = json!(["anysearch"]);
        assert_eq!(
            visible_tools(&only_anysearch, Some("claude")),
            [(WEB_SEARCH, LoadMode::Dynamic), (FETCH, LoadMode::Static)]
        );
        // 没有支持 extract 的源时 fetch 不出现
        let mut no_extract = settings();
        no_extract["search"]["sources"] =
            json!([{"id": "searx", "kind": "searxng", "base_url": "https://s"}]);
        assert_eq!(
            visible_tools(&no_extract, Some("claude")),
            [(WEB_SEARCH, LoadMode::Dynamic)]
        );
        // 没有任何源时工具全部隐藏
        let mut none = settings();
        none["search"]["sources"] = json!([]);
        assert!(visible_tools(&none, Some("claude")).is_empty());
    }

    #[test]
    fn entries_follow_load_mode() {
        let st = entry(WEB_SEARCH, LoadMode::Static);
        assert_eq!(st["name"], "web_search");
        assert_eq!(st["input_schema"]["required"], json!(["query"]));
        assert!(
            entry(FETCH, LoadMode::Dynamic)
                .get("input_schema")
                .is_none()
        );
        assert!(is_builtin("fetch") && !is_builtin("ctx7::fetch"));
    }

    #[test]
    fn anysearch_search_extract_auth_and_zero_key_behavior() {
        let src = Source {
            id: "anysearch".into(),
            kind: "anysearch".into(),
            base_url: default_base("anysearch").into(),
            pool: Some("anysearch".into()),
        };

        // 1. 带 Key 搜索：Bearer 鉴权 + max_results 钳制到 10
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

        // 2. 零 Key 匿名搜索：不发送 Authorization 头，max_results 下界钳制到 1
        let (_, _, h_anon, body_anon) = build_search(&src, "rust", 0, None);
        assert!(h_anon.is_empty(), "匿名模式不发送 Authorization 头");
        assert_eq!(body_anon, Some(json!({"query": "rust", "max_results": 1})));

        // 3. 自定义 base_url 已含 /v1 时不重复拼接 /v1/v1
        let v1_src = Source {
            base_url: "https://api.anysearch.com/v1/".into(),
            ..src.clone()
        };
        assert_eq!(
            build_search(&v1_src, "q", 3, None).1,
            "https://api.anysearch.com/v1/search"
        );
        assert_eq!(
            build_extract(&v1_src, "https://example.com", None)
                .expect("extract")
                .1,
            "https://api.anysearch.com/v1/extract"
        );

        // 4. Extract 请求格式：{"url": ...} + 可选 Bearer
        let (em, eurl, eh, ebody) =
            build_extract(&src, "https://example.com/page", Some("as_sk_demo")).expect("extract");
        assert_eq!(
            (em.as_str(), eurl.as_str()),
            ("POST", "https://api.anysearch.com/v1/extract")
        );
        assert_eq!(
            header_value(&Value::Array(eh), "authorization").as_deref(),
            Some("Bearer as_sk_demo")
        );
        assert_eq!(ebody, Some(json!({"url": "https://example.com/page"})));
        let (_, _, eh_anon, _) =
            build_extract(&src, "https://example.com/page", None).expect("anon extract");
        assert!(eh_anon.is_empty());

        // 5. 搜索响应归一化：支持 {code:0, data:{results:[...]}}、content/snippet 回退、错误信封拦截
        let parsed = parse_search(
            "anysearch",
            &json!({
                "code": 0,
                "request_id": "req-1",
                "data": {
                    "results": [
                        {"title": "T1", "url": "https://a.example", "content": "body text"},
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
            ]
        );
        assert!(
            parse_search(
                "anysearch",
                &json!({"code": 1001, "data": {"results": []}}),
                5
            )
            .is_err(),
            "非零业务码必须报错而非当作空结果"
        );
        assert!(
            parse_search("anysearch", &json!({"code": 0, "data": {}}), 5).is_err(),
            "缺少 data.results 数组必须报错"
        );

        // 6. Extract 响应归一化：{code:0, data:{url, title, content}}、超长截断、顶层兼容与错误信封拦截
        let long = "文".repeat(MAX_FETCH_CHARS + 5);
        let ext = normalize_extract(
            "anysearch",
            &json!({
                "code": 0,
                "request_id": "req-2",
                "data": {"url": "https://final.example", "title": "Doc", "content": long}
            }),
            "https://orig.example",
        )
        .expect("anysearch extract");
        assert_eq!(ext["url"], "https://final.example");
        assert_eq!(ext["title"], "Doc");
        assert_eq!(ext["truncated"], true);
        assert_eq!(
            ext["content"].as_str().expect("content").chars().count(),
            MAX_FETCH_CHARS
        );
        let flat = normalize_extract(
            "anysearch",
            &json!({"title": "Flat", "content": "hello"}),
            "https://orig.example",
        )
        .expect("flat fallback");
        assert_eq!(flat["url"], "https://orig.example");
        assert_eq!(flat["content"], "hello");
        assert_eq!(flat["truncated"], false);
        assert!(
            normalize_extract(
                "anysearch",
                &json!({"code": 40001, "data": {"url": "https://x", "title": "T", "content": "B"}}),
                "https://x"
            )
            .is_none(),
            "非零业务码必须拒绝"
        );

        // 7. 零 Key 匿名降级判定：仅当池未建（invalid-input）才降级；已配 Key 冷却/失效绝不绕过
        assert!(should_fallback_anonymous(&src, "invalid-input"));
        assert!(!should_fallback_anonymous(&src, "quota-exhausted"));
        assert!(!should_fallback_anonymous(&src, "needs-reauth"));
        let tavily = Source {
            id: "tavily".into(),
            kind: "tavily".into(),
            base_url: default_base("tavily").into(),
            pool: Some("tavily".into()),
        };
        assert!(!should_fallback_anonymous(&tavily, "invalid-input"));
    }

    #[test]
    fn request_building_and_normalization() {
        let src = |kind: &str| Source {
            id: kind.into(),
            kind: kind.into(),
            base_url: default_base(kind).into(),
            pool: Some(kind.into()),
        };
        let (m, url, h, body) = build_search(&src("tavily"), "rust wasm", 3, Some("tvly-1"));
        assert_eq!(
            (m.as_str(), url.as_str()),
            ("POST", "https://api.tavily.com/search")
        );
        assert_eq!(
            header_value(&Value::Array(h), "authorization").as_deref(),
            Some("Bearer tvly-1")
        );
        assert_eq!(body.expect("body")["max_results"], 3);
        let (_, url, h, _) = build_search(&src("brave"), "a b&c", 2, Some("bk"));
        assert_eq!(
            url,
            "https://api.search.brave.com/res/v1/web/search?q=a%20b%26c&count=2"
        );
        assert_eq!(
            header_value(&Value::Array(h), "x-subscription-token").as_deref(),
            Some("bk")
        );
        let (_, url, h, body) =
            build_extract(&src("exa"), "https://e.com/a", Some("ek")).expect("exa");
        assert_eq!(url, "https://api.exa.ai/contents");
        assert_eq!(
            header_value(&Value::Array(h), "x-api-key").as_deref(),
            Some("ek")
        );
        assert_eq!(body.expect("body")["urls"], json!(["https://e.com/a"]));
        let (_, url, _, _) =
            build_extract(&src("tavily"), "https://e.com/a", None).expect("tavily");
        assert_eq!(url, "https://api.tavily.com/extract");
        assert!(build_extract(&src("brave"), "https://e.com", None).is_none());

        let tav = normalize(
            "tavily",
            &json!({"results": [{"title": "T", "url": "u", "content": "c"}, {"title": "x"}]}),
            1,
        );
        assert_eq!(tav, vec![json!({"title": "T", "url": "u", "snippet": "c"})]);
        let br = normalize(
            "brave",
            &json!({"web": {"results": [{"title": "B", "url": "v", "description": "d"}]}}),
            5,
        );
        assert_eq!(br[0]["snippet"], "d");

        let long = "字".repeat(MAX_FETCH_CHARS + 3);
        let ex = normalize_extract(
            "tavily",
            &json!({"results": [{"url": "https://final", "raw_content": long}]}),
            "https://e.com",
        )
        .expect("extract");
        assert_eq!(ex["url"], "https://final");
        assert_eq!(ex["truncated"], true, "超长正文显式截断");
        assert_eq!(
            ex["content"].as_str().expect("content").chars().count(),
            MAX_FETCH_CHARS
        );
        let exa = normalize_extract(
            "exa",
            &json!({"results": [{"title": "E", "text": "body"}]}),
            "https://e.com",
        )
        .expect("exa");
        assert_eq!(
            (
                exa["url"].as_str(),
                exa["title"].as_str(),
                exa["truncated"].as_bool()
            ),
            (Some("https://e.com"), Some("E"), Some(false))
        );
        assert!(
            normalize_extract(
                "tavily",
                &json!({"results": [], "failed_results": [{"url": "x"}]}),
                "x"
            )
            .is_none()
        );
    }

    #[test]
    fn retry_policy_and_keypool_outcomes() {
        for s in [401, 402, 403, 408, 429, 500, 503] {
            assert!(retryable(s), "{s}");
        }
        for s in [400, 404, 422] {
            assert!(!retryable(s), "{s}");
        }
        assert_eq!(error_code(402), "quota-exhausted");
        assert_eq!(error_code(429), "quota-exhausted");
        assert_eq!(error_code(400), "invalid-input");
        assert_eq!(search_key_outcome(402, None), ("rate-limited", None));
        assert_eq!(
            search_key_outcome(429, Some(3_000)),
            ("rate-limited", Some(3_000))
        );
        assert_eq!(search_key_outcome(401, None), ("unauthorized", None));
        assert_eq!(search_key_outcome(503, None), ("transient-error", None));
        assert_eq!(search_key_outcome(422, None), ("ok", None));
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
