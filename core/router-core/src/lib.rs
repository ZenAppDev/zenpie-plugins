//! `router-core`：ZenPie 默认独占路由插件（`router` 槽位）。
//!
//! 设置（模块 `default`）：
//!
//! ```json
//! {
//!   "routes": [
//!     {"name": "gpt-4o", "strategy": "failover", "candidates": [
//!       {"plugin": "provider-std", "provider": "openai", "pool": "openai", "model": "gpt-4o", "protocol": "openai"},
//!       {"plugin": "provider-std", "provider": "deepseek", "model": "deepseek-chat", "protocol": "openai"}
//!     ]},
//!     {"name": "gemini-pro", "strategy": "failover", "candidates": [
//!       {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "google/gemini-2.5-pro", "protocols": ["gemini", "openai"]},
//!       {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"}
//!     ]},
//!     {"name": "code-model", "strategy": "failover", "allow_cross_zone_fallback": false, "candidates": [
//!       {"target": "peer", "peer_id": "corp-gpu", "model": "deepseek-r1-70b"},
//!       {"target": "peer", "peer_id": "cloud-hk", "model": "claude-sonnet-4-5"}
//!     ]}
//!   ],
//!   "aliases": {"claude-sonnet-4-5": "cloud-hk/claude-sonnet-4-5", "smart": "gpt-4o"},
//!   "default_route": "gpt-4o"
//! }
//! ```
//!
//! - 候选分两类（08-multi-instance-federation.md §4.2）：`target = "provider"`（缺省）调本节点 provider 插件；
//!   `target = "peer"`（`peer_id` + 对端自有 `model`）由网关单跳转发到已关联的对等节点。
//!   旧写法 `{"plugin": "peer", "provider": "<peer_id>"}` 仍兼容。
//! - 协议匹配：本机候选支持 `"protocol": "openai" | "anthropic" | "gemini"` 或 `"protocols": [...]` 数组（大小写不敏感，
//!   缺省按 `"openai"` 处理）；Peer 候选默认不过滤协议（覆盖 `openai` / `anthropic` / `gemini`），显式声明才过滤。
//! - 安全域防外泄（§4.3）：`allow_cross_zone_fallback` 默认 `false`，可写在路由组上（对组内全部 Peer 候选生效）
//!   或单个候选上；路由只负责把开关透传给网关，真正的拦截由网关按节点安全域执行。
//! - 逻辑别名（§4.1）：`aliases` 把无前缀的逻辑名绑定到 `<peer_id>/<model>`（单跳 Peer 候选）或另一个路由组名，
//!   让写死模型名的 Agent 无需改配置。查找顺序：路由组名 → 别名 → `default_route`。
//! - `select-candidates({"op": "route", "model", "protocol"})`：找到路由，过滤协议，按策略排序；连续失败 `>= 3`
//!   次的候选降到队尾（熔断），成功一次即恢复；
//! - `select-candidates({"op": "list-models"})`：列出路由组名与别名及其支持的协议列表；
//! - `on-outcome`：网关回报每个候选的成败，用于熔断计数与轮询游标。
//!
//! 跨源回退由网关按返回顺序执行；单源多 Key 的冷却由 provider 插件经宿主 KeyPool 完成。

use serde_json::{Value, json};
use zenpie_plugin::result;

/// 连续失败多少次后降级到队尾。
pub const BREAKER_THRESHOLD: u64 = 3;

/// 网关原生支持的推理协议集合（未显式限制协议的 Peer 候选默认覆盖全部标准协议）。
pub const STANDARD_PROTOCOLS: &[&str] = &["openai", "anthropic", "gemini"];

/// 运行期状态（存于插件隔离存储 `state.json`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// 轮询游标：`route → counter`。
    pub cursor: serde_json::Map<String, Value>,
    /// 连续失败：`plugin/provider/model` 或 `peer:<peer_id>/model` → n。
    pub failures: serde_json::Map<String, Value>,
}

