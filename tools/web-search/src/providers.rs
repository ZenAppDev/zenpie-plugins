//! 搜索源请求构造、响应解析归一化、多源 Mix 融合与状态码冷却策略。

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr};

use serde_json::{Value, json};
use zenpie_plugins_kit::net::{
    canonical_page_key, clean_text, is_bidi_or_invisible, is_private_or_localhost_host,
    parse_http_url, safe_result_url,
};
use zenpie_plugins_kit::{header, join_url, key_outcome, str_of};

use crate::{
    ANYSEARCH_MAX_RESULTS, AUTH_COOLDOWN_MS, MAX_FETCH_CHARS, MAX_RESULTS, MAX_SNIPPET_CHARS,
    QUOTA_COOLDOWN_MS, RATE_LIMIT_DEFAULT_MS, RATE_LIMIT_MAX_MS, RATE_LIMIT_MIN_MS, SearchScope,
    Source, apply_domain_operators, default_base, encode,
};

/// 一次出站请求：`(method, url, headers, json body)`。
pub type Request = (String, String, Vec<Value>, Option<Value>);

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
    let mut out = Vec::new();
    if kind == "you" {
        out.push(header(
            "user-agent",
            "zenpie-web-search/1 youdotcom-integration/yetone-magpie",
        ));
    }
    if kind == "jina" {
        out.push(header("x-respond-with", "no-content"));
    }
    let Some(k) = secret.map(str::trim).filter(|s| !s.is_empty()) else {
        return out;
    };
    match kind {
        "brave" => out.push(header("x-subscription-token", k)),
        "exa" | "you" | "tinyfish" => out.push(header("x-api-key", k)),
        "anysearch" | "tavily" | "firecrawl" | "deepseek" | "ollama" | "volcengine" | "wsa"
        | "jina" | "contextdev" => out.push(header("authorization", &format!("Bearer {k}"))),
        _ => {}
    }
    out
}

