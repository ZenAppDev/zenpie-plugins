//! 搜索结果 LRU 缓存、无池源冷却表与多源编排执行器（纯函数 + `SearchIo` 抽象）。

use serde_json::{Value, json};
use zenpie_plugins_kit::net::{LruCache, Store, cas_unpack};
use zenpie_plugins_kit::{retry_after_ms, str_of};

use crate::providers::{
    build_search_scoped, effective_search_status, error_code_for, mixed_pages, parse_search,
    retryable_for, search_key_outcome_for, should_fallback_anonymous,
};
use crate::{
    MAX_RESULTS, SEARCH_CACHE_EMPTY_TTL_SECS, SEARCH_CACHE_HIT_TTL_SECS, SEARCH_CACHE_MAX_ENTRIES,
    SearchScope, Source, matches_domain_scope, sources,
};

/// 插件宿主易失内存中的搜索缓存命名空间（`mem.*` 不落盘）。
pub const SEARCH_CACHE: LruCache =
    LruCache::new("mem.search.idx", "mem.search.c.", SEARCH_CACHE_MAX_ENTRIES);
/// 无 KeyPool 搜索源冷却表的宿主易失内存键名。
pub const COOLDOWN_STORAGE_KEY: &str = "mem.search.cool";

/// 构造键哈希缓存键（仅基于规范化查询、结果数、域名过滤与启用的源配置，绝不含明文密钥）。
pub fn search_cache_key(
    query: &str,
    max: u64,
    scope: &SearchScope,
    list: &[Source],
    mix_active: bool,
) -> String {
    let norm_q = query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut allowed = scope.allowed_domains.clone();
    allowed.sort();
    let mut blocked = scope.blocked_domains.clone();
    blocked.sort();
    let src_sig: Vec<Value> = list
        .iter()
        .map(|s| json!([s.id, s.kind, s.base_url, s.mix]))
        .collect();
    json!({
        "q": norm_q,
        "max": max,
        "allow": allowed,
        "block": blocked,
        "mix": mix_active,
        "sources": src_sig,
    })
    .to_string()
}

/// 从缓存读取搜索结果：非空命中 TTL 10 分钟，空结果 TTL 30 秒。
pub fn read_search_cache(store: &dyn Store, cache_key: &str, now_unix_secs: u64) -> Option<Value> {
    if now_unix_secs == 0 {
        return None;
    }
    let rec = SEARCH_CACHE.get(store, cache_key, now_unix_secs)?;
    let cached_at = rec.get("cached_at").and_then(Value::as_u64)?;
    let payload = rec.get("payload")?.clone();
    let empty = payload
        .get("results")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    let ttl = if empty {
        SEARCH_CACHE_EMPTY_TTL_SECS
    } else {
        SEARCH_CACHE_HIT_TTL_SECS
    };
    if now_unix_secs.saturating_sub(cached_at) < ttl {
        Some(payload)
    } else {
        None
    }
}

/// 写入搜索缓存。
pub fn write_search_cache(store: &dyn Store, cache_key: &str, payload: &Value, now_unix_secs: u64) {
    if now_unix_secs == 0 {
        return;
    }
    SEARCH_CACHE.put(
        store,
        cache_key,
        &json!({"cached_at": now_unix_secs, "payload": payload}),
        now_unix_secs,
    );
}

