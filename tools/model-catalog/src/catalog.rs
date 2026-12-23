//! `tools-model-catalog` 目录缓存刷新、状态查询与批量能力富化引擎。

mod names;
mod pricing;

pub(crate) use pricing::lookup_alias_sibling_pricing;
pub use pricing::{lookup_model_pricing, query_model_prices};

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::keys::{
    AGGREGATOR_CATALOGS, MAJOR_AGGREGATOR_CATALOGS, ResolvedLookupKeys, bare_model_id,
    base_family_from_kin, cmp_version_tuple, explicit_vendor_of, normalize_provider_catalog_key,
    vendor_matches_target, versionless_kin_and_version,
};
use crate::matrix::{OfflineReasoningProfile, is_non_chat_utility_id, offline_reasoning_profile};
use crate::parser::{CompactModelEntry, ModelsDevMatch, ModelsDevReasoning, ParsedCatalog};

#[derive(Debug, Clone)]
struct SiblingRef {
    ver: Vec<u32>,
    is_base_canonical: bool,
    vendor_head: Option<String>,
    model_key: String,
}

type SiblingBucket = Vec<SiblingRef>;
type ProviderSiblingMap = HashMap<String, SiblingBucket>;

/// 预构建 O(1) 辅助索引的目录视图（消除 `enrich_catalog` 中的 O(M * C) 全表扫描）。
#[derive(Debug, Clone, Default)]
pub struct IndexedCatalog {
    pub catalog: ParsedCatalog,
    pub(crate) names: names::NameIndex,
    /// `model_key -> [(prov_key, is_maker)]`（支持跨目录 O(1) 裸键命中）
    by_exact_key: HashMap<String, Vec<(String, bool)>>,
    /// 主流聚合器 `<vendor>/<tail>` 按 `tail` 倒排索引：`tail -> [(agg_prov, vendor, full_key)]`
    agg_by_tail: HashMap<String, Vec<(String, String, String)>>,
    /// 精确同族版本倒排索引：`prov_key -> exact_kin -> [SiblingRef]`
    kin_by_provider: HashMap<String, ProviderSiblingMap>,
    /// 基础家族版本倒排索引：`prov_key -> base_family -> [SiblingRef]`
    base_by_provider: HashMap<String, ProviderSiblingMap>,
}

impl IndexedCatalog {
    /// 加载后一次性构建全部倒排索引。
    pub fn new(catalog: ParsedCatalog) -> Self {
        let mut names = names::NameIndex::default();
        let mut by_exact_key: HashMap<String, Vec<(String, bool)>> = HashMap::new();
        let mut agg_by_tail: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
        let mut kin_by_provider: HashMap<String, ProviderSiblingMap> = HashMap::new();
        let mut base_by_provider: HashMap<String, ProviderSiblingMap> = HashMap::new();

        for (prov_key, models) in &catalog.providers {
            let is_maker = !AGGREGATOR_CATALOGS.contains(&prov_key.as_str());
            let is_major_agg = MAJOR_AGGREGATOR_CATALOGS.contains(&prov_key.as_str());
            let mut kin_map: ProviderSiblingMap = HashMap::new();
            let mut base_map: ProviderSiblingMap = HashMap::new();

            for (model_key, entry) in models {
                if let Some(name) = &entry.name {
                    names.insert(prov_key, model_key, name);
                }
                if !entry.has_metadata() {
                    continue;
                }
                by_exact_key
                    .entry(model_key.clone())
                    .or_default()
                    .push((prov_key.clone(), is_maker));

                if is_major_agg && let Some((head, tail)) = model_key.rsplit_once('/') {
                    agg_by_tail.entry(tail.to_string()).or_default().push((
                        prov_key.clone(),
                        head.to_string(),
                        model_key.clone(),
                    ));
                }

                let k_bare = bare_model_id(model_key);
                let is_media_only = entry
                    .modalities
                    .as_ref()
                    .is_some_and(|m| !m.output.is_empty() && !m.output.iter().any(|o| o == "text"));
                if is_media_only || is_non_chat_utility_id(&k_bare) {
                    continue;
                }
                if let Some((exact_kin, ver)) = versionless_kin_and_version(&k_bare) {
                    let base_fam = base_family_from_kin(&exact_kin);
                    let is_base_canonical = base_fam.is_none();
                    let vendor_head = explicit_vendor_of(model_key);
                    let sref = SiblingRef {
                        ver,
                        is_base_canonical,
                        vendor_head,
                        model_key: model_key.clone(),
                    };
                    kin_map
                        .entry(exact_kin.clone())
                        .or_default()
                        .push(sref.clone());
                    let base_key = base_fam.unwrap_or(exact_kin);
                    base_map.entry(base_key).or_default().push(sref);
                }
            }
            if !kin_map.is_empty() {
                kin_by_provider.insert(prov_key.clone(), kin_map);
            }
            if !base_map.is_empty() {
                base_by_provider.insert(prov_key.clone(), base_map);
            }
        }

        Self {
            catalog,
            names,
            by_exact_key,
            agg_by_tail,
            kin_by_provider,
            base_by_provider,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.catalog.providers.is_empty()
    }
}

/// 默认目录 URL。
pub const MODELS_DEV_URL: &str = "https://models.dev/api.json";
/// 默认 Fresh TTL（1 小时；配合 ETag `If-None-Match` 条件请求，未变更时仅返回极轻量的 `304 Not Modified`）。
pub const DEFAULT_TTL_SECS: u64 = 60 * 60;
/// 已填充目录后强制刷新的最小间隔（5 分钟）。
pub const FORCE_MIN_INTERVAL_SECS: u64 = 5 * 60;
/// 远端抓取默认超时（毫秒）。
pub const FETCH_TIMEOUT_MS: u32 = 25_000;

const META_STORAGE_KEY: &str = "catalog_meta_v1";
const INDEX_STORAGE_KEY: &str = "catalog_index_v1";
const META_SCHEMA_VERSION: u32 = 3;

/// `models.dev` 流式拉取结果。
#[derive(Debug, Clone)]
pub enum HttpStreamOutcome {
    /// 上游返回 `304 Not Modified`。
    NotModified {
        etag: Option<String>,
        date_secs: Option<u64>,
    },
    /// 上游返回 `200 OK` 并已流式解析完成紧凑索引。
    Catalog {
        etag: Option<String>,
        date_secs: Option<u64>,
        catalog: ParsedCatalog,
    },
}

/// 目录网络与隔离存储 I/O 抽象（Wasm 走宿主导入，原生单测走内存桩）。
pub trait CatalogIo {
    /// 流式拉取 `https://models.dev/api.json`（支持 `If-None-Match`）。
    fn fetch_models_dev_stream(
        &self,
        etag: Option<&str>,
        timeout_ms: u32,
    ) -> Result<HttpStreamOutcome, PluginError>;

