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
pub mod protocol;

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, retry_after_ms};

use crate::affinity::{BindOutcome, BindParams, RebindParams, StorageBackend};
use crate::breaker::{BreakerFeedback, CallPermit};
use crate::config::{
    DecisionConfig, ResolvedCandidate, effective_global_capacity, resolve_candidates,
};
use crate::protocol::ParsedDecision;

/// 连续失败多少次后降级到队尾。
pub const BREAKER_THRESHOLD: u64 = 3;

/// 对话生成协议集合（允许经独占 `protocol` 槽位做跨协议互转）。
pub const CHAT_PROTOCOLS: &[&str] = &["openai_chat", "openai_responses", "anthropic", "gemini"];

/// 非对话透传协议集合（严格限制 Tier-1 同协议直通，禁止跨协议转换与外部决策重入）。
pub const PASSTHROUGH_PROTOCOLS: &[&str] = &["embeddings", "rerank", "systemone"];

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
        other => other.to_string(),
    }
}

/// 判断协议名是否归一化为非对话透传协议（`embeddings`、`rerank`、`systemone`）。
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

/// 解析候选生效的规范协议列表（Peer 未声明时返回 `None` 表示全协议透传；本机未声明时缺省 `["openai_chat"]`）。
fn effective_canonical_protocols(c: &Value) -> Option<Vec<String>> {
    let declared = candidate_protocols(c);
    if !declared.is_empty() {
        let mut out = Vec::new();
        for p in declared {
            let norm = normalize_protocol(&p);
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
        return Some(out);
    }
    if is_peer(c) {
        None
    } else {
        Some(vec!["openai_chat".into()])
    }
}

fn protocol_matches(c: &Value, protocol: &str) -> bool {
    match effective_canonical_protocols(c) {
        None => true,
        Some(protos) => protos.iter().any(|p| same_protocol(p, protocol)),
    }
}

/// 若候选不支持入站 `inbound` 协议，但支持 `translatable` 列表中的某个目标协议，按偏好顺序返回首个可转换目标协议。
///
/// 非对话透传协议（`PASSTHROUGH_PROTOCOLS`）双向隔离：
/// - 入站为透传协议时永不进入 Tier 2；
/// - 仅声明透传协议的纯透传候选永不作为对话请求的 Tier 2 跨协议目标。
fn pick_translatable_protocol(c: &Value, inbound: &str, translatable: &[String]) -> Option<String> {
    if translatable.is_empty() || is_passthrough_only_protocol(inbound) {
        return None;
    }
    let protos = effective_canonical_protocols(c)?;
    if !protos.iter().any(|p| !is_passthrough_only_protocol(p)) {
        return None;
    }
    if protos.iter().any(|p| same_protocol(p, inbound)) {
        return None;
    }
    for target in translatable {
        if is_passthrough_only_protocol(target) {
            continue;
        }
        if protos.iter().any(|p| same_protocol(p, target)) {
            return Some(normalize_protocol(target));
        }
    }
    None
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

fn is_candidate_healthy(state: &State, cand_key: &str) -> bool {
    state
        .failures
        .get(cand_key)
        .and_then(Value::as_u64)
        .unwrap_or(0)
        < BREAKER_THRESHOLD
}

fn order_tier(cands: &mut [ResolvedCandidate], strategy: &str, tick: u64, state: &State) {
    if cands.is_empty() {
        return;
    }
    match strategy {
        "round_robin" => {
            let n = cands.len();
            cands.rotate_left((tick as usize) % n);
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
        }
        _ => {}
    }
    // 熔断：连续失败过多的候选稳定地降到队尾，仍保留作为最后兜底
    cands.sort_by_key(|c| !is_candidate_healthy(state, &c.key));
}

struct PartitionParams<'a> {
    all_resolved: &'a [ResolvedCandidate],
    inbound_protocol: &'a str,
    translatable: &'a [String],
    route_allows_translation: bool,
    require_images: bool,
    strategy: &'a str,
    route_name: &'a str,
}

/// 两档选路（14-protocol-translation.md §5.1）：
/// Tier 1：同协议直通候选永远排在最前；
/// Tier 2：允许跨协议转换且命中 `translatable_protocols` 的异协议候选排在 Tier 1 之后。
fn partition_and_order_candidates(
    p: &PartitionParams<'_>,
    state: &mut State,
) -> Vec<ResolvedCandidate> {
    let mut tier1 = Vec::new();
    let mut tier2 = Vec::new();
    for c in p.all_resolved {
        if is_peer(&c.raw) && peer_id_of(&c.raw).is_none() {
            continue;
        }
        if p.require_images && !c.supports_images {
            continue;
        }
        if protocol_matches(&c.raw, p.inbound_protocol) {
            let mut item = c.clone();
            item.selected_protocol = if is_peer(&c.raw) {
                None
            } else {
                Some(p.inbound_protocol.to_string())
            };
            item.cross_protocol = false;
            tier1.push(item);
            continue;
        }
        let cand_allows_tx = c
            .raw
            .get("allow_protocol_translation")
            .and_then(Value::as_bool)
            .unwrap_or(p.route_allows_translation);
        if cand_allows_tx
            && let Some(target_proto) =
                pick_translatable_protocol(&c.raw, p.inbound_protocol, p.translatable)
        {
            let mut item = c.clone();
            item.selected_protocol = Some(target_proto);
            item.cross_protocol = true;
            tier2.push(item);
        }
    }
    if tier1.is_empty() && tier2.is_empty() {
        return Vec::new();
    }
    let tick = state
        .cursor
        .get(p.route_name)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    order_tier(&mut tier1, p.strategy, tick, state);
    order_tier(&mut tier2, p.strategy, tick, state);
    if matches!(p.strategy, "round_robin" | "random") {
        state
            .cursor
            .insert(p.route_name.to_string(), json!(tick + 1));
    }
    tier1.extend(tier2);
    tier1
}

fn promote_to_front(ordered: &[ResolvedCandidate], target_key: &str) -> Vec<ResolvedCandidate> {
    let mut out = Vec::with_capacity(ordered.len());
    if let Some(pos) = ordered.iter().position(|c| c.key == target_key) {
        out.push(ordered[pos].clone());
        for (idx, c) in ordered.iter().enumerate() {
            if idx != pos {
                out.push(c.clone());
            }
        }
        out
    } else {
        ordered.to_vec()
    }
}

#[derive(Default)]
struct DecisionTrace<'a> {
    status: &'a str,
    affinity: Option<&'a str>,
    affinity_break_reason: Option<&'a str>,
    chosen_candidate: Option<&'a str>,
    confidence: Option<f64>,
    effective_timeout_ms: Option<u64>,
    latency_ms: u64,
    fallback_reason: Option<&'a str>,
}

fn build_decision_trace(t: &DecisionTrace<'_>) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("status".into(), Value::String(t.status.to_string()));
    if let Some(a) = t.affinity {
        obj.insert("affinity".into(), Value::String(a.to_string()));
    }
    if let Some(r) = t.affinity_break_reason {
        obj.insert("affinity_break_reason".into(), Value::String(r.to_string()));
    }
    if let Some(c) = t.chosen_candidate {
        obj.insert("chosen_candidate".into(), Value::String(c.to_string()));
    }
    if let Some(conf) = t.confidence {
        obj.insert("confidence".into(), Value::from(conf));
    }
    if let Some(eff) = t.effective_timeout_ms {
        obj.insert("effective_timeout_ms".into(), Value::from(eff));
    }
    obj.insert("latency_ms".into(), Value::from(t.latency_ms));
    if let Some(fb) = t.fallback_reason {
        obj.insert("fallback_reason".into(), Value::String(fb.to_string()));
    }
    Value::Object(obj)
}

fn empty_route_response() -> Value {
    json!({
        "candidates": [],
        "decision": Value::Null,
    })
}

fn emit_resolved_response(
    ordered: &[ResolvedCandidate],
    route_allows_cross_zone: bool,
    route_allows_translation: bool,
    decision: Value,
) -> Value {
    let cands: Vec<Value> = ordered
        .iter()
        .map(|c| c.emit(route_allows_cross_zone, route_allows_translation, true))
        .collect();
    json!({
        "candidates": cands,
        "decision": decision,
    })
}

/// 纯函数路由决策快捷入口（无外部环境依赖，供单测复用）。
pub fn select(settings: &Value, state: &mut State, ctx: &Value) -> Value {
    select_with_env(settings, state, ctx, &NoopEnv)
}

