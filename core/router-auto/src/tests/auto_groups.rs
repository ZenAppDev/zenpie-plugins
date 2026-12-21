//! `auto` 派生组：目录拉取、归一化、TTL 缓存与用户配置优先级。

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use router_shared::affinity::StorageBackend;
use router_shared::{NoopEnv, State, select_with_env};

use crate::auto::{CatalogEnv, Source, augment_settings, normalize_models};

#[derive(Default)]
struct Env {
    store: Mutex<BTreeMap<String, Vec<u8>>>,
    replies: Mutex<BTreeMap<String, Value>>,
    failures: Mutex<BTreeMap<String, String>>,
    calls: Mutex<Vec<String>>,
}

impl Env {
    fn with_models(self, key: &str, models: Value) -> Self {
        self.replies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_string(), models);
        self
    }

    fn failing(self, key: &str) -> Self {
        self.failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_string(), "provider 插件未激活".to_string());
        self
    }

    fn set_failing(&self, key: &str) {
        self.failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_string(), "provider 插件已卸载".to_string());
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl StorageBackend for Env {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        Ok(self
            .store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned())
    }
    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        self.store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.to_string(), data.to_vec());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<(), PluginError> {
        self.store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
        Ok(())
    }
}

impl CatalogEnv for Env {
    fn fetch_models(&self, source: &Source) -> Result<Value, PluginError> {
        let key = source.key();
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(key.clone());
        if let Some(err) = self
            .failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Err(PluginError::internal(err.clone()));
        }
        let replies = self.replies.lock().unwrap_or_else(PoisonError::into_inner);
        replies
            .get(&key)
            .cloned()
            .ok_or_else(|| PluginError::internal("未配置目录回复"))
    }
    fn log_warn(&self, _message: &str) {}
}

fn src(plugin: &str, provider: &str) -> Value {
    json!({"plugin": plugin, "provider": provider, "pool": format!("{provider}-pool")})
}

fn route_ctx(model: &str, now_ms: u64) -> Value {
    json!({
        "op": "route",
        "model": model,
        "protocol": "openai_chat",
        "canonical_protocol": "openai_chat",
        "translatable_protocols": ["anthropic"],
        "now_ms": now_ms,
    })
}

#[test]
fn derives_multi_provider_group_in_source_order() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!([{"id": "m"}]))
        .with_models(
            "pb/b/b-pool",
            json!({"models": [{"id": "m", "protocols": ["anthropic"]}]}),
        );
    let cfg = json!({"auto_groups": {
        "enabled": true,
        "sources": [src("pa", "a"), src("pb", "b")],
    }});
    let out = augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).expect("应派生 auto/m");
    let routes = out["routes"].as_array().expect("routes 数组");
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0]["name"], json!("auto/m"));
    assert_eq!(routes[0]["auto_discovered"], json!(true));
    let cands = routes[0]["candidates"].as_array().expect("候选数组");
    assert_eq!(cands.len(), 2);
    assert_eq!(cands[0]["provider"], json!("a"));
    assert_eq!(cands[0]["pool"], json!("a-pool"));
    assert_eq!(cands[0]["protocols"], json!(["openai_chat"]));
    assert_eq!(cands[1]["provider"], json!("b"));
    assert_eq!(cands[1]["protocols"], json!(["anthropic"]));
}

#[test]
fn derived_group_is_routable_and_listed() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({"auto_groups": {
        "enabled": true,
        "sources": [src("pa", "a"), src("pb", "b")],
    }});
    let out = augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).expect("应派生");
    let mut state = State::default();
    let reply = select_with_env(&out, &mut state, &route_ctx("auto/m", 1_000), &NoopEnv);
    let cands = reply["candidates"].as_array().expect("选路候选");
    assert_eq!(cands.len(), 2, "同协议优先，异协议候选经翻译保留：{reply}");
    assert_eq!(cands[0]["provider"], json!("a"));

    let listed = select_with_env(&out, &mut state, &json!({"op": "list-models"}), &NoopEnv);
    let ids: Vec<&str> = listed
        .as_array()
        .expect("list-models 数组")
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .collect();
    assert!(
        ids.contains(&"auto/m"),
        "派生组应出现在 list-models：{ids:?}"
    );
}