fn first_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn domain_operator_clauses(scope: &SearchScope) -> Vec<String> {
    let mut clauses = Vec::new();
    if scope.allowed_domains.len() == 1 {
        clauses.push(format!("site:{}", scope.allowed_domains[0]));
    } else if scope.allowed_domains.len() > 1 {
        let joined = scope
            .allowed_domains
            .iter()
            .map(|d| format!("site:{d}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        clauses.push(format!("({joined})"));
    }
    for blocked in &scope.blocked_domains {
        clauses.push(format!("-site:{blocked}"));
    }
    clauses
}

fn apply_domain_operators_bounded(query: &str, scope: &SearchScope, max_chars: usize) -> String {
    if scope.is_empty() || max_chars == 0 {
        return first_chars(query, max_chars);
    }
    let clauses = domain_operator_clauses(scope);
    let full_ops = clauses.join(" ");
    let ops_len = full_ops.chars().count();
    if ops_len + 2 <= max_chars {
        let q_part = first_chars(query, max_chars - ops_len - 1);
        let q_trimmed = q_part.trim_end();
        return if q_trimmed.is_empty() {
            full_ops
        } else {
            format!("{q_trimmed} {full_ops}")
        };
    }
    let q_budget = query.chars().count().min(max_chars / 2).max(1);
    let mut out = first_chars(query, q_budget).trim_end().to_string();
    let mut used = out.chars().count();
    for clause in clauses {
        let clen = clause.chars().count();
        let sep = usize::from(!out.is_empty());
        if used + sep + clen <= max_chars {
            if sep == 1 {
                out.push(' ');
            }
            out.push_str(&clause);
            used += sep + clen;
        }
    }
    out
}

fn wsa_cnt_for(n: u64) -> u64 {
    (n.div_ceil(10) * 10).clamp(10, 50)
}

/// 构造搜索请求（无域名过滤快捷入口）。
pub fn build_search(src: &Source, query: &str, max: u64, secret: Option<&str>) -> Request {
    build_search_scoped(src, query, max, secret, &SearchScope::default())
}

/// 构造带域名范围过滤的搜索请求。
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
            let mut body = json!({
                "query": query,
                "max_results": max,
                "search_depth": "basic"
            });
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
        "firecrawl" => {
            let scoped_q = apply_domain_operators(query, scope);
            (
                "POST".into(),
                join_url(&src.base_url, "/v2/search"),
                headers,
                Some(json!({"query": scoped_q, "limit": max})),
            )
        }
        "you" => {
            let scoped_q = apply_domain_operators(query, scope);
            let has_key = headers
                .iter()
                .any(|h| h.get("name").and_then(Value::as_str) == Some("x-api-key"));
            if has_key {
                (
                    "POST".into(),
                    join_url(&src.base_url, "/v1/search"),
                    headers,
                    Some(json!({"query": scoped_q, "count": max})),
                )
            } else {
                let url = if src.base_url.trim_end_matches('/') == default_base("you") {
                    "https://api.you.com/v1/agents/search".to_string()
                } else {
                    join_url(&src.base_url, "/v1/agents/search")
                };
                (
                    "GET".into(),
                    format!("{url}?query={}&count={max}", encode(&scoped_q)),
                    headers,
                    None,
                )
            }
        }
        "deepseek" => {
            let scoped_q = apply_domain_operators_bounded(query, scope, 128);
            (
                "POST".into(),
                join_url(&src.base_url, "/v1/tools/search"),
                headers,
                Some(json!({
                    "query": scoped_q,
                    "count": max
                })),
            )
        }
        "ollama" => {
            let scoped_q = apply_domain_operators(query, scope);
            (
                "POST".into(),
                join_url(&src.base_url, "/api/web_search"),
                headers,
                Some(json!({
                    "query": scoped_q,
                    "max_results": max.min(10)
                })),
            )
        }
        "volcengine" => {
            let scoped_q = apply_domain_operators_bounded(query, scope, 100);
            (
                "POST".into(),
                join_url(&src.base_url, "/search_api/web_search"),
                headers,
                Some(json!({
                    "Query": scoped_q,
                    "SearchType": "web",
                    "Count": max,
                    "Filter": {"NeedUrl": true}
                })),
            )
        }
        "wsa" => {
            let scoped_q = apply_domain_operators(query, scope);
            (
                "POST".into(),
                join_url(&src.base_url, "/SearchPro"),
                headers,
                Some(json!({
                    "Query": scoped_q,
                    "Cnt": wsa_cnt_for(max)
                })),
            )
        }
        "tinyfish" => {
            let scoped_q = apply_domain_operators(query, scope);
            (
                "GET".into(),
                format!(
                    "{}?query={}",
                    join_url(&src.base_url, "/"),
                    encode(&scoped_q)
                ),
                headers,
                None,
            )
        }
        "jina" => {
            let scoped_q = apply_domain_operators(query, scope);
            (
                "POST".into(),
                join_url(&src.base_url, "/"),
                headers,
                Some(json!({"q": scoped_q, "num": max})),
            )
        }
        "contextdev" => {
            let scoped_q = apply_domain_operators_bounded(query, scope, 500);
            (
                "POST".into(),
                join_url(&src.base_url, "/v1/web/search"),
                headers,
                Some(json!({
                    "query": scoped_q,
                    "numResults": max
                })),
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

/// 校验并归一化各家搜索结果为 `[{title, url, snippet}]`。
pub fn parse_search(kind: &str, body: &Value, max: usize) -> Result<Vec<Value>, String> {
    let (effective, embedded) = effective_search_status(kind, 200, body);
    if effective >= 400 {
        return Err(embedded.unwrap_or_else(|| format!("{kind} 返回错误")));
    }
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

fn field_ci<'a>(value: &'a Value, name: &str) -> &'a str {
    if let Some(s) = value.get(name).and_then(Value::as_str) {
        return s;
    }
    value
        .as_object()
        .and_then(|m| {
            m.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .and_then(|(_, v)| v.as_str())
        })
        .unwrap_or_default()
}

fn first_snippet(value: &Value, keys: &[&str]) -> String {
    for key in keys {
        let text = field_ci(value, key);
        if !text.trim().is_empty() {
            return text.to_string();
        }
    }
    String::new()
}

fn collect_hits(list: Option<&Value>, keys: &[&str], max: usize) -> Vec<Value> {
    list.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    sanitize_hit(
                        field_ci(item, "title"),
                        field_ci(item, "url"),
                        &first_snippet(item, keys),
                    )
                })
                .take(max)
                .collect()
        })
        .unwrap_or_default()
}

