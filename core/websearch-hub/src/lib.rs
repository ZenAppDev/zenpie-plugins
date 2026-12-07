//! `websearch-hub`：唯一联网搜索入口（`websearch` 独占槽位）。
//!
//! 设置（模块 `default`）：
//!
//! ```json
//! {
//!   "sources": [
//!     {"id": "tavily", "kind": "tavily", "pool": "tavily"},
//!     {"id": "brave", "kind": "brave", "pool": "brave"},
//!     {"id": "searx", "kind": "searxng", "base_url": "https://searx.example.org", "enabled": false}
//!   ],
//!   "assignments": [{"id": "web_search", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"}]
//! }
//! ```
//!
//! - 跨源回退：按 `sources` 顺序尝试，`429` / `5xx` / 凭证失效时回报 KeyPool 并换下一个源；
//! - 单源多 Key：每个源从宿主 KeyPool（`pool`）领 Key，冷却 / 摘除由宿主完成；
//! - `assignments` 里 `web_search` 条目决定哪些 Agent 能看到搜索工具、静态还是动态暴露（网关 `/mcp` 读取）。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, join_url, str_of};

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

fn default_base(kind: &str) -> &'static str {
    match kind {
        "tavily" => "https://api.tavily.com",
        "brave" => "https://api.search.brave.com",
        "exa" => "https://api.exa.ai",
        _ => "",
    }
}