impl State {
    /// 从存储 JSON 恢复。
    pub fn from_json(v: &Value) -> Self {
        let map = |k: &str| {
            v.get(k)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
        };
        Self {
            cursor: map("cursor"),
            failures: map("failures"),
        }
    }

    /// 序列化。
    pub fn to_json(&self) -> Value {
        json!({"cursor": self.cursor, "failures": self.failures})
    }
}

fn str_field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// 候选是否指向对等节点（新写法 `target = "peer"` 或旧写法 `plugin = "peer"`）。
pub fn is_peer(c: &Value) -> bool {
    str_field(c, "target") == Some("peer") || str_field(c, "plugin") == Some("peer")
}

/// Peer 候选的节点别名：优先 `peer_id`，旧写法回退到 `provider`。
pub fn peer_id_of(c: &Value) -> Option<&str> {
    str_field(c, "peer_id").or_else(|| {
        (str_field(c, "plugin") == Some("peer"))
            .then(|| str_field(c, "provider"))
            .flatten()
    })
}

/// 熔断计数键：本机候选 `plugin/provider/model`，Peer 候选 `peer:<peer_id>/model`。
///
/// 网关回报的 `outcome` 与路由返回的候选共用这一规则（outcome 带 `target` / `peer_id`）。
pub fn candidate_key(c: &Value) -> String {
    let model = str_field(c, "model").unwrap_or_default();
    if is_peer(c) {
        return format!("peer:{}/{model}", peer_id_of(c).unwrap_or_default());
    }
    format!(
        "{}/{}/{model}",
        str_field(c, "plugin").unwrap_or_default(),
        str_field(c, "provider").unwrap_or_default(),
    )
}

fn routes(settings: &Value) -> Vec<Value> {
    settings
        .get("routes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn aliases(settings: &Value) -> serde_json::Map<String, Value> {
    settings
        .get("aliases")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn find_route<'a>(all: &'a [Value], name: &str) -> Option<&'a Value> {
    all.iter()
        .find(|r| r.get("name").and_then(Value::as_str) == Some(name))
}

/// 按「路由组名 → 别名 → 默认路由」解析出一个路由组（别名可指向 `<peer_id>/<model>`，此时合成单候选路由）。
fn resolve_route(settings: &Value, all: &[Value], model: &str) -> Option<Value> {
    if let Some(r) = find_route(all, model) {
        return Some(r.clone());
    }
    if let Some(target) = aliases(settings).get(model).and_then(Value::as_str) {
        if let Some(r) = find_route(all, target) {
            // 别名指向另一个路由组：沿用该组的策略与候选，但游标按别名名独立计数
            let mut r = r.clone();
            r["name"] = json!(model);
            return Some(r);
        }
        if let Some((peer, remote)) = target.split_once('/')
            && !peer.is_empty()
            && !remote.is_empty()
        {
            return Some(json!({
                "name": model,
                "strategy": "failover",
                "candidates": [{"target": "peer", "peer_id": peer, "model": remote}],
            }));
        }
    }
    let default = settings.get("default_route").and_then(Value::as_str)?;
    find_route(all, default).cloned()
}

/// 解析候选显式声明的协议列表（优先 `protocols` 数组，其次 `protocol` 字符串；均缺省返回空）。
pub fn candidate_protocols(c: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = c.get("protocols").and_then(Value::as_array) {
        for item in arr {
            if let Some(p) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let norm = p.to_ascii_lowercase();
                if !out.contains(&norm) {
                    out.push(norm);
                }
            }
        }
    }
    if out.is_empty()
        && let Some(p) = str_field(c, "protocol")
    {
        let norm = p.trim().to_ascii_lowercase();
        if !norm.is_empty() {
            out.push(norm);
        }
    }
    out
}

fn protocol_matches(c: &Value, protocol: &str) -> bool {
    let declared = candidate_protocols(c);
    if !declared.is_empty() {
        return declared.iter().any(|p| p.eq_ignore_ascii_case(protocol));
    }
    // 对端节点自行按协议路由；本机 provider 缺省按 OpenAI 兼容处理
    is_peer(c) || protocol.eq_ignore_ascii_case("openai")
}

