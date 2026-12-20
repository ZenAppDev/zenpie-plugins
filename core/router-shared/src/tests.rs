mod concurrency;
mod decision_flow;
mod static_routing;
mod ui_decl;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::affinity::{CAS_MAGIC, StorageBackend};
use crate::{DecisionEnv, HttpCallResult, State, select_with_env};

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
    let arr = v
        .as_array()
        .or_else(|| v.get("candidates").and_then(Value::as_array))
        .expect("array");
    arr.iter()
        .map(|c| {
            c["provider"]
                .as_str()
                .or_else(|| c["peer_id"].as_str())
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

struct CasCell {
    ver: u64,
    cas_framed: bool,
    payload: Vec<u8>,
}

#[derive(Default)]
struct MockInner {
    kv: BTreeMap<String, CasCell>,
    mem_reads: usize,
    mem_writes: usize,
    http_queue: VecDeque<Result<HttpCallResult, PluginError>>,
    http_seen: Vec<(String, Value, u32)>,
    key_reports: Vec<(String, String, String, Option<u64>)>,
    key_available: bool,
    logs: Vec<String>,
}

#[derive(Clone)]
struct MockEnv {
    inner: Arc<Mutex<MockInner>>,
}

impl MockEnv {
    fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(MockInner {
                key_available: true,
                ..MockInner::default()
            })),
        }
    }

    fn push_http(&self, r: Result<HttpCallResult, PluginError>) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .http_queue
            .push_back(r);
    }

    fn push_jev_choice(&self, choice: &str, conf: f64, elapsed_ms: u64) {
        let body = serde_json::to_vec(&json!({
            "model": "jev-1.13.0",
            "answers": {
                "candidate": {
                    "type": "choice",
                    "choice": choice,
                    "probabilities": { choice: conf },
                    "confidence": conf
                }
            }
        }))
        .expect("json");
        self.push_http(Ok(HttpCallResult {
            status: 200,
            headers: json!([]),
            body,
            elapsed_ms,
        }));
    }

    fn push_openai_choice(&self, choice: &str, conf: f64, elapsed_ms: u64) {
        let content = json!({"candidate": choice, "confidence": conf}).to_string();
        let body = serde_json::to_vec(&json!({
            "choices": [{"message": {"role": "assistant", "content": content}}]
        }))
        .expect("json");
        self.push_http(Ok(HttpCallResult {
            status: 200,
            headers: json!([]),
            body,
            elapsed_ms,
        }));
    }

    fn http_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .http_seen
            .len()
    }

    fn http_seen(&self) -> Vec<(String, Value, u32)> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .http_seen
            .clone()
    }

    fn key_reports(&self) -> Vec<(String, String, String, Option<u64>)> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .key_reports
            .clone()
    }

    fn logs(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .logs
            .clone()
    }

    fn mem_io_counts(&self) -> (usize, usize) {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        (g.mem_reads, g.mem_writes)
    }
}

impl StorageBackend for MockEnv {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if key.starts_with("mem.") {
            g.mem_reads += 1;
        }
        let Some(cell) = g.kv.get(key) else {
            return Ok(None);
        };
        if cell.cas_framed {
            let mut out = Vec::with_capacity(16 + cell.payload.len());
            out.extend_from_slice(CAS_MAGIC);
            out.extend_from_slice(&cell.ver.to_le_bytes());
            out.extend_from_slice(&cell.payload);
            Ok(Some(out))
        } else {
            Ok(Some(cell.payload.clone()))
        }
    }

    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if key.starts_with("mem.") {
            g.mem_writes += 1;
        }
        if data.len() >= 16 && &data[..8] == CAS_MAGIC {
            let mut vb = [0u8; 8];
            vb.copy_from_slice(&data[8..16]);
            let expected = u64::from_le_bytes(vb);
            let actual = g.kv.get(key).map_or(0, |c| c.ver);
            if actual != expected {
                return Err(PluginError::new("state-mismatch", "cas conflict"));
            }
            g.kv.insert(
                key.to_string(),
                CasCell {
                    ver: actual + 1,
                    cas_framed: true,
                    payload: data[16..].to_vec(),
                },
            );
        } else {
            let actual = g.kv.get(key).map_or(0, |c| c.ver);
            g.kv.insert(
                key.to_string(),
                CasCell {
                    ver: actual + 1,
                    cas_framed: false,
                    payload: data.to_vec(),
                },
            );
        }
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), PluginError> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.kv.remove(key);
        Ok(())
    }
}

