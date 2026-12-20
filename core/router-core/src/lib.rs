//! `router-core`：ZenPie 默认独占路由插件（`router` 槽位）。
//!
//! 在两档跨协议回退、静态策略（`failover` / `round_robin` / `random`）、单跳 Peer 候选、安全域防外泄与逻辑别名的基础上，
//! 支持决策路由、会话亲和与动态熔断：
//!
//! - **协议匹配**：支持 `openai` / `anthropic` / `gemini` 与多协议 `"protocols": [...]` 数组；
//! - **按路由组开启轻量决策模型**：支持 Jev 原生协议（`kind = "systemone"`）与 OpenAI 兼容聊天协议（`kind = "openai_chat"`）；
//! - **会话亲和保护提示词缓存**：默认 10,000 条容量（64 分片 `mem.aff.00`..`mem.aff.63`，容量 `< 64` 时退化单分片精确 LRU），
//!   默认 60 分钟滑动有效期、4 类打破条件、故障接管原地改绑且旧目标恢复不回切；
//! - **按最近 50 次调用 `p50/p90` 动态超时（200..timeout_ms）与统一 30 秒冷却半开单探测熔断（`mem.lat.<group>`）**；
//! - **两步按需 `prompt_digest`**：未开启决策组、单候选组、亲和命中与熔断冷却期一律 0 摘要构造、0 外部决策请求；
//! - **`op = "status"`**：向宿主 `GET /api/v1/router/status` 暴露每组 `p50/p90`、生效超时、熔断状态与全局亲和命中率。

pub mod affinity;
pub mod breaker;
pub mod config;
mod decision;
pub mod protocol;
mod routing;
#[cfg(test)]
mod tests;
mod ui;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::affinity::StorageBackend;

pub use routing::{
    candidate_protocols, record, record_with_env, route_protocols, select, select_with_env,
};
pub(crate) use ui::describe_candidate;
pub use ui::{describe, describe_with_status, invoke_action};

/// 连续失败多少次后降级到队尾。
pub const BREAKER_THRESHOLD: u64 = 3;

/// 对话生成协议集合（允许经独占 `protocol` 槽位做跨协议互转）。
pub const CHAT_PROTOCOLS: &[&str] = &["openai_chat", "openai_responses", "anthropic", "gemini"];

/// 非对话透传协议集合（严格限制 Tier-1 同协议直通，禁止跨协议转换与外部决策重入）。
pub const PASSTHROUGH_PROTOCOLS: &[&str] =
    &["embeddings", "rerank", "systemone", "images", "videos"];

/// 网关原生支持的推理协议集合（未显式限制协议的 Peer 候选在 `list-models` 中保持向后兼容默认协议集）。
pub const STANDARD_PROTOCOLS: &[&str] = &["openai", "anthropic", "gemini"];

/// 将协议别名归一化为规范协议 ID（大小写不敏感、去除首尾空白）。
pub fn normalize_protocol(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "openai" | "openai_chat" | "openai-chat" | "chat" | "chat_completions" => {
            "openai_chat".into()
        }
        "responses" | "openai_responses" | "openai-responses" => "openai_responses".into(),
        "anthropic" | "claude" | "anthropic_messages" | "anthropic-messages" | "messages" => {
            "anthropic".into()
        }
        "gemini" | "google" | "google_gemini" => "gemini".into(),
        "embeddings" | "embedding" | "openai_embeddings" | "openai-embeddings" => {
            "embeddings".into()
        }
        "rerank" | "reranking" | "openai_rerank" | "cohere_rerank" => "rerank".into(),
        "systemone" | "system_one" | "system-one" | "decisions" | "decision" | "jev" => {
            "systemone".into()
        }
        "images" | "image" | "openai_images" | "openai-images" | "images/generations"
        | "images/edits" => "images".into(),
        "videos" | "video" | "openai_videos" | "openai-videos" => "videos".into(),
        other => other.to_string(),
    }
}

/// 判断协议名是否归一化为非对话透传协议（`embeddings`、`rerank`、`systemone`、`images`、`videos`）。
pub fn is_passthrough_only_protocol(raw: &str) -> bool {
    PASSTHROUGH_PROTOCOLS.contains(&normalize_protocol(raw).as_str())
}

/// 判断协议名是否归一化为对话生成协议（`CHAT_PROTOCOLS`）。
pub fn is_chat_protocol(raw: &str) -> bool {
    CHAT_PROTOCOLS.contains(&normalize_protocol(raw).as_str())
}

