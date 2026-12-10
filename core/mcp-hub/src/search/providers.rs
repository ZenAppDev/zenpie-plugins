//! 搜索源请求构造、响应解析归一化、多源 Mix 融合与状态码冷却策略。

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_plugins_kit::{header, join_url, key_outcome, str_of};

use crate::net::{
    canonical_page_key, clean_text, is_private_or_localhost_host, parse_http_url, safe_result_url,
};

use super::{
    ANYSEARCH_MAX_RESULTS, AUTH_COOLDOWN_MS, MAX_FETCH_CHARS, MAX_RESULTS, MAX_SNIPPET_CHARS,
    QUOTA_COOLDOWN_MS, RATE_LIMIT_DEFAULT_MS, RATE_LIMIT_MAX_MS, RATE_LIMIT_MIN_MS, SearchScope,
    Source, apply_domain_operators, encode,
};

/// 一次出站请求：`(method, url, headers, json body)`。
pub type Request = (String, String, Vec<Value>, Option<Value>);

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
