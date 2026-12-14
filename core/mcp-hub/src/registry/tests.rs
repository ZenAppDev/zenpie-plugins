use std::cell::RefCell;
use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{header, header_value};

use crate::net::Store;

use super::*;

type MockResp = Result<(u16, Value, Vec<u8>), String>;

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

struct MockIo {
    store: MemStore,
    responses: RefCell<BTreeMap<String, Vec<MockResp>>>,
    requests: RefCell<Vec<(String, Vec<Value>)>>,
    keys: BTreeMap<String, String>,
}

impl MockIo {
    fn new() -> Self {
        Self {
            store: MemStore::default(),
            responses: RefCell::new(BTreeMap::new()),
            requests: RefCell::new(Vec::new()),
            keys: BTreeMap::new(),
        }
    }

    fn push_json(&self, url: &str, status: u16, headers: Value, body: Value) {
        self.responses
            .borrow_mut()
            .entry(url.to_string())
            .or_default()
            .push(Ok((
                status,
                headers,
                serde_json::to_vec(&body).unwrap_or_default(),
            )));
    }

    fn push_status(&self, url: &str, status: u16, headers: Value) {
        self.responses
            .borrow_mut()
            .entry(url.to_string())
            .or_default()
            .push(Ok((status, headers, Vec::new())));
    }

    fn push_err(&self, url: &str, err: &str) {
        self.responses
            .borrow_mut()
            .entry(url.to_string())
            .or_default()
            .push(Err(err.to_string()));
    }
}

impl RegistryIo for MockIo {
    fn store(&self) -> &dyn Store {
        &self.store
    }

    fn http_get(&self, url: &str, headers: Vec<Value>) -> MockResp {
        self.requests.borrow_mut().push((url.to_string(), headers));
        let mut map = self.responses.borrow_mut();
        if let Some(q) = map.get_mut(url)
            && !q.is_empty()
        {
            return q.remove(0);
        }
        Err(format!("unexpected request to {url}"))
    }

    fn acquire_optional_key(&self, pool: &str) -> OptionalKey {
        match self.keys.get(pool) {
            Some(secret) => OptionalKey::Leased {
                key_id: "k1".into(),
                secret: secret.clone(),
            },
            None => OptionalKey::Unconfigured,
        }
    }

    fn report_key(&self, _pool: &str, _key_id: &str, _status: u16, _resp_headers: &Value) {}

    fn is_pool_configured(&self, pool: &str) -> bool {
        self.keys.contains_key(pool)
    }
}

#[test]
fn bundled_curated_catalog_matches_short_queries_and_ranks_github_first() {
    let entries = bundled_curated_entries();
    assert!(entries.len() >= 20);
    assert!(entries.iter().all(|e| e.category.is_some()));
    assert!(
        curated_matches_in(&entries, "gh")
            .iter()
            .any(|l| l.name == "io.github.github/github-mcp-server"
                && l.category.as_deref() == Some("dev"))
    );
    assert!(
        curated_matches_in(&entries, "db")
            .iter()
            .any(|l| l.name == "com.supabase/mcp" && l.category.as_deref() == Some("data"))
    );
    assert!(
        curated_matches_in(&entries, "ai")
            .iter()
            .any(|l| l.name == "ai.exa/exa" && l.category.as_deref() == Some("search"))
    );

    let noise = vec![
        Listing {
            name: "io.github.000takahashi/menzei-check".into(),
            version: "1.0.0".into(),
            title: "Menzei Check".into(),
            description: "unrelated".into(),
            streamable_http: true,
            source: Some(SOURCE_OFFICIAL.into()),
            attribution: None,
            category: None,
        },
        Listing {
            name: "ai.smithery/random-github".into(),
            version: "0.1.0".into(),
            title: "Random".into(),
            description: "stdio only".into(),
            streamable_http: false,
            source: Some(SOURCE_OFFICIAL.into()),
            attribution: None,
            category: None,
        },
    ];
    let merged = merge_multi_source(
        curated_matches_in(&entries, "github"),
        noise,
        Vec::new(),
        Vec::new(),
        "github",
        true,
    );
    assert_eq!(merged[0].name, "io.github.github/github-mcp-server");
    assert!(merged[0].streamable_http);
    assert_eq!(merged[0].category.as_deref(), Some("dev"));
    assert_eq!(merged[0].to_json()["category"], "dev");

    let gh_preview =
        curated_preview_in(&entries, "io.github.github/github-mcp-server").expect("preview");
    assert_eq!(
        gh_preview.endpoints[0].url.trim_end_matches('/'),
        "https://api.githubcopilot.com/mcp"
    );
    assert_eq!(
        gh_preview.endpoints[0].headers[0].console_url.as_deref(),
        Some("https://github.com/settings/personal-access-tokens")
    );
    assert_eq!(
        gh_preview.to_json()["endpoints"][0]["headers"][0]["console_url"],
        "https://github.com/settings/personal-access-tokens"
    );
    assert!(gh_preview.endpoints[0].headers[0].bearer);
}

