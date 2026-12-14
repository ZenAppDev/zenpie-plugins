use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use super::cache::load_index;
use super::*;

struct MemoryStore {
    kv: RefCell<BTreeMap<String, Vec<u8>>>,
}

impl MemoryStore {
    fn new() -> Self {
        Self {
            kv: RefCell::new(BTreeMap::new()),
        }
    }
}

impl CacheStore for MemoryStore {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        Ok(self.kv.borrow().get(key).cloned())
    }

    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        self.kv.borrow_mut().insert(key.to_owned(), data.to_vec());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), PluginError> {
        self.kv.borrow_mut().remove(key);
        Ok(())
    }
}

type RecordedCall = (String, Vec<(String, String)>);
type Responder = Box<dyn Fn(&str, &[(&str, &str)]) -> Result<HttpResponse, PluginError>>;

struct MockHttp {
    calls: RefCell<Vec<RecordedCall>>,
    queue: RefCell<VecDeque<Responder>>,
}

impl MockHttp {
    fn new() -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            queue: RefCell::new(VecDeque::new()),
        }
    }

    fn push_json(&self, status: u16, headers: Vec<(&str, &str)>, body: Value) {
        let hdrs: Vec<(String, String)> = headers
            .into_iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
            .collect();
        let bytes = serde_json::to_vec(&body).expect("json");
        self.queue.borrow_mut().push_back(Box::new(move |_, _| {
            Ok(HttpResponse {
                status,
                headers: hdrs.clone(),
                body: bytes.clone(),
            })
        }));
    }

    fn push_status(&self, status: u16, headers: Vec<(&str, &str)>) {
        let hdrs: Vec<(String, String)> = headers
            .into_iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
            .collect();
        self.queue.borrow_mut().push_back(Box::new(move |_, _| {
            Ok(HttpResponse {
                status,
                headers: hdrs.clone(),
                body: Vec::new(),
            })
        }));
    }

    fn push_err(&self, msg: &str) {
        let msg = msg.to_owned();
        self.queue.borrow_mut().push_back(Box::new(move |_, _| {
            Err(PluginError::internal(msg.clone()))
        }));
    }

    fn call_count(&self) -> usize {
        self.calls.borrow().len()
    }
}

impl HttpClient for MockHttp {
    fn get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        _timeout_ms: u32,
    ) -> Result<HttpResponse, PluginError> {
        self.calls.borrow_mut().push((
            url.to_owned(),
            headers
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        ));
        let next = self
            .queue
            .borrow_mut()
            .pop_front()
            .ok_or_else(|| PluginError::internal(format!("unexpected HTTP call: {url}")))?;
        next(url, headers)
    }
}

#[test]
fn skills_capabilities_declares_search_and_sources() {
    let http = MockHttp::new();
    let store = MemoryStore::new();
    let out = invoke_action_with(&json!({"action": "skills-capabilities"}), &http, &store)
        .expect("capabilities");
    assert_eq!(out["skills_search"], true);
    assert_eq!(out["sources"], json!(["curated", "skills_sh", "github"]));
    assert_eq!(
        out["categories"],
        json!(["rust", "frontend", "review", "testing", "writing"])
    );
    assert_eq!(http.call_count(), 0);
}