#[test]
fn single_provider_needs_include_single() {
    let env = Env::default().with_models("pa/a/a-pool", json!(["m"]));
    let cfg = json!({"auto_groups": {"enabled": true, "sources": [src("pa", "a")]}});
    assert!(augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).is_none());

    let env = Env::default().with_models("pa/a/a-pool", json!(["m"]));
    let cfg = json!({"auto_groups": {
        "enabled": true, "include_single": true, "sources": [src("pa", "a")],
    }});
    let out = augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).expect("单供应商成组");
    assert_eq!(
        out["routes"][0]["candidates"].as_array().map(Vec::len),
        Some(1)
    );
}

#[test]
fn same_as_merges_spellings_and_disabled_filters() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["glm-5-3-flash"]))
        .with_models("pb/b/b-pool", json!(["glm-5.3-flash"]));
    let cfg = json!({"auto_groups": {
        "enabled": true,
        "sources": [src("pa", "a"), src("pb", "b")],
        "same_as": {"glm-5-3-flash": "glm-5.3-flash"},
    }});
    let out = augment_settings(&cfg, &route_ctx("auto/glm-5.3-flash", 1_000), &env)
        .expect("异名应合并成组");
    let cands = out["routes"][0]["candidates"].as_array().expect("候选");
    assert_eq!(cands.len(), 2);
    assert_eq!(
        cands[0]["model"],
        json!("glm-5-3-flash"),
        "上游仍用各自原始 ID"
    );

    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({"auto_groups": {
        "enabled": true, "sources": [src("pa", "a"), src("pb", "b")], "disabled": ["auto/m"],
    }});
    assert!(augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).is_none());
}

#[test]
fn user_routes_and_aliases_take_precedence() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({
        "routes": [{"name": "auto/m", "strategy": "failover", "candidates": [
            {"plugin": "user", "provider": "mine", "model": "m"},
        ]}],
        "auto_groups": {"enabled": true, "sources": [src("pa", "a"), src("pb", "b")]},
    });
    // 组名已被用户路由占用：不派生、不拉目录，用户路由原样生效。
    assert!(augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).is_none());
    assert!(env.calls().is_empty());
    let mut state = State::default();
    let reply = select_with_env(&cfg, &mut state, &route_ctx("auto/m", 1_000), &NoopEnv);
    assert_eq!(reply["candidates"][0]["provider"], json!("mine"));

    let aliased = json!({
        "aliases": {"auto/m": "elsewhere"},
        "auto_groups": {"enabled": true, "sources": [src("pa", "a"), src("pb", "b")]},
    });
    assert!(augment_settings(&aliased, &route_ctx("auto/m", 1_000), &env).is_none());
}

#[test]
fn alias_and_default_route_reach_derived_group() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({
        "aliases": {"fast": "auto/m"},
        "auto_groups": {"enabled": true, "sources": [src("pa", "a"), src("pb", "b")]},
    });
    let out = augment_settings(&cfg, &route_ctx("fast", 1_000), &env).expect("别名指向派生组");
    let mut state = State::default();
    let reply = select_with_env(&out, &mut state, &route_ctx("fast", 1_000), &NoopEnv);
    assert_eq!(reply["candidates"].as_array().map(Vec::len), Some(2));

    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({
        "default_route": "auto/m",
        "auto_groups": {"enabled": true, "sources": [src("pa", "a"), src("pb", "b")]},
    });
    let ctx = json!({
        "op": "route", "model": "unknown-model", "default_only": true,
        "protocol": "openai_chat", "canonical_protocol": "openai_chat", "now_ms": 1_000,
    });
    let out = augment_settings(&cfg, &ctx, &env).expect("默认路由指向派生组");
    let mut state = State::default();
    let reply = select_with_env(&out, &mut state, &ctx, &NoopEnv);
    assert_eq!(reply["candidates"].as_array().map(Vec::len), Some(2));
}