/// 启用的搜索源（纯函数）。
pub fn sources(settings: &Value) -> Vec<Source> {
    settings
        .get("sources")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|s| s.get("enabled").and_then(Value::as_bool).unwrap_or(true))
                .filter_map(|s| {
                    let id = s.get("id")?.as_str()?.to_string();
                    let kind = s
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or(&id)
                        .to_string();
                    let base_url = s
                        .get("base_url")
                        .and_then(Value::as_str)
                        .unwrap_or(default_base(&kind))
                        .to_string();
                    let pool = match s.get("pool").and_then(Value::as_str) {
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

/// 构造搜索请求：`(method, url, headers, json body)`。
pub fn build_search(
    src: &Source,
    query: &str,
    max: u64,
    secret: Option<&str>,
) -> (String, String, Vec<Value>, Option<Value>) {
    let mut headers = Vec::new();
    match src.kind.as_str() {
        "tavily" => {
            if let Some(k) = secret {
                headers.push(header("authorization", &format!("Bearer {k}")));
            }
            (
                "POST".into(),
                join_url(&src.base_url, "/search"),
                headers,
                Some(json!({"query": query, "max_results": max})),
            )
        }
        "brave" => {
            if let Some(k) = secret {
                headers.push(header("x-subscription-token", k));
            }
            let url = format!(
                "{}?q={}&count={max}",
                join_url(&src.base_url, "/res/v1/web/search"),
                encode(query)
            );
            ("GET".into(), url, headers, None)
        }
        "exa" => {
            if let Some(k) = secret {
                headers.push(header("x-api-key", k));
            }
            (
                "POST".into(),
                join_url(&src.base_url, "/search"),
                headers,
                Some(json!({"query": query, "numResults": max})),
            )
        }
        _ => {
            let url = format!(
                "{}?q={}&format=json",
                join_url(&src.base_url, "/search"),
                encode(query)
            );
            ("GET".into(), url, headers, None)
        }
    }
}

/// 归一化各家结果为 `[{title, url, snippet}]`。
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
                    let snippet: String = str_of(r, snippet_key).chars().take(500).collect();
                    json!({"title": str_of(r, "title"), "url": str_of(r, "url"), "snippet": snippet})
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 设置页（MasterDetail：左侧搜索源，右侧 KeyPool 与分配）。
pub fn describe(settings: &Value) -> Value {
    let rows: Vec<Value> = sources(settings)
        .iter()
        .map(|s| json!([s.id, s.kind, s.pool.clone().unwrap_or_else(|| "—".into())]))
        .collect();
    json!({"layout": "master_detail", "nodes": [
        {"type": "table", "columns": ["搜索源", "类型", "KeyPool"], "rows": rows}
    ]})
}

zenpie_plugin::abi_section!("websearch-plugin");
zenpie_plugin::export!("websearch", "search", search);
zenpie_plugin::export!("websearch", "fetch", fetch);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", unsupported);

fn unsupported(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported("websearch-hub 没有界面动作")))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::wasm::{http_json, settings};
    use zenpie_plugins_kit::{key_outcome, retry_after_ms};

    pub fn search(args: Value) -> Option<Value> {
        let q = &args["query"];
        let query = str_of(q, "query").to_string();
        let max = q
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .clamp(1, 20);
        if query.is_empty() {
            return result(Err(PluginError::invalid_input("query 不能为空")));
        }
        let list = sources(&settings("default"));
        if list.is_empty() {
            return result(Err(PluginError::unsupported("尚未配置任何搜索源")));
        }
        let mut last = PluginError::internal("全部搜索源均失败");
        for src in &list {
            let lease = match &src.pool {
                Some(p) => match host::keypool_acquire(p) {
                    Ok(l) => Some((p.clone(), l)),
                    Err(e) => {
                        last = e;
                        continue;
                    }
                },
                None => None,
            };
            let (method, url, headers, body) = build_search(
                src,
                &query,
                max,
                lease.as_ref().map(|(_, (_, s))| s.as_str()),
            );
            let report = |status: u16, h: &Value| {
                if let Some((pool, (key_id, _))) = &lease {
                    let (o, r) = key_outcome(status, retry_after_ms(h));
                    host::keypool_report(pool, key_id, o, r);
                }
            };
            match http_json(&method, &url, headers, body.as_ref(), 15_000) {
                Ok((status, h, v)) if status < 400 => {
                    report(status, &h);
                    return result(Ok(
                        json!({"source": src.id, "query": query, "results": normalize(&src.kind, &v, max as usize)}),
                    ));
                }
                Ok((status, h, _)) => {
                    report(status, &h);
                    last = PluginError::new(
                        if status == 429 {
                            "quota-exhausted"
                        } else if status == 401 || status == 403 {
                            "unauthorized"
                        } else {
                            "internal"
                        },
                        format!("{} 返回 {status}", src.id),
                    );
                }
                Err(e) => {
                    report(503, &Value::Null);
                    last = e;
                }
            }
        }
        result(Err(last))
    }

    pub fn fetch(args: Value) -> Option<Value> {
        result((|| {
            let url = str_of(&args["req"], "url").to_string();
            let src = sources(&settings("default"))
                .into_iter()
                .find(|s| s.kind == "tavily")
                .ok_or_else(|| {
                    PluginError::unsupported("fetch 需要启用 Tavily 源（extract 接口）")
                })?;
            let pool = src.pool.clone().unwrap_or_else(|| src.id.clone());
            let (key_id, secret) = host::keypool_acquire(&pool)?;
            let (status, h, v) = http_json(
                "POST",
                &join_url(&src.base_url, "/extract"),
                vec![header("authorization", &format!("Bearer {secret}"))],
                Some(&json!({"urls": [url]})),
                30_000,
            )?;
            let (o, r) = key_outcome(status, retry_after_ms(&h));
            host::keypool_report(&pool, &key_id, o, r);
            if status >= 400 {
                return Err(PluginError::internal(format!("extract 返回 {status}")));
            }
            Ok(
                json!({"url": url, "content": v.pointer("/results/0/raw_content").cloned().unwrap_or(Value::Null)}),
            )
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{fetch, search, ui_describe};

#[cfg(not(target_arch = "wasm32"))]
fn search(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn fetch(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::header_value;

    #[test]
    fn sources_defaults_and_disabled() {
        let s = json!({"sources": [
            {"id": "tavily", "kind": "tavily"},
            {"id": "off", "kind": "brave", "enabled": false},
            {"id": "searx", "kind": "searxng", "base_url": "http://127.0.0.1:8888"}
        ]});
        let list = sources(&s);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].base_url, "https://api.tavily.com");
        assert_eq!(list[0].pool.as_deref(), Some("tavily"));
        assert_eq!(list[1].pool, None, "searxng 不需要 Key");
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
    }
}
