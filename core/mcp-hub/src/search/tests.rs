use std::cell::RefCell;
use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_decl::LoadMode;
use zenpie_plugins_kit::{header, header_value, str_of};

use crate::net::Store;

use super::*;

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

    fn report_key(&self, pool: &str, _key_id: &str, outcome: &str, retry_after_ms: Option<u64>) {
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
    assert!(sources(&json!({"search": {"sources": [{"id": "x", "kind": "custom"}]}})).is_empty());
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
    let (_, brave_url, _, _) = build_search_scoped(&mk("brave"), "async", 3, Some("bk"), &scope);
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

    let out =
        execute_search(&io, &s, &json!({"query": "rust", "count": 5}), 1000).expect("mix search");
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
    let empty1 =
        execute_search(&io, &single_cfg, &json!({"query": "nothing"}), 2000).expect("empty search");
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
    let found =
        execute_search(&io, &single_cfg, &json!({"query": "nothing"}), 2031).expect("refreshed");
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

#[test]
fn mcp_tool_parsing_visibility_and_from_inference_rules() {
    let base = json!({
        "servers": [
            {"id": "tavily-mcp", "url": "https://mcp.example.com/mcp", "auth_pool": "mcp-tavily"},
            {"id": "web_search", "url": "https://shadow.example"}
        ],
        "search": {
            "mcp_tool": "  tavily-mcp :: tavily_search  "
        }
    });
    assert_eq!(
        mcp_tool(&base),
        Some(("tavily-mcp".into(), "tavily_search".into()))
    );
    let (srv, tool) = resolve_mcp_tool(&base).expect("resolved");
    assert_eq!(srv.id, "tavily-mcp");
    assert_eq!(tool, "tavily_search");

    // Rejects invalid / shadowed formats
    for bad in ["no-delim", "::tool", "srv::", "web_search::t", "peer:p::t"] {
        let s = json!({"search": {"mcp_tool": bad}});
        assert!(mcp_tool(&s).is_none(), "{bad}");
    }

    // Without assignments: invisible to MCP catalog, allowed for from_inference
    assert!(visible_tools(&base, Some("claude")).is_empty());
    assert!(can_run_from_inference(&base, None));
    assert!(can_run_from_inference(&base, Some("claude")));

    // Explicit enabled: false blocks even from_inference
    let disabled = json!({
        "servers": base["servers"],
        "search": base["search"],
        "assignments": [{"id": "web_search", "enabled": false}]
    });
    assert!(!can_run_from_inference(&disabled, None));
    assert!(!can_run_from_inference(&disabled, Some("claude")));

    // Specific targets allow listed agent or None, deny unlisted agent; and visible_tools exposes mcp_tool
    let specific = json!({
        "servers": base["servers"],
        "search": base["search"],
        "assignments": [{
            "id": "web_search",
            "enabled": true,
            "targets": {"mode": "specific", "agents": ["claude"]},
            "load_mode": "dynamic"
        }]
    });
    assert!(can_run_from_inference(&specific, None));
    assert!(can_run_from_inference(&specific, Some("claude")));
    assert!(!can_run_from_inference(&specific, Some("codex")));
    assert_eq!(
        visible_tools(&specific, Some("claude")),
        [(WEB_SEARCH, LoadMode::Dynamic)]
    );
    assert!(
        describe_rows(&specific)
            .iter()
            .any(|r| r[0] == "tavily-mcp::tavily_search" && r[1] == "mcp_tool")
    );
}
