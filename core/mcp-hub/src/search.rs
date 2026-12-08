//! 联网搜索反射为 MCP 工具（07-websearch.md）：`web_search` / `fetch`。
//!
//! 设置（模块 `default`，与上游 MCP 服务共用同一份设置）：
//!
//! ```json
//! {
//!   "search": {
//!     "sources": [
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
//! - **跨源回退**：按 `sources` 顺序尝试，仅对传输失败、`401/403`（Key 失效）、`408`、`429` 与 `5xx` 换下一个源；
//!   其余 `4xx`（参数或配置错误）立即失败，不盲目重试（§7）；
//! - **单源多 Key**：每个源从宿主 KeyPool（`pool`，缺省同源 id）领 Key，冷却 / 摘除由宿主完成；
//! - **`fetch` 由搜索服务商的 extract 接口代抓**（Tavily `/extract`、Exa `/contents`）：插件从不直连目标网页，
//!   因此不需要也不引入「用户运行期授权任意主机」；目标 URL 仍先做 scheme 与私网 / 回环字面量校验。

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde_json::{Value, json};
use zenpie_decl::{Assignment, LoadMode, assignments_of};
use zenpie_plugins_kit::{header, join_url, str_of};

/// 搜索工具 id（同时是 MCP 工具名）。
pub const WEB_SEARCH: &str = "web_search";
/// 抓取工具 id（同时是 MCP 工具名）。
pub const FETCH: &str = "fetch";
/// 全部内置搜索工具。
pub const TOOLS: [&str; 2] = [WEB_SEARCH, FETCH];

/// 单次 `web_search` 最多返回的结果数。
pub const MAX_RESULTS: u64 = 20;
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
    /// `tavily` / `brave` / `exa` / `searxng`。
    pub kind: String,
    /// 基础地址。
    pub base_url: String,
    /// KeyPool 池名（`searxng` 可为空）。
    pub pool: Option<String>,
}

impl Source {
    /// 是否提供 extract（正文抽取）接口，可用于 `fetch`。
    pub fn supports_extract(&self) -> bool {
        matches!(self.kind.as_str(), "tavily" | "exa")
    }
}

fn default_base(kind: &str) -> &'static str {
    match kind {
        "tavily" => "https://api.tavily.com",
        "brave" => "https://api.search.brave.com",
        "exa" => "https://api.exa.ai",
        _ => "",
    }
}

/// 启用的搜索源（纯函数）。条目可以是对象，也可以是简写字符串（id 即类型，如 `"tavily"`）。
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
                    let id = obj.get("id")?.as_str()?.to_string();
                    let kind = obj
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or(&id)
                        .to_string();
                    let base_url = obj
                        .get("base_url")
                        .and_then(Value::as_str)
                        .unwrap_or(default_base(&kind))
                        .to_string();
                    if base_url.is_empty() {
                        return None;
                    }
                    let pool = match obj.get("pool").and_then(Value::as_str) {
                        Some(p) => Some(p.to_string()),
                        None if kind == "searxng" => None,
                        None => Some(id.clone()),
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
        WEB_SEARCH => "Search the web and return ranked results (title, url, snippet, source).",
        _ => "Fetch a web page through the search provider's extract API and return readable text.",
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
    let Some(k) = secret else {
        return Vec::new();
    };
    match kind {
        "tavily" => vec![header("authorization", &format!("Bearer {k}"))],
        "brave" => vec![header("x-subscription-token", k)],
        "exa" => vec![header("x-api-key", k)],
        _ => Vec::new(),
    }
}

/// 构造搜索请求。
pub fn build_search(src: &Source, query: &str, max: u64, secret: Option<&str>) -> Request {
    let headers = auth_headers(&src.kind, secret);
    match src.kind.as_str() {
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

/// 归一化各家搜索结果为 `[{title, url, snippet}]`。
pub fn normalize(kind: &str, body: &Value, max: usize) -> Vec<Value> {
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

/// 上游状态是否值得换下一个源（§7：仅网络抖动、限流、超时、5xx 与 Key 失效）。
pub fn retryable(status: u16) -> bool {
    matches!(status, 401 | 403 | 408 | 429) || status >= 500
}

/// 状态码对应的 WIT 错误码。
pub fn error_code(status: u16) -> &'static str {
    match status {
        429 => "quota-exhausted",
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
    use zenpie_plugins_kit::wasm::http_json;
    use zenpie_plugins_kit::{key_outcome, retry_after_ms};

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
                    let (o, r) = key_outcome(status, retry_after_ms(h));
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
                Ok(json!({"source": src.id, "query": query,
                          "results": normalize(&src.kind, v, max as usize)}))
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
                "fetch 需要启用支持 extract 的搜索源（Tavily / Exa）",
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
            ["tavily", "searx", "exa"]
        );
        assert_eq!(list[0].base_url, "https://api.tavily.com");
        assert_eq!(list[0].pool.as_deref(), Some("tavily"));
        assert_eq!(list[1].pool, None, "searxng 不需要 Key");
        assert_eq!(list[2].kind, "exa", "字符串简写：id 即类型");
        assert!(list[0].supports_extract() && list[2].supports_extract());
        assert!(!list[1].supports_extract());
        assert!(
            sources(&json!({"search": {"sources": [{"id": "x", "kind": "custom"}]}})).is_empty(),
            "未知类型且无 base_url 的源被忽略"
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
        assert!(
            visible_tools(&s, None).is_empty(),
            "未绑定 Agent 只看得到全局条目"
        );
        // 没有分配记录：默认不可见
        let bare = json!({"search": settings()["search"].clone()});
        assert!(visible_tools(&bare, Some("claude")).is_empty());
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
    fn retry_policy() {
        for s in [401, 403, 408, 429, 500, 503] {
            assert!(retryable(s), "{s}");
        }
        for s in [400, 404, 422] {
            assert!(!retryable(s), "{s}");
        }
        assert_eq!(error_code(429), "quota-exhausted");
        assert_eq!(error_code(400), "invalid-input");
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