#[test]
fn parse_curated_catalog_validates_https_host_and_headers() {
    let valid = json!({
        "schema_version": 1,
        "servers": [
            {
                "name": "io.example/docs-mcp",
                "title": "Example Docs",
                "description": "Official docs",
                "url": "https://mcp.example.com/mcp",
                "host": "mcp.example.com",
                "headers": [
                    {"name": "Authorization", "description": "API Key", "required": true, "bearer": true}
                ],
                "keywords": ["Docs", "Example"]
            },
            {
                "name": "io.bad/plain-http",
                "title": "Plain HTTP",
                "url": "http://mcp.example.com/mcp",
                "host": "mcp.example.com"
            },
            {
                "name": "io.bad/host-mismatch",
                "title": "Mismatch",
                "url": "https://a.example.com/mcp",
                "host": "b.example.com"
            },
            {
                "name": "io.bad/localhost",
                "title": "Localhost",
                "url": "https://localhost/mcp",
                "host": "localhost"
            },
            {
                "name": "io.bad/reserved-header",
                "title": "Bad Header",
                "url": "https://safe.example.com/mcp",
                "host": "safe.example.com",
                "headers": [{"name": "Host", "description": "bad"}]
            }
        ]
    });
    let entries = parse_curated_catalog(&valid).expect("valid curated catalog");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "io.example/docs-mcp");
    assert_eq!(entries[0].headers[0].name, "authorization");
    assert_eq!(entries[0].keywords, vec!["docs", "example"]);
    assert!(parse_curated_catalog(&json!({"schema_version": 2, "servers": []})).is_err());
    assert!(parse_curated_catalog(&json!({"schema_version": 1, "servers": []})).is_err());
}

#[test]
fn official_preview_binds_version_and_keeps_only_public_https_endpoints() {
    let name = "io.github.example/docs";
    let version = "1.2.3";
    let detail = official_detail_url(name, version).expect("detail url");
    assert!(detail.ends_with("io.github.example%2Fdocs/versions/1.2.3"));
    let mut body = json!({
        "server": {
            "name": name,
            "version": version,
            "title": "Example Docs",
            "remotes": [
                {"type": "streamable-http", "url": "https://example.com/mcp", "headers": [{"name": "X-Docs-Key", "isSecret": true, "isRequired": true}]},
                {"type": "streamable-http", "url": "https://[::ffff:127.0.0.1]/mcp"},
                {"type": "streamable-http", "url": "https://{tenant}.example.com/mcp"},
                {"type": "sse", "url": "https://example.com/sse"}
            ],
            "packages": [{"registryType": "npm", "identifier": "example"}]
        }
    });
    let review = parse_official_preview(name, version, &body).expect("preview");
    assert_eq!(review.endpoints.len(), 1);
    assert!(review.endpoints[0].headers[0].required);
    assert_eq!(review.unavailable.len(), 3);
    assert_eq!(review.listing.source.as_deref(), Some(SOURCE_OFFICIAL));

    body["server"]["remotes"][0]["url"] = json!("https://example.org/mcp");
    let review2 = parse_official_preview(name, version, &body).expect("changed");
    assert_ne!(review.sha256, review2.sha256);

    body["server"]["version"] = json!("1.2.4");
    assert!(parse_official_preview(name, version, &body).is_err());
}