/// 聚合路由组内全部候选支持的协议列表（按标准协议顺序归一化）。
pub fn route_protocols(route: &Value) -> Vec<String> {
    let cands = route
        .get("candidates")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut collected: Vec<String> = Vec::new();
    let mut push = |p: &str| {
        let norm = p.to_ascii_lowercase();
        if !collected.contains(&norm) {
            collected.push(norm);
        }
    };
    for c in cands {
        let declared = candidate_protocols(c);
        if !declared.is_empty() {
            for p in declared {
                push(&p);
            }
        } else if is_peer(c) {
            for p in STANDARD_PROTOCOLS {
                push(p);
            }
        } else {
            push("openai");
        }
    }
    let mut ordered = Vec::with_capacity(collected.len());
    for std_p in STANDARD_PROTOCOLS {
        if collected.iter().any(|p| p == std_p) {
            ordered.push((*std_p).to_string());
        }
    }
    for p in collected {
        if !ordered.contains(&p) {
            ordered.push(p);
        }
    }
    ordered
}

/// 归一化成网关认识的候选形态（`target = "provider"` / `target = "peer"`）。
fn emit(c: &Value, route_allows_cross_zone: bool) -> Value {
    if is_peer(c) {
        let allow = c
            .get("allow_cross_zone_fallback")
            .and_then(Value::as_bool)
            .unwrap_or(route_allows_cross_zone);
        return json!({
            "target": "peer",
            "peer_id": peer_id_of(c),
            "model": c.get("model"),
            "allow_cross_zone_fallback": allow,
        });
    }
    json!({
        "target": "provider",
        "plugin": c.get("plugin"),
        "provider": c.get("provider"),
        "pool": c.get("pool").cloned().unwrap_or_else(|| c.get("provider").cloned().unwrap_or(Value::Null)),
        "model": c.get("model"),
    })
}

/// 路由决策（纯函数）：返回候选列表并推进轮询游标。
pub fn select(settings: &Value, state: &mut State, ctx: &Value) -> Value {
    let all = routes(settings);
    if ctx.get("op").and_then(Value::as_str) == Some("list-models") {
        let mut items: Vec<Value> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for r in &all {
            let Some(name) = r.get("name").and_then(Value::as_str) else {
                continue;
            };
            seen.push(name.to_string());
            items.push(json!({"id": name, "protocols": route_protocols(r)}));
        }
        for (alias, target_val) in aliases(settings) {
            if seen.contains(&alias) {
                continue;
            }
            seen.push(alias.clone());
            let protocols: Vec<String> = match target_val.as_str() {
                Some(target) => {
                    if let Some(r) = find_route(&all, target) {
                        route_protocols(r)
                    } else if let Some((peer, remote)) = target.split_once('/')
                        && !peer.is_empty()
                        && !remote.is_empty()
                    {
                        STANDARD_PROTOCOLS
                            .iter()
                            .map(|s| (*s).to_string())
                            .collect()
                    } else {
                        Vec::new()
                    }
                }
                None => Vec::new(),
            };
            items.push(json!({"id": alias, "protocols": protocols}));
        }
        return Value::Array(items);
    }
    let model = ctx.get("model").and_then(Value::as_str).unwrap_or_default();
    let protocol = ctx
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or("openai");
    let Some(route) = resolve_route(settings, &all, model) else {
        return json!([]);
    };
    let name = route
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let route_allows_cross_zone = route
        .get("allow_cross_zone_fallback")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut cands: Vec<Value> = route
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|c| protocol_matches(c, protocol))
        .filter(|c| !is_peer(c) || peer_id_of(c).is_some())
        .collect();
    if cands.is_empty() {
        return json!([]);
    }
    let strategy = route
        .get("strategy")
        .and_then(Value::as_str)
        .unwrap_or("failover");
    let tick = state.cursor.get(&name).and_then(Value::as_u64).unwrap_or(0);
    match strategy {
        "round_robin" => {
            let n = cands.len();
            cands.rotate_left((tick as usize) % n);
            state.cursor.insert(name, json!(tick + 1));
        }
        "random" => {
            // 宿主不向插件开放随机源：用游标做确定性混洗（Fisher–Yates + LCG）
            let mut x = tick
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            for i in (1..cands.len()).rev() {
                x ^= x >> 33;
                x = x.wrapping_mul(0xff51afd7ed558ccd);
                cands.swap(i, (x % (i as u64 + 1)) as usize);
            }
            state.cursor.insert(name, json!(tick + 1));
        }
        _ => {}
    }
    // 熔断：连续失败过多的候选稳定地降到队尾，仍保留作为最后兜底
    cands.sort_by_key(|c| {
        state
            .failures
            .get(&candidate_key(c))
            .and_then(Value::as_u64)
            .unwrap_or(0)
            >= BREAKER_THRESHOLD
    });
    Value::Array(
        cands
            .iter()
            .map(|c| emit(c, route_allows_cross_zone))
            .collect(),
    )
}

