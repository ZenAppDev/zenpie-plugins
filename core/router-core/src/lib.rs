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
//!     ]}
//!   ],
//!   "default_route": "gpt-4o"
//! }
//! ```
//!
//! - `select-candidates({"op": "route", "model", "protocol"})`：按别名（或 `default_route`）找到路由，
//!   过滤协议，按策略排序；连续失败 `>= 3` 次的候选降到队尾（熔断），成功一次即恢复；
//! - `select-candidates({"op": "list-models"})`：列出路由别名；
//! - `on-outcome`：网关回报每个候选的成败，用于熔断计数与轮询游标。
//!
//! 跨源回退由网关按返回顺序执行；单源多 Key 的冷却由 provider 插件经宿主 KeyPool 完成。

use serde_json::{Value, json};
use zenpie_plugin::result;

/// 连续失败多少次后降级到队尾。
pub const BREAKER_THRESHOLD: u64 = 3;

/// 运行期状态（存于插件隔离存储 `state.json`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// 轮询游标：`route → counter`。
    pub cursor: serde_json::Map<String, Value>,
    /// 连续失败：`plugin/provider/model → n`。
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

fn candidate_key(c: &Value) -> String {
    format!(
        "{}/{}/{}",
        c.get("plugin").and_then(Value::as_str).unwrap_or_default(),
        c.get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        c.get("model").and_then(Value::as_str).unwrap_or_default()
    )
}

fn routes(settings: &Value) -> Vec<Value> {
    settings
        .get("routes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// 路由决策（纯函数）：返回候选列表并推进轮询游标。
pub fn select(settings: &Value, state: &mut State, ctx: &Value) -> Value {
    let all = routes(settings);
    if ctx.get("op").and_then(Value::as_str) == Some("list-models") {
        return Value::Array(
            all.iter()
                .filter_map(|r| r.get("name").and_then(Value::as_str))
                .map(|n| json!({"id": n}))
                .collect(),
        );
    }
    let model = ctx.get("model").and_then(Value::as_str).unwrap_or_default();
    let protocol = ctx
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or("openai");
    let default = settings.get("default_route").and_then(Value::as_str);
    let Some(route) = all
        .iter()
        .find(|r| r.get("name").and_then(Value::as_str) == Some(model))
        .or_else(|| {
            default.and_then(|d| {
                all.iter()
                    .find(|r| r.get("name").and_then(Value::as_str) == Some(d))
            })
        })
    else {
        return json!([]);
    };
    let name = route
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut cands: Vec<Value> = route
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|c| {
            c.get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("openai")
                == protocol
        })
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
            .into_iter()
            .map(|c| {
                json!({
                    "plugin": c.get("plugin"), "provider": c.get("provider"),
                    "pool": c.get("pool").cloned().unwrap_or_else(|| c.get("provider").cloned().unwrap_or(Value::Null)),
                    "model": c.get("model"),
                })
            })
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

/// 设置页声明（FormSettings 模板）。
pub fn describe(settings: &Value) -> Value {
    let rows: Vec<Value> = routes(settings)
        .iter()
        .map(|r| {
            let n = r
                .get("candidates")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            json!([
                r.get("name"),
                r.get("strategy")
                    .and_then(Value::as_str)
                    .unwrap_or("failover"),
                n.to_string()
            ])
        })
        .collect();
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "路由组", "children": [
                {"type": "table", "columns": ["模型别名", "策略", "候选数"], "rows": rows}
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
            .map(|c| c["provider"].as_str().unwrap_or("").to_string())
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
        assert_eq!(models, json!([{"id": "smart"}, {"id": "rr"}]));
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
}
