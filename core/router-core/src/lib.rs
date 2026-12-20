//! `router-core`：ZenPie 默认独占路由插件（`router` 槽位）。
//!
//! 选路、协议分层、熔断与连续会话保持的实现在 `router-shared`；本 crate 只做 wasm 导出与
//! 宿主环境绑定。`router-auto` 复用同一实现并额外提供自动组合，二者独立导出 ABI 符号。

pub use router_shared::*;

use serde_json::Value;
use zenpie_plugin::result;

#[cfg(target_arch = "wasm32")]
pub use router_shared::affinity::{self, StorageBackend};
#[cfg(target_arch = "wasm32")]
pub use router_shared::{BREAKER_THRESHOLD, DecisionEnv, HttpCallResult, State};
#[cfg(target_arch = "wasm32")]
use serde_json::json;
#[cfg(target_arch = "wasm32")]
use zenpie_plugin::PluginError;

#[cfg(target_arch = "wasm32")]
const ROUTER_STATE_KEY: &str = "mem.router.state";
#[cfg(target_arch = "wasm32")]
const DECISION_RESPONSE_LIMIT_BYTES: usize = 256 * 1024;

zenpie_plugin::abi_section!("router-plugin");
zenpie_plugin::export!("router", "select-candidates", wasm_select);
zenpie_plugin::export!("router", "on-outcome", wasm_on_outcome);
zenpie_plugin::export!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", wasm_invoke_action);

#[cfg(target_arch = "wasm32")]
struct WasmEnv;

#[cfg(target_arch = "wasm32")]
impl StorageBackend for WasmEnv {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        zenpie_plugin::guest::host::storage_read(key)
    }
    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        zenpie_plugin::guest::host::storage_write(key, data)
    }
    fn delete(&self, key: &str) -> Result<(), PluginError> {
        zenpie_plugin::guest::host::storage_delete(key)
    }
}

#[cfg(target_arch = "wasm32")]
impl DecisionEnv for WasmEnv {
    fn keypool_acquire(&self, pool: &str) -> Result<(String, String), PluginError> {
        zenpie_plugin::guest::host::keypool_acquire(pool)
    }
    fn keypool_report(&self, pool: &str, key_id: &str, outcome: &str, retry_after_ms: Option<u64>) {
        zenpie_plugin::guest::host::keypool_report(pool, key_id, outcome, retry_after_ms);
    }
    fn http_post_json(
        &self,
        url: &str,
        headers: Vec<Value>,
        body: &Value,
        timeout_ms: u32,
    ) -> Result<HttpCallResult, PluginError> {
        use zenpie_plugin::guest::host;
        let payload = serde_json::to_vec(body).unwrap_or_default();
        let req_handle = host::body_from_bytes(&payload);
        let resp = host::http_send(&json!({
            "method": "POST",
            "url": url,
            "headers": headers,
            "body": req_handle,
            "timeout-ms": timeout_ms,
        }))?;
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let elapsed_ms = resp.get("elapsed-ms").and_then(Value::as_u64).unwrap_or(0);
        let body_handle = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;
        let raw_body = zenpie_plugins_kit::wasm::read_body_bounded(
            body_handle,
            DECISION_RESPONSE_LIMIT_BYTES,
            "决策模型响应体超出 256 KiB 上限",
        )?;
        Ok(HttpCallResult {
            status,
            headers: resp.get("headers").cloned().unwrap_or(Value::Null),
            body: raw_body,
            elapsed_ms,
        })
    }
    fn log_warn(&self, message: &str) {
        zenpie_plugin::guest::host::log(3, message);
    }
}

#[cfg(target_arch = "wasm32")]
fn wasm_select(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::settings;
    let cfg = settings("default");
    let (_, mut state) = affinity::read_cas_json::<WasmEnv, State>(&WasmEnv, ROUTER_STATE_KEY);
    let before = state.clone();
    let out = router_shared::select_with_env(&cfg, &mut state, &args["route-ctx"], &WasmEnv);
    if state != before {
        let next_cursor = state.cursor;
        let next_failures = state.failures;
        affinity::cas_update_json::<WasmEnv, State, _, _>(&WasmEnv, ROUTER_STATE_KEY, |cur| {
            let mut dirty = false;
            for (k, v) in &next_cursor {
                if cur.cursor.get(k) != Some(v) {
                    cur.cursor.insert(k.clone(), v.clone());
                    dirty = true;
                }
            }
            for (k, v) in &next_failures {
                if cur.failures.get(k) != Some(v) {
                    cur.failures.insert(k.clone(), v.clone());
                    dirty = true;
                }
            }
            (dirty, ())
        });
    }
    result(Ok(out))
}

#[cfg(target_arch = "wasm32")]
fn wasm_on_outcome(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::settings;
    let cfg = settings("default");
    let outcome = &args["outcome"];
    affinity::cas_update_json::<WasmEnv, State, _, _>(&WasmEnv, ROUTER_STATE_KEY, |state| {
        let before = state.clone();
        router_shared::record_with_env(&cfg, state, outcome, &WasmEnv);
        (*state != before, ())
    });
    None
}

#[cfg(target_arch = "wasm32")]
fn wasm_describe(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::settings;
    let cfg = settings("default");
    let (_, mut state) = affinity::read_cas_json::<WasmEnv, State>(&WasmEnv, ROUTER_STATE_KEY);
    let demoted = state
        .failures
        .values()
        .filter(|v| v.as_u64().unwrap_or(0) >= BREAKER_THRESHOLD)
        .count();
    let now_ms = args.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let rt_status = router_shared::select_with_env(
        &cfg,
        &mut state,
        &json!({"op": "status", "now_ms": now_ms}),
        &WasmEnv,
    );
    result(Ok(router_shared::describe_with_status(
        &cfg,
        Some(&rt_status),
        demoted,
    )))
}

fn wasm_invoke_action(args: Value) -> Option<Value> {
    result(router_shared::invoke_action(&args))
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