#[test]
fn removed_source_is_dropped_from_cache_and_derivation() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let both = json!({"auto_groups": {
        "enabled": true, "sources": [src("pa", "a"), src("pb", "b")],
    }});
    assert!(augment_settings(&both, &route_ctx("auto/m", 1_000), &env).is_some());

    // 供应商被移出 sources：缓存条目清除，同名模型不再成组。
    let only_a = json!({"auto_groups": {"enabled": true, "sources": [src("pa", "a")]}});
    assert!(augment_settings(&only_a, &route_ctx("auto/m", 2_000), &env).is_none());
    let cached = env
        .read(crate::auto::CATALOG_KEY)
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .expect("目录缓存");
    let keys: Vec<&str> = cached["sources"]
        .as_object()
        .map(|m| m.keys().map(String::as_str).collect())
        .unwrap_or_default();
    assert_eq!(keys, vec!["pa/a/a-pool"]);
}

#[test]
fn stale_cache_survives_transient_failure() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({"auto_groups": {
        "enabled": true, "sources": [src("pa", "a"), src("pb", "b")],
    }});
    assert!(augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).is_some());

    // 刷新时某来源失败：保留旧候选（宿主会再过滤已卸载插件的候选），不错失仍可用的一侧。
    env.set_failing("pb/b/b-pool");
    let out = augment_settings(&cfg, &route_ctx("auto/m", 400_000), &env).expect("旧缓存兜底");
    assert_eq!(
        out["routes"][0]["candidates"].as_array().map(Vec::len),
        Some(2)
    );
}

#[test]
fn list_models_force_refresh() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({"auto_groups": {
        "enabled": true, "sources": [src("pa", "a"), src("pb", "b")],
    }});
    let ctx = json!({"op": "list-models"});
    assert!(augment_settings(&cfg, &ctx, &env).is_some());
    assert!(augment_settings(&cfg, &ctx, &env).is_some());
    assert_eq!(env.calls().len(), 2, "无时间戳时只在无缓存时拉取");

    let forced = json!({"op": "list-models", "refresh": true});
    assert!(augment_settings(&cfg, &forced, &env).is_some());
    assert_eq!(env.calls().len(), 4, "refresh = true 强制刷新目录");
}

#[test]
fn default_only_derives_default_route_not_requested_model() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({
        "default_route": "auto/m",
        "auto_groups": {"enabled": true, "sources": [src("pa", "a"), src("pb", "b")]},
    });
    // 原始模型是另一个 `auto/` 名：选路只看 default_route，必须派生 auto/m。
    let ctx = json!({
        "op": "route", "model": "auto/other", "default_only": true,
        "protocol": "openai_chat", "canonical_protocol": "openai_chat", "now_ms": 1_000,
    });
    let out = augment_settings(&cfg, &ctx, &env).expect("default_only 应派生默认组");
    let mut state = State::default();
    let reply = select_with_env(&out, &mut state, &ctx, &NoopEnv);
    assert_eq!(reply["candidates"].as_array().map(Vec::len), Some(2));

    // 默认路由不是派生组：不读目录、不拉取。
    let env = Env::default().with_models("pa/a/a-pool", json!(["m"]));
    let cfg = json!({
        "default_route": "code-model",
        "auto_groups": {"enabled": true, "sources": [src("pa", "a")]},
    });
    let ctx = json!({"op": "route", "model": "auto/m", "default_only": true, "now_ms": 1_000});
    assert!(augment_settings(&cfg, &ctx, &env).is_none());
    assert!(env.calls().is_empty());
}

#[test]
fn empty_sources_prunes_cache_and_requires_refetch() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let both = json!({"auto_groups": {
        "enabled": true, "sources": [src("pa", "a"), src("pb", "b")],
    }});
    assert!(augment_settings(&both, &route_ctx("auto/m", 1_000), &env).is_some());

    // 清空 sources：不派生，且缓存中的来源全部清除。
    let emptied = json!({"auto_groups": {"enabled": true, "sources": []}});
    assert!(augment_settings(&emptied, &route_ctx("auto/m", 2_000), &env).is_none());
    let cached = env
        .read(crate::auto::CATALOG_KEY)
        .ok()
        .flatten()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .expect("目录缓存");
    assert_eq!(
        cached["sources"].as_object().map(serde_json::Map::len),
        Some(0)
    );

    // 重新加入来源：必须重新拉取，不能复用被清掉的旧缓存。
    let before = env.calls().len();
    assert!(augment_settings(&both, &route_ctx("auto/m", 3_000), &env).is_some());
    assert_eq!(env.calls().len(), before + 2);
}