#[test]
fn skills_search_curated_returns_categorized_picks_on_empty_query_and_curated_source() {
    let http = MockHttp::new();
    let store = MemoryStore::new();

    // 1. Empty query returns full curated recommendations immediately with zero HTTP calls.
    let empty = invoke_action_with(
        &json!({"action": "skills-search", "query": "", "now_unix_secs": 1000}),
        &http,
        &store,
    )
    .expect("empty query curated");
    let all_items = empty["items"].as_array().expect("items");
    assert!(all_items.len() >= 18);
    assert_eq!(empty["source"], "curated");
    assert_eq!(empty["offline"], false);
    assert_eq!(http.call_count(), 0);

    // 2. Category filter returns only matching category items with repository & summary_zh.
    let rust_only = invoke_action_with(
        &json!({"action": "skills-search", "source": "curated", "category": "rust", "now_unix_secs": 1000}),
        &http,
        &store,
    )
    .expect("rust curated");
    let rust_items = rust_only["items"].as_array().expect("rust items");
    assert!(!rust_items.is_empty());
    assert!(rust_items.iter().all(|i| {
        i["category"] == "rust"
            && i["repository"].as_str().is_some_and(|r| r.contains('/'))
            && i["source"] == i["repository"]
            && i["summary_zh"].as_str().is_some_and(|s| !s.is_empty())
    }));

    // 3. Keyword search within curated source works offline.
    let tdd = invoke_action_with(
        &json!({"action": "skills-search", "source": "curated", "query": "tdd"}),
        &http,
        &store,
    )
    .expect("tdd curated");
    assert!(
        tdd["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|i| i["skill_id"] == "test-driven-development")
    );
    assert_eq!(http.call_count(), 0);
}

#[test]
fn skills_search_fresh_hit_etag_304_rate_limit_and_offline_fallback() {
    let http = MockHttp::new();
    let store = MemoryStore::new();

    // 1. Short query returns Null with zero HTTP calls.
    let short = invoke_action_with(
        &json!({"action": "skills-search", "query": "a", "now_unix_secs": 1000}),
        &http,
        &store,
    )
    .expect("short query");
    assert!(short.is_null());
    assert_eq!(http.call_count(), 0);

    // 2. Cache-only miss returns Null with zero HTTP calls.
    let miss = invoke_action_with(
        &json!({"action": "skills-search", "query": "pdf", "cache_only": true, "now_unix_secs": 1000}),
        &http,
        &store,
    )
    .expect("cache miss");
    assert!(miss.is_null());
    assert_eq!(http.call_count(), 0);

    // 3. Initial fetch filters invalid entries and caches ETag.
    http.push_json(
        200,
        vec![("etag", "\"v1\"")],
        json!({
            "skills": [
                {"name": "PDF Helper", "source": "example/skills", "skillId": "pdf"},
                {"name": "Bad Path", "source": "example/skills", "skillId": "../evil"},
                {"name": "Bad Repo", "source": "https://evil.invalid/a/b", "skillId": "bad"}
            ]
        }),
    );
    let first = invoke_action_with(
        &json!({"action": "skills-search", "query": "  PDF ", "now_unix_secs": 1000}),
        &http,
        &store,
    )
    .expect("first search");
    assert_eq!(http.call_count(), 1);
    assert_eq!(
        http.calls.borrow()[0].0,
        "https://skills.sh/api/search?q=pdf&limit=24"
    );
    assert_eq!(first["items"].as_array().expect("items").len(), 1);
    assert_eq!(first["items"][0]["skill_id"], "pdf");
    assert_eq!(first["fetched_at"], 1000);
    assert_eq!(first["stale"], false);
    assert_eq!(first["offline"], false);

    // 4. Fresh TTL hit does zero network calls.
    let cached = invoke_action_with(
        &json!({"action": "skills-search", "query": "pdf", "now_unix_secs": 1200}),
        &http,
        &store,
    )
    .expect("fresh hit");
    assert_eq!(http.call_count(), 1);
    assert_eq!(cached["stale"], false);

    // 5. Force refresh sends If-None-Match and accepts 304 Not Modified.
    http.push_status(304, vec![]);
    let revalidated = invoke_action_with(
        &json!({"action": "skills-search", "query": "pdf", "force": true, "now_unix_secs": 2000}),
        &http,
        &store,
    )
    .expect("304 revalidate");
    assert_eq!(http.call_count(), 2);
    assert!(
        http.calls.borrow()[1]
            .1
            .iter()
            .any(|(k, v)| k == "if-none-match" && v == "\"v1\"")
    );
    assert_eq!(revalidated["fetched_at"], 2000);
    assert_eq!(revalidated["offline"], false);
    assert_eq!(revalidated["items"][0]["skill_id"], "pdf");

    // 6. Rate-limit (429) falls back to cached body (offline=true) and respects cooldown window.
    http.push_status(429, vec![("retry-after", "120")]);
    let limited = invoke_action_with(
        &json!({"action": "skills-search", "query": "pdf", "force": true, "now_unix_secs": 3000}),
        &http,
        &store,
    )
    .expect("429 fallback");
    assert_eq!(http.call_count(), 3);
    assert_eq!(limited["offline"], true);
    assert_eq!(limited["items"][0]["skill_id"], "pdf");

    // During cooldown (3050 < 3120), zero network calls and offline fallback returned.
    let cooled = invoke_action_with(
        &json!({"action": "skills-search", "query": "pdf", "force": true, "now_unix_secs": 3050}),
        &http,
        &store,
    )
    .expect("cooldown fallback");
    assert_eq!(http.call_count(), 3);
    assert_eq!(cooled["offline"], true);

    // 7. Network error after cooldown falls back to cached body.
    http.push_err("connection reset");
    let net_err = invoke_action_with(
        &json!({"action": "skills-search", "query": "pdf", "force": true, "now_unix_secs": 3200}),
        &http,
        &store,
    )
    .expect("network error fallback");
    assert_eq!(http.call_count(), 4);
    assert_eq!(net_err["offline"], true);
}

#[test]
fn skills_search_follows_same_host_redirect_and_rejects_cross_host() {
    let http = MockHttp::new();
    let store = MemoryStore::new();

    http.push_status(302, vec![("location", "/api/search?q=rust&limit=24")]);
    http.push_json(
        200,
        vec![],
        json!({"skills": [{"name": "Rust", "source": "acme/skills", "skillId": "rust"}]}),
    );
    let ok = invoke_action_with(
        &json!({"action": "skills-search", "query": "rust", "now_unix_secs": 100}),
        &http,
        &store,
    )
    .expect("same-host redirect");
    assert_eq!(http.call_count(), 2);
    assert_eq!(ok["items"][0]["skill_id"], "rust");

    // Cross-host redirect must be refused cleanly.
    http.push_status(302, vec![("location", "https://evil.invalid/steal")]);
    let err = invoke_action_with(
        &json!({"action": "skills-search", "query": "evil", "now_unix_secs": 100}),
        &http,
        &store,
    )
    .expect_err("cross-host redirect blocked");
    assert!(err.message.contains("跨主机重定向"));
}

#[test]
fn skills_cache_evicts_lru_entries_beyond_64() {
    let http = MockHttp::new();
    let store = MemoryStore::new();
    for i in 0..70u64 {
        http.push_json(200, vec![], json!({"skills": []}));
        invoke_action_with(
            &json!({"action": "skills-search", "query": format!("q{i:02}"), "now_unix_secs": 1000 + i}),
            &http,
            &store,
        )
        .expect("search");
    }
    let idx = load_index(&store);
    assert_eq!(idx.len(), MAX_CACHE_ENTRIES);
    // Entry keys in KV store = 64 entries + 1 index key.
    assert_eq!(store.kv.borrow().len(), MAX_CACHE_ENTRIES + 1);
}

#[test]
fn skills_discover_parses_repo_urls_branches_commits_and_preserves_symlink_mode() {
    let http = MockHttp::new();
    let store = MemoryStore::new();
    let commit_sha = "a".repeat(40);
    let tree_sha = "b".repeat(40);

    // Reject evil host & traversal paths before any HTTP call.
    assert!(
        invoke_action_with(
            &json!({"action": "skills-discover", "repository": "https://github.com.evil.invalid/a/b", "now_unix_secs": 100}),
            &http,
            &store,
        )
        .is_err()
    );
    assert!(
        invoke_action_with(
            &json!({"action": "skills-discover", "repository": "https://github.com/a/b/tree/main/%2e%2e", "now_unix_secs": 100}),
            &http,
            &store,
        )
        .is_err()
    );
    assert_eq!(http.call_count(), 0);

    // Branch with slash (`release/v1`) + subpath (`skills`), with one regular skill and one containing a symlink.
    // First probe `release/v1/skills` -> 404; second probe `release/v1` -> 200.
    http.push_status(404, vec![]);
    http.push_json(
        200,
        vec![],
        json!({"sha": commit_sha, "commit": {"tree": {"sha": tree_sha}}}),
    );
    http.push_json(
        200,
        vec![],
        json!({
            "truncated": false,
            "tree": [
                {"path": "skills/demo/SKILL.md", "mode": "100644", "type": "blob", "size": 42},
                {"path": "skills/demo/scripts/run.sh", "mode": "100755", "type": "blob", "size": 15},
                {"path": "skills/sym/SKILL.md", "mode": "100644", "type": "blob", "size": 20},
                {"path": "skills/sym/link.md", "mode": "120000", "type": "blob", "size": 9}
            ]
        }),
    );

    let out = invoke_action_with(
        &json!({
            "action": "skills-discover",
            "repository": "https://github.com/example/skills/tree/release/v1/skills",
            "now_unix_secs": 500
        }),
        &http,
        &store,
    )
    .expect("discover");
    assert_eq!(out["owner"], "example");
    assert_eq!(out["repo"], "skills");
    assert_eq!(out["repository_url"], "https://github.com/example/skills");
    assert_eq!(out["commit_sha"], commit_sha);
    assert_eq!(out["source_id"], "github");
    assert_eq!(out["source_label"], "GitHub");
    assert!(out.get("from_skills_sh").is_none());

    let cands = out["candidates"].as_array().expect("candidates");
    assert_eq!(cands.len(), 2);
    assert_eq!(cands[0]["subpath"], "skills/demo");
    assert_eq!(cands[0]["blobs"][0]["path"], "SKILL.md");
    assert_eq!(cands[0]["blobs"][1]["executable"], true);
    assert_eq!(cands[1]["subpath"], "skills/sym");
    assert_eq!(cands[1]["blobs"][1]["mode"], "120000");

    // Truncated tree must be rejected.
    let c2 = "c".repeat(40);
    let t2 = "d".repeat(40);
    http.push_json(
        200,
        vec![],
        json!([{"sha": c2, "commit": {"tree": {"sha": t2}}}]),
    );
    http.push_json(200, vec![], json!({"truncated": true, "tree": []}));
    let err = invoke_action_with(
        &json!({"action": "skills-discover", "repository": "example/huge", "now_unix_secs": 500}),
        &http,
        &store,
    )
    .expect_err("truncated rejected");
    assert!(err.message.contains("截断"));
}

#[test]
fn parse_skill_import_supports_shorthand_urls_cli_and_rejects_invalid() {
    let http = MockHttp::new();
    let store = MemoryStore::new();

    // 1. Bare owner/repo via wrapped WIT call envelope (`{"module":"default","call":{...}}`)
    let r1 = invoke_action_with(
        &json!({
            "module": "default",
            "call": {
                "action": "parse_skill_import",
                "input": {"raw": "anthropics/skills"}
            }
        }),
        &http,
        &store,
    )
    .expect("bare owner/repo");
    assert_eq!(
        r1,
        json!({"repository": "anthropics/skills", "skill": null})
    );

    // 2. Full GitHub tree URL with query string
    let r2 = parse_skill_import(
        "https://github.com/anthropics/skills/tree/main/skills/frontend-design?tab=readme",
    )
    .expect("tree url");
    assert_eq!(
        r2,
        json!({
            "repository": "https://github.com/anthropics/skills/tree/main/skills/frontend-design",
            "skill": null
        })
    );

    // 3. GitHub blob SKILL.md URL normalizes to tree directory
    let r3 =
        parse_skill_import("https://github.com/anthropics/skills/blob/main/skills/pdf/SKILL.md")
            .expect("blob SKILL.md url");
    assert_eq!(
        r3,
        json!({
            "repository": "https://github.com/anthropics/skills/tree/main/skills/pdf",
            "skill": null
        })
    );

    // 4. `npx skills add` CLI with --skill / -s / @skill
    let r4 = parse_skill_import("npx -y skills add anthropics/skills --skill frontend-design")
        .expect("npx --skill");
    assert_eq!(
        r4,
        json!({"repository": "anthropics/skills", "skill": "frontend-design"})
    );

    let r5 = parse_skill_import(
        "npx skills add https://github.com/anthropics/skills.git -s pdf -a claude",
    )
    .expect("npx -s");
    assert_eq!(
        r5,
        json!({"repository": "anthropics/skills", "skill": "pdf"})
    );

    let r6 = parse_skill_import("npx skills add anthropics/skills@sql-tune").expect("@skill");
    assert_eq!(
        r6,
        json!({"repository": "anthropics/skills", "skill": "sql-tune"})
    );

    // 5. Reject empty, non-GitHub hosts, http://, traversal, and random text
    for bad in [
        "",
        "   ",
        "not-a-repo",
        "http://github.com/anthropics/skills",
        "https://gitlab.com/anthropics/skills",
        "https://github.com.evil.com/a/b",
        "npx skills add anthropics/skills --skill ../evil",
        "npx skills add anthropics/skills --skill",
    ] {
        assert!(
            parse_skill_import(bad).is_err(),
            "expected error for {bad:?}"
        );
    }
    assert_eq!(http.call_count(), 0);
}

#[test]
fn skills_curated_meta_exports_topics_rules_and_enriches_hits() {
    let http = MockHttp::new();
    let store = MemoryStore::new();

    let caps = invoke_action_with(&json!({"action": "skills-capabilities"}), &http, &store)
        .expect("capabilities");
    assert_eq!(caps["topics"].as_array().expect("topics").len(), 6);
    assert_eq!(caps["topics"][0]["code"], "all");
    assert_eq!(caps["topics"][1]["label"], "Rust 与系统");

    let meta = invoke_action_with(
        &json!({
            "action": "skills-curated-meta",
            "hits": [
                {"repository": "leonardomso/rust-skills", "skill_id": "rust-skills", "name": "Rust"},
                {"repository": "acme/web", "skill_id": "playwright-qa", "name": "E2E"},
            ]
        }),
        &http,
        &store,
    )
    .expect("skills-curated-meta");
    assert_eq!(meta["schema_version"], 1);
    assert_eq!(meta["source_id"], "skills_sh");
    assert_eq!(meta["source_label"], "skills.sh");
    assert!(
        meta["search_placeholder"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        meta["directory_subtitle"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let entries = meta["entries"].as_array().expect("entries");
    assert!(entries.len() >= 18);
    assert!(entries.iter().any(|e| {
        e["repository"] == "anthropics/skills"
            && e["skill_id"] == "frontend-design"
            && e["topic"] == "frontend"
            && !e["summary_zh"].as_str().unwrap_or_default().is_empty()
    }));
    let enriched = meta["enriched_hits"].as_array().expect("enriched_hits");
    assert_eq!(enriched.len(), 2);
    assert_eq!(enriched[0]["is_curated"], true);
    assert_eq!(enriched[0]["topic"], "rust");
    assert_eq!(enriched[1]["is_curated"], false);
    assert_eq!(enriched[1]["topic"], "testing");
    assert!(
        enriched[1]["summary_zh"]
            .as_str()
            .unwrap()
            .contains("acme/web")
    );
    assert_eq!(http.call_count(), 0);
}