    /// 读取插件隔离存储原始字节。
    fn storage_read(&self, key: &str) -> Option<Vec<u8>>;

    /// 写入插件隔离存储原始字节。
    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), PluginError>;
}

/// 持久化目录元信息（轻量级 JSON，状态检查无需加载全量索引）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CatalogMeta {
    pub fetched_at: u64,
    pub etag: Option<String>,
    pub last_attempt_at: u64,
    pub last_error: Option<String>,
    pub provider_count: usize,
    pub model_count: usize,
    pub reasoning_count: usize,
    pub limit_count: usize,
}

impl CatalogMeta {
    pub fn populated(&self) -> bool {
        self.provider_count > 0 && self.model_count > 0
    }

    fn clear_index_stats(&mut self) {
        self.fetched_at = 0;
        self.etag = None;
        self.provider_count = 0;
        self.model_count = 0;
        self.reasoning_count = 0;
        self.limit_count = 0;
    }

    pub fn is_stale(&self, now: u64, ttl_secs: u64) -> bool {
        if !self.populated() || self.fetched_at == 0 {
            return true;
        }
        now > 0 && now.saturating_sub(self.fetched_at) >= ttl_secs
    }

    pub fn source_status(&self, now: u64, ttl_secs: u64) -> &'static str {
        if !self.populated() {
            if self.last_error.is_some() {
                "error"
            } else {
                "empty"
            }
        } else if self.is_stale(now, ttl_secs) {
            "stale"
        } else {
            "ready"
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "schema_version": META_SCHEMA_VERSION,
            "fetched_at": self.fetched_at,
            "etag": self.etag,
            "last_attempt_at": self.last_attempt_at,
            "last_error": self.last_error,
            "provider_count": self.provider_count,
            "model_count": self.model_count,
            "reasoning_count": self.reasoning_count,
            "limit_count": self.limit_count,
        })
    }

    fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let version = obj.get("schema_version")?.as_u64()?;
        if !(1..=u64::from(META_SCHEMA_VERSION)).contains(&version) {
            return None;
        }
        // 旧索引没有名称。保留离线能力数据，但下次刷新不发送旧 ETag，避免 304 永久跳过迁移。
        let current = version == u64::from(META_SCHEMA_VERSION);
        Some(Self {
            fetched_at: obj
                .get("fetched_at")
                .filter(|_| current)
                .and_then(Value::as_u64)
                .unwrap_or(0),
            etag: obj
                .get("etag")
                .filter(|_| current)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            last_attempt_at: obj
                .get("last_attempt_at")
                .filter(|_| current)
                .and_then(Value::as_u64)
                .unwrap_or(0),
            last_error: obj
                .get("last_error")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            provider_count: obj
                .get("provider_count")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            model_count: obj.get("model_count").and_then(Value::as_u64).unwrap_or(0) as usize,
            reasoning_count: obj
                .get("reasoning_count")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            limit_count: obj.get("limit_count").and_then(Value::as_u64).unwrap_or(0) as usize,
        })
    }
}