/// 完整路由决策入口（支持 `list-models`、`status`、两档跨协议静态路由与动态决策 + 会话亲和 + 统一熔断）。
pub fn select_with_env<E: DecisionEnv>(
    settings: &Value,
    state: &mut State,
    ctx: &Value,
    env: &E,
) -> Value {
    let all = routes(settings);
    match ctx.get("op").and_then(Value::as_str) {
        Some("list-models") => {
            let mut items: Vec<Value> = Vec::new();
            let mut seen: Vec<String> = Vec::new();
            for r in &all {
                let Some(name) = r.get("name").and_then(Value::as_str) else {
                    continue;
                };
                seen.push(name.to_string());
                let protos = route_protocols(r);
                let pure_passthrough =
                    !protos.is_empty() && protos.iter().all(|p| is_passthrough_only_protocol(p));
                let mut item = json!({"id": name, "protocols": protos});
                if pure_passthrough
                    || r.get("allow_protocol_translation").and_then(Value::as_bool) == Some(false)
                {
                    item["allow_protocol_translation"] = Value::Bool(false);
                }
                items.push(item);
            }
            for (alias, target_val) in aliases(settings) {
                if seen.contains(&alias) {
                    continue;
                }
                seen.push(alias.clone());
                let mut allow_tx = true;
                let protocols: Vec<String> = match target_val.as_str() {
                    Some(target) => {
                        if let Some(r) = find_route(&all, target) {
                            let protos = route_protocols(r);
                            let pure_passthrough = !protos.is_empty()
                                && protos.iter().all(|p| is_passthrough_only_protocol(p));
                            allow_tx = !pure_passthrough
                                && r.get("allow_protocol_translation")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true);
                            protos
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
                let mut item = json!({"id": alias, "protocols": protocols});
                if !allow_tx {
                    item["allow_protocol_translation"] = Value::Bool(false);
                }
                items.push(item);
            }
            return Value::Array(items);
        }
        Some("status") => {
            let now_ms = ctx.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
            let mut groups = Vec::new();
            for r in &all {
                if let Some(cfg) = DecisionConfig::from_route(r, settings) {
                    let gname = r.get("name").and_then(Value::as_str).unwrap_or_default();
                    groups.push(breaker::group_status(env, gname, &cfg, now_ms).to_json());
                }
            }
            let cap = effective_global_capacity(settings);
            let aff = affinity::summarize_all_shards(env, cap, now_ms).to_json();
            return json!({
                "groups": groups,
                "affinity": aff,
            });
        }
        _ => {}
    }

    let model = ctx.get("model").and_then(Value::as_str).unwrap_or_default();
    let raw_protocol = ctx
        .get("canonical_protocol")
        .and_then(Value::as_str)
        .or_else(|| ctx.get("protocol").and_then(Value::as_str))
        .unwrap_or("openai_chat");
    let inbound_protocol = normalize_protocol(raw_protocol);
    let passthrough_inbound = is_passthrough_only_protocol(&inbound_protocol);
    let translatable: Vec<String> = if passthrough_inbound {
        Vec::new()
    } else {
        ctx.get("translatable_protocols")
            .and_then(Value::as_array)
            .map(|arr| {
                let mut out = Vec::new();
                for item in arr {
                    if let Some(s) = item.as_str() {
                        let norm = normalize_protocol(s);
                        if !norm.is_empty()
                            && norm != inbound_protocol
                            && !is_passthrough_only_protocol(&norm)
                            && !out.contains(&norm)
                        {
                            out.push(norm);
                        }
                    }
                }
                out
            })
            .unwrap_or_default()
    };
    let Some(route) = resolve_route(settings, &all, model) else {
        return empty_route_response();
    };
    let route_name = route
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let route_allows_cross_zone = route
        .get("allow_cross_zone_fallback")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let route_allows_translation = !passthrough_inbound
        && route
            .get("allow_protocol_translation")
            .and_then(Value::as_bool)
            .unwrap_or(true);
    let raw_cands: Vec<Value> = route
        .get("candidates")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let all_resolved = resolve_candidates(&raw_cands);
    let strategy = route
        .get("strategy")
        .and_then(Value::as_str)
        .unwrap_or("failover");

    // 1. 未开启决策的静态路由组，或入站为非对话透传协议（`embeddings` / `rerank` / `systemone`）：
    //    强制跳过外部决策与 `need_prompt_digest`（防止 `/v1/systemone` 递归外呼或把重排文档当聊天历史），
    //    零 mem.* 读写、仅做 Tier-1 同协议选路（对话协议保持两档跨协议），统一返回结构化 `{candidates, decision: null}`。
    let dec_cfg = if passthrough_inbound {
        None
    } else {
        DecisionConfig::from_route(&route, settings)
    };
    let Some(dec_cfg) = dec_cfg else {
        let cands = partition_and_order_candidates(
            &PartitionParams {
                all_resolved: &all_resolved,
                inbound_protocol: &inbound_protocol,
                translatable: &translatable,
                route_allows_translation,
                require_images: false,
                strategy,
                route_name: &route_name,
            },
            state,
        );
        if cands.is_empty() {
            return empty_route_response();
        }
        return json!({
            "candidates": cands
                .iter()
                .map(|c| c.emit(route_allows_cross_zone, route_allows_translation, false))
                .collect::<Vec<_>>(),
            "decision": Value::Null,
        });
    };

    // 2. 开启决策的路由组
    let now_ms = ctx.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let session_key = ctx
        .get("session_key")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let first_user_hash = ctx
        .get("first_user_hash")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let has_images = ctx
        .get("has_images")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_compact = ctx
        .get("is_compact")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_prompt_digest = ctx.get("prompt_digest").is_some_and(|v| v.is_object());

    let compat_cands = partition_and_order_candidates(
        &PartitionParams {
            all_resolved: &all_resolved,
            inbound_protocol: &inbound_protocol,
            translatable: &translatable,
            route_allows_translation,
            require_images: has_images,
            strategy,
            route_name: &route_name,
        },
        state,
    );
    if compat_cands.is_empty() {
        return empty_route_response();
    }

    let healthy_compat: Vec<ResolvedCandidate> = compat_cands
        .iter()
        .filter(|c| is_candidate_healthy(state, &c.key))
        .cloned()
        .collect();
    let eligible: Vec<ResolvedCandidate> = if healthy_compat.is_empty() {
        compat_cands.clone()
    } else {
        healthy_compat
    };
    let eligible_keys: BTreeSet<String> = eligible.iter().map(|c| c.key.clone()).collect();

    // Step A: 只读查会话亲和记录（Step 1 未命中时绝不提前修改记录，留给 Step 2 准确记录 broken/created）
    let mut break_reason: Option<&'static str> = None;
    if let Some(rec) = affinity::lookup(env, session_key, dec_cfg.affinity_capacity, now_ms)
        && rec.route_group == route_name
    {
        let exists_in_route = all_resolved.iter().any(|c| c.key == rec.candidate_key);
        let healthy = is_candidate_healthy(state, &rec.candidate_key);
        if !exists_in_route || !healthy {
            break_reason = Some("target_unhealthy");
        } else if let Some(matched) = compat_cands.iter().find(|c| c.key == rec.candidate_key) {
            let compacted = is_compact
                || (!rec.first_user_hash.is_empty() && rec.first_user_hash != first_user_hash);
            if compacted {
                break_reason = Some("context_compacted");
            } else {
                // 亲和命中（最短路径）：0 摘要、0 外呼、顺延 60 分钟滑动 TTL
                let _ = affinity::touch_hit(
                    env,
                    session_key,
                    &matched.key,
                    dec_cfg.affinity_capacity,
                    now_ms,
                    dec_cfg.affinity_ttl_ms(),
                );
                let ordered = promote_to_front(&compat_cands, &matched.key);
                let trace = build_decision_trace(&DecisionTrace {
                    status: "affinity_hit",
                    affinity: Some("hit"),
                    chosen_candidate: Some(&matched.id),
                    ..DecisionTrace::default()
                });
                return emit_resolved_response(
                    &ordered,
                    route_allows_cross_zone,
                    route_allows_translation,
                    trace,
                );
            }
        } else {
            break_reason = Some("capability_mismatch");
        }
    }

    let was_broken = break_reason.is_some();
    let affinity_state_str = if was_broken { "broken" } else { "created" };
    let run_ctx = DecisionRunCtx {
        compat_cands: &compat_cands,
        route_name: &route_name,
        dec_cfg: &dec_cfg,
        route_allows_cross_zone,
        route_allows_translation,
        session_key,
        first_user_hash,
        now_ms,
        was_broken,
        affinity_state_str,
        break_reason,
        eligible_keys: &eligible_keys,
    };

    // Step B: 过滤后仅剩 1 个可用候选 → 直接选用并写入亲和，0 摘要、0 外呼
    if eligible.len() == 1 {
        let only = &eligible[0];
        let _ = affinity::bind_after_decision(
            env,
            &BindParams {
                session_key,
                route_group: &route_name,
                candidate_id: &only.id,
                candidate_key: &only.key,
                first_user_hash,
                total_capacity: dec_cfg.affinity_capacity,
                now_ms,
                ttl_ms: dec_cfg.affinity_ttl_ms(),
                was_broken,
                eligible_healthy_keys: &eligible_keys,
            },
        );
        let ordered = promote_to_front(&compat_cands, &only.key);
        let trace = build_decision_trace(&DecisionTrace {
            status: "single_candidate",
            affinity: Some(affinity_state_str),
            affinity_break_reason: break_reason,
            chosen_candidate: Some(&only.id),
            ..DecisionTrace::default()
        });
        return emit_resolved_response(
            &ordered,
            route_allows_cross_zone,
            route_allows_translation,
            trace,
        );
    }

    // Step C: Step 1（尚未提供 prompt_digest）
    if !has_prompt_digest {
        if breaker::is_open_readonly(env, &route_name, now_ms) {
            // 熔断冷却中：0ms 短路回落，不请求摘要、不外呼，默认首位健康候选记入亲和
            return finalize_fallback(
                env,
                &run_ctx,
                &eligible[0],
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: None,
                    latency_ms: 0,
                    reason: "breaker_open",
                },
            );
        }
        return json!({"need_prompt_digest": true});
    }

    // Step D: Step 2（已拿到脱敏 prompt_digest，申请熔断器单探测/常规许可并调用决策后端）
    let permit = breaker::acquire_call_slot(env, &route_name, &dec_cfg, now_ms);
    let (eff_timeout_ms, is_probe) = match permit {
        CallPermit::SkipBreakerOpen => {
            return finalize_fallback(
                env,
                &run_ctx,
                &eligible[0],
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: None,
                    latency_ms: 0,
                    reason: "breaker_open",
                },
            );
        }
        CallPermit::Normal {
            effective_timeout_ms,
        } => (effective_timeout_ms, false),
        CallPermit::Probe {
            effective_timeout_ms,
        } => (effective_timeout_ms, true),
    };

    let default_first = &eligible[0];

    let Some(kind) = dec_cfg.kind else {
        breaker::record_feedback(
            env,
            &route_name,
            &dec_cfg,
            now_ms,
            is_probe,
            BreakerFeedback::NoSampleReleaseProbe,
        );
        return finalize_fallback(
            env,
            &run_ctx,
            default_first,
            &FallbackInfo {
                confidence: None,
                effective_timeout_ms: Some(eff_timeout_ms),
                latency_ms: 0,
                reason: "invalid_output",
            },
        );
    };

    if dec_cfg.base_url.is_empty() || dec_cfg.model.is_empty() {
        breaker::record_feedback(
            env,
            &route_name,
            &dec_cfg,
            now_ms,
            is_probe,
            BreakerFeedback::NoSampleReleaseProbe,
        );
        return finalize_fallback(
            env,
            &run_ctx,
            default_first,
            &FallbackInfo {
                confidence: None,
                effective_timeout_ms: Some(eff_timeout_ms),
                latency_ms: 0,
                reason: "invalid_output",
            },
        );
    }

    let (key_id, secret) = if dec_cfg.pool.is_empty() {
        breaker::record_feedback(
            env,
            &route_name,
            &dec_cfg,
            now_ms,
            is_probe,
            BreakerFeedback::NoSampleReleaseProbe,
        );
        return finalize_fallback(
            env,
            &run_ctx,
            default_first,
            &FallbackInfo {
                confidence: None,
                effective_timeout_ms: Some(eff_timeout_ms),
                latency_ms: 0,
                reason: "key_unavailable",
            },
        );
    } else {
        match env.keypool_acquire(&dec_cfg.pool) {
            Ok(pair) => pair,
            Err(_) => {
                breaker::record_feedback(
                    env,
                    &route_name,
                    &dec_cfg,
                    now_ms,
                    is_probe,
                    BreakerFeedback::NoSampleReleaseProbe,
                );
                return finalize_fallback(
                    env,
                    &run_ctx,
                    default_first,
                    &FallbackInfo {
                        confidence: None,
                        effective_timeout_ms: Some(eff_timeout_ms),
                        latency_ms: 0,
                        reason: "key_unavailable",
                    },
                );
            }
        }
    };

    let (url, req_body) = protocol::build_request(kind, &dec_cfg, ctx, &eligible);
    let headers = vec![
        header("authorization", &format!("Bearer {secret}")),
        header("content-type", "application/json"),
        header("accept", "application/json"),
    ];

    let http_res = env.http_post_json(&url, headers, &req_body, eff_timeout_ms as u32);
    match http_res {
        Err(e) if e.code == "timeout" => {
            // 超时按触发阈值计入熔断窗口，且绝不向 KeyPool 上报 transient-error（防单 Key 池被冻结 15s）
            breaker::record_feedback(
                env,
                &route_name,
                &dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::FailureLatency(eff_timeout_ms),
            );
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: eff_timeout_ms,
                    reason: "timeout",
                },
            )
        }
        Err(e) if e.code == "capability-denied" => {
            // 域名未授权：未发请求，不刷熔断、不回报 KeyPool
            breaker::record_feedback(
                env,
                &route_name,
                &dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: 0,
                    reason: "host_not_granted",
                },
            )
        }
        Err(_) => {
            breaker::record_feedback(
                env,
                &route_name,
                &dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::FailureLatency(0),
            );
            env.keypool_report(&dec_cfg.pool, &key_id, "transient-error", None);
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: 0,
                    reason: "http_error",
                },
            )
        }
        Ok(res) if res.status == 401 || res.status == 403 => {
            breaker::record_feedback(
                env,
                &route_name,
                &dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            env.keypool_report(&dec_cfg.pool, &key_id, "unauthorized", None);
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason: "key_unavailable",
                },
            )
        }
        Ok(res) if res.status == 429 => {
            breaker::record_feedback(
                env,
                &route_name,
                &dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            env.keypool_report(
                &dec_cfg.pool,
                &key_id,
                "rate-limited",
                retry_after_ms(&res.headers),
            );
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason: "key_unavailable",
                },
            )
        }
        Ok(res) if res.status >= 500 => {
            breaker::record_feedback(
                env,
                &route_name,
                &dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::FailureLatency(res.elapsed_ms),
            );
            env.keypool_report(&dec_cfg.pool, &key_id, "transient-error", None);
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason: "http_error",
                },
            )
        }
        Ok(res) if !(200..300).contains(&res.status) => {
            breaker::record_feedback(
                env,
                &route_name,
                &dec_cfg,
                now_ms,
                is_probe,
                BreakerFeedback::NoSampleReleaseProbe,
            );
            env.keypool_report(&dec_cfg.pool, &key_id, "ok", None);
            finalize_fallback(
                env,
                &run_ctx,
                default_first,
                &FallbackInfo {
                    confidence: None,
                    effective_timeout_ms: Some(eff_timeout_ms),
                    latency_ms: res.elapsed_ms,
                    reason: "http_error",
                },
            )
        }
        Ok(res) => {
            env.keypool_report(&dec_cfg.pool, &key_id, "ok", None);
            let valid_ids: BTreeSet<&str> = eligible.iter().map(|c| c.id.as_str()).collect();
            match protocol::parse_response(kind, &res.body, &valid_ids) {
                ParsedDecision::Choice {
                    candidate_id,
                    confidence,
                } if confidence >= dec_cfg.min_confidence => {
                    breaker::record_feedback(
                        env,
                        &route_name,
                        &dec_cfg,
                        now_ms,
                        is_probe,
                        BreakerFeedback::SuccessLatency(res.elapsed_ms),
                    );
                    let picked = eligible
                        .iter()
                        .find(|c| c.id == candidate_id)
                        .unwrap_or(default_first);
                    let final_cand = bind_and_resolve_winner(env, &run_ctx, picked);
                    let ordered = promote_to_front(&compat_cands, &final_cand.key);
                    let trace = build_decision_trace(&DecisionTrace {
                        status: "selected",
                        affinity: Some(affinity_state_str),
                        affinity_break_reason: break_reason,
                        chosen_candidate: Some(&final_cand.id),
                        confidence: Some(confidence),
                        effective_timeout_ms: Some(eff_timeout_ms),
                        latency_ms: res.elapsed_ms,
                        fallback_reason: None,
                    });
                    emit_resolved_response(
                        &ordered,
                        route_allows_cross_zone,
                        route_allows_translation,
                        trace,
                    )
                }
                ParsedDecision::Choice { confidence, .. } => {
                    breaker::record_feedback(
                        env,
                        &route_name,
                        &dec_cfg,
                        now_ms,
                        is_probe,
                        BreakerFeedback::SuccessLatency(res.elapsed_ms),
                    );
                    finalize_fallback(
                        env,
                        &run_ctx,
                        default_first,
                        &FallbackInfo {
                            confidence: Some(confidence),
                            effective_timeout_ms: Some(eff_timeout_ms),
                            latency_ms: res.elapsed_ms,
                            reason: "low_confidence",
                        },
                    )
                }
                ParsedDecision::NoneMatched { confidence } => {
                    breaker::record_feedback(
                        env,
                        &route_name,
                        &dec_cfg,
                        now_ms,
                        is_probe,
                        BreakerFeedback::SuccessLatency(res.elapsed_ms),
                    );
                    finalize_fallback(
                        env,
                        &run_ctx,
                        default_first,
                        &FallbackInfo {
                            confidence: Some(confidence),
                            effective_timeout_ms: Some(eff_timeout_ms),
                            latency_ms: res.elapsed_ms,
                            reason: "none_matched",
                        },
                    )
                }
                ParsedDecision::InvalidOutput(reason_code) => {
                    // 仅记结构化元数据，绝不回显响应体或提问原文
                    env.log_warn(&format!(
                        "router-core 决策响应校验未通过：route={route_name} kind={} reason={reason_code} body_bytes={}",
                        kind.as_str(),
                        res.body.len()
                    ));
                    breaker::record_feedback(
                        env,
                        &route_name,
                        &dec_cfg,
                        now_ms,
                        is_probe,
                        BreakerFeedback::InvalidOutput,
                    );
                    finalize_fallback(
                        env,
                        &run_ctx,
                        default_first,
                        &FallbackInfo {
                            confidence: None,
                            effective_timeout_ms: Some(eff_timeout_ms),
                            latency_ms: res.elapsed_ms,
                            reason: "invalid_output",
                        },
                    )
                }
            }
        }
    }
}