/// 归一化各家搜索结果为 `[{title, url, snippet}]`，自动过滤不安全 URL。
pub fn normalize(kind: &str, body: &Value, max: usize) -> Vec<Value> {
    if kind == "anysearch" {
        return parse_search(kind, body, max).unwrap_or_default();
    }
    match kind {
        "brave" => collect_hits(
            body.pointer("/web/results"),
            &["description", "content", "snippet"],
            max,
        ),
        "firecrawl" => {
            let list = body
                .pointer("/data/web")
                .or_else(|| body.get("data").filter(|v| v.is_array()))
                .or_else(|| body.get("results"));
            collect_hits(
                list,
                &["content", "description", "markdown", "text", "snippet"],
                max,
            )
        }
        "you" => {
            let mut out = Vec::new();
            for path in ["/results/web", "/results/news"] {
                if let Some(items) = body.pointer(path).and_then(Value::as_array) {
                    for item in items {
                        let snippet = {
                            let description = field_ci(item, "description");
                            if !description.trim().is_empty() {
                                description.to_string()
                            } else {
                                item.get("snippets")
                                    .and_then(Value::as_array)
                                    .and_then(|arr| {
                                        arr.iter()
                                            .filter_map(Value::as_str)
                                            .find(|s| !s.trim().is_empty())
                                    })
                                    .unwrap_or_default()
                                    .to_string()
                            }
                        };
                        if let Some(hit) =
                            sanitize_hit(field_ci(item, "title"), field_ci(item, "url"), &snippet)
                        {
                            out.push(hit);
                            if out.len() >= max {
                                return out;
                            }
                        }
                    }
                }
            }
            out
        }
        "volcengine" => collect_hits(
            body.pointer("/Result/WebResults"),
            &["Summary", "summary", "Snippet", "snippet", "content"],
            max,
        ),
        "wsa" => {
            let mut out = Vec::new();
            let Some(pages) = body.pointer("/Response/Pages").and_then(Value::as_array) else {
                return out;
            };
            for page in pages {
                let Some(raw) = page.as_str() else {
                    continue;
                };
                let Ok(item) = serde_json::from_str::<Value>(raw) else {
                    continue;
                };
                let title = field_ci(&item, "title");
                let passage = field_ci(&item, "passage");
                let text = if passage.trim().is_empty() || passage.trim() == title.trim() {
                    field_ci(&item, "content")
                } else {
                    passage
                };
                if let Some(hit) = sanitize_hit(title, field_ci(&item, "url"), text) {
                    out.push(hit);
                    if out.len() >= max {
                        break;
                    }
                }
            }
            out
        }
        "jina" => {
            let list = body
                .get("data")
                .filter(|v| v.is_array())
                .or_else(|| body.get("results"));
            collect_hits(list, &["description", "content", "text", "snippet"], max)
        }
        "contextdev" => collect_hits(
            body.get("results"),
            &["description", "content", "snippet"],
            max,
        ),
        "deepseek" | "ollama" | "tinyfish" => collect_hits(
            body.get("results"),
            &[
                "content",
                "summary",
                "text",
                "description",
                "markdown",
                "snippet",
            ],
            max,
        ),
        "exa" => collect_hits(body.get("results"), &["text", "content", "snippet"], max),
        _ => collect_hits(
            body.get("results"),
            &["content", "text", "description", "snippet"],
            max,
        ),
    }
}

fn ci_get<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    if let Some(v) = value.get(name) {
        return Some(v);
    }
    value.as_object().and_then(|m| {
        m.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    })
}