fn load_cooldowns(store: &dyn Store) -> serde_json::Map<String, Value> {
    store
        .read(COOLDOWN_STORAGE_KEY)
        .and_then(|raw| {
            let (_, body) = cas_unpack(&raw);
            serde_json::from_slice::<Value>(body).ok()
        })
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// 检查无 KeyPool 源是否正处于插件侧冷却期。
pub fn is_source_cooling(store: &dyn Store, source_id: &str, now_unix_secs: u64) -> bool {
    if now_unix_secs == 0 {
        return false;
    }
    load_cooldowns(store)
        .get(source_id)
        .and_then(Value::as_u64)
        .is_some_and(|until| until > now_unix_secs)
}

pub fn record_source_cooldown(
    io: &dyn SearchIo,
    source_id: &str,
    cooldown_ms: u64,
    now_unix_secs: u64,
) {
    if now_unix_secs == 0 || cooldown_ms == 0 {
        return;
    }
    let until = now_unix_secs.saturating_add(cooldown_ms.div_ceil(1000));
    io.update_cas_bytes(COOLDOWN_STORAGE_KEY, &mut |body| {
        let mut map = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        map.retain(|_, v| v.as_u64().is_some_and(|u| u > now_unix_secs));
        map.insert(source_id.to_string(), json!(until));
        serde_json::to_vec(&Value::Object(map)).ok()
    });
}

pub trait SearchIo {
    fn store(&self) -> &dyn Store;
    fn acquire_key(&self, pool: &str) -> Result<(String, String), (String, String)>;
    fn report_key(&self, pool: &str, key_id: &str, outcome: &str, retry_after_ms: Option<u64>);
    fn http_json(
        &self,
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
    ) -> Result<(u16, Value, Value), String>;
    fn update_cas_bytes(&self, key: &str, update: &mut dyn FnMut(&[u8]) -> Option<Vec<u8>>) {
        let body = self
            .store()
            .read(key)
            .map(|raw| cas_unpack(&raw).1.to_vec())
            .unwrap_or_default();
        if let Some(next) = update(&body) {
            self.store().write(key, &next);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchFailure {
    pub code: &'static str,
    pub message: String,
    pub source: Option<String>,
    pub upstream_status: Option<u16>,
}

fn should_cool_anonymous(outcome: &str) -> bool {
    matches!(outcome, "quota-exhausted" | "rate-limited" | "unauthorized")
}

fn should_rotate_key(outcome: &str) -> bool {
    matches!(outcome, "quota-exhausted" | "unauthorized")
}

struct SourceCallErr {
    code: &'static str,
    message: String,
    upstream_status: Option<u16>,
    can_retry: bool,
}

fn run_single_source(
    io: &dyn SearchIo,
    src: &Source,
    query: &str,
    max: u64,
    scope: &SearchScope,
    now_unix_secs: u64,
    timeout_ms: u32,
) -> Result<Vec<Value>, SourceCallErr> {
    if src.pool.is_none() && is_source_cooling(io.store(), &src.id, now_unix_secs) {
        return Err(SourceCallErr {
            code: "quota-exhausted",
            message: format!("{}: 处于冷却期", src.id),
            upstream_status: Some(429),
            can_retry: true,
        });
    }
    let mut prev_key_id: Option<String> = None;
    for attempt in 0..2 {
        let lease = match &src.pool {
            Some(p) => match io.acquire_key(p) {
                Ok(l) => {
                    if prev_key_id.as_deref() == Some(l.0.as_str()) {
                        return Err(SourceCallErr {
                            code: "quota-exhausted",
                            message: format!("{}: 密钥池无更多可用密钥", src.id),
                            upstream_status: Some(429),
                            can_retry: true,
                        });
                    }
                    Some((p.clone(), l))
                }
                Err((code, _)) if attempt == 0 && should_fallback_anonymous(src, &code) => {
                    if is_source_cooling(io.store(), &src.id, now_unix_secs) {
                        return Err(SourceCallErr {
                            code: "quota-exhausted",
                            message: format!("{}: 处于冷却期", src.id),
                            upstream_status: Some(429),
                            can_retry: true,
                        });
                    }
                    None
                }
                Err((_, msg)) => {
                    return Err(SourceCallErr {
                        code: "quota-exhausted",
                        message: format!("{}: {msg}", src.id),
                        upstream_status: Some(429),
                        can_retry: true,
                    });
                }
            },
            None => None,
        };
        let (method, url, headers, body) = build_search_scoped(
            src,
            query,
            max,
            lease.as_ref().map(|(_, (_, s))| s.as_str()),
            scope,
        );
        let report = |status: u16, h: &Value| -> &'static str {
            let (o, r) = search_key_outcome_for(&src.kind, status, retry_after_ms(h));
            if let Some((pool, (key_id, _))) = &lease {
                io.report_key(pool, key_id, o, r);
            } else if should_cool_anonymous(o)
                && let Some(ms) = r
            {
                record_source_cooldown(io, &src.id, ms, now_unix_secs);
            }
            o
        };
        match io.http_json(&method, &url, headers, body.as_ref(), timeout_ms) {
            Ok((raw_status, h, v)) => {
                let (status, embedded) = effective_search_status(&src.kind, raw_status, &v);
                let outcome = report(status, &h);
                if (200..300).contains(&status) {
                    match parse_search(&src.kind, &v, max as usize) {
                        Ok(mut hits) => {
                            if !scope.is_empty() {
                                hits.retain(|hit| matches_domain_scope(str_of(hit, "url"), scope));
                            }
                            return Ok(hits);
                        }
                        Err(msg) => {
                            return Err(SourceCallErr {
                                code: "internal",
                                message: format!("{}: {msg}", src.id),
                                upstream_status: Some(502),
                                can_retry: true,
                            });
                        }
                    }
                }
                if attempt == 0
                    && let Some((_, (kid, _))) = &lease
                    && should_rotate_key(outcome)
                {
                    prev_key_id = Some(kid.clone());
                    continue;
                }
                let msg = embedded.unwrap_or_else(|| format!("{} 返回 {status}", src.id));
                return Err(SourceCallErr {
                    code: error_code_for(&src.kind, status),
                    message: msg,
                    upstream_status: Some(status),
                    can_retry: retryable_for(&src.kind, status),
                });
            }
            Err(msg) => {
                report(503, &Value::Null);
                return Err(SourceCallErr {
                    code: "internal",
                    message: format!("{}: {msg}", src.id),
                    upstream_status: Some(502),
                    can_retry: true,
                });
            }
        }
    }
    Err(SourceCallErr {
        code: "internal",
        message: format!("{}: 请求失败", src.id),
        upstream_status: Some(502),
        can_retry: true,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchOutcome {
    pub payload: Value,
    pub cached: bool,
}

struct FallbackQuery<'a> {
    io: &'a dyn SearchIo,
    query: &'a str,
    max: u64,
    scope: &'a SearchScope,
    cache_key: &'a str,
    now_unix_secs: u64,
    timeout_ms: u32,
}

impl FallbackQuery<'_> {
    fn run<'s>(
        &self,
        sources: impl Iterator<Item = &'s Source>,
        failures: &mut Vec<String>,
        last_code: &mut &'static str,
        last_source: &mut Option<String>,
        last_status: &mut Option<u16>,
    ) -> Result<SearchOutcome, SearchFailure> {
        let mut first_empty: Option<Value> = None;
        for src in sources {
            match run_single_source(
                self.io,
                src,
                self.query,
                self.max,
                self.scope,
                self.now_unix_secs,
                self.timeout_ms,
            ) {
                Ok(hits) => {
                    let out = json!({"source": src.id, "query": self.query, "results": hits});
                    if out["results"].as_array().is_none_or(Vec::is_empty) {
                        if first_empty.is_none() {
                            first_empty = Some(out);
                        }
                        continue;
                    }
                    write_search_cache(self.io.store(), self.cache_key, &out, self.now_unix_secs);
                    return Ok(SearchOutcome {
                        payload: out,
                        cached: false,
                    });
                }
                Err(err) => {
                    *last_code = err.code;
                    *last_source = Some(src.id.clone());
                    *last_status = err.upstream_status;
                    if !err.can_retry {
                        return Err(SearchFailure {
                            code: err.code,
                            message: err.message,
                            source: last_source.clone(),
                            upstream_status: err.upstream_status,
                        });
                    }
                    failures.push(err.message);
                }
            }
        }
        if let Some(empty_out) = first_empty {
            write_search_cache(
                self.io.store(),
                self.cache_key,
                &empty_out,
                self.now_unix_secs,
            );
            return Ok(SearchOutcome {
                payload: empty_out,
                cached: false,
            });
        }
        Err(SearchFailure {
            code: last_code,
            message: format!("全部搜索源均失败：{}", failures.join("；")),
            source: last_source.clone(),
            upstream_status: *last_status,
        })
    }
}

pub fn execute_search(
    io: &dyn SearchIo,
    settings: &Value,
    args: &Value,
    now_unix_secs: u64,
) -> Result<SearchOutcome, SearchFailure> {
    let query = str_of(args, "query").trim().to_string();
    if query.is_empty() {
        return Err(SearchFailure {
            code: "invalid-input",
            message: "query 不能为空".into(),
            source: None,
            upstream_status: Some(400),
        });
    }
    let max = args
        .get("max_results")
        .or_else(|| args.get("count"))
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, MAX_RESULTS);
    let scope = SearchScope::from_args(args);
    let list = sources(settings);
    if list.is_empty() {
        return Err(SearchFailure {
            code: "unsupported",
            message: "尚未启用任何搜索源，请在「联网搜索与正文抓取」插件设置中启用至少一个搜索源"
                .into(),
            source: None,
            upstream_status: Some(501),
        });
    }

    let mix_sources: Vec<Source> = list.iter().filter(|s| s.mix).cloned().collect();
    let mix_active = mix_sources.len() >= 2;
    let cache_key = search_cache_key(&query, max, &scope, &list, mix_active);
    if let Some(cached) = read_search_cache(io.store(), &cache_key, now_unix_secs) {
        return Ok(SearchOutcome {
            payload: cached,
            cached: true,
        });
    }

    let mut failures: Vec<String> = Vec::new();
    let mut last_code = "internal";
    let mut last_source: Option<String> = None;
    let mut last_status: Option<u16> = None;
    let fallback_timeout = (45_000 / list.len().max(1) as u32).clamp(8_000, 15_000);
    let fallback = FallbackQuery {
        io,
        query: &query,
        max,
        scope: &scope,
        cache_key: &cache_key,
        now_unix_secs,
        timeout_ms: fallback_timeout,
    };

    if mix_active {
        let mix_timeout = (45_000 / mix_sources.len().max(1) as u32).clamp(5_000, 15_000);
        let mut lists: Vec<Vec<Value>> = Vec::new();
        let mut ok_sources: Vec<String> = Vec::new();
        for src in &mix_sources {
            match run_single_source(io, src, &query, max, &scope, now_unix_secs, mix_timeout) {
                Ok(hits) => {
                    ok_sources.push(src.id.clone());
                    lists.push(hits);
                }
                Err(err) => {
                    failures.push(err.message);
                    last_code = err.code;
                    last_source = Some(src.id.clone());
                    last_status = err.upstream_status;
                }
            }
        }
        if !ok_sources.is_empty() {
            let results = mixed_pages(&lists, max as usize);
            let source_label = if ok_sources.len() == 1 {
                ok_sources[0].clone()
            } else {
                format!("mix:{}", ok_sources.join("+"))
            };
            let out = json!({
                "source": source_label,
                "sources": ok_sources,
                "query": query,
                "results": results,
            });
            write_search_cache(io.store(), &cache_key, &out, now_unix_secs);
            return Ok(SearchOutcome {
                payload: out,
                cached: false,
            });
        }
        return fallback.run(
            list.iter().filter(|s| !s.mix),
            &mut failures,
            &mut last_code,
            &mut last_source,
            &mut last_status,
        );
    }

    fallback.run(
        list.iter(),
        &mut failures,
        &mut last_code,
        &mut last_source,
        &mut last_status,
    )
}