/// 两个协议名在归一化语义下是否等价（例如 `"openai"` 与 `"openai_chat"`）。
pub fn same_protocol(a: &str, b: &str) -> bool {
    normalize_protocol(a) == normalize_protocol(b)
}

/// 运行期状态（存于宿主易失内存键 `mem.router.state`，避免热路径落盘与并发覆盖）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct State {
    /// 轮询游标：`route → counter`。
    pub cursor: serde_json::Map<String, Value>,
    /// 连续失败：`plugin/provider/model` 或 `peer:<peer_id>/model` → n。
    pub failures: serde_json::Map<String, Value>,
}

impl affinity::JsonState for State {
    fn from_json(v: &Value) -> Self {
        Self::from_json(v)
    }

    fn to_json(&self) -> Value {
        Self::to_json(self)
    }
}

#[cfg(all(target_arch = "wasm32", feature = "wasm-exports"))]
const ROUTER_STATE_KEY: &str = "mem.router.state";
#[cfg(all(target_arch = "wasm32", feature = "wasm-exports"))]
const DECISION_RESPONSE_LIMIT_BYTES: usize = 256 * 1024;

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

/// 一次外部决策 HTTP 调用的结果。
#[derive(Debug, Clone)]
pub struct HttpCallResult {
    pub status: u16,
    pub headers: Value,
    pub body: Vec<u8>,
    pub elapsed_ms: u64,
}

/// 决策选路所需的宿主能力抽象（Wasm 下委托 `host::*`，原生单测下挂载线程安全桩）。
pub trait DecisionEnv: StorageBackend {
    fn keypool_acquire(&self, pool: &str) -> Result<(String, String), PluginError>;
    fn keypool_report(&self, pool: &str, key_id: &str, outcome: &str, retry_after_ms: Option<u64>);
    fn http_post_json(
        &self,
        url: &str,
        headers: Vec<Value>,
        body: &Value,
        timeout_ms: u32,
    ) -> Result<HttpCallResult, PluginError>;
    fn log_warn(&self, message: &str);
}

/// 静态无外部能力环境（供纯函数 `select` / `record` 兼容入口使用）。
#[derive(Debug, Default)]
pub struct NoopEnv;

impl StorageBackend for NoopEnv {
    fn read(&self, _key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        Ok(None)
    }
    fn write(&self, _key: &str, _data: &[u8]) -> Result<(), PluginError> {
        Ok(())
    }
    fn delete(&self, _key: &str) -> Result<(), PluginError> {
        Ok(())
    }
}

impl DecisionEnv for NoopEnv {
    fn keypool_acquire(&self, _pool: &str) -> Result<(String, String), PluginError> {
        Err(PluginError::unsupported("noop keypool"))
    }
    fn keypool_report(
        &self,
        _pool: &str,
        _key_id: &str,
        _outcome: &str,
        _retry_after_ms: Option<u64>,
    ) {
    }
    fn http_post_json(
        &self,
        _url: &str,
        _headers: Vec<Value>,
        _body: &Value,
        _timeout_ms: u32,
    ) -> Result<HttpCallResult, PluginError> {
        Err(PluginError::unsupported("noop http"))
    }
    fn log_warn(&self, _message: &str) {}
}

pub(crate) fn str_field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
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

/// Wasm 导出与宿主环境绑定。`router-auto` 以 `default-features = false` 复用选路实现时关闭本模块，
/// 避免重复导出 ABI 符号；默认开启，`router-core` 自身行为不变。
#[cfg(feature = "wasm-exports")]
mod wasm_exports {
    use super::*;
    use zenpie_plugin::result;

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
        fn keypool_report(
            &self,
            pool: &str,
            key_id: &str,
            outcome: &str,
            retry_after_ms: Option<u64>,
        ) {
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
        let out = select_with_env(&cfg, &mut state, &args["route-ctx"], &WasmEnv);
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
            record_with_env(&cfg, state, outcome, &WasmEnv);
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
        let rt_status = select_with_env(
            &cfg,
            &mut state,
            &json!({"op": "status", "now_ms": now_ms}),
            &WasmEnv,
        );
        result(Ok(describe_with_status(&cfg, Some(&rt_status), demoted)))
    }

    fn wasm_invoke_action(args: Value) -> Option<Value> {
        result(invoke_action(&args))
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
}