/// 记录一次结果（纯函数）。
pub fn record(state: &mut State, outcome: &Value) {
    let key = candidate_key(outcome);
    if outcome.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        state.failures.remove(&key);
    } else {
        let n = state
            .failures
            .get(&key)
            .and_then(Value::as_u64)
            .unwrap_or(0)
            + 1;
        state.failures.insert(key, json!(n));
    }
}

fn describe_candidate(c: &Value) -> String {
    let model = str_field(c, "model").unwrap_or("—");
    let protos = candidate_protocols(c);
    let suffix = if protos.is_empty() || (!is_peer(c) && protos == ["openai"]) {
        String::new()
    } else {
        format!(" [{}]", protos.join(", "))
    };
    if is_peer(c) {
        return format!("节点 {}/{model}{suffix}", peer_id_of(c).unwrap_or("?"));
    }
    format!(
        "{}/{}:{model}{suffix}",
        str_field(c, "plugin").unwrap_or("?"),
        str_field(c, "provider").unwrap_or("?")
    )
}

/// 设置页声明（FormSettings 模板）。
pub fn describe(settings: &Value) -> Value {
    let rows: Vec<Value> = routes(settings)
        .iter()
        .map(|r| {
            let cands = r
                .get("candidates")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let chain = cands
                .iter()
                .map(describe_candidate)
                .collect::<Vec<_>>()
                .join(" → ");
            let cross_zone = r
                .get("allow_cross_zone_fallback")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || cands.iter().any(|c| {
                    c.get("allow_cross_zone_fallback")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                });
            json!([
                r.get("name"),
                r.get("strategy")
                    .and_then(Value::as_str)
                    .unwrap_or("failover"),
                if chain.is_empty() {
                    "—".to_string()
                } else {
                    chain
                },
                if cross_zone {
                    "允许"
                } else {
                    "禁止（默认）"
                }
            ])
        })
        .collect();
    let alias_rows: Vec<Value> = aliases(settings)
        .iter()
        .map(|(k, v)| json!([k, v.as_str().unwrap_or("—")]))
        .collect();
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "路由组", "children": [
                {"type": "table", "columns": ["模型别名", "策略", "候选链", "跨安全域回退"], "rows": rows}
            ]},
            {"type": "section", "title": "逻辑别名", "children": [
                {"type": "table", "columns": ["逻辑名", "指向"], "rows": alias_rows}
            ]},
            {"type": "key_value", "label": "默认路由", "value": settings.get("default_route").and_then(Value::as_str).unwrap_or("—")}
        ]
    })
}

zenpie_plugin::abi_section!("router-plugin");
zenpie_plugin::export!("router", "select-candidates", wasm_select);
zenpie_plugin::export!("router", "on-outcome", wasm_on_outcome);
zenpie_plugin::export!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", wasm_unsupported);