#[test]
fn glama_and_smithery_parsers_extract_endpoints_attribution_and_cursors() {
    let glama_body = json!({
        "servers": [
            {
                "id": "uuid-1",
                "name": "Playwright MCP",
                "namespace": "microsoft",
                "slug": "playwright-mcp",
                "description": "Browser automation",
                "url": "https://glama.ai/mcp/servers/@microsoft/playwright-mcp",
                "mcpUrl": "https://mcp.playwright.dev/mcp"
            },
            {
                "id": "uuid-2",
                "name": "Local Only",
                "namespace": "acme",
                "slug": "local-stdio",
                "description": "Runs locally",
                "url": "https://glama.ai/mcp/servers/@acme/local-stdio"
            }
        ],
        "pageInfo": {
            "hasNextPage": true,
            "endCursor": "glama-cur-1"
        }
    });
    let (g_items, g_next) = parse_glama_search(&glama_body).expect("glama search");
    assert_eq!(g_items.len(), 2);
    assert_eq!(g_items[0].name, "microsoft/playwright-mcp");
    assert_eq!(g_items[0].source.as_deref(), Some(SOURCE_GLAMA));
    assert_eq!(
        g_items[0].attribution.as_deref(),
        Some("https://glama.ai/mcp/servers/@microsoft/playwright-mcp")
    );
    assert!(g_items[0].streamable_http);
    assert!(!g_items[1].streamable_http);
    assert_eq!(g_next.as_deref(), Some("glama-cur-1"));

    let g_prev = parse_glama_preview(
        "microsoft/playwright-mcp",
        GLAMA_VERSION,
        &glama_body["servers"][0],
    )
    .expect("glama preview");
    assert_eq!(g_prev.endpoints[0].url, "https://mcp.playwright.dev/mcp");
    assert_eq!(
        g_prev.attribution.as_deref(),
        Some("https://glama.ai/mcp/servers/@microsoft/playwright-mcp")
    );

    let smithery_body = json!({
        "servers": [
            {
                "qualifiedName": "@smithery-ai/google-maps",
                "displayName": "Google Maps",
                "description": "Maps tools",
                "remote": true,
                "connections": [
                    {
                        "type": "http",
                        "deploymentUrl": "https://maps.example.com/mcp",
                        "headers": [{"name": "X-Maps-Key", "required": true}]
                    }
                ]
            }
        ],
        "pagination": {"currentPage": 1, "pageSize": 30, "totalPages": 3, "totalCount": 75}
    });
    let (s_items, s_next) = parse_smithery_search(&smithery_body).expect("smithery search");
    assert_eq!(s_items.len(), 1);
    assert_eq!(s_items[0].name, "@smithery-ai/google-maps");
    assert_eq!(s_items[0].source.as_deref(), Some(SOURCE_SMITHERY));
    assert_eq!(
        s_items[0].attribution.as_deref(),
        Some(SMITHERY_ATTRIBUTION)
    );
    assert!(s_items[0].streamable_http);
    assert_eq!(s_next.as_deref(), Some("2"));

    let s_prev = parse_smithery_preview(
        "@smithery-ai/google-maps",
        SMITHERY_VERSION,
        &smithery_body["servers"][0],
    )
    .expect("smithery preview");
    assert_eq!(s_prev.endpoints[0].url, "https://maps.example.com/mcp");
    assert_eq!(s_prev.endpoints[0].headers[0].name, "x-maps-key");
}

#[test]
fn swr_etag_304_cooldown_and_offline_fallback_work_in_storage() {
    let io = MockIo::new();
    let url = official_search_url("docs", None);
    let first_body = json!({
        "servers": [{
            "server": {
                "name": "io.example/docs",
                "version": "1.0.0",
                "title": "Docs",
                "description": "Docs MCP",
                "remotes": [{"type": "streamable-http", "url": "https://docs.example.com/mcp"}]
            }
        }]
    });
    io.push_json(
        &url,
        200,
        json!([header("etag", "\"v1\"")]),
        first_body.clone(),
    );
    // 1. Live fetch populates cache
    let p1 = execute_search(
        &io,
        &json!({"query": "docs", "source": "official", "now_unix_secs": 1000}),
    )
    .expect("initial fetch");
    assert_eq!(p1.items.len(), 1);
    assert!(!p1.stale && !p1.offline);
    assert_eq!(io.requests.borrow().len(), 1);

    // 2. Within Fresh TTL (15m) -> served from cache without HTTP call
    let p2 = execute_search(
        &io,
        &json!({"query": "docs", "source": "official", "now_unix_secs": 1200}),
    )
    .expect("fresh hit");
    assert_eq!(p2.items.len(), 1);
    assert_eq!(io.requests.borrow().len(), 1);

    // 3. Past Fresh TTL -> sends If-None-Match and refreshes on 304
    io.push_status(&url, 304, json!([header("etag", "\"v1\"")]));
    let p3 = execute_search(
        &io,
        &json!({"query": "docs", "source": "official", "now_unix_secs": 2000}),
    )
    .expect("304 refresh");
    assert_eq!(p3.items.len(), 1);
    assert!(!p3.stale && !p3.offline);
    assert_eq!(p3.fetched_at, Some(2000));
    assert_eq!(
        header_value(
            &Value::Array(io.requests.borrow()[1].1.clone()),
            "if-none-match"
        )
        .as_deref(),
        Some("\"v1\"")
    );

    // 4. Past Fresh TTL again + network failure -> returns stale offline cache & sets cooldown
    io.push_err(&url, "dns timeout");
    let p4 = execute_search(
        &io,
        &json!({"query": "docs", "source": "official", "now_unix_secs": 3000}),
    )
    .expect("offline fallback");
    assert_eq!(p4.items.len(), 1);
    assert!(p4.stale && p4.offline);
    assert_eq!(io.requests.borrow().len(), 3);

    // 5. During cooldown (3000 + 30 < 3060) -> skips HTTP and serves offline cache
    let p5 = execute_search(
        &io,
        &json!({"query": "docs", "source": "official", "now_unix_secs": 3030}),
    )
    .expect("cooldown hit");
    assert!(p5.stale && p5.offline);
    assert_eq!(io.requests.borrow().len(), 3);
}