#[test]
fn min_providers_counts_distinct_providers_not_pools() {
    // 同一 plugin/provider 的两个 KeyPool 不构成「多供应商」。
    let mut two_pools = src("pa", "a");
    two_pools["pool"] = json!("a-pool-2");
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pa/a/a-pool-2", json!(["m"]));
    let cfg = json!({"auto_groups": {"enabled": true, "sources": [src("pa", "a"), two_pools]}});
    assert!(augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).is_none());

    // 加上第二家供应商后成组，候选包含同供应商的两个池。
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pa/a/a-pool-2", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let mut two_pools = src("pa", "a");
    two_pools["pool"] = json!("a-pool-2");
    let cfg = json!({"auto_groups": {
        "enabled": true,
        "sources": [src("pa", "a"), two_pools, src("pb", "b")],
    }});
    let out = augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).expect("应成组");
    assert_eq!(
        out["routes"][0]["candidates"].as_array().map(Vec::len),
        Some(3)
    );
}

#[test]
fn describe_ctx_omits_zero_timestamp() {
    assert!(crate::describe_route_ctx(0).get("now_ms").is_none());
    assert_eq!(crate::describe_route_ctx(42)["now_ms"], json!(42));
    assert_eq!(crate::describe_route_ctx(0)["op"], json!("list-models"));
}

#[test]
fn protocols_fall_back_to_source_then_openai_chat() {
    let source = Source {
        plugin: "p".into(),
        provider: "a".into(),
        pool: "pool".into(),
        protocols: vec!["openai_responses".into()],
    };
    let models = normalize_models(&json!(["m", {"id": "n", "protocols": ["OpenAI"]}]), &source);
    assert_eq!(models[0]["protocols"], json!(["openai_responses"]));
    assert_eq!(models[1]["protocols"], json!(["openai_chat"]));

    let bare = Source {
        protocols: Vec::new(),
        ..source
    };
    let models = normalize_models(&json!({"data": ["m"]}), &bare);
    assert_eq!(models[0]["protocols"], json!(["openai_chat"]));
}

#[test]
fn failing_source_keeps_others_and_is_throttled_by_ttl() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .failing("pb/b/b-pool");
    let cfg = json!({"auto_groups": {
        "enabled": true, "min_providers": 1,
        "sources": [src("pa", "a"), src("pb", "b")],
    }});
    let out = augment_settings(&cfg, &route_ctx("auto/m", 1_000), &env).expect("失败源不拖垮派生");
    assert_eq!(
        out["routes"][0]["candidates"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(env.calls().len(), 2, "两个来源各拉一次");

    let again = augment_settings(&cfg, &route_ctx("auto/m", 2_000), &env);
    assert!(again.is_some(), "TTL 内仍由缓存派生");
    assert_eq!(env.calls().len(), 2, "TTL 内不重复请求上游，失败源同样节流");

    let _ = augment_settings(&cfg, &route_ctx("auto/m", 400_000), &env);
    assert_eq!(env.calls().len(), 4, "超过 refresh_secs 后重新拉取");
}

#[test]
fn timeless_entry_fetches_only_once() {
    let env = Env::default()
        .with_models("pa/a/a-pool", json!(["m"]))
        .with_models("pb/b/b-pool", json!(["m"]));
    let cfg = json!({"auto_groups": {
        "enabled": true, "sources": [src("pa", "a"), src("pb", "b")],
    }});
    let ctx = json!({"op": "list-models"});
    assert!(augment_settings(&cfg, &ctx, &env).is_some());
    assert!(augment_settings(&cfg, &ctx, &env).is_some());
    assert_eq!(env.calls().len(), 2, "无 now_ms 的入口只在无缓存时拉取");
}

#[test]
fn disabled_or_unrelated_model_is_zero_cost() {
    let env = Env::default().with_models("pa/a/a-pool", json!(["m"]));
    assert!(augment_settings(&json!({}), &route_ctx("auto/m", 1_000), &env).is_none());
    assert!(env.calls().is_empty());

    let cfg = json!({"auto_groups": {"enabled": true, "sources": [src("pa", "a")]}});
    assert!(augment_settings(&cfg, &route_ctx("provider-a/m", 1_000), &env).is_none());
    assert!(augment_settings(&cfg, &json!({"op": "status", "now_ms": 1}), &env).is_none());
    assert!(env.calls().is_empty(), "非派生组请求不触发任何目录拉取");
}
