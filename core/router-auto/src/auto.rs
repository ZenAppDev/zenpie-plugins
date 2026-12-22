//! 自动组合多个供应商的同名模型（`auto/<model>` 派生路由组）。
//!
//! 目录由插件自己通过 `bus-invoke("provider:<plugin>", "models")` 拉取，缓存于宿主易失键
//! [`CATALOG_KEY`]；派生组仅在运行时合并进 settings，**不落盘**，用户路由与别名永远优先。
//!
//! 与宿主 `provider_models` 管线的差异（使用限制）：
//! - bus 路径不做 OAuth 刷新与代理上下文注入，OAuth 类供应商 token 过期时可能拉取失败：
//!   该来源记录错误并保留旧缓存，不影响其它来源；
//! - 协议由插件侧归一化（模型条目 `protocols` → 来源 `protocols` → `openai_chat`），不含宿主
//!   `normalize_provider_models` 的限额、定价、推理档位等富化字段；
//! - 目录按 `refresh_secs` 缓存，过期才重新请求上游，失败同样按 TTL 节流。

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use router_shared::affinity::StorageBackend;
use router_shared::{is_passthrough_only_protocol, normalize_protocol};

/// 目录缓存键（易失内存，不写盘）。
pub const CATALOG_KEY: &str = "mem.auto.catalog.v1";
/// 派生组模型 ID 的默认前缀。
pub const DEFAULT_PREFIX: &str = "auto/";
/// 目录缓存默认有效期（秒）。
pub const DEFAULT_REFRESH_SECS: u64 = 300;

/// 一个目录来源：某个 provider 插件里的一个供应商 + 其 KeyPool。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub plugin: String,
    pub provider: String,
    pub pool: String,
    /// 模型条目未声明协议时的回退协议列表（已归一化）。
    pub protocols: Vec<String>,
}

impl Source {
    /// 缓存键：`plugin/provider/pool`。
    pub fn key(&self) -> String {
        format!("{}/{}/{}", self.plugin, self.provider, self.pool)
    }

    /// 供应商身份（`min_providers` 按它去重，同供应商多 KeyPool 不算多供应商）。
    fn identity(&self) -> String {
        format!("{}/{}", self.plugin, self.provider)
    }
}

/// `auto_groups` 配置。
#[derive(Debug, Clone)]
pub struct AutoConfig {
    pub enabled: bool,
    pub prefix: String,
    pub min_providers: usize,
    pub include_single: bool,
    pub strategy: String,
    pub refresh_secs: u64,
    pub sources: Vec<Source>,
    /// 异名模型归并表：`别名 → 规范模型 ID`（默认不做任何归一化，避免误并不同模型）。
    pub same_as: BTreeMap<String, String>,
    /// 不派生的组名或模型 ID。
    pub disabled: Vec<String>,
}