/// 从存储读取目录元信息（缺省或损坏时返回空元信息）。
pub fn load_meta(io: &dyn CatalogIo) -> CatalogMeta {
    io.storage_read(META_STORAGE_KEY)
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| CatalogMeta::from_json(&v))
        .unwrap_or_default()
}

fn save_meta(io: &dyn CatalogIo, meta: &CatalogMeta) -> Result<(), PluginError> {
    let bytes = serde_json::to_vec(&meta.to_json())
        .map_err(|e| PluginError::internal(format!("序列化目录元信息失败：{e}")))?;
    io.storage_write(META_STORAGE_KEY, &bytes)
}

fn has_catalog_index(io: &dyn CatalogIo) -> bool {
    io.storage_read(INDEX_STORAGE_KEY)
        .is_some_and(|raw| !raw.is_empty())
}

pub fn load_catalog(io: &dyn CatalogIo) -> Option<ParsedCatalog> {
    io.storage_read(INDEX_STORAGE_KEY)
        .and_then(|raw| ParsedCatalog::decode_storage_bytes(&raw))
}

/// 将已解析好的目录索引与时间戳直接写入存储（主要供测试夹具或预设加载使用）。
pub fn save_catalog_snapshot(
    io: &dyn CatalogIo,
    catalog: &ParsedCatalog,
    fetched_at: u64,
    etag: Option<String>,
) -> Result<CatalogMeta, PluginError> {
    let (provider_count, model_count, reasoning_count, limit_count) = catalog.counts();
    let encoded = catalog.encode_storage_bytes();
    io.storage_write(INDEX_STORAGE_KEY, &encoded)?;
    let meta = CatalogMeta {
        fetched_at,
        etag,
        last_attempt_at: fetched_at,
        last_error: None,
        provider_count,
        model_count,
        reasoning_count,
        limit_count,
    };
    save_meta(io, &meta)?;
    Ok(meta)
}

/// 从插件配置中解析有效 Fresh TTL（秒）。
pub fn effective_ttl_secs(settings: &Value) -> u64 {
    settings
        .get("ttl_secs")
        .and_then(Value::as_u64)
        .filter(|&v| v >= 60)
        .unwrap_or(DEFAULT_TTL_SECS)
}

/// 查询当前缓存状态（`model-catalog-status`）。
pub fn catalog_status(io: &dyn CatalogIo, call: &Value, settings: &Value) -> Value {
    let now = call
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let ttl = effective_ttl_secs(settings);
    let mut meta = load_meta(io);
    if meta.populated() && !has_catalog_index(io) {
        meta.clear_index_stats();
    }
    let stale = meta.is_stale(now, ttl);
    let source_status = meta.source_status(now, ttl);
    json!({
        "source": "models.dev",
        "source_status": source_status,
        "populated": meta.populated(),
        "provider_count": meta.provider_count,
        "model_count": meta.model_count,
        "reasoning_count": meta.reasoning_count,
        "limit_count": meta.limit_count,
        "fetched_at": meta.fetched_at,
        "ttl_secs": ttl,
        "stale": stale,
        "etag": meta.etag,
        "last_error": meta.last_error,
        "last_attempt_at": meta.last_attempt_at,
    })
}

fn should_refresh(meta: &CatalogMeta, now: u64, ttl: u64, force: bool, ignore_min: bool) -> bool {
    if !meta.populated() || meta.fetched_at == 0 {
        if !ignore_min && now > 0 && meta.last_attempt_at > 0 {
            return now.saturating_sub(meta.last_attempt_at) >= FORCE_MIN_INTERVAL_SECS;
        }
        return true;
    }
    if now == 0 {
        return force;
    }
    let last_check = meta.fetched_at.max(meta.last_attempt_at);
    if force {
        ignore_min || now.saturating_sub(last_check) >= FORCE_MIN_INTERVAL_SECS
    } else {
        if now.saturating_sub(meta.fetched_at) < ttl {
            return false;
        }
        // 上游刚失败且仍在最小冷却窗口内时暂缓自动重试，避免高频轮询撞击上游
        ignore_min
            || meta.last_attempt_at <= meta.fetched_at
            || now.saturating_sub(meta.last_attempt_at) >= FORCE_MIN_INTERVAL_SECS
    }
}