#[test]
fn all_sources_gracefully_skips_401_optional_sources_and_deduplicates() {
    let io = MockIo::new();
    io.push_err(CURATED_CATALOG_URL, "offline");
    let off_url = official_search_url("github", None);
    io.push_json(
        &off_url,
        200,
        json!([]),
        json!({
            "servers": [{
                "server": {
                    "name": "io.github.github/github-mcp-server",
                    "version": "2.0.0",
                    "title": "GitHub Official",
                    "description": "Official",
                    "remotes": [{"type": "streamable-http", "url": "https://api.githubcopilot.com/mcp/"}]
                }
            }],
            "metadata": {"nextCursor": "off-2"}
        }),
    );
    // Glama returns 401 (no key configured), Smithery returns 410 -> both skipped gracefully in "all"
    io.push_status(&glama_search_url("github", None), 401, json!([]));
    io.push_status(&smithery_search_url("github", None), 410, json!([]));

    let page = execute_search(
        &io,
        &json!({"query": "github", "source": "all", "now_unix_secs": 5000}),
    )
    .expect("all search succeeds");
    assert_eq!(page.items[0].name, "io.github.github/github-mcp-server");
    assert_eq!(
        page.items[0].version, "2.0.0",
        "pinned curated entry upgrades to Official versioned record"
    );
    assert_eq!(
        page.items
            .iter()
            .filter(|i| i.name == "io.github.github/github-mcp-server")
            .count(),
        1,
        "deduplicated across curated and official"
    );
    let decoded = MultiCursor::decode(page.next_cursor.as_deref().expect("composite cursor"));
    assert_eq!(decoded.official.as_deref(), Some("off-2"));

    // Explicitly querying Glama alone with 401 surfaces clear KeyPool hint.
    io.push_status(&glama_search_url("github", None), 401, json!([]));
    let glama_err = execute_search(
        &io,
        &json!({"query": "github", "source": "glama", "force": true, "now_unix_secs": 5001}),
    )
    .unwrap_err();
    assert!(glama_err.contains(GLAMA_KEYPOOL));
}

