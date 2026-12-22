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

/// 为无 KeyPool 源记录冷却截止时间（自动清理已过期条目）。
pub fn record_source_cooldown(
    store: &dyn Store,
    source_id: &str,
    cooldown_ms: u64,
    now_unix_secs: u64,
) {
    if now_unix_secs == 0 || cooldown_ms == 0 {
        return;
    }
    let mut map = load_cooldowns(store);
    map.retain(|_, v| v.as_u64().is_some_and(|u| u > now_unix_secs));
    let secs = cooldown_ms.div_ceil(1000);
    map.insert(
        source_id.to_string(),
        json!(now_unix_secs.saturating_add(secs)),
    );
    let bytes = serde_json::to_vec(&Value::Object(map)).unwrap_or_default();
    store.write(COOLDOWN_STORAGE_KEY, &bytes);
}

/// 可测试的搜索 I/O 抽象。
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
}

fn run_single_source(
    io: &dyn SearchIo,
    src: &Source,
    query: &str,
    max: u64,
    scope: &SearchScope,
    now_unix_secs: u64,
) -> Result<Vec<Value>, (&'static str, String, bool)> {
    if src.pool.is_none() && is_source_cooling(io.store(), &src.id, now_unix_secs) {
        return Err(("quota-exhausted", format!("{}: 处于冷却期", src.id), true));
    }
    let lease = match &src.pool {
        Some(p) => match io.acquire_key(p) {
            Ok(l) => Some((p.clone(), l)),
            Err((code, _)) if should_fallback_anonymous(src, &code) => {
                if is_source_cooling(io.store(), &src.id, now_unix_secs) {
                    return Err(("quota-exhausted", format!("{}: 处于冷却期", src.id), true));
                }
                None
            }
            Err((_, msg)) => {
                return Err(("quota-exhausted", format!("{}: {msg}", src.id), true));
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
    let report = |status: u16, h: &Value| {
        let (o, r) = search_key_outcome_for(&src.kind, status, retry_after_ms(h));
        if let Some((pool, (key_id, _))) = &lease {
            io.report_key(pool, key_id, o, r);
        } else if o == "rate-limited"
            && let Some(ms) = r
        {
            record_source_cooldown(io.store(), &src.id, ms, now_unix_secs);
        }
    };
    match io.http_json(&method, &url, headers, body.as_ref(), 15_000) {
        Ok((status, h, v)) => {
            let (status, embedded) = effective_search_status(&src.kind, status, &v);
            report(status, &h);
            if status < 400 {
                match parse_search(&src.kind, &v, max as usize) {
                    Ok(mut hits) => {
                        if !scope.is_empty() {
                            hits.retain(|hit| matches_domain_scope(str_of(hit, "url"), scope));
                        }
                        Ok(hits)
                    }
                    Err(msg) => Err(("internal", format!("{}: {msg}", src.id), true)),
                }
            } else {
                let msg = embedded.unwrap_or_else(|| format!("{} 返回 {status}", src.id));
                Err((
                    error_code_for(&src.kind, status),
                    msg,
                    retryable_for(&src.kind, status),
                ))
            }
        }
        Err(msg) => {
            report(503, &Value::Null);
            Err(("internal", format!("{}: {msg}", src.id), true))
        }
    }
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
}

impl FallbackQuery<'_> {
    fn run<'s>(
        &self,
        sources: impl Iterator<Item = &'s Source>,
        failures: &mut Vec<String>,
        last_code: &mut &'static str,
    ) -> Result<SearchOutcome, (&'static str, String)> {
        for src in sources {
            match run_single_source(
                self.io,
                src,
                self.query,
                self.max,
                self.scope,
                self.now_unix_secs,
            ) {
                Ok(hits) => {
                    let out = json!({"source": src.id, "query": self.query, "results": hits});
                    write_search_cache(self.io.store(), self.cache_key, &out, self.now_unix_secs);
                    return Ok(SearchOutcome {
                        payload: out,
                        cached: false,
                    });
                }
                Err((code, msg, can_retry)) => {
                    if !can_retry {
                        return Err((code, msg));
                    }
                    failures.push(msg);
                    *last_code = code;
                }
            }
        }
        Err((
            *last_code,
            format!("全部搜索源均失败：{}", failures.join("；")),
        ))
    }
}

/// 完整执行 `web_search`（含缓存、域名过滤、Mix 融合去重与按状态码冷却）。
pub fn execute_search(
    io: &dyn SearchIo,
    settings: &Value,
    args: &Value,
    now_unix_secs: u64,
) -> Result<SearchOutcome, (&'static str, String)> {
    let query = str_of(args, "query").trim().to_string();
    if query.is_empty() {
        return Err(("invalid-input", "query 不能为空".into()));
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
        return Err((
            "unsupported",
            "尚未启用任何搜索源，请在「联网搜索与正文抓取」插件设置中启用至少一个搜索源".into(),
        ));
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
    let fallback = FallbackQuery {
        io,
        query: &query,
        max,
        scope: &scope,
        cache_key: &cache_key,
        now_unix_secs,
    };

    if mix_active {
        let mut lists: Vec<Vec<Value>> = Vec::new();
        let mut ok_sources: Vec<String> = Vec::new();
        for src in &mix_sources {
            match run_single_source(io, src, &query, max, &scope, now_unix_secs) {
                Ok(hits) => {
                    ok_sources.push(src.id.clone());
                    lists.push(hits);
                }
                Err((code, msg, _)) => {
                    failures.push(msg);
                    last_code = code;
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
        );
    }

    fallback.run(list.iter(), &mut failures, &mut last_code)
}
