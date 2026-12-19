//! `tools-web-search` 原生单元测试。

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};

use serde_json::{Value, json};
use zenpie_decl::FieldKind;
use zenpie_plugins_kit::net::{MemStore, Store};
use zenpie_plugins_kit::{header, header_value};

use crate::*;

type HttpReply = Result<(u16, Value, Value), String>;

struct FakeSearchIo {
    store: MemStore,
    keys: BTreeMap<String, String>,
    replies: RefCell<VecDeque<HttpReply>>,
    calls: RefCell<Vec<(String, String, Option<Value>)>>,
    reports: RefCell<Vec<(String, String, Option<u64>)>>,
}

impl FakeSearchIo {
    fn new(keys: &[(&str, &str)], replies: Vec<HttpReply>) -> Self {
        Self {
            store: MemStore::default(),
            keys: keys
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            replies: RefCell::new(replies.into()),
            calls: RefCell::new(Vec::new()),
            reports: RefCell::new(Vec::new()),
        }
    }
}

impl SearchIo for FakeSearchIo {
    fn store(&self) -> &dyn Store {
        &self.store
    }

    fn acquire_key(&self, pool: &str) -> Result<(String, String), (String, String)> {
        self.keys
            .get(pool)
            .map(|s| (format!("kid-{pool}"), s.clone()))
            .ok_or_else(|| ("invalid-input".into(), format!("池 `{pool}` 未配置")))
    }

    fn report_key(&self, pool: &str, _key_id: &str, outcome: &str, retry_after_ms: Option<u64>) {
        self.reports
            .borrow_mut()
            .push((pool.to_string(), outcome.to_string(), retry_after_ms));
    }

    fn http_json(
        &self,
        method: &str,
        url: &str,
        _headers: Vec<Value>,
        body: Option<&Value>,
        _timeout_ms: u32,
    ) -> Result<(u16, Value, Value), String> {
        self.calls
            .borrow_mut()
            .push((method.to_string(), url.to_string(), body.cloned()));
        self.replies
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Err("no mock reply".into()))
    }
}

#[test]
fn discover_tools_and_load_schema_match_slot_tools_contract() {
    let disc = discover_tools_response();
    let list = disc["tools"].as_array().expect("tools array");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["name"], "web_search");
    assert_eq!(list[0]["category"], "search");
    assert_eq!(list[0]["category_label"], "联网搜索");
    assert!(
        list[0]["keywords"]
            .as_array()
            .is_some_and(|k| !k.is_empty())
    );
    assert_eq!(list[0]["annotations"]["readOnlyHint"], true);
    assert_eq!(disc["category_label"], "联网搜索");
    assert!(
        disc["plugin_description"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(list[1]["name"], "fetch");
    assert!(
        list[1]["keywords"]
            .as_array()
            .is_some_and(|k| !k.is_empty())
    );
    assert_eq!(list[1]["input_schema"]["required"], json!(["url"]));

    let ws = tool_descriptor("web_search").expect("web_search descriptor");
    assert_eq!(ws["title"], "Web Search");
    assert!(tool_descriptor("nonexistent").is_err());
}

#[test]
fn sources_support_both_flat_ui_decl_and_structured_array() {
    // Empty settings must have zero pre-enabled search sources
    assert!(sources(&json!({})).is_empty());

    // Flat ui-decl switches
    let flat = sources(&json!({
        "mix": true,
        "anysearch_enabled": false,
        "tavily_enabled": true,
        "exa_enabled": true,
        "searxng_enabled": true,
        "searxng_base_url": "https://searx.example.org"
    }));
    let ids: Vec<&str> = flat.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["tavily", "exa", "searxng"]);
    assert!(flat.iter().all(|s| s.mix));
    assert_eq!(flat[2].pool, None);

    // Empty structured array must NOT shadow flat ui-decl switches
    assert!(sources(&json!({"sources": []})).is_empty());
    let flat_with_empty_sources = sources(&json!({
        "sources": [],
        "tavily_enabled": true
    }));
    assert_eq!(flat_with_empty_sources.len(), 1);
    assert_eq!(flat_with_empty_sources[0].id, "tavily");

    // Empty `sources: []` falls back to non-empty `search.sources` when no flat toggles exist
    let nested_fallback = sources(&json!({
        "sources": [],
        "search": {
            "sources": [{"kind": "exa"}]
        }
    }));
    assert_eq!(nested_fallback.len(), 1);
    assert_eq!(nested_fallback[0].id, "exa");

    // Flat ui-decl switches take precedence over stale legacy `sources`
    let flat_overrides_stale = sources(&json!({
        "sources": [{"id": "brave", "kind": "brave", "enabled": false}],
        "tavily_enabled": true
    }));
    assert_eq!(flat_overrides_stale.len(), 1);
    assert_eq!(flat_overrides_stale[0].id, "tavily");

    let flat_overrides_active_legacy = sources(&json!({
        "sources": [{"id": "brave", "kind": "brave"}],
        "brave_enabled": false,
        "exa_enabled": true
    }));
    assert_eq!(flat_overrides_active_legacy.len(), 1);
    assert_eq!(flat_overrides_active_legacy[0].id, "exa");

    // Missing `id` in structured source falls back to `kind`
    let legacy = sources(&json!({
        "search": {
            "sources": [
                {"id": "brave", "kind": "brave"},
                {"kind": "exa"},
                {"id": "off", "kind": "tavily", "enabled": false}
            ]
        }
    }));
    assert_eq!(legacy.len(), 2);
    assert_eq!(legacy[0].id, "brave");
    assert_eq!(legacy[1].id, "exa");
    assert_eq!(legacy[1].kind, "exa");
}