#[test]
fn capabilities_sources_wire_contract_and_preview_routing() {
    let caps = capabilities_json();
    assert_eq!(caps["registry_http"], true);
    assert_eq!(caps["registry_search"], true);
    assert_eq!(
        caps["sources"],
        json!(["curated", "official", "glama", "smithery"])
    );

    let srcs = sources_json(true, false);
    let arr = srcs.as_array().expect("Vec<SourceDescriptor> array");
    assert_eq!(arr.len(), 4);
    assert_eq!(arr[2]["id"], "glama");
    assert_eq!(arr[2]["auth_configured"], true);
    assert_eq!(arr[2]["attribution"], GLAMA_ATTRIBUTION);
    assert_eq!(arr[3]["id"], "smithery");
    assert_eq!(arr[3]["auth_configured"], false);

    // MultiCursor round-trip across all 3 remote sources.
    let mc = MultiCursor {
        official: Some("off/1+2".into()),
        glama: Some("glama=cur".into()),
        smithery: Some("3".into()),
    };
    let encoded = mc.encode().expect("encoded");
    assert_eq!(MultiCursor::decode(&encoded), mc);

    // Preview routing across curated, glama, smithery, and official.
    let io = MockIo::new();
    io.push_err(CURATED_CATALOG_URL, "offline");
    let curated_prev = execute_preview(
        &io,
        &json!({
            "name": "io.github.upstash/context7",
            "version": CURATED_VERSION,
            "now_unix_secs": 9000
        }),
    )
    .expect("curated preview");
    assert_eq!(curated_prev.listing.source.as_deref(), Some(SOURCE_CURATED));
    assert_eq!(curated_prev.endpoints[0].host, "mcp.context7.com");

    let g_url = glama_detail_url("microsoft/playwright-mcp").expect("glama url");
    io.push_json(
        &g_url,
        200,
        json!([]),
        json!({
            "namespace": "microsoft",
            "slug": "playwright-mcp",
            "name": "Playwright",
            "url": "https://glama.ai/mcp/servers/@microsoft/playwright-mcp",
            "mcpUrl": "https://mcp.playwright.dev/mcp"
        }),
    );
    let glama_prev = execute_preview(
        &io,
        &json!({
            "name": "microsoft/playwright-mcp",
            "version": GLAMA_VERSION,
            "source": "glama",
            "now_unix_secs": 9000
        }),
    )
    .expect("glama preview");
    assert_eq!(glama_prev.listing.source.as_deref(), Some(SOURCE_GLAMA));
    assert_eq!(glama_prev.endpoints[0].host, "mcp.playwright.dev");

    let s_url = smithery_detail_url("@smithery-ai/google-maps").expect("smithery url");
    io.push_json(
        &s_url,
        200,
        json!([]),
        json!({
            "qualifiedName": "@smithery-ai/google-maps",
            "displayName": "Google Maps",
            "connections": [{"type": "http", "deploymentUrl": "https://maps.example.com/mcp"}]
        }),
    );
    let smithery_prev = execute_preview(
        &io,
        &json!({
            "name": "@smithery-ai/google-maps",
            "version": SMITHERY_VERSION,
            "source": "smithery",
            "now_unix_secs": 9000
        }),
    )
    .expect("smithery preview");
    assert_eq!(
        smithery_prev.listing.source.as_deref(),
        Some(SOURCE_SMITHERY)
    );
    assert_eq!(smithery_prev.endpoints[0].host, "maps.example.com");
}

#[test]
fn curated_meta_exports_sources_categories_entries_and_enriches_listings() {
    let out = curated_meta_action(&json!({
        "listings": [
            {
                "name": "io.github.github/github-mcp-server",
                "title": "GitHub",
                "description": "GitHub 官方远程 MCP",
                "source": "curated"
            },
            {
                "name": "custom/cf-docs",
                "title": "Cloudflare Docs",
                "description": "官方文档远程 MCP（免密钥）",
                "source": "official"
            },
            {
                "name": "acme/figma-pro",
                "title": "Figma Pro",
                "description": "API Key required",
                "source": "glama"
            }
        ]
    }));
    assert_eq!(out["schema_version"], 1);
    assert_eq!(out["sources"].as_array().expect("sources").len(), 5);
    assert_eq!(out["categories"].as_array().expect("categories").len(), 7);
    let entries = out["entries"].as_array().expect("entries");
    assert!(entries.len() >= 18);
    let gh = entries
        .iter()
        .find(|e| e["name"] == "io.github.github/github-mcp-server")
        .expect("github entry");
    assert_eq!(gh["auth_badge"], "required_key");
    assert_eq!(gh["auth_pill_label"], "需密钥");
    assert_eq!(
        gh["console_url"],
        "https://github.com/settings/personal-access-tokens"
    );

    let enriched = out["enriched_listings"]
        .as_array()
        .expect("enriched_listings");
    assert_eq!(enriched.len(), 3);
    assert_eq!(enriched[0]["category"], "dev");
    assert_eq!(enriched[0]["auth_pill_label"], "需密钥");
    assert_eq!(enriched[0]["source_badge"], "官方精选");
    assert_eq!(enriched[1]["category"], "docs");
    assert_eq!(enriched[1]["auth_pill_label"], "免密钥");
    assert_eq!(enriched[2]["category"], "design");
    assert_eq!(enriched[2]["auth_badge"], "required_key");
    assert_eq!(enriched[2]["source_badge"], "Glama");
}
