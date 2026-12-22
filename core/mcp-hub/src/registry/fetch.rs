//! SWR + ETag + cooldown cached fetch engine and `registry-search` / `registry-preview` orchestration.

use serde_json::Value;
use zenpie_plugins_kit::{header, header_value, retry_after_ms, str_of};

use crate::net::Store;
use crate::{cat2, cat3, cat4, opt_str_val, u_str};

use super::curated::{
    CuratedEntry, bundled_curated_entries, curated_matches_in, curated_preview_in,
    parse_curated_catalog,
};
use super::external::{
    glama_detail_url, glama_search_url, parse_glama_preview, parse_glama_search,
    parse_smithery_preview, parse_smithery_search, smithery_detail_url, smithery_search_url,
};
use super::merge::{MultiCursor, matches_listing_query, merge_multi_source};
use super::official::{
    official_detail_url, official_search_url, parse_official_preview, parse_official_search,
};
use super::{
    CURATED_CATALOG_URL, CURATED_VERSION, DETAIL_TTL_SECS, ERROR_COOLDOWN_SECS, GLAMA_KEYPOOL,
    GLAMA_VERSION, Preview, REGISTRY_CACHE, SEARCH_TTL_SECS, SMITHERY_KEYPOOL, SMITHERY_VERSION,
    SOURCE_CURATED, SOURCE_GLAMA, SOURCE_OFFICIAL, SOURCE_SMITHERY, SearchPage, SourceFilter,
};

/// Result of a cached or live JSON fetch.
#[derive(Debug, Clone)]
pub struct CachedSnap {
    pub body: Value,
    pub fetched_at: u64,
    pub stale: bool,
    pub offline: bool,
}

/// Optional KeyPool lease status returned by [`RegistryIo::acquire_optional_key`].
#[derive(Debug, Clone)]
pub enum OptionalKey {
    /// KeyPool does not exist (use anonymous request).
    Unconfigured,
    /// Successfully leased `(key_id, secret)`.
    Leased { key_id: String, secret: String },
    /// Pool exists but all keys are exhausted/cooling.
    Unavailable(String),
}

/// Abstract I/O for yellow-pages fetching so all 4 sources and SWR caching can be tested natively.
pub trait RegistryIo {
    /// Storage backend (`DirStorage` on Wasm, in-memory map in tests).
    fn store(&self) -> &dyn Store;
    /// Issue a GET request with headers (handling bounded safe redirects on Wasm).
    fn http_get(&self, url: &str, headers: Vec<Value>) -> Result<(u16, Value, Vec<u8>), String>;
    /// Acquire an optional KeyPool lease (returns `Unconfigured` if pool doesn't exist).
    fn acquire_optional_key(&self, pool: &str) -> OptionalKey;
    /// Report a KeyPool lease outcome.
    fn report_key(&self, pool: &str, key_id: &str, status: u16, resp_headers: &Value);
    /// True if a KeyPool is configured and currently has at least one usable key.
    fn is_pool_configured(&self, pool: &str) -> bool;
}

/// Read an existing cached snapshot without network I/O.
pub fn cache_read(
    store: &dyn Store,
    cache_key: &str,
    ttl_secs: u64,
    now_unix_secs: u64,
) -> Option<CachedSnap> {
    let entry = REGISTRY_CACHE.get(store, cache_key, now_unix_secs)?;
    let body = entry.get("body")?.clone();
    if body.is_null() {
        return None;
    }
    let fetched_at = entry.get("fetched_at").and_then(Value::as_u64).unwrap_or(0);
    let stale = now_unix_secs == 0 || now_unix_secs.saturating_sub(fetched_at) >= ttl_secs;
    Some(CachedSnap {
        body,
        fetched_at,
        stale,
        offline: false,
    })
}

/// Parameters for [`cached_get_json`].
pub struct CachedGetParams<'a> {
    pub cache_key: &'a str,
    pub url: &'a str,
    pub ttl_secs: u64,
    pub cache_only: bool,
    pub force: bool,
    pub now_unix_secs: u64,
    pub auth_pool: Option<&'a str>,
}