/// 流式拉取并刷新 `models.dev/api.json` 目录索引（`model-catalog-refresh`）。
pub fn refresh_catalog(
    io: &dyn CatalogIo,
    call: &Value,
    settings: &Value,
) -> Result<Value, PluginError> {
    let has_force_param = call.get("force").is_some();
    let now = call
        .get("now_unix_secs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // 声明式 UI 按钮触发时不带 `force` 与 `now_unix_secs`，视为用户手动立即同步。
    let manual_ui_click = !has_force_param && call.get("now_unix_secs").is_none();
    let force = call
        .get("force")
        .and_then(Value::as_bool)
        .unwrap_or(manual_ui_click);
    let ignore_min = call
        .get("ignore_min_interval")
        .and_then(Value::as_bool)
        .unwrap_or(manual_ui_click);
    let ttl = effective_ttl_secs(settings);
    let mut meta = load_meta(io);
    if meta.populated() && !has_catalog_index(io) {
        meta.clear_index_stats();
    }

    if !should_refresh(&meta, now, ttl, force, ignore_min) {
        return Ok(json!({
            "ok": true,
            "refreshed": false,
            "skipped": true,
            "not_modified": false,
            "source": "models.dev",
            "source_status": meta.source_status(now, ttl),
            "provider_count": meta.provider_count,
            "model_count": meta.model_count,
            "reasoning_count": meta.reasoning_count,
            "limit_count": meta.limit_count,
            "fetched_at": meta.fetched_at,
            "etag": meta.etag,
        }));
    }

    let req_etag = if meta.populated() {
        meta.etag.as_deref()
    } else {
        None
    };

    let apply_catalog = |meta: &mut CatalogMeta,
                         etag: Option<String>,
                         date_secs: Option<u64>,
                         catalog: ParsedCatalog|
     -> Result<Value, PluginError> {
        let (prov_cnt, model_cnt, _, _) = catalog.counts();
        if prov_cnt == 0 || model_cnt == 0 {
            let err = PluginError::internal("models.dev 返回空模型目录，已保留旧缓存");
            meta.last_attempt_at = if now > 0 {
                now
            } else {
                date_secs.unwrap_or(meta.last_attempt_at)
            };
            meta.last_error = Some(err.message.clone());
            let _ = save_meta(io, meta);
            return Err(err);
        }
        let eff_now = if now > 0 { now } else { date_secs.unwrap_or(1) };
        let next_meta = save_catalog_snapshot(io, &catalog, eff_now, etag)?;
        Ok(json!({
            "ok": true,
            "refreshed": true,
            "skipped": false,
            "not_modified": false,
            "source": "models.dev",
            "source_status": next_meta.source_status(eff_now, ttl),
            "provider_count": next_meta.provider_count,
            "model_count": next_meta.model_count,
            "reasoning_count": next_meta.reasoning_count,
            "limit_count": next_meta.limit_count,
            "fetched_at": next_meta.fetched_at,
            "etag": next_meta.etag,
        }))
    };

    match io.fetch_models_dev_stream(req_etag, FETCH_TIMEOUT_MS) {
        Ok(HttpStreamOutcome::NotModified { etag, date_secs }) => {
            if !meta.populated() || !has_catalog_index(io) {
                meta.clear_index_stats();
                return match io.fetch_models_dev_stream(None, FETCH_TIMEOUT_MS) {
                    Ok(HttpStreamOutcome::Catalog {
                        etag,
                        date_secs,
                        catalog,
                    }) => apply_catalog(&mut meta, etag, date_secs, catalog),
                    Ok(HttpStreamOutcome::NotModified { date_secs, .. }) => {
                        let err = PluginError::internal("models.dev 返回 304 但本地目录索引缺失");
                        meta.last_attempt_at = if now > 0 {
                            now
                        } else {
                            date_secs.unwrap_or(meta.last_attempt_at)
                        };
                        meta.last_error = Some(err.message.clone());
                        let _ = save_meta(io, &meta);
                        Err(err)
                    }
                    Err(e) => {
                        meta.last_attempt_at = now;
                        meta.last_error = Some(e.message.clone());
                        let _ = save_meta(io, &meta);
                        Err(e)
                    }
                };
            }
            let eff_now = if now > 0 {
                now
            } else {
                date_secs.unwrap_or(meta.fetched_at)
            };
            meta.fetched_at = eff_now;
            meta.last_attempt_at = eff_now;
            if let Some(tag) = etag.filter(|s| !s.trim().is_empty()) {
                meta.etag = Some(tag);
            }
            meta.last_error = None;
            save_meta(io, &meta)?;
            Ok(json!({
                "ok": true,
                "refreshed": false,
                "skipped": false,
                "not_modified": true,
                "source": "models.dev",
                "source_status": meta.source_status(eff_now, ttl),
                "provider_count": meta.provider_count,
                "model_count": meta.model_count,
                "reasoning_count": meta.reasoning_count,
                "limit_count": meta.limit_count,
                "fetched_at": meta.fetched_at,
                "etag": meta.etag,
            }))
        }
        Ok(HttpStreamOutcome::Catalog {
            etag,
            date_secs,
            catalog,
        }) => apply_catalog(&mut meta, etag, date_secs, catalog),
        Err(e) => {
            meta.last_attempt_at = now;
            meta.last_error = Some(e.message.clone());
            let _ = save_meta(io, &meta);
            Err(e)
        }
    }
}

fn find_model_entry<'a>(
    models: &'a BTreeMap<String, CompactModelEntry>,
    keys: &ResolvedLookupKeys,
    allow_full_lower: bool,
) -> Option<&'a CompactModelEntry> {
    if allow_full_lower && let Some(found) = models.get(&keys.full_lower) {
        return Some(found);
    }
    let ev = keys.explicit_vendor.as_deref();
    if let Some(v) = ev {
        for cand in &keys.cands {
            if let Some(found) = models.get(&format!("{v}/{cand}")) {
                return Some(found);
            }
        }
    }
    for cand in &keys.cands {
        if let Some(found) = models.get(cand) {
            return Some(found);
        }
    }
    None
}