struct DecisionRunCtx<'a> {
    compat_cands: &'a [ResolvedCandidate],
    route_name: &'a str,
    dec_cfg: &'a DecisionConfig,
    route_allows_cross_zone: bool,
    route_allows_translation: bool,
    session_key: &'a str,
    first_user_hash: &'a str,
    now_ms: u64,
    was_broken: bool,
    affinity_state_str: &'a str,
    break_reason: Option<&'a str>,
    eligible_keys: &'a BTreeSet<String>,
}

struct FallbackInfo<'a> {
    confidence: Option<f64>,
    effective_timeout_ms: Option<u64>,
    latency_ms: u64,
    reason: &'a str,
}

fn bind_and_resolve_winner<'a>(
    env: &impl StorageBackend,
    ctx: &DecisionRunCtx<'a>,
    picked: &'a ResolvedCandidate,
) -> &'a ResolvedCandidate {
    match affinity::bind_after_decision(
        env,
        &BindParams {
            session_key: ctx.session_key,
            route_group: ctx.route_name,
            candidate_id: &picked.id,
            candidate_key: &picked.key,
            first_user_hash: ctx.first_user_hash,
            total_capacity: ctx.dec_cfg.affinity_capacity,
            now_ms: ctx.now_ms,
            ttl_ms: ctx.dec_cfg.affinity_ttl_ms(),
            was_broken: ctx.was_broken,
            eligible_healthy_keys: ctx.eligible_keys,
        },
    ) {
        BindOutcome::BoundNew => picked,
        BindOutcome::AdoptedExisting { candidate_key, .. } => ctx
            .compat_cands
            .iter()
            .find(|c| c.key == candidate_key)
            .unwrap_or(picked),
    }
}

fn finalize_fallback(
    env: &impl StorageBackend,
    ctx: &DecisionRunCtx<'_>,
    default_first: &ResolvedCandidate,
    info: &FallbackInfo<'_>,
) -> Value {
    let final_cand = bind_and_resolve_winner(env, ctx, default_first);
    let ordered = promote_to_front(ctx.compat_cands, &final_cand.key);
    let trace = build_decision_trace(&DecisionTrace {
        status: "fallback",
        affinity: Some(ctx.affinity_state_str),
        affinity_break_reason: ctx.break_reason,
        chosen_candidate: Some(&final_cand.id),
        confidence: info.confidence,
        effective_timeout_ms: info.effective_timeout_ms,
        latency_ms: info.latency_ms,
        fallback_reason: Some(info.reason),
    });
    emit_resolved_response(
        &ordered,
        ctx.route_allows_cross_zone,
        ctx.route_allows_translation,
        trace,
    )
}

/// 记录一次结果（纯函数快捷入口）。
pub fn record(state: &mut State, outcome: &Value) {
    record_with_env(&json!({}), state, outcome, &NoopEnv);
}

/// 记录一次结果：更新候选连续失败计数，并对开启决策的路由组处理故障原地改绑与全败清理。
pub fn record_with_env<E: StorageBackend>(
    settings: &Value,
    state: &mut State,
    outcome: &Value,
    env: &E,
) {
    let target = str_field(outcome, "target").unwrap_or("provider");
    let ok = outcome.get("ok").and_then(Value::as_bool).unwrap_or(false);
    // 缺省视为 true；宿主对常规 400/422 显式传 false
    let affinity_break = outcome
        .get("affinity_break")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let cand_key = candidate_key(outcome);

    if target != "route" {
        if ok {
            state.failures.remove(&cand_key);
        } else if affinity_break {
            let n = state
                .failures
                .get(&cand_key)
                .and_then(Value::as_u64)
                .unwrap_or(0)
                + 1;
            state.failures.insert(cand_key.clone(), json!(n));
        }
    }

    let Some(session_key) = str_field(outcome, "session_key") else {
        return;
    };
    let Some(route_model) = str_field(outcome, "route_model") else {
        return;
    };
    let all = routes(settings);
    let Some(route) = resolve_route(settings, &all, route_model) else {
        return;
    };
    let Some(dec_cfg) = DecisionConfig::from_route(&route, settings) else {
        return;
    };
    let route_name = route
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(route_model);
    let now_ms = outcome.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let failover_rebind = outcome
        .get("failover_rebind")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let clear_affinity = outcome
        .get("clear_affinity")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if ok && failover_rebind && target != "route" {
        let raw_cands: Vec<Value> = route
            .get("candidates")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let resolved = resolve_candidates(&raw_cands);
        let cand_id = str_field(outcome, "id")
            .map(str::to_string)
            .or_else(|| {
                resolved
                    .iter()
                    .find(|c| c.key == cand_key)
                    .map(|c| c.id.clone())
            })
            .unwrap_or_else(|| cand_key.clone());
        let first_user_hash = str_field(outcome, "first_user_hash").unwrap_or_default();
        affinity::rebind_on_failover(
            env,
            &RebindParams {
                session_key,
                route_group: route_name,
                candidate_id: &cand_id,
                candidate_key: &cand_key,
                first_user_hash,
                total_capacity: dec_cfg.affinity_capacity,
                now_ms,
                ttl_ms: dec_cfg.affinity_ttl_ms(),
            },
        );
    } else if clear_affinity {
        let failed_key = (target != "route").then_some(cand_key.as_str());
        affinity::clear_on_failure(
            env,
            session_key,
            failed_key,
            dec_cfg.affinity_capacity,
            now_ms,
        );
    }
}

