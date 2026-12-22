use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::wasm::{read_body_bounded, settings};

use crate::affinity::{self, StorageBackend};
use crate::{
    BREAKER_THRESHOLD, DecisionEnv, HttpCallResult, State, describe_with_status, record_with_env,
    select_with_env,
};

const DECISION_RESPONSE_LIMIT_BYTES: usize = 256 * 1024;

pub struct WasmEnv;

impl StorageBackend for WasmEnv {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        host::storage_read(key)
    }
    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        host::storage_write(key, data)
    }
    fn delete(&self, key: &str) -> Result<(), PluginError> {
        host::storage_delete(key)
    }
}

impl DecisionEnv for WasmEnv {
    fn keypool_acquire(&self, pool: &str) -> Result<(String, String), PluginError> {
        host::keypool_acquire(pool)
    }
    fn keypool_report(&self, pool: &str, key_id: &str, outcome: &str, retry_after_ms: Option<u64>) {
        host::keypool_report(pool, key_id, outcome, retry_after_ms);
    }
    fn http_post_json(
        &self,
        url: &str,
        headers: Vec<Value>,
        body: &Value,
        timeout_ms: u32,
    ) -> Result<HttpCallResult, PluginError> {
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
        let raw_body = read_body_bounded(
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
        host::log(3, message);
    }
}

pub fn select_cas<E: DecisionEnv>(
    cfg: &Value,
    route_ctx: &Value,
    state_key: &str,
    env: &E,
) -> Value {
    let (_, mut state) = affinity::read_cas_json::<E, State>(env, state_key);
    let before = state.clone();
    let out = select_with_env(cfg, &mut state, route_ctx, env);
    if state != before {
        let next_cursor = state.cursor;
        let next_failures = state.failures;
        affinity::cas_update_json::<E, State, _, _>(env, state_key, |cur| {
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
    out
}

pub fn record_outcome_cas<E: StorageBackend>(state_key: &str, args: &Value, env: &E) {
    let cfg = settings("default");
    let outcome = &args["outcome"];
    affinity::cas_update_json::<E, State, _, _>(env, state_key, |state| {
        let before = state.clone();
        record_with_env(&cfg, state, outcome, env);
        (*state != before, ())
    });
}

pub fn describe_with_live_status<E: DecisionEnv>(
    cfg: &Value,
    state_key: &str,
    now_ms: u64,
    env: &E,
) -> Value {
    let (_, mut state) = affinity::read_cas_json::<E, State>(env, state_key);
    let demoted = state
        .failures
        .values()
        .filter(|v| v.as_u64().unwrap_or(0) >= BREAKER_THRESHOLD)
        .count();
    let rt_status = select_with_env(
        cfg,
        &mut state,
        &json!({"op": "status", "now_ms": now_ms}),
        env,
    );
    describe_with_status(cfg, Some(&rt_status), demoted)
}