impl DecisionEnv for MockEnv {
    fn keypool_acquire(&self, _pool: &str) -> Result<(String, String), PluginError> {
        let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if g.key_available {
            Ok(("1".into(), "sk-dec-test".into()))
        } else {
            Err(PluginError::quota_exhausted("empty pool", None))
        }
    }

    fn keypool_report(&self, pool: &str, key_id: &str, outcome: &str, retry_after_ms: Option<u64>) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .key_reports
            .push((
                pool.to_string(),
                key_id.to_string(),
                outcome.to_string(),
                retry_after_ms,
            ));
    }

    fn http_post_json(
        &self,
        url: &str,
        _headers: Vec<Value>,
        body: &Value,
        timeout_ms: u32,
    ) -> Result<HttpCallResult, PluginError> {
        let mut g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        g.http_seen
            .push((url.to_string(), body.clone(), timeout_ms));
        g.http_queue
            .pop_front()
            .unwrap_or_else(|| Err(PluginError::internal("no mock response")))
    }

    fn log_warn(&self, message: &str) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .logs
            .push(message.to_string());
    }
}

fn decision_settings(kind: &str, cap: usize) -> Value {
    json!({
        "routes": [
            {
                "name": "smart-coding",
                "strategy": "failover",
                "decision": {
                    "enabled": true,
                    "kind": kind,
                    "base_url": "https://decision.example.com/v1",
                    "model": if kind == "systemone" { "jev-latest" } else { "gpt-4.1-nano" },
                    "pool": "jev-main",
                    "timeout_ms": 800,
                    "min_confidence": 0.6,
                    "affinity_ttl_secs": 3600,
                    "cooldown_secs": 30,
                    "affinity_capacity": cap,
                    "instructions": "拿不准选 __none__。"
                },
                "candidates": [
                    {
                        "id": "sonnet-default",
                        "description": "常规开发",
                        "plugin": "provider-std",
                        "provider": "anthropic",
                        "model": "claude-sonnet-4-5",
                        "protocol": "anthropic"
                    },
                    {
                        "id": "opus-deep",
                        "description": "复杂重构",
                        "plugin": "provider-std",
                        "provider": "anthropic",
                        "model": "claude-opus-4-6",
                        "protocol": "anthropic"
                    },
                    {
                        "id": "text-fast",
                        "description": "简单文本",
                        "supports_images": false,
                        "plugin": "provider-std",
                        "provider": "anthropic",
                        "model": "claude-haiku-4-5",
                        "protocol": "anthropic"
                    }
                ]
            },
            {
                "name": "static-plain",
                "strategy": "failover",
                "candidates": [
                    {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o"}
                ]
            }
        ]
    })
}

struct StepInput<'a> {
    session_key: &'a str,
    now_ms: u64,
    first_user_hash: &'a str,
    has_images: bool,
    is_compact: bool,
}

impl<'a> StepInput<'a> {
    fn new(session_key: &'a str, now_ms: u64, first_user_hash: &'a str) -> Self {
        Self {
            session_key,
            now_ms,
            first_user_hash,
            has_images: false,
            is_compact: false,
        }
    }
}

fn route_step(cfg: &Value, st: &mut State, env: &MockEnv, input: StepInput<'_>) -> Value {
    let step1 = json!({
        "op": "route",
        "model": "smart-coding",
        "protocol": "anthropic",
        "agent": "claude",
        "stream": true,
        "now_ms": input.now_ms,
        "session_key": input.session_key,
        "first_user_hash": input.first_user_hash,
        "has_images": input.has_images,
        "is_compact": input.is_compact,
        "prompt_digest": null
    });
    let r1 = select_with_env(cfg, st, &step1, env);
    if r1.get("need_prompt_digest").and_then(Value::as_bool) != Some(true) {
        return r1;
    }
    let mut step2 = step1;
    step2["prompt_digest"] = json!({
        "last_user": "design concurrency",
        "input_chars": 120,
        "truncated": false
    });
    select_with_env(cfg, st, &step2, env)
}