pub(crate) fn describe_candidate(c: &Value) -> String {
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

/// 设置页声明（FormSettings 模板 + `zenpie-decl 1.1` `status` 视图）。
pub fn describe(settings: &Value) -> Value {
    describe_with_status(settings, None, 0)
}

/// 带实时熔断与会话亲和指标的声明式界面描述。
pub fn describe_with_status(
    settings: &Value,
    runtime_status: Option<&Value>,
    demoted_candidates: usize,
) -> Value {
    let all_routes = routes(settings);
    let mut decision_groups = 0usize;
    let rows: Vec<Value> = all_routes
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
            let (dec_col, aff_col) = match DecisionConfig::from_route(r, settings) {
                Some(cfg) => {
                    decision_groups += 1;
                    let kind_label = cfg.kind.map_or("未配置", |k| k.label());
                    let model_label = if cfg.model.is_empty() {
                        "—"
                    } else {
                        cfg.model.as_str()
                    };
                    (
                        format!("{kind_label} · {model_label}（≤{}ms）", cfg.timeout_ms),
                        format!("滑动 {}s", cfg.affinity_ttl_secs),
                    )
                }
                None => ("未开启".to_string(), "—".to_string()),
            };
            json!([
                r.get("name").and_then(Value::as_str).unwrap_or("—"),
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
                },
                dec_col,
                aff_col
            ])
        })
        .collect();
    let alias_rows: Vec<Value> = aliases(settings)
        .iter()
        .map(|(k, v)| json!([k, v.as_str().unwrap_or("—")]))
        .collect();

    let mut open_breakers = Vec::new();
    if let Some(groups) = runtime_status
        .and_then(|s| s.get("groups"))
        .and_then(Value::as_array)
    {
        for g in groups {
            if g.get("breaker_state").and_then(Value::as_str) == Some("open")
                && let Some(name) = g.get("route").and_then(Value::as_str)
            {
                open_breakers.push(name.to_string());
            }
        }
    }
    let affinity_summary = runtime_status
        .and_then(|s| s.get("affinity"))
        .map(|a| {
            let entries = a.get("entries").and_then(Value::as_u64).unwrap_or(0);
            let cap = a.get("capacity").and_then(Value::as_u64).unwrap_or(0);
            let hits = a.get("hits").and_then(Value::as_u64).unwrap_or(0);
            format!("{entries} / {cap} entries ({hits} hits)")
        })
        .unwrap_or_else(|| format!("{} max capacity", effective_global_capacity(settings)));

    let mut notices = Vec::new();
    if !open_breakers.is_empty() {
        notices.push(format!(
            "Decision circuit breaker open for route(s): {}",
            open_breakers.join(", ")
        ));
    }
    if demoted_candidates > 0 {
        notices.push(format!(
            "{demoted_candidates} candidate(s) currently demoted by consecutive failures."
        ));
    }
    let tone = if !open_breakers.is_empty() || demoted_candidates > 0 {
        "warn"
    } else if all_routes.is_empty() {
        "neutral"
    } else {
        "ok"
    };
    let default_route = settings
        .get("default_route")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("—");

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "路由组", "children": [
                {"type": "table", "columns": ["模型别名", "策略", "候选链", "跨安全域回退", "动态决策", "会话亲和"], "rows": rows}
            ]},
            {"type": "section", "title": "逻辑别名", "children": [
                {"type": "table", "columns": ["逻辑名", "指向"], "rows": alias_rows}
            ]},
            {"type": "key_value", "label": "默认路由", "value": default_route}
        ],
        "status": {
            "summary": format!(
                "{} routes · {} aliases · {decision_groups} decision-enabled",
                all_routes.len(),
                alias_rows.len()
            ),
            "tone": tone,
            "items": [
                {
                    "label": "Route Groups / Aliases",
                    "value": format!("{} / {}", all_routes.len(), alias_rows.len()),
                    "tone": if all_routes.is_empty() { "neutral" } else { "ok" },
                    "mono": true
                },
                {
                    "label": "Default Route",
                    "value": default_route,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Decision Breakers Open",
                    "value": format!("{} / {decision_groups}", open_breakers.len()),
                    "tone": if open_breakers.is_empty() { "ok" } else { "warn" },
                    "mono": true
                },
                {
                    "label": "Session Affinity",
                    "value": affinity_summary,
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": notices
        }
    })
}

zenpie_plugin::abi_section!("router-plugin");
zenpie_plugin::export!("router", "select-candidates", wasm_select);
zenpie_plugin::export!("router", "on-outcome", wasm_on_outcome);
zenpie_plugin::export!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", wasm_unsupported);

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
        let raw_body = host::body_read_all(body_handle)?;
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
    use zenpie_plugins_kit::wasm::{load_json, save_json, settings};
    let mut state = State::from_json(&load_json("state.json"));
    let before = state.clone();
    let out = select_with_env(
        &settings("default"),
        &mut state,
        &args["route-ctx"],
        &WasmEnv,
    );
    if state != before {
        let _ = save_json("state.json", &state.to_json());
    }
    result(Ok(out))
}

#[cfg(target_arch = "wasm32")]
fn wasm_on_outcome(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::{load_json, save_json, settings};
    let mut state = State::from_json(&load_json("state.json"));
    let before = state.clone();
    record_with_env(&settings("default"), &mut state, &args["outcome"], &WasmEnv);
    if state != before {
        let _ = save_json("state.json", &state.to_json());
    }
    None
}