fn json_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_u64().map(|v| v as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn classify_error_text_status(text: &str, fallback: u16) -> u16 {
    let lower = text.to_ascii_lowercase();
    if lower.contains("rate limit")
        || lower.contains("ratelimit")
        || lower.contains("too many")
        || lower.contains("throttl")
        || lower.contains("requestlimit")
        || lower.contains("qps")
    {
        429
    } else if lower.contains("payment")
        || lower.contains("credit")
        || lower.contains("quota")
        || lower.contains("balance")
        || lower.contains("arrears")
        || lower.contains("insufficient")
        || lower.contains("limitexceeded")
    {
        402
    } else if lower.contains("unauth") || lower.contains("invalid api key") {
        401
    } else if lower.contains("forbidden")
        || lower.contains("accessdenied")
        || lower.contains("authfailure")
        || lower.contains("invalidkey")
        || lower.contains("signature")
    {
        403
    } else {
        fallback
    }
}

pub fn effective_search_status(kind: &str, status: u16, body: &Value) -> (u16, Option<String>) {
    match kind {
        "anysearch" => {
            let Some(code) = json_i64(ci_get(body, "code")) else {
                return (status, None);
            };
            if code == 0 {
                return (status, None);
            }
            let detail = {
                let m = field_ci(body, "message").trim();
                if !m.is_empty() {
                    m
                } else {
                    field_ci(body, "msg").trim()
                }
            };
            let msg = if detail.is_empty() {
                format!("AnySearch 返回错误码 {code}")
            } else {
                format!("AnySearch 返回错误码 {code}: {detail}")
            };
            let mapped = match code {
                401 => 401,
                402 => 402,
                403 => 403,
                429 => 429,
                400..=599 => code as u16,
                _ if status < 300 => classify_error_text_status(&msg, 502),
                _ => status,
            };
            (mapped, Some(msg))
        }
        "firecrawl" => {
            if body.get("success").and_then(Value::as_bool) != Some(false) {
                return (status, None);
            }
            let detail = {
                let e = field_ci(body, "error").trim();
                if !e.is_empty() {
                    e
                } else {
                    field_ci(body, "message").trim()
                }
            };
            let msg = if detail.is_empty() {
                "Firecrawl 返回失败".to_string()
            } else {
                detail.to_string()
            };
            let mapped = if status >= 400 {
                status
            } else {
                classify_error_text_status(&msg, 502)
            };
            (mapped, Some(msg))
        }
        "volcengine" => {
            let Some(err) = ci_get(body, "ResponseMetadata")
                .and_then(|meta| ci_get(meta, "Error"))
                .filter(|v| !v.is_null())
            else {
                return (status, None);
            };
            let code_n = json_i64(ci_get(err, "CodeN")).or_else(|| json_i64(ci_get(err, "Code")));
            let code_str = field_ci(err, "Code").trim();
            let message = field_ci(err, "Message").trim();
            let label = if !code_str.is_empty() {
                code_str.to_string()
            } else if let Some(n) = code_n {
                n.to_string()
            } else {
                String::new()
            };
            let msg = format!("{label} {message}").trim().to_string();
            let mapped = match code_n {
                Some(10401 | 10403 | 10409) => 403,
                Some(10406 | 10408 | 10410 | 10412) => 402,
                Some(700429) => 429,
                _ if !code_str.is_empty() => {
                    classify_error_text_status(code_str, if status < 300 { 502 } else { status })
                }
                _ if status < 300 => classify_error_text_status(message, 502),
                _ => status,
            };
            (mapped, Some(msg))
        }
        "wsa" => {
            let Some(err) = ci_get(body, "Response")
                .and_then(|resp| ci_get(resp, "Error"))
                .filter(|v| !v.is_null())
            else {
                return (status, None);
            };
            let code = field_ci(err, "Code").trim();
            if code.is_empty() {
                return (status, None);
            }
            let message = field_ci(err, "Message").trim();
            let msg = format!("{code} {message}").trim().to_string();
            let prefix = code.split('.').next().unwrap_or(code);
            let mapped = match prefix {
                "AuthFailure" | "UnauthorizedOperation" | "ResourceNotFound" => 403,
                "ResourceUnavailable" | "LimitExceeded" | "ResourceInsufficient" => 402,
                "RequestLimitExceeded" => 429,
                _ if status < 300 => 502,
                _ => status,
            };
            (mapped, Some(msg))
        }
        _ => (status, None),
    }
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

fn clean_extract_content(text: &str, max: usize) -> (String, bool) {
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    let mut prev_cr = false;
    for ch in text.chars() {
        if is_bidi_or_invisible(ch) {
            continue;
        }
        let normalized = match ch {
            '\r' => {
                prev_cr = true;
                '\n'
            }
            '\n' if prev_cr => {
                prev_cr = false;
                continue;
            }
            '\n' | '\t' => {
                prev_cr = false;
                ch
            }
            c if c.is_control() => {
                prev_cr = false;
                continue;
            }
            c => {
                prev_cr = false;
                c
            }
        };
        if count >= max {
            truncated = true;
            break;
        }
        out.push(normalized);
        count += 1;
    }
    (out, truncated)
}

fn sanitize_extract_url(candidate: Option<&str>, requested: &str) -> Option<String> {
    if let Some(u) = candidate.map(str::trim).filter(|u| safe_result_url(u)) {
        return Some(u.to_string());
    }
    let req = requested.trim();
    safe_result_url(req).then(|| req.to_string())
}

pub fn normalize_extract(kind: &str, body: &Value, requested: &str) -> Option<Value> {
    if effective_search_status(kind, 200, body).0 >= 400 {
        return None;
    }
    if kind == "anysearch" {
        if anysearch_envelope_error(body).is_some() {
            return None;
        }
        let data = body.get("data").filter(|v| v.is_object()).unwrap_or(body);
        let text = data
            .get("content")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())?;
        let (content, truncated) = clean_extract_content(text, MAX_FETCH_CHARS);
        if content.trim().is_empty() {
            return None;
        }
        let url = sanitize_extract_url(data.get("url").and_then(Value::as_str), requested)?;
        return Some(json!({
            "url": url,
            "title": clean_text(str_of(data, "title").trim(), 240),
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
    let (content, truncated) = clean_extract_content(text, MAX_FETCH_CHARS);
    if content.trim().is_empty() {
        return None;
    }
    let url = sanitize_extract_url(first.get("url").and_then(Value::as_str), requested)?;
    Some(json!({
        "url": url,
        "title": clean_text(str_of(first, "title").trim(), 240),
        "content": content,
        "truncated": truncated,
        "content_type": "text/plain",
    }))
}

pub fn should_fallback_anonymous(src: &Source, acquire_error_code: &str) -> bool {
    src.allows_anonymous() && acquire_error_code == "invalid-input"
}

pub fn clamp_rate_limit_ms(retry_after_ms: Option<u64>) -> u64 {
    retry_after_ms
        .unwrap_or(RATE_LIMIT_DEFAULT_MS)
        .clamp(RATE_LIMIT_MIN_MS, RATE_LIMIT_MAX_MS)
}

pub fn search_key_outcome_for(
    kind: &str,
    status: u16,
    retry_after_ms: Option<u64>,
) -> (&'static str, Option<u64>) {
    match status {
        401 => ("unauthorized", Some(AUTH_COOLDOWN_MS)),
        403 => ("quota-exhausted", Some(AUTH_COOLDOWN_MS)),
        402 => ("quota-exhausted", Some(QUOTA_COOLDOWN_MS)),
        432 | 433 if kind == "tavily" => ("quota-exhausted", Some(QUOTA_COOLDOWN_MS)),
        429 => ("quota-exhausted", Some(clamp_rate_limit_ms(retry_after_ms))),
        200..=299 => ("ok", None),
        300..=499 => ("transient-error", None),
        _ => key_outcome(status, retry_after_ms),
    }
}

pub fn retryable_for(_kind: &str, status: u16) -> bool {
    !(200..300).contains(&status)
}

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

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !matches!(
        (a, b, c),
        (0 | 10 | 127 | 224..=255, _, _)
            | (100, 64..=127, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 0, 0 | 2)
            | (192, 168, _)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
    )
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let [a, b, ..] = ip.segments();
    (0x2000..=0x3fff).contains(&a) && !(a == 0x2001 && matches!(b, 0 | 0x0db8)) && a != 0x2002
}

fn is_numeric_ipv4_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if let Some(hex) = label
        .strip_prefix("0x")
        .or_else(|| label.strip_prefix("0X"))
    {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    label.bytes().all(|b| b.is_ascii_digit())
}

fn is_non_canonical_ipv4_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    (1..=4).contains(&labels.len()) && labels.iter().all(|l| is_numeric_ipv4_label(l))
}

pub fn check_fetch_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    let parsed = parse_http_url(trimmed)?;
    if parsed.has_userinfo {
        return Err("不允许在抓取地址中包含用户名或密码".into());
    }
    let host = parsed.host_lower();
    if host.is_empty() || host.contains('%') {
        return Err("抓取地址主机无效".into());
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return Err("不允许抓取本机或内网保留地址".into());
    }
    if parsed.is_ipv6 {
        let Ok(v6) = host.parse::<Ipv6Addr>() else {
            return Err("抓取地址 IPv6 主机格式无效".into());
        };
        if !is_public_v6(v6) {
            return Err("不允许抓取私网、回环、保留或链路本地地址".into());
        }
        return Ok(());
    }
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        if !is_public_v4(v4) {
            return Err("不允许抓取私网、回环、保留或链路本地地址".into());
        }
        return Ok(());
    }
    if is_non_canonical_ipv4_host(&host) || !host.contains('.') {
        return Err("不允许抓取非规范 IP 或单段内网主机名".into());
    }
    if is_private_or_localhost_host(&parsed.host) {
        return Err("不允许抓取私网、回环或链路本地地址".into());
    }
    Ok(())
}