impl AutoConfig {
    pub fn from_settings(settings: &Value) -> Self {
        let v = settings.get("auto_groups").cloned().unwrap_or(Value::Null);
        let sources = v
            .get("sources")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| {
                        let plugin = s.get("plugin")?.as_str()?.trim().to_string();
                        let provider = s.get("provider")?.as_str()?.trim().to_string();
                        if plugin.is_empty() || provider.is_empty() {
                            return None;
                        }
                        if s.get("enabled").and_then(Value::as_bool) == Some(false) {
                            return None;
                        }
                        Some(Source {
                            plugin,
                            provider,
                            pool: s
                                .get("pool")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .trim()
                                .to_string(),
                            protocols: normalize_protocols(s.get("protocols")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            prefix: v
                .get("prefix")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(DEFAULT_PREFIX)
                .to_string(),
            min_providers: v
                .get("min_providers")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .max(1) as usize,
            include_single: v
                .get("include_single")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            strategy: v
                .get("strategy")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("failover")
                .to_string(),
            refresh_secs: v
                .get("refresh_secs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_REFRESH_SECS),
            sources,
            same_as: v
                .get("same_as")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, val)| {
                            Some((k.trim().to_string(), val.as_str()?.trim().to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            disabled: v
                .get("disabled")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// 去掉派生组名前缀；非派生组名返回 `None`。
    fn strip<'a>(&self, name: &'a str) -> Option<&'a str> {
        name.strip_prefix(self.prefix.as_str())
            .filter(|s| !s.is_empty())
    }

    fn wanted_key<'a>(&self, settings: &'a Value, ctx: &'a Value) -> Option<&'a str> {
        if ctx.get("default_only").and_then(Value::as_bool) == Some(true) {
            return settings
                .get("default_route")
                .and_then(Value::as_str)
                .and_then(|def| self.strip(def));
        }
        let model = ctx.get("model").and_then(Value::as_str).unwrap_or_default();
        if let Some(key) = self.strip(model) {
            return Some(key);
        }
        if let Some(key) = settings
            .get("aliases")
            .and_then(Value::as_object)
            .and_then(|m| m.get(model))
            .and_then(Value::as_str)
            .and_then(|target| self.strip(target))
        {
            return Some(key);
        }
        let exact_only = ctx
            .get("exact_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !exact_only && !exact_route_matches(settings, model) {
            return settings
                .get("default_route")
                .and_then(Value::as_str)
                .and_then(|def| self.strip(def));
        }
        None
    }
}

fn exact_route_matches(settings: &Value, model: &str) -> bool {
    if model.is_empty() {
        return false;
    }
    if settings
        .get("routes")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|r| {
                r.get("enabled").and_then(Value::as_bool) != Some(false)
                    && r.get("name").and_then(Value::as_str) == Some(model)
            })
        })
    {
        return true;
    }
    if settings
        .get("aliases")
        .and_then(Value::as_object)
        .is_some_and(|m| m.contains_key(model))
    {
        return true;
    }
    if let Some((provider_prefix, upstream_model)) = model.split_once('/')
        && !provider_prefix.is_empty()
        && !upstream_model.is_empty()
        && let Some(routes) = settings.get("routes").and_then(Value::as_array)
    {
        return routes.iter().any(|r| {
            r.get("enabled").and_then(Value::as_bool) != Some(false)
                && r.get("candidates")
                    .and_then(Value::as_array)
                    .is_some_and(|cands| {
                        cands.iter().any(|c| {
                            c.get("enabled").and_then(Value::as_bool) != Some(false)
                                && c.get("target").and_then(Value::as_str) != Some("peer")
                                && c.get("plugin").and_then(Value::as_str) != Some("peer")
                                && c.get("provider").and_then(Value::as_str)
                                    == Some(provider_prefix)
                                && c.get("model").and_then(Value::as_str) == Some(upstream_model)
                        })
                    })
        });
    }
    false
}

/// 目录拉取能力：Wasm 下走 `host::bus_invoke`，单测下挂桩。
pub trait CatalogEnv {
    fn fetch_models(&self, source: &Source) -> Result<Value, PluginError>;
    fn log_warn(&self, message: &str);
}

fn normalize_protocols(v: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = v.and_then(Value::as_array) {
        for p in arr.iter().filter_map(Value::as_str) {
            let norm = normalize_protocol(p);
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

fn protocol_from_supported_api(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let tail = trimmed.trim_start_matches('/');
    let stripped = tail
        .strip_prefix("v1beta/")
        .or_else(|| tail.strip_prefix("v1/"))
        .unwrap_or(tail);
    match stripped {
        "chat.completions" | "chat/completions" | "chat_completions" | "chat" | "openai"
        | "openai_chat" | "openai-chat" => Some("openai_chat"),
        "responses" | "openai_responses" | "openai-responses" => Some("openai_responses"),
        "messages" | "anthropic" | "anthropic_messages" | "anthropic-messages" => Some("anthropic"),
        "generatecontent" | "streamgeneratecontent" | "gemini" | "google" | "google_gemini" => {
            Some("gemini")
        }
        "embeddings" | "embedding" | "openai_embeddings" | "openai-embeddings" => {
            Some("embeddings")
        }
        "rerank" | "reranking" | "openai_rerank" | "cohere_rerank" => Some("rerank"),
        "systemone" | "system_one" | "system-one" | "decisions" | "decision" | "jev" => {
            Some("systemone")
        }
        "images" | "image" | "images/generations" | "images/edits" | "openai_images"
        | "openai-images" => Some("images"),
        "videos" | "video" | "videos/generations" | "openai_videos" | "openai-videos" => {
            Some("videos")
        }
        _ => None,
    }
}

fn protocols_from_supported_apis(v: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = v.and_then(Value::as_array) {
        for item in arr.iter().filter_map(Value::as_str) {
            if let Some(proto) = protocol_from_supported_api(item)
                && !out.iter().any(|existing| existing == proto)
            {
                out.push(proto.to_string());
            }
        }
    }
    out
}

pub fn normalize_models(raw: &Value, source: &Source) -> Vec<Value> {
    let Some(items) = raw
        .as_array()
        .or_else(|| raw.get("data").and_then(Value::as_array))
        .or_else(|| raw.get("models").and_then(Value::as_array))
    else {
        return Vec::new();
    };
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for item in items {
        let (id, mut protocols, derived) = match item {
            Value::String(s) => (s.trim().to_string(), Vec::new(), Vec::new()),
            Value::Object(obj) => {
                let id = obj
                    .get("id")
                    .or_else(|| obj.get("baseModelId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                (
                    id,
                    normalize_protocols(obj.get("protocols")),
                    protocols_from_supported_apis(obj.get("supported_apis")),
                )
            }
            _ => continue,
        };
        if id.is_empty() || seen.contains(&id) {
            continue;
        }
        seen.push(id.clone());
        if !derived.is_empty() && derived.iter().all(|p| is_passthrough_only_protocol(p)) {
            protocols = derived;
        } else {
            if protocols.is_empty() {
                protocols = if source.protocols.is_empty() {
                    vec!["openai_chat".to_string()]
                } else {
                    source.protocols.clone()
                };
            }
            for dp in derived {
                if !protocols.contains(&dp) {
                    protocols.push(dp);
                }
            }
        }
        out.push(json!({"id": id, "protocols": protocols}));
    }
    out
}

fn read_catalog<E: StorageBackend>(env: &E) -> Value {
    env.read(CATALOG_KEY)
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({"sources": {}}))
}

/// 按 TTL 刷新目录。`now_ms` 为 `None`（如 `list-models` / `on-outcome`）时只在无缓存时拉取。
fn refresh_catalog<E: StorageBackend + CatalogEnv>(
    cfg: &AutoConfig,
    env: &E,
    catalog: &mut Value,
    now_ms: Option<u64>,
    force: bool,
) {
    let refresh_ms = cfg.refresh_secs.saturating_mul(1000);
    let mut sources = catalog
        .get("sources")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    // 已移出配置的来源连同缓存一起删除，不再参与派生。
    let before = sources.len();
    sources.retain(|k, _| cfg.sources.iter().any(|s| s.key() == *k));
    let mut dirty = sources.len() != before;
    for source in &cfg.sources {
        let key = source.key();
        let prev = sources.get(&key).cloned();
        let stale = force
            || match (&prev, now_ms) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some(p), Some(now)) => {
                    let fetched = p.get("fetched_at_ms").and_then(Value::as_u64).unwrap_or(0);
                    // fetched_at_ms == 0：此前在无时间戳的入口拉过，补一次带时间戳的拉取。
                    fetched == 0 || now.saturating_sub(fetched) >= refresh_ms
                }
            };
        if !stale {
            continue;
        }
        dirty = true;
        let mut entry = prev.unwrap_or_else(|| json!({}));
        entry["plugin"] = json!(source.plugin);
        entry["provider"] = json!(source.provider);
        entry["pool"] = json!(source.pool);
        entry["fetched_at_ms"] = json!(now_ms.unwrap_or(0));
        match env.fetch_models(source) {
            Ok(raw) => {
                entry["models"] = Value::Array(normalize_models(&raw, source));
                entry["error"] = Value::Null;
            }
            Err(e) => {
                // 保留旧 models（stale-if-error），单来源失败不影响其它来源。
                entry["error"] = json!(e.to_string());
                env.log_warn(&format!("auto 组目录拉取失败 {}：{e}", source.key()));
            }
        }
        sources.insert(key, entry);
    }
    if dirty {
        catalog["sources"] = Value::Object(sources);
        let _ = env.write(
            CATALOG_KEY,
            &serde_json::to_vec(catalog).unwrap_or_default(),
        );
    }
}

/// 由目录派生路由组：同一模型 ID 被 ≥ `min_providers` 个不同供应商提供时成组。
///
/// 候选顺序跟随 `sources` 配置顺序；`auto_discovered = true` 让既有选路走协议分层排序。
/// `only` 为模型 ID（不含前缀）时只派生该组，避免单次选路对全量目录分组。
pub fn derive_routes(cfg: &AutoConfig, catalog: &Value, only: Option<&str>) -> Vec<Value> {
    let sources = catalog
        .get("sources")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    // model key → (供应商身份 → 候选)，候选顺序 = sources 配置顺序。
    let mut by_model: BTreeMap<String, Vec<(String, Value)>> = BTreeMap::new();
    for source in &cfg.sources {
        let Some(entry) = sources.get(&source.key()) else {
            continue;
        };
        let Some(models) = entry.get("models").and_then(Value::as_array) else {
            continue;
        };
        for m in models {
            let Some(raw_id) = m.get("id").and_then(Value::as_str) else {
                continue;
            };
            let key = cfg
                .same_as
                .get(raw_id)
                .cloned()
                .unwrap_or_else(|| raw_id.to_string());
            if key.is_empty() || only.is_some_and(|want| want != key) {
                continue;
            }
            let protocols = m
                .get("protocols")
                .cloned()
                .unwrap_or_else(|| json!(["openai_chat"]));
            let cand = json!({
                "target": "provider",
                "plugin": source.plugin,
                "provider": source.provider,
                "pool": source.pool,
                "model": raw_id,
                "protocols": protocols,
            });
            let offers = by_model.entry(key).or_default();
            // 同一供应商在同一 KeyPool 的同一模型只保留一个候选。
            if !offers.iter().any(|(_, c)| {
                c["plugin"] == cand["plugin"]
                    && c["provider"] == cand["provider"]
                    && c["pool"] == cand["pool"]
                    && c["model"] == cand["model"]
            }) {
                offers.push((source.identity(), cand));
            }
        }
    }
    let mut out = Vec::new();
    for (key, offers) in by_model {
        let name = format!("{}{key}", cfg.prefix);
        if cfg.disabled.iter().any(|d| d == &name || d == &key) {
            continue;
        }
        let mut providers: Vec<&str> = offers.iter().map(|(id, _)| id.as_str()).collect();
        providers.sort_unstable();
        providers.dedup();
        let enough =
            providers.len() >= cfg.min_providers || (cfg.include_single && providers.len() == 1);
        if !enough || offers.is_empty() {
            continue;
        }
        out.push(json!({
            "name": name,
            "strategy": cfg.strategy,
            "auto_discovered": true,
            "candidates": offers.into_iter().map(|(_, c)| c).collect::<Vec<_>>(),
        }));
    }
    out
}

/// 把派生组追加到 `routes` 末尾：既有 `find_route` 取首个命中，因此用户路由与别名永远优先。
fn merge_routes(settings: &Value, derived: Vec<Value>) -> Value {
    let mut out = match settings.as_object() {
        Some(m) => m.clone(),
        None => Map::new(),
    };
    let mut routes = out
        .get("routes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut taken: Vec<String> = routes
        .iter()
        .filter_map(|r| r.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    if let Some(aliases) = out.get("aliases").and_then(Value::as_object) {
        taken.extend(aliases.keys().cloned());
    }
    for r in derived {
        let name = r.get("name").and_then(Value::as_str).unwrap_or_default();
        if name.is_empty() || taken.iter().any(|t| t == name) {
            continue;
        }
        taken.push(name.to_string());
        routes.push(r);
    }
    out.insert("routes".into(), Value::Array(routes));
    Value::Object(out)
}

/// 组名是否已被用户路由或别名占用（占用时用户配置优先）。
fn name_taken(settings: &Value, name: &str) -> bool {
    let route_hit = settings
        .get("routes")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|r| r.get("name").and_then(Value::as_str) == Some(name))
        });
    route_hit
        || settings
            .get("aliases")
            .and_then(Value::as_object)
            .is_some_and(|m| m.contains_key(name))
}

/// 返回合并了派生组的 settings；无需派生时返回 `None`（调用方继续用原 settings，零额外开销）。
pub fn augment_settings<E: StorageBackend + CatalogEnv>(
    settings: &Value,
    ctx: &Value,
    env: &E,
) -> Option<Value> {
    let cfg = AutoConfig::from_settings(settings);
    if !cfg.enabled {
        return None;
    }
    // 注意：`sources` 为空时不能提前返回——只有走到 `refresh_catalog` 才会清理已移除来源的缓存；
    // 此时不会拉取任何上游，派生结果为空。非派生组请求仍在下方 `op` 匹配处提前返回，零缓存读写。
    let now_ms = ctx.get("now_ms").and_then(Value::as_u64);
    let only = match ctx.get("op").and_then(Value::as_str) {
        Some("status") => return None,
        // `list-models` / `auto-groups` 需要全量派生。
        Some("list-models") | Some("auto-groups") => None,
        // 选路只在模型名、别名或默认路由指向派生组时才读目录。
        _ => {
            let key = cfg.wanted_key(settings, ctx)?;
            // 组名已被用户路由或别名占用时无需派生，避免无谓的目录拉取。
            if name_taken(settings, &format!("{}{key}", cfg.prefix)) {
                return None;
            }
            Some(key)
        }
    };
    // 无时间戳的入口（如 `list-models`）默认只在无缓存时拉取，`refresh = true` 强制刷新。
    let force = ctx.get("refresh").and_then(Value::as_bool).unwrap_or(false);
    let mut catalog = read_catalog(env);
    refresh_catalog(&cfg, env, &mut catalog, now_ms, force);
    let derived = derive_routes(&cfg, &catalog, only);
    if derived.is_empty() {
        return None;
    }
    Some(merge_routes(settings, derived))
}