/// 精确目录推理查找（maker -> provider -> 跨目录裸键 -> 主流聚合器尾部键），不含同族启发式回退。
pub(crate) fn lookup_exact_reasoning_entry(
    indexed: &IndexedCatalog,
    provider_id: &str,
    keys: &ResolvedLookupKeys,
) -> Option<ModelsDevMatch> {
    let catalog = &indexed.catalog;
    if catalog.providers.is_empty() {
        return None;
    }

    // Priority 1: Maker / explicit-vendor catalog(s)
    for cat_key in &keys.vendor_keys {
        if let Some(models) = catalog.providers.get(cat_key)
            && let Some(found) = find_model_entry(models, keys, false)
            && let Some(ref r) = found.reasoning
        {
            return Some(r.to_match());
        }
    }

    // Priority 2: Provider-specific catalog with right-to-left suffix stripping
    for prov_key in normalize_provider_catalog_key(provider_id) {
        if let Some(models) = catalog.providers.get(&prov_key)
            && let Some(found) = find_model_entry(models, keys, true)
            && let Some(ref r) = found.reasoning
        {
            return Some(r.to_match());
        }
    }

    let is_known_non_reasoning = matches!(
        offline_reasoning_profile(&keys.bare),
        Some(OfflineReasoningProfile::NonReasoning)
    );

    // Priority 3: Cross-catalog exact global fallback (O(1) via pre-built `by_exact_key` & `agg_by_tail`)
    if !is_known_non_reasoning {
        let mut best_bare: Option<((bool, usize), &ModelsDevReasoning)> = None;
        for cand in &keys.cands {
            if let Some(hits) = indexed.by_exact_key.get(cand) {
                for (prov_key, is_maker_catalog) in hits {
                    if let Some(entry) = catalog.providers.get(prov_key).and_then(|m| m.get(cand))
                        && let Some(ref r @ ModelsDevReasoning::Effort { ref values }) =
                            entry.reasoning
                        && !values.is_empty()
                    {
                        let rank = (*is_maker_catalog, values.len());
                        if best_bare
                            .as_ref()
                            .is_none_or(|(best_rank, _)| rank > *best_rank)
                        {
                            best_bare = Some((rank, r));
                        }
                    }
                }
            }
        }
        if let Some((_, r)) = best_bare {
            return Some(r.to_match());
        }

        let explicit_vendor = keys.explicit_vendor.as_deref();
        let mut best_agg: Option<((bool, usize), &ModelsDevReasoning)> = None;
        for cand in &keys.cands {
            if let Some(hits) = indexed.agg_by_tail.get(cand) {
                for (agg_prov, head, full_key) in hits {
                    let Some(entry) = catalog
                        .providers
                        .get(agg_prov)
                        .and_then(|m| m.get(full_key))
                    else {
                        continue;
                    };
                    let Some(ref r @ ModelsDevReasoning::Effort { ref values }) = entry.reasoning
                    else {
                        continue;
                    };
                    if values.is_empty() {
                        continue;
                    }
                    let vendor_match = explicit_vendor.is_some_and(|ev| head == ev);
                    let rank = (vendor_match, values.len());
                    if best_agg
                        .as_ref()
                        .is_none_or(|(best_rank, _)| rank > *best_rank)
                    {
                        best_agg = Some((rank, r));
                    }
                }
            }
        }
        if let Some((_, r)) = best_agg {
            return Some(r.to_match());
        }
    }

    None
}