#[cfg(target_arch = "wasm32")]
fn wasm_describe(_: Value) -> Option<Value> {
    use zenpie_plugins_kit::wasm::{load_json, settings};
    let cfg = settings("default");
    let mut state = State::from_json(&load_json("state.json"));
    let demoted = state
        .failures
        .values()
        .filter(|v| v.as_u64().unwrap_or(0) >= BREAKER_THRESHOLD)
        .count();
    let rt_status = select_with_env(
        &cfg,
        &mut state,
        &json!({"op": "status", "now_ms": 0}),
        &WasmEnv,
    );
    result(Ok(describe_with_status(&cfg, Some(&rt_status), demoted)))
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
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Barrier, Mutex, PoisonError};

    use super::*;
    use crate::affinity::{CAS_MAGIC, SHARD_COUNT_LARGE, active_shard_count, shard_capacity};
    use crate::breaker::{
        BreakerState, GroupLatencyWindow, LatencySample, acquire_call_slot,
        compute_effective_timeout_ms, quantiles_ms, should_trip_breaker,
    };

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

    // -------------------------------------------------------- 静态路由回归单测

    #[test]
    fn failover_protocol_filter_and_default_route() {
        let mut st = State::default();
        let out = select(
            &settings(),
            &mut st,
            &json!({"op": "route", "model": "smart", "protocol": "openai"}),
        );
        assert_eq!(providers(&out), ["a", "b"]);
        assert_eq!(out["candidates"][0]["pool"], "a", "缺省池名等于 provider");
        assert_eq!(out["candidates"][0]["target"], "provider");
        assert_eq!(out["decision"], Value::Null);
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
            json!({"candidates": [], "decision": null})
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
        assert_eq!(providers(&out), ["corp-gpu", "cloud-hk"]);
        assert_eq!(out["candidates"][0]["target"], "peer");
        assert_eq!(out["candidates"][0]["model"], "corp-code");
        assert_eq!(out["candidates"][1]["allow_cross_zone_fallback"], false);
        assert!(out["candidates"][0].get("plugin").is_none());

        let out = select(
            &federated(),
            &mut st,
            &json!({"op": "route", "model": "fast-chat"}),
        );
        assert_eq!(out["candidates"][0]["allow_cross_zone_fallback"], true);
        assert_eq!(out["candidates"][1]["allow_cross_zone_fallback"], false);

        let out = select(
            &federated(),
            &mut st,
            &json!({"op": "route", "model": "legacy"}),
        );
        assert_eq!(out["candidates"][0]["target"], "peer");
        assert_eq!(out["candidates"][0]["peer_id"], "corp-gpu");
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
            json!({
                "candidates": [{"target": "peer", "peer_id": "cloud-hk", "model": "claude-sonnet-4-5", "allow_cross_zone_fallback": false}],
                "decision": null
            })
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
        assert_eq!(providers(&out), ["cloud-hk", "openai", "corp-gpu"]);
        assert_eq!(
            candidate_key(&json!({"plugin": "peer", "provider": "corp-gpu", "model": "corp-code"})),
            "peer:corp-gpu/corp-code"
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
        assert_eq!(out["candidates"][0]["model"], "google/gemini-2.5-pro");
        assert_eq!(out["candidates"][1]["model"], "gemini-2.5-pro");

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
        assert_eq!(
            an,
            json!({"candidates": [], "decision": null}),
            "仅支持 gemini 的路由不匹配 openai 请求"
        );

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

    #[test]
    fn two_tier_cross_protocol_routing_and_opt_out_switch() {
        let cfg = json!({
            "routes": [
                {"name": "hybrid", "strategy": "failover", "candidates": [
                    {"plugin": "provider-std", "provider": "anthropic", "model": "claude-sonnet-4-5", "protocol": "anthropic"},
                    {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o", "protocol": "openai_chat"},
                    {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"}
                ]},
                {"name": "strict-anthropic", "allow_protocol_translation": false, "candidates": [
                    {"plugin": "provider-std", "provider": "anthropic", "model": "claude-sonnet-4-5", "protocol": "anthropic"}
                ]},
                {"name": "per-cand-opt-out", "candidates": [
                    {"plugin": "provider-std", "provider": "anthropic", "model": "claude-private", "protocol": "anthropic", "allow_protocol_translation": false},
                    {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"}
                ]},
                {"name": "multi-proto", "candidates": [
                    {"plugin": "provider-zenmux", "provider": "zm", "model": "m", "protocols": ["gemini", "anthropic"]}
                ]}
            ]
        });
        let mut st = State::default();

        // Tier 1（同协议 openai_chat）永远排在 Tier 2（anthropic/gemini）之前
        let out = select(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": "hybrid",
                "protocol": "openai",
                "canonical_protocol": "openai_chat",
                "translatable_protocols": ["anthropic", "gemini"]
            }),
        );
        assert_eq!(providers(&out), ["openai", "anthropic", "gemini"]);
        assert_eq!(out["candidates"][0]["protocol"], "openai_chat");
        assert_eq!(out["candidates"][1]["protocol"], "anthropic");
        assert_eq!(out["candidates"][2]["protocol"], "gemini");

        // 无 translatable_protocols 时严格退化为同协议过滤（兼容无 protocol 插件的旧网关）
        let no_tx = select(
            &cfg,
            &mut st,
            &json!({"op": "route", "model": "hybrid", "protocol": "openai"}),
        );
        assert_eq!(providers(&no_tx), ["openai"]);

        // 路由级 allow_protocol_translation = false 禁止异协议候选
        let blocked = select(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": "strict-anthropic",
                "canonical_protocol": "openai_chat",
                "translatable_protocols": ["anthropic"]
            }),
        );
        assert_eq!(blocked, json!({"candidates": [], "decision": null}));

        // 候选级 allow_protocol_translation = false 跳过该候选但允许其余可转换候选
        let partial = select(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": "per-cand-opt-out",
                "canonical_protocol": "openai_chat",
                "translatable_protocols": ["anthropic", "gemini"]
            }),
        );
        assert_eq!(providers(&partial), ["gemini"]);
        assert_eq!(partial["candidates"][0]["protocol"], "gemini");

        // 多协议候选按 translatable_protocols 偏好顺序选取目标协议
        let pref = select(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": "multi-proto",
                "canonical_protocol": "openai_responses",
                "translatable_protocols": ["anthropic", "gemini"]
            }),
        );
        assert_eq!(providers(&pref), ["zm"]);
        assert_eq!(pref["candidates"][0]["protocol"], "anthropic");

        // list-models 透传 allow_protocol_translation = false
        let models = select(&cfg, &mut st, &json!({"op": "list-models"}));
        let strict_entry = models
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "strict-anthropic")
            .unwrap();
        assert_eq!(strict_entry["allow_protocol_translation"], false);
    }

    // -------------------------------------------------------- 1.2.0 多线程 CAS 测试环境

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

        fn keypool_report(
            &self,
            pool: &str,
            key_id: &str,
            outcome: &str,
            retry_after_ms: Option<u64>,
        ) {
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

    #[test]
    fn static_routes_do_zero_mem_storage_io_and_return_structured_envelope() {
        let cfg = decision_settings("systemone", 10_000);
        let env = MockEnv::new();
        let mut st = State::default();
        let before = st.clone();
        let out = select_with_env(
            &cfg,
            &mut st,
            &json!({"op": "route", "model": "static-plain", "protocol": "openai", "now_ms": 1000, "session_key": "sk_1"}),
            &env,
        );
        assert!(
            out["candidates"].is_array(),
            "未开启决策组返回结构化 candidates 数组"
        );
        assert_eq!(
            out["decision"],
            Value::Null,
            "未开启决策组 decision 为 null"
        );
        assert_eq!(st, before, "静态 failover 不改写 State");
        assert_eq!(env.mem_io_counts(), (0, 0), "未开启决策组 0 mem.* 读写");
        assert_eq!(env.http_count(), 0);
    }

    #[test]
    fn affinity_hit_renews_sliding_ttl_and_skips_digest() {
        let cfg = decision_settings("systemone", 10_000);
        let env = MockEnv::new();
        let mut st = State::default();

        env.push_jev_choice("opus-deep", 0.92, 80);
        let r1 = route_step(&cfg, &mut st, &env, StepInput::new("sk_a", 1_000, "h1"));
        assert_eq!(r1["decision"]["status"], "selected");
        assert_eq!(r1["decision"]["affinity"], "created");
        assert_eq!(r1["decision"]["chosen_candidate"], "opus-deep");
        assert_eq!(r1["candidates"][0]["id"], "opus-deep");
        assert_eq!(env.http_count(), 1);

        // t = 2000s：命中并顺延至 5600s，0 摘要、0 外呼
        let r2 = select_with_env(
            &cfg,
            &mut st,
            &json!({
                "op": "route", "model": "smart-coding", "protocol": "anthropic",
                "now_ms": 2_001_000, "session_key": "sk_a", "first_user_hash": "h1",
                "has_images": false, "is_compact": false, "prompt_digest": null
            }),
            &env,
        );
        assert_eq!(r2["decision"]["status"], "affinity_hit");
        assert_eq!(r2["decision"]["affinity"], "hit");
        assert_eq!(r2["decision"]["chosen_candidate"], "opus-deep");
        assert_eq!(env.http_count(), 1);

        // t = 5599s：仍在顺延后的 60 分钟内
        let r3 = route_step(&cfg, &mut st, &env, StepInput::new("sk_a", 5_599_000, "h1"));
        assert_eq!(r3["decision"]["status"], "affinity_hit");
        assert_eq!(env.http_count(), 1);

        // 闲置超过 60 分钟（5599s + 3601s = 9200s）：亲和过期，重新请求 prompt_digest
        let step1_expired = select_with_env(
            &cfg,
            &mut st,
            &json!({
                "op": "route", "model": "smart-coding", "protocol": "anthropic",
                "now_ms": 9_200_000, "session_key": "sk_a", "first_user_hash": "h1",
                "has_images": false, "is_compact": false, "prompt_digest": null
            }),
            &env,
        );
        assert_eq!(step1_expired["need_prompt_digest"], true);
    }

    #[test]
    fn affinity_four_break_conditions_and_single_candidate_shortcut() {
        let cfg = decision_settings("systemone", 10_000);
        let env = MockEnv::new();
        let mut st = State::default();

        // 首轮锁定到纯文本候选 text-fast（supports_images = false）
        env.push_jev_choice("text-fast", 0.88, 60);
        let r1 = route_step(&cfg, &mut st, &env, StepInput::new("sk_cap", 1_000, "h1"));
        assert_eq!(r1["decision"]["chosen_candidate"], "text-fast");

        // 打破条件 2：带图片请求打破亲和 -> capability_mismatch
        env.push_jev_choice("opus-deep", 0.9, 60);
        let r2 = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput {
                has_images: true,
                ..StepInput::new("sk_cap", 2_000, "h1")
            },
        );
        assert_eq!(r2["decision"]["affinity"], "broken");
        assert_eq!(
            r2["decision"]["affinity_break_reason"],
            "capability_mismatch"
        );
        assert_eq!(r2["decision"]["chosen_candidate"], "opus-deep");

        // 打破条件 3a：is_compact = true -> context_compacted
        env.push_jev_choice("sonnet-default", 0.85, 60);
        let r3 = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput {
                is_compact: true,
                ..StepInput::new("sk_cap", 3_000, "h1")
            },
        );
        assert_eq!(r3["decision"]["affinity"], "broken");
        assert_eq!(r3["decision"]["affinity_break_reason"], "context_compacted");
        assert_eq!(r3["decision"]["chosen_candidate"], "sonnet-default");

        // 打破条件 3b：first_user_hash 变化 -> context_compacted
        env.push_jev_choice("opus-deep", 0.85, 60);
        let r4 = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new("sk_cap", 4_000, "h2_compacted"),
        );
        assert_eq!(r4["decision"]["affinity"], "broken");
        assert_eq!(r4["decision"]["affinity_break_reason"], "context_compacted");
        assert_eq!(r4["decision"]["chosen_candidate"], "opus-deep");

        // 打破条件 1：目标连续失败 3 次 -> target_unhealthy
        for _ in 0..BREAKER_THRESHOLD {
            record_with_env(
                &cfg,
                &mut st,
                &json!({
                    "target": "provider", "plugin": "provider-std", "provider": "anthropic",
                    "model": "claude-opus-4-6", "ok": false, "affinity_break": true
                }),
                &env,
            );
        }
        env.push_jev_choice("sonnet-default", 0.9, 60);
        let r5 = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new("sk_cap", 5_000, "h2_compacted"),
        );
        assert_eq!(r5["decision"]["affinity"], "broken");
        assert_eq!(r5["decision"]["affinity_break_reason"], "target_unhealthy");

        // 单候选免决策：令 sonnet-default 与 opus-deep 均不健康外加带图仅剩 1 候选
        // 单独配置一个仅 1 个支持图片候选的组验证 single_candidate
        let single_cfg = json!({
            "routes": [{
                "name": "smart-coding",
                "decision": {"enabled": true, "kind": "systemone", "base_url": "https://d.example/v1", "model": "jev", "pool": "p"},
                "candidates": [
                    {"id": "text-only", "supports_images": false, "plugin": "p", "provider": "a", "model": "m1"},
                    {"id": "vision-only", "supports_images": true, "plugin": "p", "provider": "b", "model": "m2"}
                ]
            }]
        });
        let env2 = MockEnv::new();
        let mut st2 = State::default();
        let rs = select_with_env(
            &single_cfg,
            &mut st2,
            &json!({
                "op": "route", "model": "smart-coding", "protocol": "openai",
                "now_ms": 1_000, "session_key": "sk_single", "first_user_hash": "h",
                "has_images": true, "is_compact": false, "prompt_digest": null
            }),
            &env2,
        );
        assert_eq!(rs["decision"]["status"], "single_candidate");
        assert_eq!(rs["decision"]["chosen_candidate"], "vision-only");
        assert_eq!(env2.http_count(), 0, "过滤后仅剩 1 候选绝不调决策");
    }

    #[test]
    fn affinity_failover_rebind_never_switches_back_and_4xx_preserves() {
        let cfg = decision_settings("systemone", 10_000);
        let env = MockEnv::new();
        let mut st = State::default();

        env.push_jev_choice("sonnet-default", 0.9, 60);
        let r1 = route_step(&cfg, &mut st, &env, StepInput::new("sk_fb", 1_000, "h1"));
        assert_eq!(r1["decision"]["chosen_candidate"], "sonnet-default");

        // 常规 400（affinity_break = false）：既不增失败计数也不破亲和
        record_with_env(
            &cfg,
            &mut st,
            &json!({
                "target": "provider", "plugin": "provider-std", "provider": "anthropic",
                "model": "claude-sonnet-4-5", "id": "sonnet-default", "ok": false,
                "status": 400, "affinity_break": false, "failover_rebind": false,
                "clear_affinity": false, "session_key": "sk_fb", "route_model": "smart-coding",
                "first_user_hash": "h1", "now_ms": 1_500
            }),
            &env,
        );
        assert!(st.failures.is_empty());
        let r_still = route_step(&cfg, &mut st, &env, StepInput::new("sk_fb", 1_600, "h1"));
        assert_eq!(r_still["decision"]["status"], "affinity_hit");
        assert_eq!(r_still["decision"]["chosen_candidate"], "sonnet-default");

        // 候选 A 返回 502，网关顺延候选 B（opus-deep）成功接管并 failover_rebind = true
        record_with_env(
            &cfg,
            &mut st,
            &json!({
                "target": "provider", "plugin": "provider-std", "provider": "anthropic",
                "model": "claude-sonnet-4-5", "id": "sonnet-default", "ok": false,
                "status": 502, "affinity_break": true, "failover_rebind": false,
                "clear_affinity": false, "session_key": "sk_fb", "route_model": "smart-coding",
                "first_user_hash": "h1", "now_ms": 2_000
            }),
            &env,
        );
        record_with_env(
            &cfg,
            &mut st,
            &json!({
                "target": "provider", "plugin": "provider-std", "provider": "anthropic",
                "model": "claude-opus-4-6", "id": "opus-deep", "ok": true,
                "status": 200, "affinity_break": false, "failover_rebind": true,
                "clear_affinity": false, "session_key": "sk_fb", "route_model": "smart-coding",
                "first_user_hash": "h1", "now_ms": 2_100
            }),
            &env,
        );

        // 旧候选 A 恢复健康（ok = true）后，第 3 轮同会话仍稳定留在 B，绝不回切！
        record_with_env(
            &cfg,
            &mut st,
            &json!({
                "target": "provider", "plugin": "provider-std", "provider": "anthropic",
                "model": "claude-sonnet-4-5", "id": "sonnet-default", "ok": true
            }),
            &env,
        );
        let r3 = route_step(&cfg, &mut st, &env, StepInput::new("sk_fb", 3_000, "h1"));
        assert_eq!(r3["decision"]["status"], "affinity_hit");
        assert_eq!(r3["decision"]["chosen_candidate"], "opus-deep");
        assert_eq!(r3["candidates"][0]["id"], "opus-deep");
        assert_eq!(env.http_count(), 1, "不回切且不重新调决策");

        // clear_affinity = true 清除亲和，下一轮重新触发决策
        record_with_env(
            &cfg,
            &mut st,
            &json!({
                "target": "route", "ok": false, "affinity_break": true,
                "clear_affinity": true, "session_key": "sk_fb", "route_model": "smart-coding",
                "first_user_hash": "h1", "now_ms": 4_000
            }),
            &env,
        );
        let step1 = select_with_env(
            &cfg,
            &mut st,
            &json!({
                "op": "route", "model": "smart-coding", "protocol": "anthropic",
                "now_ms": 4_100, "session_key": "sk_fb", "first_user_hash": "h1",
                "has_images": false, "is_compact": false, "prompt_digest": null
            }),
            &env,
        );
        assert_eq!(step1["need_prompt_digest"], true);
    }

    #[test]
    fn lru_small_capacity_fallback_and_default_64_shard_capacity_math() {
        // 退化只在容量严格小于分片数（64）时发生
        assert_eq!(active_shard_count(32), 1);
        assert_eq!(active_shard_count(63), 1);
        assert_eq!(active_shard_count(64), SHARD_COUNT_LARGE);
        assert_eq!(active_shard_count(10_000), SHARD_COUNT_LARGE);

        let sum_10k: usize = (0..SHARD_COUNT_LARGE)
            .map(|i| shard_capacity(10_000, i))
            .sum();
        assert_eq!(sum_10k, 10_000);

        // 小容量 32 在同一毫秒写入 40 个会话：最早 8 个精确淘汰，最近 32 个全部命中不误删
        let cfg = decision_settings("systemone", 32);
        let env = MockEnv::new();
        let mut st = State::default();
        for i in 0..40usize {
            env.push_jev_choice("opus-deep", 0.9, 50);
            let out = route_step(
                &cfg,
                &mut st,
                &env,
                StepInput::new(&format!("sk_{i:02}"), 5_000, "h"),
            );
            assert_eq!(out["decision"]["status"], "selected");
        }
        assert_eq!(env.http_count(), 40);

        // 最近 8 个全部命中亲和（0 新增外呼）
        for i in 32..40usize {
            let out = route_step(
                &cfg,
                &mut st,
                &env,
                StepInput::new(&format!("sk_{i:02}"), 5_001, "h"),
            );
            assert_eq!(
                out["decision"]["status"], "affinity_hit",
                "近期会话 sk_{i:02} 不得被误淘汰"
            );
        }
        assert_eq!(env.http_count(), 40);

        // 最早 8 个全部被淘汰，需要重新触发决策
        for i in 0..8usize {
            let step1 = select_with_env(
                &cfg,
                &mut st,
                &json!({
                    "op": "route", "model": "smart-coding", "protocol": "anthropic",
                    "now_ms": 5_002, "session_key": format!("sk_{i:02}"), "first_user_hash": "h",
                    "has_images": false, "is_compact": false, "prompt_digest": null
                }),
                &env,
            );
            assert_eq!(
                step1["need_prompt_digest"], true,
                "最早会话 sk_{i:02} 必须已被淘汰"
            );
        }

        let status = select_with_env(
            &cfg,
            &mut st,
            &json!({"op": "status", "now_ms": 5_002}),
            &env,
        );
        assert_eq!(status["affinity"]["entries"], 32);
        assert_eq!(status["affinity"]["capacity"], 32);
        assert_eq!(status["affinity"]["created"], 40);
        assert_eq!(status["affinity"]["hits"], 8);
    }

    #[test]
    fn quantiles_and_effective_timeout_exact_boundaries() {
        let cold: Vec<LatencySample> = (0..9)
            .map(|_| LatencySample {
                latency_ms: 80,
                failed: false,
            })
            .collect();
        assert_eq!(
            compute_effective_timeout_ms(&cold, 800),
            800,
            "冷启动 < 10 样本保持上限"
        );

        let fast12: Vec<LatencySample> = (0..12)
            .map(|_| LatencySample {
                latency_ms: 80,
                failed: false,
            })
            .collect();
        assert_eq!(quantiles_ms(&fast12), Some((80, 80)));
        assert_eq!(compute_effective_timeout_ms(&fast12, 800), 200);

        let mid10: Vec<LatencySample> = (0..10)
            .map(|_| LatencySample {
                latency_ms: 201,
                failed: false,
            })
            .collect();
        assert_eq!(compute_effective_timeout_ms(&mid10, 800), 302);

        let slow10: Vec<LatencySample> = (0..10)
            .map(|_| LatencySample {
                latency_ms: 600,
                failed: false,
            })
            .collect();
        assert_eq!(compute_effective_timeout_ms(&slow10, 800), 800);
    }

    #[test]
    fn breaker_three_trip_conditions_and_half_open_probe_window_reset() {
        let cfg = decision_settings("systemone", 10_000);
        let dec = DecisionConfig::from_route(&cfg["routes"][0], &cfg).expect("cfg");

        // 条件 2（p50 > timeout_ms / 2）：10 样本中 5 慢不熔断、6 慢精准熔断
        let mut w = GroupLatencyWindow::default();
        for i in 0..10 {
            w.samples.push(LatencySample {
                latency_ms: if i < 5 { 80 } else { 500 },
                failed: false,
            });
        }
        assert!(!should_trip_breaker(&w, 800), "恰好一半慢未过半不熔断");
        w.samples[0].latency_ms = 500;
        assert!(should_trip_breaker(&w, 800), "6/10 慢即 p50=500 > 400 熔断");

        // 条件 3（失败占比 > 30%）：10 样本中 3 失败（30%）不熔断、4 失败（40%）熔断
        let mut wf = GroupLatencyWindow::default();
        for i in 0..10 {
            wf.samples.push(LatencySample {
                latency_ms: 80,
                failed: i < 3,
            });
        }
        assert!(!should_trip_breaker(&wf, 800), "30% 不大于 30% 不熔断");
        wf.samples[3].failed = true;
        assert!(should_trip_breaker(&wf, 800), "40% > 30% 熔断");

        // 条件 1 + 完整端到端熔断与半开探测清空旧窗口验证
        let env = MockEnv::new();
        let mut st = State::default();
        // 先注入 7 次成功 80ms，再注入 3 次超时触发连续 3 次失败（此时窗口 10 样本 3 失败，若再加 2 失败会 > 30%）
        // 改为先注入 7 次成功 80ms + 5 次连续失败（第 3 次失败即熔断，这里构造历史 4 失败/11 样本 > 30%）
        for i in 0..7usize {
            env.push_jev_choice("opus-deep", 0.9, 80);
            let _ = route_step(
                &cfg,
                &mut st,
                &env,
                StepInput::new(&format!("sk_ok_{i}"), 1_000 + i as u64, "h"),
            );
        }
        for i in 0..2usize {
            env.push_http(Err(PluginError::new("timeout", "t")));
            let r = route_step(
                &cfg,
                &mut st,
                &env,
                StepInput::new(&format!("sk_to1_{i}"), 2_000 + i as u64, "h"),
            );
            assert_eq!(r["decision"]["fallback_reason"], "timeout");
        }
        // 1 次成功清零连续失败，再 2 次超时使总失败达到 4/12 > 30% 触发窗口比例熔断
        env.push_jev_choice("opus-deep", 0.9, 80);
        let _ = route_step(&cfg, &mut st, &env, StepInput::new("sk_reset", 2_500, "h"));
        for i in 0..2usize {
            env.push_http(Err(PluginError::new("timeout", "t")));
            let _ = route_step(
                &cfg,
                &mut st,
                &env,
                StepInput::new(&format!("sk_to2_{i}"), 3_000 + i as u64, "h"),
            );
        }

        // 冷却期内 0ms 跳过
        let st_open = select_with_env(
            &cfg,
            &mut st,
            &json!({"op": "status", "now_ms": 10_000}),
            &env,
        );
        assert_eq!(st_open["groups"][0]["breaker_state"], "open");
        let calls_before = env.http_count();
        let skipped = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new("sk_during_open", 10_000, "h"),
        );
        assert_eq!(skipped["decision"]["fallback_reason"], "breaker_open");
        assert_eq!(env.http_count(), calls_before, "冷却期 0 外呼");

        // 推进 30 秒后探测失败（仍慢 500ms > 400ms）→ 重入下一个 30s Open
        env.push_jev_choice("opus-deep", 0.9, 500);
        let _slow_probe = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new("sk_probe_slow", 33_500, "h"),
        );
        assert_eq!(
            env.http_seen().last().expect("probe").2,
            dec.timeout_ms as u32,
            "半开探测必须使用配置上限 timeout_ms"
        );
        let st_reopen = select_with_env(
            &cfg,
            &mut st,
            &json!({"op": "status", "now_ms": 34_000}),
            &env,
        );
        assert_eq!(st_reopen["groups"][0]["breaker_state"], "open");

        // 再推进 30 秒，探测 80ms <= 400ms 成功 → 关闭熔断并清空旧高失败率窗口
        env.push_jev_choice("opus-deep", 0.9, 80);
        let recovered = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new("sk_probe_ok", 64_000, "h"),
        );
        assert_eq!(recovered["decision"]["status"], "selected");
        let st_closed = select_with_env(
            &cfg,
            &mut st,
            &json!({"op": "status", "now_ms": 64_100}),
            &env,
        );
        assert_eq!(st_closed["groups"][0]["breaker_state"], "closed");
        assert_eq!(
            st_closed["groups"][0]["sample_count"], 1,
            "探测恢复必须清空旧窗口仅留本次成功样本"
        );

        // 紧接着的下一请求继续正常决策，绝不因历史 >30% 失败率二次误熔断
        env.push_jev_choice("sonnet-default", 0.9, 80);
        let next = route_step(
            &cfg,
            &mut st,
            &env,
            StepInput::new("sk_after_recover", 64_200, "h"),
        );
        assert_eq!(next["decision"]["status"], "selected");
        assert_eq!(next["decision"]["chosen_candidate"], "sonnet-default");
    }

    #[test]
    fn protocol_systemone_and_openai_chat_validation_and_zero_raw_echo_log() {
        let env = MockEnv::new();
        let mut st = State::default();

        // 1. OpenAI 兼容协议成功，且单轮省略 first_user
        let oa_cfg = decision_settings("openai_chat", 10_000);
        env.push_openai_choice("opus-deep", 0.85, 70);
        let out = route_step(&oa_cfg, &mut st, &env, StepInput::new("sk_oa1", 1_000, "h"));
        assert_eq!(out["decision"]["status"], "selected");
        assert_eq!(out["decision"]["chosen_candidate"], "opus-deep");
        let (url, body, _) = env.http_seen().pop().expect("seen");
        assert_eq!(url, "https://decision.example.com/v1/chat/completions");
        let user_json: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().expect("user"))
                .expect("json");
        assert!(
            user_json.get("first_user").is_none(),
            "单轮应省略空 first_user"
        );

        // 2. 非法 JSON 回显敏感探针词：回落 invalid_output，不刷熔断，告警日志零原文泄露
        let raw_echo = b"not json PROMPT_RAW_CHECK_9941".to_vec();
        env.push_http(Ok(HttpCallResult {
            status: 200,
            headers: json!([]),
            body: raw_echo,
            elapsed_ms: 40,
        }));
        let out_bad = route_step(
            &oa_cfg,
            &mut st,
            &env,
            StepInput::new("sk_bad1", 2_000, "h"),
        );
        assert_eq!(out_bad["decision"]["fallback_reason"], "invalid_output");
        assert!(
            env.logs()
                .iter()
                .all(|l| !l.contains("PROMPT_RAW_CHECK_9941")),
            "非法输出告警日志严禁回显原文：{:?}",
            env.logs()
        );

        // 3. 未知候选 ID、越界置信度、__none__、低置信度
        let jev_cfg = decision_settings("systemone", 10_000);
        env.push_jev_choice("unknown-model", 0.9, 40);
        assert_eq!(
            route_step(
                &jev_cfg,
                &mut st,
                &env,
                StepInput::new("sk_unk", 3_000, "h")
            )["decision"]["fallback_reason"],
            "invalid_output"
        );
        env.push_jev_choice("opus-deep", 1.5, 40);
        assert_eq!(
            route_step(
                &jev_cfg,
                &mut st,
                &env,
                StepInput::new("sk_oob", 3_100, "h")
            )["decision"]["fallback_reason"],
            "invalid_output"
        );
        env.push_jev_choice("__none__", 0.9, 40);
        assert_eq!(
            route_step(
                &jev_cfg,
                &mut st,
                &env,
                StepInput::new("sk_none", 3_200, "h")
            )["decision"]["fallback_reason"],
            "none_matched"
        );
        env.push_jev_choice("opus-deep", 0.3, 40);
        assert_eq!(
            route_step(
                &jev_cfg,
                &mut st,
                &env,
                StepInput::new("sk_low", 3_300, "h")
            )["decision"]["fallback_reason"],
            "low_confidence"
        );
    }

    #[test]
    fn decision_timeout_does_not_poison_single_key_pool() {
        let cfg = decision_settings("systemone", 10_000);
        let env = MockEnv::new();
        let mut st = State::default();

        env.push_http(Err(PluginError::new("timeout", "deadline")));
        let r1 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t1", 1_000, "h"));
        assert_eq!(r1["decision"]["fallback_reason"], "timeout");
        assert!(
            env.key_reports().is_empty(),
            "决策超时不得向 KeyPool 上报 transient-error：{:?}",
            env.key_reports()
        );

        // capability-denied 归为 host_not_granted，不刷熔断、不回报 KeyPool
        env.push_http(Err(PluginError::new("capability-denied", "host blocked")));
        let r2 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t2", 1_100, "h"));
        assert_eq!(r2["decision"]["fallback_reason"], "host_not_granted");
        assert!(env.key_reports().is_empty());

        // 401 -> unauthorized, 429 -> rate-limited
        env.push_http(Ok(HttpCallResult {
            status: 401,
            headers: json!([]),
            body: Vec::new(),
            elapsed_ms: 20,
        }));
        let r3 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t3", 1_200, "h"));
        assert_eq!(r3["decision"]["fallback_reason"], "key_unavailable");
        assert_eq!(env.key_reports().last().expect("rep").2, "unauthorized");

        env.push_http(Ok(HttpCallResult {
            status: 429,
            headers: json!([header("Retry-After", "12")]),
            body: Vec::new(),
            elapsed_ms: 20,
        }));
        let r4 = route_step(&cfg, &mut st, &env, StepInput::new("sk_t4", 1_300, "h"));
        assert_eq!(r4["decision"]["fallback_reason"], "key_unavailable");
        assert_eq!(env.key_reports().last().expect("rep").2, "rate-limited");
        assert_eq!(env.key_reports().last().expect("rep").3, Some(12_000));
    }

    // -------------------------------------------------------- R1–R4 多线程 Barrier 竞态回归

    #[test]
    fn concurrent_8_threads_40_sessions_single_shard_zero_lost_updates() {
        let cfg = decision_settings("systemone", 32);
        let env = MockEnv::new();
        let mut st = State::default();

        // 先顺序写入前 32 个会话（s_0..s_31）
        for i in 0..32usize {
            env.push_jev_choice("opus-deep", 0.9, 40);
            let _ = route_step(
                &cfg,
                &mut st,
                &env,
                StepInput::new(&format!("s_{i:02}"), 1_000 + i as u64, "h"),
            );
        }

        // 8 线程 + Barrier 并发写入最近 8 个会话（s_32..s_39）
        for _ in 0..8 {
            env.push_jev_choice("opus-deep", 0.9, 40);
        }
        let bar = Arc::new(Barrier::new(8));
        std::thread::scope(|s| {
            for idx in 32..40usize {
                let env_c = env.clone();
                let cfg_c = cfg.clone();
                let bar_c = Arc::clone(&bar);
                s.spawn(move || {
                    let mut local_st = State::default();
                    bar_c.wait();
                    let out = route_step(
                        &cfg_c,
                        &mut local_st,
                        &env_c,
                        StepInput::new(&format!("s_{idx:02}"), 2_000, "h"),
                    );
                    assert_eq!(out["decision"]["status"], "selected");
                });
            }
        });

        // 最近 8 个全部命中亲和，最早 8 个全部被淘汰，累计 created == 40 零丢数
        let calls_after_write = env.http_count();
        for idx in 32..40usize {
            let out = route_step(
                &cfg,
                &mut st,
                &env,
                StepInput::new(&format!("s_{idx:02}"), 2_010, "h"),
            );
            assert_eq!(
                out["decision"]["status"], "affinity_hit",
                "并发写入的近期会话 s_{idx:02} 必须全部命中"
            );
        }
        assert_eq!(env.http_count(), calls_after_write);
        for idx in 0..8usize {
            let step1 = select_with_env(
                &cfg,
                &mut st,
                &json!({
                    "op": "route", "model": "smart-coding", "protocol": "anthropic",
                    "now_ms": 2_010, "session_key": format!("s_{idx:02}"), "first_user_hash": "h",
                    "has_images": false, "is_compact": false, "prompt_digest": null
                }),
                &env,
            );
            assert_eq!(
                step1["need_prompt_digest"], true,
                "最早会话 s_{idx:02} 必须已淘汰"
            );
        }
        let status = select_with_env(
            &cfg,
            &mut st,
            &json!({"op": "status", "now_ms": 2_010}),
            &env,
        );
        assert_eq!(status["affinity"]["created"], 40);
        assert_eq!(status["affinity"]["entries"], 32);
    }

    #[test]
    fn concurrent_first_turn_same_session_converges_to_first_winner() {
        let cfg = decision_settings("systemone", 10_000);
        let env = MockEnv::new();
        let eligible_keys: BTreeSet<String> = [
            "provider-std/anthropic/claude-opus-4-6".to_string(),
            "provider-std/anthropic/claude-sonnet-4-5".to_string(),
        ]
        .into_iter()
        .collect();

        let bar = Arc::new(Barrier::new(2));
        let results: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        std::thread::scope(|s| {
            for (cid, ckey) in [
                ("opus-deep", "provider-std/anthropic/claude-opus-4-6"),
                ("sonnet-default", "provider-std/anthropic/claude-sonnet-4-5"),
            ] {
                let env_c = env.clone();
                let bar_c = Arc::clone(&bar);
                let keys_c = eligible_keys.clone();
                let res_c = Arc::clone(&results);
                s.spawn(move || {
                    bar_c.wait();
                    let outcome = affinity::bind_after_decision(
                        &env_c,
                        &BindParams {
                            session_key: "sk_same",
                            route_group: "smart-coding",
                            candidate_id: cid,
                            candidate_key: ckey,
                            first_user_hash: "h1",
                            total_capacity: 10_000,
                            now_ms: 1_000,
                            ttl_ms: 3_600_000,
                            was_broken: false,
                            eligible_healthy_keys: &keys_c,
                        },
                    );
                    let final_id = match outcome {
                        BindOutcome::BoundNew => cid.to_string(),
                        BindOutcome::AdoptedExisting { candidate_id, .. } => candidate_id,
                    };
                    res_c.lock().expect("lock").push(final_id);
                });
            }
        });
        let got = results.lock().expect("lock").clone();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], got[1], "首轮并发请求必须收敛到同一胜出候选");
        let status = select_with_env(
            &cfg,
            &mut State::default(),
            &json!({"op": "status", "now_ms": 1_000}),
            &env,
        );
        assert_eq!(status["affinity"]["created"], 1, "created 只计 1 次");
    }

    #[test]
    fn breaker_cooldown_expiry_8_threads_barrier_allows_single_probe() {
        let cfg = decision_settings("systemone", 10_000);
        let dec = DecisionConfig::from_route(&cfg["routes"][0], &cfg).expect("cfg");
        let env = MockEnv::new();

        // 预置熔断器为 Open 且冷却正好在 t = 10_000 到期
        let key = breaker::latency_storage_key("smart-coding");
        let win = GroupLatencyWindow {
            state: BreakerState::Open,
            cooldown_until_ms: 10_000,
            ..GroupLatencyWindow::default()
        };
        let _: () = affinity::cas_update_json::<_, GroupLatencyWindow, _, _>(&env, &key, |w| {
            *w = win.clone();
            (true, ())
        });

        let bar = Arc::new(Barrier::new(8));
        let permits: Arc<Mutex<Vec<CallPermit>>> = Arc::new(Mutex::new(Vec::new()));
        std::thread::scope(|s| {
            for _ in 0..8 {
                let env_c = env.clone();
                let dec_c = dec.clone();
                let bar_c = Arc::clone(&bar);
                let out_c = Arc::clone(&permits);
                s.spawn(move || {
                    bar_c.wait();
                    let p = acquire_call_slot(&env_c, "smart-coding", &dec_c, 10_000);
                    out_c.lock().expect("lock").push(p);
                });
            }
        });

        let got = permits.lock().expect("lock").clone();
        let probe_count = got
            .iter()
            .filter(|p| {
                matches!(
                    p,
                    CallPermit::Probe {
                        effective_timeout_ms: 800
                    }
                )
            })
            .count();
        let skip_count = got
            .iter()
            .filter(|p| matches!(p, CallPermit::SkipBreakerOpen))
            .count();
        assert_eq!(probe_count, 1, "冷却到期瞬间严格只放行 1 次单探测");
        assert_eq!(skip_count, 7, "其余 7 个并发请求必须 0ms 短路");
    }

    #[test]
    fn stale_on_outcome_failure_does_not_delete_rebound_new_candidate() {
        let cfg = decision_settings("systemone", 10_000);
        let env = MockEnv::new();
        let mut st = State::default();

        // t = 1000 时会话已绑定新目标 opus-deep
        env.push_jev_choice("opus-deep", 0.9, 50);
        let _ = route_step(&cfg, &mut st, &env, StepInput::new("sk_race", 1_000, "h1"));

        // 第 1 轮迟到的旧目标 sonnet-default 失败清理在 now_ms = 999 与 now_ms = 1050（流式中途断流晚到）分别到达
        for stale_ts in [999u64, 1_050u64] {
            record_with_env(
                &cfg,
                &mut st,
                &json!({
                    "target": "provider", "plugin": "provider-std", "provider": "anthropic",
                    "model": "claude-sonnet-4-5", "id": "sonnet-default", "ok": false,
                    "affinity_break": true, "clear_affinity": true,
                    "session_key": "sk_race", "route_model": "smart-coding",
                    "first_user_hash": "h1", "now_ms": stale_ts
                }),
                &env,
            );
        }

        let r = route_step(&cfg, &mut st, &env, StepInput::new("sk_race", 1_100, "h1"));
        assert_eq!(r["decision"]["status"], "affinity_hit");
        assert_eq!(r["decision"]["chosen_candidate"], "opus-deep");
    }

    #[test]
    fn describe_includes_decision_and_affinity_columns() {
        let cfg = decision_settings("systemone", 10_000);
        let d = describe(&cfg);
        let ui: zenpie_decl::PluginUiDescribe =
            serde_json::from_value(d.clone()).expect("zenpie-decl 1.1 envelope");
        zenpie_decl::validate_status_view(ui.status.as_ref().expect("status"))
            .expect("valid status");
        assert_eq!(d["layout"], "form_settings");
        let table = &d["nodes"][0]["children"][0];
        assert_eq!(
            table["columns"],
            json!([
                "模型别名",
                "策略",
                "候选链",
                "跨安全域回退",
                "动态决策",
                "会话亲和"
            ])
        );
        let rows = table["rows"].as_array().expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][4], "Jev · jev-latest（≤800ms）");
        assert_eq!(rows[0][5], "滑动 3600s");
        assert_eq!(rows[1][4], "未开启");
        assert_eq!(rows[1][5], "—");
    }

    // -------------------------------------------------------- 非对话透传协议不变量单测（§2.1 & §5.2）

    #[test]
    fn normalizes_all_passthrough_and_chat_protocol_aliases() {
        for (raw, expected) in [
            ("openai", "openai_chat"),
            (" chat ", "openai_chat"),
            ("OpenAI-Chat", "openai_chat"),
            ("responses", "openai_responses"),
            ("OpenAI_Responses", "openai_responses"),
            ("anthropic", "anthropic"),
            (" CLAUDE ", "anthropic"),
            ("gemini", "gemini"),
            ("Google", "gemini"),
            ("embeddings", "embeddings"),
            (" EMBEDDING ", "embeddings"),
            ("openai_embeddings", "embeddings"),
            ("OpenAI-Embeddings", "embeddings"),
            ("rerank", "rerank"),
            (" Reranking ", "rerank"),
            ("openai_rerank", "rerank"),
            ("Cohere_Rerank", "rerank"),
            ("systemone", "systemone"),
            (" system_one ", "systemone"),
            ("System-One", "systemone"),
            ("decisions", "systemone"),
            ("DECISION", "systemone"),
            ("jev", "systemone"),
        ] {
            assert_eq!(normalize_protocol(raw), expected, "alias `{raw}`");
        }

        for p in [
            "embeddings",
            "embedding",
            "rerank",
            "cohere_rerank",
            "systemone",
            "jev",
        ] {
            assert!(is_passthrough_only_protocol(p), "{p}");
            assert!(!is_chat_protocol(p), "{p}");
        }
        for p in ["openai", "chat", "responses", "claude", "google"] {
            assert!(is_chat_protocol(p), "{p}");
            assert!(!is_passthrough_only_protocol(p), "{p}");
        }
    }

    #[test]
    fn passthrough_protocols_enforce_tier1_isolation_and_default_route_anti_crosstalk() {
        let cfg = json!({
            "routes": [
                {
                    "name": "chat-default",
                    "allow_protocol_translation": true,
                    "candidates": [
                        {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o"},
                        {"plugin": "provider-std", "provider": "anthropic", "model": "claude-sonnet-4-5", "protocol": "anthropic"}
                    ]
                },
                {
                    "name": "mixed-embed",
                    "allow_protocol_translation": true,
                    "candidates": [
                        {"plugin": "provider-std", "provider": "openai", "model": "gpt-4o", "protocol": "openai_chat"},
                        {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "openai/text-embedding-3-large", "protocol": "openai-embeddings"},
                        {"target": "peer", "peer_id": "lan-gpu", "model": "bge-m3"}
                    ]
                },
                {
                    "name": "pure-rerank",
                    "allow_protocol_translation": true,
                    "candidates": [
                        {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "baai/bge-reranker-v2-m3", "protocol": "cohere_rerank"}
                    ]
                },
                {
                    "name": "pure-systemone",
                    "allow_protocol_translation": true,
                    "candidates": [
                        {"plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "typesafe/jev-1", "protocols": ["decisions"]}
                    ]
                }
            ],
            "default_route": "chat-default"
        });
        let mut st = State::default();

        // 1. 未知模型回退到聊天 default_route（含无标签默认 openai_chat 候选）时，三类透传协议绝不误命中
        for proto in ["embeddings", "rerank", "systemone"] {
            let missed = select(
                &cfg,
                &mut st,
                &json!({
                    "op": "route",
                    "model": "unregistered-model",
                    "protocol": proto,
                    "canonical_protocol": proto,
                    "translatable_protocols": ["openai_chat", "anthropic", "gemini", "openai_responses"]
                }),
            );
            assert_eq!(
                missed,
                json!({"candidates": [], "decision": null}),
                "default_route 绝不可串台接管 {proto}"
            );
        }

        // 2. 混合路由组对 embeddings 请求仅返回同协议 Tier-1 候选与未限协议 Peer，忽略 openai_chat 候选与 translatable_protocols
        let embed_out = select(
            &cfg,
            &mut st,
            &json!({
                "op": "route",
                "model": "mixed-embed",
                "protocol": "embedding",
                "translatable_protocols": ["openai_chat", "anthropic"]
            }),
        );
        assert_eq!(providers(&embed_out), ["zenmux-payg", "lan-gpu"]);
        assert_eq!(embed_out["candidates"][0]["protocol"], "embeddings");
        assert_eq!(
            embed_out["candidates"][0]["allow_protocol_translation"],
            false
        );
        assert_eq!(embed_out["candidates"][1]["target"], "peer");
        assert_eq!(
            embed_out["candidates"][1]["allow_protocol_translation"],
            false
        );

        // 3. 兼容别名匹配 rerank / systemone 纯透传路由
        let rerank_out = select(
            &cfg,
            &mut st,
            &json!({"op": "route", "model": "pure-rerank", "protocol": "reranking"}),
        );
        assert_eq!(providers(&rerank_out), ["zenmux-payg"]);
        assert_eq!(rerank_out["candidates"][0]["protocol"], "rerank");
        assert_eq!(
            rerank_out["candidates"][0]["allow_protocol_translation"],
            false
        );

        let sys1_out = select(
            &cfg,
            &mut st,
            &json!({"op": "route", "model": "pure-systemone", "protocol": "jev"}),
        );
        assert_eq!(providers(&sys1_out), ["zenmux-payg"]);
        assert_eq!(sys1_out["candidates"][0]["protocol"], "systemone");
        assert_eq!(
            sys1_out["candidates"][0]["allow_protocol_translation"],
            false
        );

        // 4. 反向隔离：向纯透传路由发送对话请求（即使 translatable_protocols 误传了透传协议名）也绝不命中 Tier-2
        for pure_route in ["pure-rerank", "pure-systemone"] {
            let chat_to_pass = select(
                &cfg,
                &mut st,
                &json!({
                    "op": "route",
                    "model": pure_route,
                    "protocol": "openai_chat",
                    "translatable_protocols": ["anthropic", "rerank", "systemone", "embeddings"]
                }),
            );
            assert_eq!(
                chat_to_pass,
                json!({"candidates": [], "decision": null}),
                "对话请求绝不可跨协议命中 {pure_route}"
            );
        }

        // 5. list-models 对纯透传路由强制标记 allow_protocol_translation = false
        let listed = select(&cfg, &mut st, &json!({"op": "list-models"}));
        let arr = listed.as_array().expect("list-models array");
        let by_id = |id: &str| arr.iter().find(|m| m["id"] == id).expect(id);
        assert_eq!(by_id("pure-rerank")["allow_protocol_translation"], false);
        assert_eq!(by_id("pure-systemone")["allow_protocol_translation"], false);
    }

    #[test]
    fn passthrough_protocols_skip_external_decision_and_never_request_prompt_digest() {
        let cfg = json!({
            "routes": [
                {
                    "name": "passthrough-group",
                    "strategy": "round_robin",
                    "decision": {
                        "enabled": true,
                        "kind": "systemone",
                        "base_url": "https://zenmux.ai/api/v1",
                        "model": "typesafe/jev-1",
                        "pool": "zenmux-payg",
                        "timeout_ms": 800,
                        "min_confidence": 0.6
                    },
                    "candidates": [
                        {"id": "c1", "plugin": "provider-zenmux", "provider": "zenmux-payg", "model": "m-a", "protocols": ["embeddings", "rerank", "systemone"], "supports_images": false},
                        {"id": "c2", "plugin": "provider-std", "provider": "openai", "model": "m-b", "protocols": ["embeddings", "rerank", "systemone"], "supports_images": false}
                    ]
                }
            ]
        });

        for proto in [
            "embeddings",
            "rerank",
            "systemone",
            "jev",
            "cohere_rerank",
            "openai-embeddings",
        ] {
            let env = MockEnv::new();
            env.push_jev_choice("c2", 0.99, 10);
            let mut st = State::default();

            // Step 1（prompt_digest = null）：即使开启了 decision 且有 2 个候选、has_images = true，也绝不返回 need_prompt_digest、不筛掉无图候选、不读写 mem.*
            let step1 = select_with_env(
                &cfg,
                &mut st,
                &json!({
                    "op": "route",
                    "model": "passthrough-group",
                    "protocol": proto,
                    "now_ms": 5_000,
                    "session_key": "sk_passthrough",
                    "first_user_hash": "abc",
                    "has_images": true,
                    "prompt_digest": null
                }),
                &env,
            );
            assert!(
                step1.get("need_prompt_digest").is_none(),
                "{proto} 不得请求 prompt_digest: {step1}"
            );
            assert_eq!(providers(&step1), ["zenmux-payg", "openai"]);
            assert_eq!(env.http_count(), 0, "{proto} 不得触发外部决策 HTTP 请求");
            assert_eq!(env.mem_io_counts(), (0, 0), "{proto} 不得读写亲和/熔断存储");

            // 即便调用方直接塞入 prompt_digest 对象，也仍然跳过外部决策调用，防止 /v1/systemone 递归外呼
            let with_digest = select_with_env(
                &cfg,
                &mut st,
                &json!({
                    "op": "route",
                    "model": "passthrough-group",
                    "protocol": proto,
                    "now_ms": 5_100,
                    "session_key": "sk_passthrough",
                    "prompt_digest": {"last_user": "query", "input_chars": 5, "truncated": false}
                }),
                &env,
            );
            assert_eq!(providers(&with_digest), ["openai", "zenmux-payg"]);
            assert_eq!(env.http_count(), 0, "{proto} 带摘要时同样不得外呼决策模型");
            assert_eq!(env.mem_io_counts(), (0, 0));
        }
    }
}