#[cfg(target_arch = "wasm32")]
fn wasm_select(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::{load_json, save_json, settings};
    let mut state = State::from_json(&load_json("state.json"));
    let out = select(&settings("default"), &mut state, &args["route-ctx"]);
    let _ = save_json("state.json", &state.to_json());
    result(Ok(out))
}

#[cfg(target_arch = "wasm32")]
fn wasm_on_outcome(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::{load_json, save_json};
    let mut state = State::from_json(&load_json("state.json"));
    record(&mut state, &args["outcome"]);
    let _ = save_json("state.json", &state.to_json());
    None
}

#[cfg(target_arch = "wasm32")]
fn wasm_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&zenpie_plugins_kit::wasm::settings("default"))))
}

fn wasm_unsupported(_: Value) -> Option<Value> {
    result(Err(zenpie_plugin::PluginError::unsupported(
        "router-core 没有界面动作",
    )))
}

#[cfg(not(target_arch = "wasm32"))]
fn wasm_select(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn wasm_on_outcome(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn wasm_describe(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Value {
        json!({
            "routes": [
                {"name": "smart", "strategy": "failover", "candidates": [
                    {"plugin": "p", "provider": "a", "model": "m1"},
                    {"plugin": "p", "provider": "b", "model": "m2"},
                    {"plugin": "p", "provider": "c", "model": "m3", "protocol": "anthropic"}
                ]},
                {"name": "rr", "strategy": "round_robin", "candidates": [
                    {"plugin": "p", "provider": "a"}, {"plugin": "p", "provider": "b"}
                ]}
            ],
            "default_route": "smart"
        })
    }

    fn providers(v: &Value) -> Vec<String> {
        v.as_array()
            .expect("array")
            .iter()
            .map(|c| {
                c["provider"]
                    .as_str()
                    .or_else(|| c["peer_id"].as_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn failover_protocol_filter_and_default_route() {
        let mut st = State::default();
        let out = select(
            &settings(),
            &mut st,
            &json!({"op": "route", "model": "smart", "protocol": "openai"}),
        );
        assert_eq!(providers(&out), ["a", "b"]);
        assert_eq!(out[0]["pool"], "a", "缺省池名等于 provider");
        assert_eq!(out[0]["target"], "provider");
        let out = select(
            &settings(),
            &mut st,
            &json!({"op": "route", "model": "smart", "protocol": "anthropic"}),
        );
        assert_eq!(providers(&out), ["c"]);
        let out = select(
            &settings(),
            &mut st,
            &json!({"op": "route", "model": "unknown", "protocol": "openai"}),
        );
        assert_eq!(providers(&out), ["a", "b"], "未知别名走默认路由");
        assert_eq!(
            select(&json!({}), &mut st, &json!({"model": "x"})),
            json!([])
        );
    }

    #[test]
    fn round_robin_rotates_and_breaker_demotes() {
        let mut st = State::default();
        let ctx = json!({"op": "route", "model": "rr"});
        assert_eq!(providers(&select(&settings(), &mut st, &ctx)), ["a", "b"]);
        assert_eq!(providers(&select(&settings(), &mut st, &ctx)), ["b", "a"]);
        let ctx = json!({"op": "route", "model": "smart"});
        for _ in 0..BREAKER_THRESHOLD {
            record(
                &mut st,
                &json!({"plugin": "p", "provider": "a", "model": "m1", "ok": false}),
            );
        }
        assert_eq!(
            providers(&select(&settings(), &mut st, &ctx)),
            ["b", "a"],
            "熔断后降到队尾"
        );
        record(
            &mut st,
            &json!({"plugin": "p", "provider": "a", "model": "m1", "ok": true}),
        );
        assert_eq!(
            providers(&select(&settings(), &mut st, &ctx)),
            ["a", "b"],
            "成功一次即恢复"
        );
        let back = State::from_json(&st.to_json());
        assert_eq!(back, st);
    }

    #[test]
    fn list_models_and_random_is_permutation() {
        let mut st = State::default();
        let models = select(&settings(), &mut st, &json!({"op": "list-models"}));
        assert_eq!(
            models,
            json!([
                {"id": "smart", "protocols": ["openai", "anthropic"]},
                {"id": "rr", "protocols": ["openai"]}
            ])
        );
        let s = json!({"routes": [{"name": "r", "strategy": "random", "candidates": [
            {"provider": "a"}, {"provider": "b"}, {"provider": "c"}]}]});
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..12 {
            let mut p = providers(&select(&s, &mut st, &json!({"model": "r"})));
            seen.insert(p.join(""));
            p.sort();
            assert_eq!(p, ["a", "b", "c"]);
        }
        assert!(seen.len() > 1, "random 应当产生不同顺序");
        assert!(describe(&settings())["nodes"].is_array());
    }

    fn federated() -> Value {
        json!({
            "routes": [
                {"name": "code-model", "candidates": [
                    {"target": "peer", "peer_id": "corp-gpu", "model": "corp-code"},
                    {"target": "peer", "peer_id": "cloud-hk", "model": "cloud-code"},
                    {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o"}
                ]},
                {"name": "fast-chat", "allow_cross_zone_fallback": true, "candidates": [
                    {"target": "peer", "peer_id": "home-gpu", "model": "qwen"},
                    {"target": "peer", "peer_id": "cloud-hk", "model": "deepseek", "allow_cross_zone_fallback": false}
                ]},
                {"name": "legacy", "candidates": [
                    {"plugin": "peer", "provider": "corp-gpu", "model": "corp-code"}
                ]}
            ],
            "aliases": {
                "claude-sonnet-4-5": "cloud-hk/claude-sonnet-4-5",
                "coder": "code-model"
            }
        })
    }

    #[test]
    fn peer_candidates_pass_through_target_and_zone_switch() {
        let mut st = State::default();
        let out = select(
            &federated(),
            &mut st,
            &json!({"op": "route", "model": "code-model", "protocol": "anthropic"}),
        );
        // Peer 候选不按协议过滤；本机 provider 缺省 openai，被 anthropic 请求过滤掉
        assert_eq!(providers(&out), ["corp-gpu", "cloud-hk"]);
        assert_eq!(out[0]["target"], "peer");
        assert_eq!(out[0]["model"], "corp-code");
        assert_eq!(
            out[1]["allow_cross_zone_fallback"], false,
            "默认禁止跨安全域回退"
        );
        assert!(
            out[0].get("plugin").is_none(),
            "peer 候选不再伪装成 provider"
        );

        let out = select(
            &federated(),
            &mut st,
            &json!({"op": "route", "model": "fast-chat"}),
        );
        assert_eq!(
            out[0]["allow_cross_zone_fallback"], true,
            "路由组开关作用于组内 Peer 候选"
        );
        assert_eq!(
            out[1]["allow_cross_zone_fallback"], false,
            "候选级显式关闭优先于路由组开关"
        );

        let out = select(
            &federated(),
            &mut st,
            &json!({"op": "route", "model": "legacy"}),
        );
        assert_eq!(out[0]["target"], "peer");
        assert_eq!(out[0]["peer_id"], "corp-gpu", "旧写法 plugin=peer 仍兼容");
    }

    #[test]
    fn aliases_bind_logical_names_to_peer_models_and_routes() {
        let mut st = State::default();
        let out = select(
            &federated(),
            &mut st,
            &json!({"op": "route", "model": "claude-sonnet-4-5", "protocol": "anthropic"}),
        );
        assert_eq!(
            out,
            json!([{"target": "peer", "peer_id": "cloud-hk", "model": "claude-sonnet-4-5", "allow_cross_zone_fallback": false}])
        );
        let out = select(
            &federated(),
            &mut st,
            &json!({"op": "route", "model": "coder"}),
        );
        assert_eq!(providers(&out), ["corp-gpu", "cloud-hk", "openai"]);
        let models = select(&federated(), &mut st, &json!({"op": "list-models"}));
        let ids: Vec<&str> = models
            .as_array()
            .expect("arr")
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        assert_eq!(
            ids,
            [
                "code-model",
                "fast-chat",
                "legacy",
                "claude-sonnet-4-5",
                "coder"
            ]
        );
    }

    #[test]
    fn peer_breaker_keys_by_peer_and_model() {
        let mut st = State::default();
        for _ in 0..BREAKER_THRESHOLD {
            record(
                &mut st,
                &json!({"target": "peer", "peer_id": "corp-gpu", "model": "corp-code", "ok": false}),
            );
        }
        let out = select(
            &federated(),
            &mut st,
            &json!({"op": "route", "model": "code-model"}),
        );
        assert_eq!(
            providers(&out),
            ["cloud-hk", "openai", "corp-gpu"],
            "Peer 候选同样参与熔断降级"
        );
        assert_eq!(
            candidate_key(&json!({"plugin": "peer", "provider": "corp-gpu", "model": "corp-code"})),
            "peer:corp-gpu/corp-code",
            "新旧写法共用同一熔断键"
        );
        let d = describe(&federated());
        let text = d.to_string();
        assert!(text.contains("节点 corp-gpu/corp-code"));
        assert!(text.contains("逻辑别名"));
    }

    #[test]
    fn gemini_protocol_and_multi_protocol_candidates() {
        let cfg = json!({
            "routes": [
                {"name": "gemini-pro", "strategy": "failover", "candidates": [
                    {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "google/gemini-2.5-pro", "protocols": ["Gemini", "openai"]},
                    {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"},
                    {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o"}
                ]},
                {"name": "gemini-image", "candidates": [
                    {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "google/gemini-3-pro-image", "protocol": "gemini"}
                ]}
            ],
            "aliases": {
                "google/gemini-2.5-pro": "gemini-pro",
                "remote-gemini": "corp-gpu/gemini-2.5-pro"
            }
        });
        let mut st = State::default();
        let out = select(
            &cfg,
            &mut st,
            &json!({"op": "route", "model": "gemini-pro", "protocol": "gemini"}),
        );
        assert_eq!(providers(&out), ["zenmux-builder", "gemini"]);
        assert_eq!(out[0]["model"], "google/gemini-2.5-pro");
        assert_eq!(out[1]["model"], "gemini-2.5-pro");

        let oa = select(
            &cfg,
            &mut st,
            &json!({"op": "route", "model": "gemini-pro", "protocol": "openai"}),
        );
        assert_eq!(providers(&oa), ["zenmux-builder", "openai"]);

        let an = select(
            &cfg,
            &mut st,
            &json!({"op": "route", "model": "gemini-image", "protocol": "openai"}),
        );
        assert_eq!(an, json!([]), "仅支持 gemini 的路由不匹配 openai 请求");

        // 熔断降级与恢复（带斜杠的 ZenMux 模型名）
        for _ in 0..BREAKER_THRESHOLD {
            record(
                &mut st,
                &json!({
                    "target": "provider",
                    "plugin": "provider-zenmux",
                    "provider": "zenmux-builder",
                    "model": "google/gemini-2.5-pro",
                    "ok": false
                }),
            );
        }
        let demoted = select(
            &cfg,
            &mut st,
            &json!({"op": "route", "model": "google/gemini-2.5-pro", "protocol": "gemini"}),
        );
        assert_eq!(providers(&demoted), ["gemini", "zenmux-builder"]);

        // list-models 上报每个路由组与别名支持的协议
        let models = select(&cfg, &mut st, &json!({"op": "list-models"}));
        assert_eq!(
            models,
            json!([
                {"id": "gemini-pro", "protocols": ["openai", "gemini"]},
                {"id": "gemini-image", "protocols": ["gemini"]},
                {"id": "google/gemini-2.5-pro", "protocols": ["openai", "gemini"]},
                {"id": "remote-gemini", "protocols": ["openai", "anthropic", "gemini"]}
            ])
        );

        let desc = describe(&cfg).to_string();
        assert!(desc.contains("[gemini, openai]"), "{desc}");
        assert!(desc.contains("[gemini]"), "{desc}");
    }
}