fn ordered_sibling_catalogs(
    provider_id: &str,
    keys: &ResolvedLookupKeys,
) -> Vec<(String, u8, bool)> {
    let mut out: Vec<(String, u8, bool)> = Vec::new();
    let mut push = |key: String, prio: u8| {
        if !key.is_empty() && !out.iter().any(|(existing, _, _)| existing == &key) {
            let is_agg_cat = AGGREGATOR_CATALOGS.contains(&key.as_str());
            out.push((key, prio, is_agg_cat));
        }
    };
    for cat_key in &keys.vendor_keys {
        push(cat_key.clone(), 3);
    }
    for prov_key in normalize_provider_catalog_key(provider_id) {
        push(prov_key, 2);
    }
    for &agg_key in MAJOR_AGGREGATOR_CATALOGS {
        push(agg_key.to_string(), 1);
    }
    out
}

fn reasoning_effort_count(r: &ModelsDevReasoning) -> usize {
    match r.to_match() {
        ModelsDevMatch::Reasoning { efforts } => efforts.len(),
        ModelsDevMatch::Disabled => 0,
    }
}

#[derive(Clone, Copy)]
struct SiblingRank<'a> {
    tier: u8,
    ver: &'a [u32],
    prio: u8,
    extra: usize,
}

impl SiblingRank<'_> {
    fn beats(&self, other: &SiblingRank<'_>) -> bool {
        self.tier
            .cmp(&other.tier)
            .then_with(|| cmp_version_tuple(self.ver, other.ver))
            .then_with(|| self.prio.cmp(&other.prio))
            .then_with(|| self.extra.cmp(&other.extra))
            == Ordering::Greater
    }
}

struct SiblingPickContext<'a> {
    models: &'a BTreeMap<String, CompactModelEntry>,
    same_major_only: bool,
    want_major: u32,
    is_agg_cat: bool,
    keys: &'a ResolvedLookupKeys,
    prio: u8,
}

fn pick_sibling_candidate<'a>(
    cand: &'a SiblingRef,
    tier: u8,
    ctx: &SiblingPickContext<'a>,
) -> Option<(SiblingRank<'a>, &'a ModelsDevReasoning)> {
    if ctx.same_major_only && cand.ver.first().copied().unwrap_or(0) != ctx.want_major {
        return None;
    }
    if (ctx.is_agg_cat || cand.vendor_head.is_some())
        && !vendor_matches_target(cand.vendor_head.as_deref(), ctx.keys)
    {
        return None;
    }
    let reasoning = ctx
        .models
        .get(&cand.model_key)
        .and_then(|e| e.reasoning.as_ref())
        .filter(|r| r.is_inheritable_kin() || matches!(r, ModelsDevReasoning::Disabled))?;
    let rank = SiblingRank {
        tier,
        ver: cand.ver.as_slice(),
        prio: ctx.prio,
        extra: reasoning_effort_count(reasoning),
    };
    Some((rank, reasoning))
}