#[test]
fn ui_describe_declares_secret_pools_and_allow_hosts_for_all_sources() {
    let desc = describe_ui(&json!({
        "anysearch_enabled": true,
        "tavily_enabled": true
    }));
    assert_eq!(desc.layout, Some(zenpie_decl::PageLayout::FormSettings));
    assert_eq!(desc.actions.len(), 1);
    assert_eq!(desc.actions[0].id, "test_search");
    let schema = desc.config_schema.expect("config schema");
    assert!(schema.actions.is_empty(), "test_search must not duplicate");
    assert!(
        zenpie_decl::validate_config_schema(&schema).is_ok(),
        "ConfigSchema must pass zenpie-decl validation"
    );
    let pools: Vec<&str> = schema
        .fields
        .iter()
        .filter_map(|f| match &f.kind {
            FieldKind::Secret { pool } => Some(pool.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        pools,
        [
            "anysearch",
            "tavily",
            "exa",
            "brave",
            "firecrawl",
            "you",
            "deepseek",
            "ollama",
            "volcengine",
            "wsa",
            "tinyfish",
            "jina",
            "contextdev",
        ]
    );
    for kind in [
        "anysearch",
        "tavily",
        "exa",
        "brave",
        "firecrawl",
        "you",
        "deepseek",
        "ollama",
        "volcengine",
        "wsa",
        "tinyfish",
        "jina",
        "contextdev",
        "searxng",
    ] {
        let base_field = schema
            .fields
            .iter()
            .find(|f| f.key == format!("{kind}_base_url"))
            .expect("base_url field");
        let vis = base_field.visible_when.as_ref().expect("visible_when");
        assert_eq!(vis.field, format!("{kind}_enabled"));
        assert_eq!(vis.equals, json!(true));
    }
    let hosts_field = schema
        .fields
        .iter()
        .find(|f| matches!(f.kind, FieldKind::AllowHosts))
        .expect("AllowHosts field");
    assert!(!hosts_field.advanced);
    let specs = source_specs_json();
    assert_eq!(specs["sources"].as_array().map(Vec::len), Some(14));

    let warn_desc = describe_ui(&json!({
        "searxng_enabled": true,
        "searxng_base_url": ""
    }));
    let warn_status = warn_desc.status.expect("status");
    assert!(!warn_status.notices.is_empty());
}

#[test]
fn providers_build_normalize_mix_and_scope_correctly() {
    let tavily = Source {
        id: "tavily".into(),
        kind: "tavily".into(),
        base_url: default_base("tavily").into(),
        pool: Some("tavily".into()),
        mix: true,
    };
    let scope = SearchScope::from_args(&json!({
        "allowed_domains": ["https://docs.rs/path", "Rust-Lang.org"],
        "blocked_domains": ["spam.example"]
    }));
    let (m, u, h, b) = build_search_scoped(&tavily, "async", 5, Some("tv-key"), &scope);
    assert_eq!(m, "POST");
    assert_eq!(u, "https://api.tavily.com/search");
    assert_eq!(
        header_value(&Value::Array(h), "authorization").as_deref(),
        Some("Bearer tv-key")
    );
    assert_eq!(
        b.as_ref().expect("body")["include_domains"],
        json!(["docs.rs", "rust-lang.org"])
    );

    let a = vec![
        json!({"title": "A1", "url": "https://example.com/p/", "snippet": "s1"}),
        json!({"title": "A2", "url": "https://docs.rs/a", "snippet": "s2"}),
    ];
    let b = vec![
        json!({"title": "B1 dup", "url": "http://EXAMPLE.COM/p#top", "snippet": "s1b"}),
        json!({"title": "B2", "url": "https://rust-lang.org/", "snippet": "s3"}),
    ];
    let mixed = mixed_pages(&[a, b], 5);
    assert_eq!(mixed.len(), 3);
    assert_eq!(mixed[0]["title"], "A1");
    assert_eq!(mixed[1]["title"], "A2");
    assert_eq!(mixed[2]["title"], "B2");

    assert!(check_fetch_url("https://docs.rs/tokio").is_ok());
    assert!(check_fetch_url("http://127.0.0.1:8080/a").is_err());
    assert!(check_fetch_url("http://localhost/secret").is_err());
}

#[test]
fn execute_search_handles_mix_cache_and_cooldowns() {
    let settings = json!({
        "mix": true,
        "anysearch_enabled": true,
        "tavily_enabled": true
    });
    let io = FakeSearchIo::new(
        &[("tavily", "tv-k")],
        vec![
            Ok((
                200,
                Value::Null,
                json!({"code": 0, "data": {"results": [{"title": "A", "url": "https://a.example", "content": "x"}]}}),
            )),
            Ok((
                200,
                Value::Null,
                json!({"results": [{"title": "B", "url": "https://b.example", "content": "y"}]}),
            )),
        ],
    );
    let out = execute_search(&io, &settings, &json!({"query": "rust"}), 1000).expect("mix search");
    assert_eq!(out.payload["source"], "mix:anysearch+tavily");
    assert_eq!(out.payload["results"].as_array().map(Vec::len), Some(2));
    assert!(!out.cached);
    assert_eq!(io.calls.borrow().len(), 2);

    // Cache hit within 600s
    let cached =
        execute_search(&io, &settings, &json!({"query": "  RUST  "}), 1200).expect("cached");
    assert_eq!(cached.payload["results"], out.payload["results"]);
    assert!(cached.cached);
    assert_eq!(io.calls.borrow().len(), 2);

    // Rate-limit clamping & Tavily 432 quota cooldown
    assert_eq!(
        search_key_outcome_for("tavily", 432, None),
        ("rate-limited", Some(QUOTA_COOLDOWN_MS))
    );
    assert_eq!(
        search_key_outcome_for("brave", 429, Some(5_000)),
        ("rate-limited", Some(RATE_LIMIT_MIN_MS))
    );
    assert_eq!(header("x-test", "1")["name"], json!("x-test"));
}

fn source(kind: &str) -> Source {
    Source {
        id: kind.into(),
        kind: kind.into(),
        base_url: default_base(kind).into(),
        pool: Some(kind.into()),
        mix: false,
    }
}

#[test]
fn magpie_aligned_providers_build_requests_and_parse_replies() {
    // Firecrawl v2：POST /v2/search，Bearer，data.web 数组
    let (m, u, h, b) = build_search(&source("firecrawl"), "rust", 5, Some("fc-k"));
    assert_eq!(
        (m.as_str(), u.as_str()),
        ("POST", "https://api.firecrawl.dev/v2/search")
    );
    assert_eq!(
        header_value(&Value::Array(h), "authorization").as_deref(),
        Some("Bearer fc-k")
    );
    assert_eq!(b.expect("body"), json!({"query": "rust", "limit": 5}));
    let hits = normalize(
        "firecrawl",
        &json!({"data": {"web": [{"title": "Rust", "url": "https://rust-lang.org", "description": "lang"}]}}),
        5,
    );
    assert_eq!(hits[0]["snippet"], "lang");

    // You.com：有 Key 走 ydc-index.io/v1/search + X-API-Key；无 Key 走匿名免费接口
    let (_, u, h, b) = build_search(&source("you"), "rust", 3, Some("you-k"));
    assert_eq!(u, "https://ydc-index.io/v1/search");
    assert_eq!(
        header_value(&Value::Array(h.clone()), "x-api-key").as_deref(),
        Some("you-k")
    );
    assert!(header_value(&Value::Array(h), "user-agent").is_some());
    assert_eq!(b.expect("body"), json!({"query": "rust", "count": 3}));
    let (m, u, h, b) = build_search(&source("you"), "rust", 3, None);
    assert_eq!(
        (m.as_str(), u.as_str()),
        (
            "GET",
            "https://api.you.com/v1/agents/search?query=rust&count=3"
        )
    );
    assert_eq!(header_value(&Value::Array(h), "x-api-key"), None);
    assert!(b.is_none());
    let hits = normalize(
        "you",
        &json!({"results": {"web": [{"title": "W", "url": "https://w.example", "description": "web"}], "news": [{"title": "N", "url": "https://n.example", "snippets": ["news"]}]}}),
        5,
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[1]["snippet"], "news");

    // DeepSeek 截断 128 字符、Bearer，解析 summary/snippet 优先级
    let long_q = "a".repeat(200);
    let (m, u, h, b) = build_search(&source("deepseek"), &long_q, 5, Some("ds-k"));
    assert_eq!(
        (m.as_str(), u.as_str()),
        ("POST", "https://api.deepseek.com/v1/tools/search")
    );
    assert_eq!(
        header_value(&Value::Array(h), "authorization").as_deref(),
        Some("Bearer ds-k")
    );
    assert_eq!(b.expect("body")["query"].as_str().map(str::len), Some(128));
    let hits = normalize(
        "deepseek",
        &json!({"results": [{"title": "D", "url": "https://d.example", "summary": "long", "snippet": "short"}]}),
        5,
    );
    assert_eq!(hits[0]["snippet"], "long");

    // Ollama 最多请求 10 条结果
    let (m, u, _, b) = build_search(&source("ollama"), "rust", 20, Some("ol-k"));
    assert_eq!(
        (m.as_str(), u.as_str()),
        ("POST", "https://ollama.com/api/web_search")
    );
    assert_eq!(b.expect("body")["max_results"], json!(10));

    // 豆包搜索（火山引擎）：Query 截断 100 字符，200 响应体错误码映射状态
    let (m, u, _, b) = build_search(&source("volcengine"), &long_q, 6, Some("volc-k"));
    assert_eq!(
        (m.as_str(), u.as_str()),
        ("POST", "https://open.feedcoopapi.com/search_api/web_search")
    );
    let body = b.expect("body");
    assert_eq!(body["Query"].as_str().map(|s| s.chars().count()), Some(100));
    assert_eq!(body["SearchType"], "web");
    assert_eq!(body["Filter"]["NeedUrl"], true);
    let volc_hits = normalize(
        "volcengine",
        &json!({"Result": {"WebResults": [{"Title": "V", "Url": "https://v.example", "Summary": "sum", "Snippet": "snip"}]}}),
        5,
    );
    assert_eq!(volc_hits[0]["snippet"], "sum");
    assert_eq!(
        effective_search_status(
            "volcengine",
            200,
            &json!({"ResponseMetadata": {"Error": {"CodeN": 700429, "Message": "limited"}}})
        )
        .0,
        429
    );
    assert_eq!(
        effective_search_status(
            "volcengine",
            200,
            &json!({"ResponseMetadata": {"Error": {"Code": "10401", "Message": "bad key"}}})
        )
        .0,
        403
    );

    // 腾讯云元宝搜索：Cnt 取 10 的倍数并截到 50，Pages 为 JSON 字符串数组
    let (m, u, _, b) = build_search(&source("wsa"), "rust", 15, Some("wsa-k"));
    assert_eq!(
        (m.as_str(), u.as_str()),
        ("POST", "https://api.wsa.cloud.tencent.com/SearchPro")
    );
    assert_eq!(b.expect("body")["Cnt"], json!(20));
    let wsa_hits = normalize(
        "wsa",
        &json!({"Response": {"Pages": ["{\"title\":\"T\",\"url\":\"https://t.example\",\"passage\":\"T\",\"content\":\"body\"}"]}}),
        5,
    );
    assert_eq!(wsa_hits[0]["snippet"], "body");
    assert_eq!(
        effective_search_status(
            "wsa",
            200,
            &json!({"Response": {"Error": {"Code": "AuthFailure.InvalidKey", "Message": "bad"}}})
        )
        .0,
        403
    );

    // TinyFish / Jina / Context.dev：认证头、端点与响应解析
    let (m, u, h, _) = build_search(&source("tinyfish"), "rust", 5, Some("tf-k"));
    assert_eq!(
        (m.as_str(), u.as_str()),
        ("GET", "https://api.search.tinyfish.ai/?query=rust")
    );
    assert_eq!(
        header_value(&Value::Array(h), "x-api-key").as_deref(),
        Some("tf-k")
    );
    let (m, u, h, b) = build_search(&source("jina"), "rust", 4, Some("jina-k"));
    assert_eq!((m.as_str(), u.as_str()), ("POST", "https://s.jina.ai/"));
    assert_eq!(
        header_value(&Value::Array(h.clone()), "x-respond-with").as_deref(),
        Some("no-content")
    );
    assert_eq!(
        header_value(&Value::Array(h), "authorization").as_deref(),
        Some("Bearer jina-k")
    );
    assert_eq!(b.expect("body"), json!({"q": "rust", "num": 4}));
    let jina_hits = normalize(
        "jina",
        &json!({"data": [{"title": "J", "url": "https://j.example", "description": "desc"}]}),
        5,
    );
    assert_eq!(jina_hits[0]["snippet"], "desc");
    let ctx = source("contextdev");
    assert!(ctx.allows_anonymous());
    let long_ctx = "b".repeat(600);
    let (m, u, h, b) = build_search(&ctx, &long_ctx, 5, None);
    assert_eq!(
        (m.as_str(), u.as_str()),
        ("POST", "https://api.context.dev/v1/web/search")
    );
    assert!(header_value(&Value::Array(h), "authorization").is_none());
    assert_eq!(
        b.expect("body")["query"]
            .as_str()
            .map(|s| s.chars().count()),
        Some(500)
    );
    let ctx_hits = normalize(
        "contextdev",
        &json!({"results": [{"title": "C", "url": "https://c.example", "description": "ctx"}]}),
        5,
    );
    assert_eq!(ctx_hits[0]["snippet"], "ctx");
}