fn build_cache_record(
    url: &str,
    etag: Option<&str>,
    fetched_at: u64,
    retry_at: u64,
    body: Value,
) -> Value {
    jobj!(
        "url": url,
        "etag": opt_str_val(etag),
        "fetched_at": fetched_at,
        "retry_at": retry_at,
        "body": body,
    )
}

/// Perform SWR + `If-None-Match` ETag + cooldown-aware JSON fetch backed by `DirStorage`.
pub fn cached_get_json(
    io: &dyn RegistryIo,
    params: &CachedGetParams<'_>,
) -> Result<Option<CachedSnap>, (Option<u16>, String)> {
    let CachedGetParams {
        cache_key,
        url,
        ttl_secs,
        cache_only,
        force,
        now_unix_secs,
        auth_pool,
    } = *params;
    let store = io.store();
    let existing = REGISTRY_CACHE.get(store, cache_key, now_unix_secs);
    let cached_body = existing
        .as_ref()
        .and_then(|e| e.get("body"))
        .filter(|b| !b.is_null())
        .cloned();
    let cached_etag = existing
        .as_ref()
        .and_then(|e| e.get("etag"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let fetched_at = existing
        .as_ref()
        .and_then(|e| e.get("fetched_at"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let retry_at = existing
        .as_ref()
        .and_then(|e| e.get("retry_at"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let is_fresh = cached_body.is_some()
        && now_unix_secs > 0
        && now_unix_secs.saturating_sub(fetched_at) < ttl_secs;
    if cache_only {
        return Ok(cached_body.map(|body| CachedSnap {
            body,
            fetched_at,
            stale: !is_fresh,
            offline: false,
        }));
    }
    if !force && is_fresh {
        return Ok(cached_body.map(|body| CachedSnap {
            body,
            fetched_at,
            stale: false,
            offline: false,
        }));
    }
    if !force && now_unix_secs > 0 && retry_at > now_unix_secs {
        if let Some(body) = cached_body {
            return Ok(Some(CachedSnap {
                body,
                fetched_at,
                stale: true,
                offline: true,
            }));
        }
        return Err((None, "上游处于冷却期，请稍后重试或点击强制刷新".into()));
    }

    let mut req_headers = vec![
        header("accept", "application/json"),
        header(
            "user-agent",
            &cat2("zenpie-mcp-hub/", crate::PLUGIN_VERSION),
        ),
    ];
    if let Some(etag) = &cached_etag {
        req_headers.push(header("if-none-match", etag));
    }

    let lease = match auth_pool {
        Some(pool) => match io.acquire_optional_key(pool) {
            OptionalKey::Leased { key_id, secret } => {
                req_headers.push(header("authorization", &cat2("Bearer ", &secret)));
                Some((pool, key_id))
            }
            OptionalKey::Unconfigured => None,
            OptionalKey::Unavailable(msg) => {
                if let Some(body) = cached_body {
                    return Ok(Some(CachedSnap {
                        body,
                        fetched_at,
                        stale: true,
                        offline: true,
                    }));
                }
                return Err((Some(401), msg));
            }
        },
        None => None,
    };

    let persist_cooldown = |cooldown_secs: u64| {
        if now_unix_secs == 0 {
            return;
        }
        let next_retry = now_unix_secs.saturating_add(cooldown_secs);
        let record = build_cache_record(
            url,
            cached_etag.as_deref(),
            fetched_at,
            next_retry,
            cached_body.clone().unwrap_or(Value::Null),
        );
        REGISTRY_CACHE.put(store, cache_key, &record, now_unix_secs);
    };

    match io.http_get(url, req_headers) {
        Ok((304, resp_h, _)) => {
            if let Some((pool, key_id)) = &lease {
                io.report_key(pool, key_id, 304, &resp_h);
            }
            let new_etag = header_value(&resp_h, "etag").or(cached_etag);
            if let Some(body) = cached_body {
                let record =
                    build_cache_record(url, new_etag.as_deref(), now_unix_secs, 0, body.clone());
                REGISTRY_CACHE.put(store, cache_key, &record, now_unix_secs);
                return Ok(Some(CachedSnap {
                    body,
                    fetched_at: now_unix_secs,
                    stale: false,
                    offline: false,
                }));
            }
            Err((Some(304), "上游返回 304 但本地无缓存正文".into()))
        }
        Ok((status, resp_h, raw)) if (200..300).contains(&status) => {
            if let Some((pool, key_id)) = &lease {
                io.report_key(pool, key_id, status, &resp_h);
            }
            let body: Value = serde_json::from_slice(&raw)
                .map_err(|e| (Some(status), cat2("上游返回非法 JSON：", &e.to_string())))?;
            let new_etag = header_value(&resp_h, "etag");
            let record =
                build_cache_record(url, new_etag.as_deref(), now_unix_secs, 0, body.clone());
            REGISTRY_CACHE.put(store, cache_key, &record, now_unix_secs);
            Ok(Some(CachedSnap {
                body,
                fetched_at: now_unix_secs,
                stale: false,
                offline: false,
            }))
        }
        Ok((status, resp_h, _)) => {
            if let Some((pool, key_id)) = &lease {
                io.report_key(pool, key_id, status, &resp_h);
            }
            let cooldown_secs = retry_after_ms(&resp_h)
                .map(|ms| (ms / 1000).clamp(30, 600))
                .unwrap_or(ERROR_COOLDOWN_SECS);
            persist_cooldown(cooldown_secs);
            if let Some(body) = cached_body {
                return Ok(Some(CachedSnap {
                    body,
                    fetched_at,
                    stale: true,
                    offline: true,
                }));
            }
            Err((
                Some(status),
                cat2("上游返回 HTTP ", &u_str(status as usize)),
            ))
        }
        Err(err) => {
            if let Some((pool, key_id)) = &lease {
                io.report_key(pool, key_id, 503, &Value::Null);
            }
            persist_cooldown(ERROR_COOLDOWN_SECS);
            if let Some(body) = cached_body {
                return Ok(Some(CachedSnap {
                    body,
                    fetched_at,
                    stale: true,
                    offline: true,
                }));
            }
            Err((None, err))
        }
    }
}

fn load_curated_entries(
    io: &dyn RegistryIo,
    cache_only: bool,
    force: bool,
    now_unix_secs: u64,
) -> Vec<CuratedEntry> {
    let key = cat2("curated:", CURATED_CATALOG_URL);
    match cached_get_json(
        io,
        &CachedGetParams {
            cache_key: &key,
            url: CURATED_CATALOG_URL,
            ttl_secs: DETAIL_TTL_SECS,
            cache_only,
            force,
            now_unix_secs,
            auth_pool: None,
        },
    ) {
        Ok(Some(snap)) => {
            parse_curated_catalog(&snap.body).unwrap_or_else(|_| bundled_curated_entries())
        }
        _ => bundled_curated_entries(),
    }
}

/// Execute `invoke-action("registry-search")` across the selected source(s).
pub fn execute_search(io: &dyn RegistryIo, args: &Value) -> Result<SearchPage, String> {
    let raw_query = str_of(args, "query");
    let query = raw_query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let cursor = args
        .get("cursor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if query.len() > 256 || cursor.is_some_and(|c| c.len() > 1024) {
        return Err("搜索词或游标过长".into());
    }
    let filter = SourceFilter::parse(args.get("source").and_then(Value::as_str))?;
    let category_filter = args
        .get("category")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let cache_only = args
        .get("cache_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    let now = args
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    // 1. Curated-only fast path.
    if filter == SourceFilter::Curated {
        let entries = load_curated_entries(io, cache_only, force, now);
        let mut items = curated_matches_in(&entries, &query);
        if let Some(cat) = category_filter.as_deref() {
            items.retain(|item| item.category.as_deref() == Some(cat));
        }
        return Ok(SearchPage {
            items,
            next_cursor: None,
            fetched_at: (now > 0).then_some(now),
            stale: false,
            offline: false,
        });
    }

    let is_first_page = cursor.is_none();
    let multi_cursor = match (filter, cursor) {
        (SourceFilter::All, Some(c)) => MultiCursor::decode(c),
        (SourceFilter::Official, Some(c)) => MultiCursor {
            official: Some(c.to_string()),
            ..MultiCursor::default()
        },
        (SourceFilter::Glama, Some(c)) => MultiCursor {
            glama: Some(c.to_string()),
            ..MultiCursor::default()
        },
        (SourceFilter::Smithery, Some(c)) => MultiCursor {
            smithery: Some(c.to_string()),
            ..MultiCursor::default()
        },
        _ => MultiCursor::default(),
    };

    let want_official = matches!(filter, SourceFilter::All | SourceFilter::Official)
        && (is_first_page || multi_cursor.official.is_some());
    let want_glama = matches!(filter, SourceFilter::All | SourceFilter::Glama)
        && (is_first_page || multi_cursor.glama.is_some());
    let want_smithery = matches!(filter, SourceFilter::All | SourceFilter::Smithery)
        && (is_first_page || multi_cursor.smithery.is_some());

    // Official MCP Registry rejects < 3 non-whitespace characters with HTTP 422.
    let official_rejects_short =
        !query.is_empty() && query.chars().filter(|c| !c.is_whitespace()).count() < 3;

    let (curated_entries_loaded, curated) = if filter == SourceFilter::All && is_first_page {
        let entries = load_curated_entries(io, cache_only || official_rejects_short, force, now);
        let matched = curated_matches_in(&entries, &query);
        (Some(entries), matched)
    } else {
        (None, Vec::new())
    };

    let mut fetched_at: Option<u64> = None;
    let mut any_stale = false;
    let mut any_offline = false;
    let mut any_remote_ok = false;
    let mut last_err: Option<String> = None;

    // 2. Official MCP Registry
    let mut official_items = Vec::new();
    let mut official_next = None;
    if want_official {
        let url = official_search_url(
            if official_rejects_short { "" } else { &query },
            if official_rejects_short {
                None
            } else {
                multi_cursor.official.as_deref()
            },
        );
        let key = cat2("official:", &url);
        let snap_res = if cache_only || official_rejects_short {
            let direct = cache_read(io.store(), &key, SEARCH_TTL_SECS, now);
            let fallback = direct.or_else(|| {
                if !is_first_page || query.is_empty() {
                    return None;
                }
                let empty_key = cat2("official:", &official_search_url("", None));
                cache_read(io.store(), &empty_key, SEARCH_TTL_SECS, now)
            });
            Ok(fallback)
        } else {
            cached_get_json(
                io,
                &CachedGetParams {
                    cache_key: &key,
                    url: &url,
                    ttl_secs: SEARCH_TTL_SECS,
                    cache_only: false,
                    force,
                    now_unix_secs: now,
                    auth_pool: None,
                },
            )
        };
        match snap_res {
            Ok(Some(snap)) => match parse_official_search(&snap.body) {
                Ok((mut items, mut next)) => {
                    if official_rejects_short {
                        items.retain(|i| matches_listing_query(i, &query));
                        next = None;
                    }
                    official_items = items;
                    official_next = next;
                    fetched_at =
                        Some(fetched_at.map_or(snap.fetched_at, |t| t.max(snap.fetched_at)));
                    any_stale |= snap.stale;
                    any_offline |= snap.offline;
                    any_remote_ok = true;
                }
                Err(e) => last_err = Some(e),
            },
            Ok(None) => {
                any_remote_ok = true;
            }
            Err((_, e)) => last_err = Some(cat2("Official Registry 不可用：", &e)),
        }
    }

    // 3. Glama MCP Directory
    let mut glama_items = Vec::new();
    let mut glama_next = None;
    if want_glama {
        let url = glama_search_url(&query, multi_cursor.glama.as_deref());
        let key = cat2("glama:", &url);
        match cached_get_json(
            io,
            &CachedGetParams {
                cache_key: &key,
                url: &url,
                ttl_secs: SEARCH_TTL_SECS,
                cache_only,
                force,
                now_unix_secs: now,
                auth_pool: Some(GLAMA_KEYPOOL),
            },
        ) {
            Ok(Some(snap)) => match parse_glama_search(&snap.body) {
                Ok((items, next)) => {
                    glama_items = items;
                    glama_next = next;
                    fetched_at =
                        Some(fetched_at.map_or(snap.fetched_at, |t| t.max(snap.fetched_at)));
                    any_stale |= snap.stale;
                    any_offline |= snap.offline;
                    any_remote_ok = true;
                }
                Err(e) => {
                    if filter == SourceFilter::Glama {
                        last_err = Some(e);
                    }
                }
            },
            Ok(None) => {
                if filter == SourceFilter::Glama {
                    any_remote_ok = true;
                }
            }
            Err((status, e)) => {
                if filter == SourceFilter::Glama {
                    let hint = if matches!(status, Some(401 | 403)) {
                        cat4(
                            "Glama MCP 目录需要 API Key：请在 KeyPool `",
                            GLAMA_KEYPOOL,
                            "` 中配置 Glama Token（",
                            &cat2(&e, "）"),
                        )
                    } else {
                        cat2("Glama MCP 目录不可用：", &e)
                    };
                    last_err = Some(hint);
                }
            }
        }
    }

    // 4. Smithery Registry
    let mut smithery_items = Vec::new();
    let mut smithery_next = None;
    if want_smithery {
        let url = smithery_search_url(&query, multi_cursor.smithery.as_deref());
        let key = cat2("smithery:", &url);
        match cached_get_json(
            io,
            &CachedGetParams {
                cache_key: &key,
                url: &url,
                ttl_secs: SEARCH_TTL_SECS,
                cache_only,
                force,
                now_unix_secs: now,
                auth_pool: Some(SMITHERY_KEYPOOL),
            },
        ) {
            Ok(Some(snap)) => match parse_smithery_search(&snap.body) {
                Ok((items, next)) => {
                    smithery_items = items;
                    smithery_next = next;
                    fetched_at =
                        Some(fetched_at.map_or(snap.fetched_at, |t| t.max(snap.fetched_at)));
                    any_stale |= snap.stale;
                    any_offline |= snap.offline;
                    any_remote_ok = true;
                }
                Err(e) => {
                    if filter == SourceFilter::Smithery {
                        last_err = Some(e);
                    }
                }
            },
            Ok(None) => {
                if filter == SourceFilter::Smithery {
                    any_remote_ok = true;
                }
            }
            Err((status, e)) => {
                if filter == SourceFilter::Smithery {
                    let hint = match status {
                        Some(401 | 403) => cat4(
                            "Smithery 目录需要 API Key：请在 KeyPool `",
                            SMITHERY_KEYPOOL,
                            "` 中配置 Token（",
                            &cat2(&e, "）"),
                        ),
                        Some(404 | 410) => cat3("Smithery API 当前已不可用或下线（", &e, "）"),
                        _ => cat2("Smithery 目录不可用：", &e),
                    };
                    last_err = Some(hint);
                }
            }
        }
    }

    let mut items = merge_multi_source(
        curated,
        official_items,
        glama_items,
        smithery_items,
        &query,
        is_first_page,
    );
    if let Some(cat) = category_filter.as_deref() {
        let curated_ref: &[super::CuratedEntry] = match curated_entries_loaded.as_deref() {
            Some(list) => list,
            None => super::curated::bundled_curated_slice(),
        };
        for item in &mut items {
            if item.category.is_none() {
                item.category = Some(super::infer_listing_category(curated_ref, item).to_string());
            }
        }
        items.retain(|item| item.category.as_deref() == Some(cat));
    }

    if !any_remote_ok {
        if !items.is_empty() {
            return Ok(SearchPage {
                items,
                next_cursor: None,
                fetched_at: (now > 0).then_some(now),
                stale: true,
                offline: true,
            });
        }
        return Err(last_err.unwrap_or_else(|| "MCP 黄页暂时不可用".into()));
    }

    let next_cursor = match filter {
        SourceFilter::All => MultiCursor {
            official: official_next,
            glama: glama_next,
            smithery: smithery_next,
        }
        .encode(),
        SourceFilter::Official => official_next,
        SourceFilter::Glama => glama_next,
        SourceFilter::Smithery => smithery_next,
        SourceFilter::Curated => None,
    };

    Ok(SearchPage {
        items,
        next_cursor,
        fetched_at: fetched_at.or_else(|| (now > 0).then_some(now)),
        stale: any_stale,
        offline: any_offline,
    })
}

/// Execute `invoke-action("registry-preview")` for a pinned server record.
pub fn execute_preview(io: &dyn RegistryIo, args: &Value) -> Result<Preview, String> {
    let name = str_of(args, "name").trim();
    let version = str_of(args, "version").trim();
    let source = args
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let now = args
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_only = args
        .get("cache_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);

    if name.is_empty() {
        return Err("服务名不能为空".into());
    }

    let effective_source = match source.as_deref() {
        Some(SOURCE_CURATED) => SOURCE_CURATED,
        Some(SOURCE_GLAMA) => SOURCE_GLAMA,
        Some(SOURCE_SMITHERY) => SOURCE_SMITHERY,
        Some(SOURCE_OFFICIAL) => SOURCE_OFFICIAL,
        None | Some("all") => match version {
            CURATED_VERSION => SOURCE_CURATED,
            GLAMA_VERSION => SOURCE_GLAMA,
            SMITHERY_VERSION => SOURCE_SMITHERY,
            _ => SOURCE_OFFICIAL,
        },
        Some(other) => return Err(cat3("不支持的 MCP 黄页来源 `", other, "`")),
    };

    let fetch_detail = |prefix: &str, url: &str, label: &str, auth_pool: Option<&str>| {
        let key = cat2(prefix, url);
        cached_get_json(
            io,
            &CachedGetParams {
                cache_key: &key,
                url,
                ttl_secs: DETAIL_TTL_SECS,
                cache_only,
                force,
                now_unix_secs: now,
                auth_pool,
            },
        )
        .map_err(|(status, e)| {
            if let Some(pool) = auth_pool
                && matches!(status, Some(401 | 403))
            {
                cat4(
                    label,
                    " 详情需要配置 KeyPool `",
                    pool,
                    &cat3("`（", &e, "）"),
                )
            } else {
                cat4("读取 ", label, " 服务详情失败：", &e)
            }
        })?
        .ok_or_else(|| cat3("未找到 ", label, " 服务详情缓存"))
    };

    let mut preview = match effective_source {
        SOURCE_CURATED => {
            let entries = load_curated_entries(io, cache_only, force, now);
            curated_preview_in(&entries, name)
                .ok_or_else(|| cat3("精选黄页中未找到服务 `", name, "`"))?
        }
        SOURCE_GLAMA => {
            let url = glama_detail_url(name)?;
            let snap = fetch_detail("glama-detail:", &url, "Glama", Some(GLAMA_KEYPOOL))?;
            parse_glama_preview(name, version, &snap.body)?
        }
        SOURCE_SMITHERY => {
            let url = smithery_detail_url(name)?;
            let snap = fetch_detail("smithery-detail:", &url, "Smithery", Some(SMITHERY_KEYPOOL))?;
            parse_smithery_preview(name, version, &snap.body)?
        }
        _ => {
            let url = official_detail_url(name, version)?;
            let snap = fetch_detail("official-detail:", &url, "Official Registry", None)?;
            parse_official_preview(name, version, &snap.body)?
        }
    };
    if preview.auth_mode.is_none()
        && let Some(known) = super::curated::bundled_curated_slice()
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(&preview.listing.name))
    {
        preview = preview.with_auth_mode(known.auth_mode);
    }
    Ok(preview)
}
