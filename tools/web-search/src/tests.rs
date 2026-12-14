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
    assert_eq!(pools, ["anysearch", "tavily", "exa", "brave"]);
    for kind in ["anysearch", "tavily", "exa", "brave", "searxng"] {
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
    assert_eq!(specs["sources"].as_array().map(Vec::len), Some(5));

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
    assert_eq!(out["source"], "mix:anysearch+tavily");
    assert_eq!(out["results"].as_array().map(Vec::len), Some(2));
    assert_eq!(io.calls.borrow().len(), 2);

    // Cache hit within 600s
    let cached =
        execute_search(&io, &settings, &json!({"query": "  RUST  "}), 1200).expect("cached");
    assert_eq!(cached["results"], out["results"]);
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