/// 同家族兄弟模型推理档位启发式查找。
///
/// 优先顺序：精确同族（如 `deepseek-v-flash`）> 规范基础家族（如 `deepseek-v`）> 更老版本变体；
/// 版本只向前继承（`cand_ver <= want_ver`），并严格隔离厂商命名空间与非对话/已知非推理模型。
/// 显式禁用推理（`Disabled`）的兄弟条目同样参与排序：若最高优先级兄弟为 `Disabled`，
/// 直接返回 `Some(ModelsDevMatch::Disabled)` 阻断向更低层级变体或更老版本回退，杜绝假阳性。
pub(crate) fn lookup_sibling_reasoning(
    indexed: &IndexedCatalog,
    provider_id: &str,
    keys: &ResolvedLookupKeys,
    same_major_only: bool,
) -> Option<ModelsDevMatch> {
    let catalog = &indexed.catalog;
    if catalog.providers.is_empty() || is_non_chat_utility_id(&keys.bare) {
        return None;
    }
    if matches!(
        offline_reasoning_profile(&keys.bare),
        Some(OfflineReasoningProfile::NonReasoning)
    ) {
        return None;
    }
    let (want_kin, want_ver) = versionless_kin_and_version(&keys.bare)?;
    let want_base = base_family_from_kin(&want_kin).unwrap_or_else(|| want_kin.clone());
    let want_major = want_ver.first().copied().unwrap_or(0);
    let allow_base_fallback = keys.explicit_vendor.is_some() || !keys.vendor_keys.is_empty();

    let catalogs = ordered_sibling_catalogs(provider_id, keys);
    let mut best: Option<(SiblingRank<'_>, &ModelsDevReasoning)> = None;

    for (prov_key, prio, is_agg_cat) in &catalogs {
        let Some(models) = catalog.providers.get(prov_key) else {
            continue;
        };

        let ctx = SiblingPickContext {
            models,
            same_major_only,
            want_major,
            is_agg_cat: *is_agg_cat,
            keys,
            prio: *prio,
        };

        // Tier 1: 精确同族键（如 `deepseek-v-flash`、`claude-sonnet`、`gpt-sol`）
        if let Some(bucket) = indexed
            .kin_by_provider
            .get(prov_key)
            .and_then(|m| m.get(&want_kin))
        {
            for cand in bucket {
                if cmp_version_tuple(&cand.ver, &want_ver) == Ordering::Greater {
                    continue;
                }
                if let Some(pair) = pick_sibling_candidate(cand, 2, &ctx)
                    && best.as_ref().is_none_or(|(b, _)| pair.0.beats(b))
                {
                    best = Some(pair);
                }
            }
        }

        // Tier 2: 基础家族回退（如 `deepseek-v4.1-flash` -> `deepseek-v4` / `deepseek-v3.2`）
        if allow_base_fallback
            && let Some(bucket) = indexed
                .base_by_provider
                .get(prov_key)
                .and_then(|m| m.get(&want_base))
        {
            for cand in bucket {
                let cmp = cmp_version_tuple(&cand.ver, &want_ver);
                if cmp == Ordering::Greater {
                    continue;
                }
                let tier = if cand.is_base_canonical {
                    1u8
                } else if cmp == Ordering::Less {
                    0u8
                } else {
                    continue;
                };
                if let Some(pair) = pick_sibling_candidate(cand, tier, &ctx)
                    && best.as_ref().is_none_or(|(b, _)| pair.0.beats(b))
                {
                    best = Some(pair);
                }
            }
        }
    }

    best.map(|(_, reasoning)| reasoning.to_match())
}

fn conservative_sibling_metadata(entry: &CompactModelEntry) -> Option<CompactModelEntry> {
    let modalities = entry.modalities.as_ref().and_then(|m| {
        let valid_chat = m.output.is_empty() || m.output.iter().any(|o| o == "text");
        valid_chat.then(|| m.clone())
    });
    let out = CompactModelEntry {
        name: None,
        reasoning: None,
        limit: entry.limit.clone(),
        modalities,
        pricing: None,
        release_date: None,
        tool_call: entry.tool_call,
        attachment: entry.attachment,
    };
    out.is_useful().then_some(out)
}

fn metadata_richness(entry: &CompactModelEntry) -> usize {
    let lim_score = match &entry.limit {
        Some(l) if l.context.is_some() && l.output.is_some() => 4,
        Some(_) => 2,
        None => 0,
    };
    lim_score
        + usize::from(entry.modalities.is_some())
        + usize::from(entry.tool_call.is_some())
        + usize::from(entry.attachment.is_some())
}

/// 同家族兄弟模型保守元数据启发式查找（仅继承 `limit`、文本模态、`tool_call` 与 `attachment`，绝不继承价格或发布日期）。
pub(crate) fn lookup_sibling_metadata(
    indexed: &IndexedCatalog,
    provider_id: &str,
    keys: &ResolvedLookupKeys,
) -> Option<CompactModelEntry> {
    let catalog = &indexed.catalog;
    if catalog.providers.is_empty() || is_non_chat_utility_id(&keys.bare) {
        return None;
    }
    let (want_kin, want_ver) = versionless_kin_and_version(&keys.bare)?;
    let want_base = base_family_from_kin(&want_kin).unwrap_or_else(|| want_kin.clone());
    let want_major = want_ver.first().copied().unwrap_or(0);
    let allow_base_fallback = keys.explicit_vendor.is_some() || !keys.vendor_keys.is_empty();

    let catalogs = ordered_sibling_catalogs(provider_id, keys);
    let mut best: Option<(SiblingRank<'_>, CompactModelEntry)> = None;

    for (prov_key, prio, is_agg_cat) in &catalogs {
        let Some(models) = catalog.providers.get(prov_key) else {
            continue;
        };

        if let Some(bucket) = indexed
            .kin_by_provider
            .get(prov_key)
            .and_then(|m| m.get(&want_kin))
        {
            for cand in bucket {
                if cmp_version_tuple(&cand.ver, &want_ver) == Ordering::Greater {
                    continue;
                }
                if (*is_agg_cat || cand.vendor_head.is_some())
                    && !vendor_matches_target(cand.vendor_head.as_deref(), keys)
                {
                    continue;
                }
                let Some(meta) = models
                    .get(&cand.model_key)
                    .and_then(conservative_sibling_metadata)
                else {
                    continue;
                };
                let same_maj_bonus = u8::from(cand.ver.first().copied().unwrap_or(0) == want_major);
                let rank = SiblingRank {
                    tier: 4 + same_maj_bonus,
                    ver: cand.ver.as_slice(),
                    prio: *prio,
                    extra: metadata_richness(&meta),
                };
                if best.as_ref().is_none_or(|(b, _)| rank.beats(b)) {
                    best = Some((rank, meta));
                }
            }
        }

        if allow_base_fallback
            && let Some(bucket) = indexed
                .base_by_provider
                .get(prov_key)
                .and_then(|m| m.get(&want_base))
        {
            for cand in bucket {
                let cmp = cmp_version_tuple(&cand.ver, &want_ver);
                if cmp == Ordering::Greater {
                    continue;
                }
                let base_tier = if cand.is_base_canonical {
                    2u8
                } else if cmp == Ordering::Less {
                    0u8
                } else {
                    continue;
                };
                if (*is_agg_cat || cand.vendor_head.is_some())
                    && !vendor_matches_target(cand.vendor_head.as_deref(), keys)
                {
                    continue;
                }
                let Some(meta) = models
                    .get(&cand.model_key)
                    .and_then(conservative_sibling_metadata)
                else {
                    continue;
                };
                let same_maj_bonus = u8::from(cand.ver.first().copied().unwrap_or(0) == want_major);
                let rank = SiblingRank {
                    tier: base_tier + same_maj_bonus,
                    ver: cand.ver.as_slice(),
                    prio: *prio,
                    extra: metadata_richness(&meta),
                };
                if best.as_ref().is_none_or(|(b, _)| rank.beats(b)) {
                    best = Some((rank, meta));
                }
            }
        }
    }

    best.map(|(_, meta)| meta)
}

fn merge_catalog_entry(acc: &mut Option<CompactModelEntry>, entry: &CompactModelEntry) {
    if !entry.has_metadata() {
        return;
    }
    match acc {
        Some(dst) => {
            if dst.limit.is_none() {
                dst.limit = entry.limit.clone();
            } else if let (Some(dl), Some(sl)) = (&mut dst.limit, &entry.limit) {
                if dl.context.is_none() {
                    dl.context = sl.context;
                }
                if dl.output.is_none() {
                    dl.output = sl.output;
                }
                if let (Some(c), Some(o)) = (dl.context, dl.output)
                    && o > c
                {
                    dl.output = Some(c);
                }
            }
            if dst.modalities.is_none() {
                dst.modalities = entry.modalities.clone();
            }
            if dst.pricing.is_none() {
                dst.pricing = entry.pricing.clone();
            }
            if dst.release_date.is_none() {
                dst.release_date = entry.release_date.clone();
            }
            if dst.tool_call.is_none() {
                dst.tool_call = entry.tool_call;
            }
            if dst.attachment.is_none() {
                dst.attachment = entry.attachment;
            }
        }
        None => *acc = Some(entry.clone()),
    }
}

pub(crate) fn lookup_catalog_metadata(
    indexed: &IndexedCatalog,
    provider_id: &str,
    keys: &ResolvedLookupKeys,
) -> Option<CompactModelEntry> {
    let catalog = &indexed.catalog;
    if catalog.providers.is_empty() {
        return None;
    }

    let mut acc: Option<CompactModelEntry> = None;

    for cat_key in &keys.vendor_keys {
        if let Some(models) = catalog.providers.get(cat_key)
            && let Some(found) = find_model_entry(models, keys, false)
        {
            merge_catalog_entry(&mut acc, found);
        }
    }
    for prov_key in normalize_provider_catalog_key(provider_id) {
        if let Some(models) = catalog.providers.get(&prov_key)
            && let Some(found) = find_model_entry(models, keys, true)
        {
            merge_catalog_entry(&mut acc, found);
        }
    }

    let mut agg_matches: Vec<&CompactModelEntry> = Vec::new();
    for cand in &keys.cands {
        if let Some(hits) = indexed.by_exact_key.get(cand) {
            for (prov_key, is_maker) in hits {
                if let Some(found) = catalog.providers.get(prov_key).and_then(|m| m.get(cand)) {
                    if *is_maker {
                        merge_catalog_entry(&mut acc, found);
                    } else {
                        agg_matches.push(found);
                    }
                }
            }
        }
    }
    for found in agg_matches {
        merge_catalog_entry(&mut acc, found);
    }

    if acc.is_none() {
        let explicit_vendor = keys.explicit_vendor.as_deref();
        for cand in &keys.cands {
            if let Some(hits) = indexed.agg_by_tail.get(cand) {
                for (agg_prov, head, full_key) in hits {
                    if explicit_vendor.is_none_or(|ev| head == ev)
                        && let Some(found) = catalog
                            .providers
                            .get(agg_prov)
                            .and_then(|m| m.get(full_key))
                    {
                        merge_catalog_entry(&mut acc, found);
                    }
                }
            }
        }
    }

    acc
}
