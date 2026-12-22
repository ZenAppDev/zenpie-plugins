//! 路由解析、两档协议过滤排序、`select` / `select_with_env` 与 `record` / `record_with_env` 入口。

use serde_json::{Value, json};

use crate::affinity::{RebindParams, StorageBackend};
use crate::config::{
    DecisionConfig, ResolvedCandidate, effective_global_capacity, resolve_candidates,
};
use crate::decision::{DecisionRouteInput, empty_route_response, select_decision_route};
use crate::{
    BREAKER_THRESHOLD, DecisionEnv, NoopEnv, STANDARD_PROTOCOLS, State, affinity, breaker,
    candidate_key, is_passthrough_only_protocol, is_peer, normalize_protocol, peer_id_of,
    same_protocol, str_field,
};

pub(crate) fn routes(settings: &Value) -> &[Value] {
    settings
        .get("routes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub(crate) fn aliases(settings: &Value) -> Option<&serde_json::Map<String, Value>> {
    settings.get("aliases").and_then(Value::as_object)
}

fn is_enabled_flag(v: &Value) -> bool {
    v.get("enabled").and_then(Value::as_bool).unwrap_or(true)
}

fn find_route<'a>(all: &'a [Value], name: &str) -> Option<&'a Value> {
    all.iter()
        .find(|r| is_enabled_flag(r) && r.get("name").and_then(Value::as_str) == Some(name))
}

fn resolve_route_exact(settings: &Value, all: &[Value], model: &str) -> Option<Value> {
    if let Some(r) = find_route(all, model) {
        return Some(r.clone());
    }
    if let Some(target) = aliases(settings)
        .and_then(|m| m.get(model))
        .and_then(Value::as_str)
    {
        if let Some(r) = find_route(all, target) {
            return Some(r.clone());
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
    if let Some((provider_prefix, upstream_model)) = model.split_once('/')
        && !provider_prefix.is_empty()
        && !upstream_model.is_empty()
    {
        let mut matched = Vec::new();
        let mut seen = Vec::new();
        for r in all.iter().filter(|r| is_enabled_flag(r)) {
            let Some(cands) = r.get("candidates").and_then(Value::as_array) else {
                continue;
            };
            for c in cands {
                if is_enabled_flag(c)
                    && !is_peer(c)
                    && str_field(c, "provider") == Some(provider_prefix)
                    && str_field(c, "model") == Some(upstream_model)
                {
                    let key = (
                        str_field(c, "plugin").unwrap_or_default().to_string(),
                        str_field(c, "provider").unwrap_or_default().to_string(),
                        str_field(c, "pool").unwrap_or_default().to_string(),
                        str_field(c, "model").unwrap_or_default().to_string(),
                    );
                    if !seen.contains(&key) {
                        seen.push(key);
                        matched.push(c.clone());
                    }
                }
            }
        }
        if !matched.is_empty() {
            return Some(json!({
                "name": model,
                "strategy": "failover",
                "candidates": matched,
            }));
        }
    }
    None
}

fn resolve_default_route(settings: &Value, all: &[Value]) -> Option<Value> {
    let default = settings.get("default_route").and_then(Value::as_str)?;
    find_route(all, default).cloned()
}

/// 按「路由组名 → 别名 → 供应商限定模型 → 默认路由」解析出一个路由组。
fn resolve_route(settings: &Value, all: &[Value], model: &str) -> Option<Value> {
    resolve_route_exact(settings, all, model).or_else(|| resolve_default_route(settings, all))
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

pub(crate) fn is_candidate_healthy(state: &State, cand_key: &str) -> bool {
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

pub(crate) struct PartitionParams<'a> {
    pub(crate) all_resolved: &'a [ResolvedCandidate],
    pub(crate) inbound_protocol: &'a str,
    pub(crate) translatable: &'a [String],
    pub(crate) route_allows_translation: bool,
    pub(crate) require_images: bool,
    pub(crate) preserve_order: bool,
    pub(crate) strategy: &'a str,
    pub(crate) route_name: &'a str,
    pub(crate) advance_cursor: bool,
}

pub(crate) fn partition_and_order_candidates(
    p: &PartitionParams<'_>,
    state: &mut State,
) -> Vec<ResolvedCandidate> {
    let mut tier1 = Vec::new();
    let mut tier2 = Vec::new();
    for c in p.all_resolved {
        if !is_enabled_flag(&c.raw) {
            continue;
        }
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
            if p.preserve_order {
                tier1.push(item);
            } else {
                tier2.push(item);
            }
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
    if p.advance_cursor && matches!(p.strategy, "round_robin" | "random") {
        state
            .cursor
            .insert(p.route_name.to_string(), json!(tick + 1));
    }
    tier1.extend(tier2);
    tier1
}

pub(crate) fn advance_route_cursor(state: &mut State, strategy: &str, route_name: &str) {
    if matches!(strategy, "round_robin" | "random") {
        let tick = state
            .cursor
            .get(route_name)
            .and_then(Value::as_u64)
            .unwrap_or(0);
        state.cursor.insert(route_name.to_string(), json!(tick + 1));
    }
}

pub(crate) fn promote_to_front(
    ordered: &[ResolvedCandidate],
    target_key: &str,
) -> Vec<ResolvedCandidate> {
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
            for r in all {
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
            if let Some(alias_map) = aliases(settings) {
                for (alias, target_val) in alias_map {
                    if seen.contains(alias) {
                        continue;
                    }
                    seen.push(alias.clone());
                    let mut allow_tx = true;
                    let protocols: Vec<String> = match target_val.as_str() {
                        Some(target) => {
                            if let Some(r) = find_route(all, target) {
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
            }
            return Value::Array(items);
        }
        Some("status") => {
            let now_ms = ctx.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
            let mut groups = Vec::new();
            for r in all {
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
    let exact_only = ctx
        .get("exact_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let default_only = ctx
        .get("default_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let Some(route) = (if default_only {
        resolve_default_route(settings, all)
    } else if exact_only {
        resolve_route_exact(settings, all, model)
    } else {
        resolve_route(settings, all, model)
    }) else {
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
    let raw_cands = route
        .get("candidates")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let all_resolved = resolve_candidates(raw_cands);
    let strategy = route
        .get("strategy")
        .and_then(Value::as_str)
        .unwrap_or("failover");
    let auto_discovered = route
        .get("auto_discovered")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let preserve_order = !auto_discovered && strategy == "failover";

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
                preserve_order,
                strategy,
                route_name: &route_name,
                advance_cursor: true,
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
    select_decision_route(
        env,
        state,
        ctx,
        &DecisionRouteInput {
            all_resolved: &all_resolved,
            inbound_protocol: &inbound_protocol,
            translatable: &translatable,
            route_name: &route_name,
            route_allows_cross_zone,
            route_allows_translation,
            strategy,
            dec_cfg: &dec_cfg,
        },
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
    let Some(route) = resolve_route(settings, all, route_model) else {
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
        let raw_cands = route
            .get("candidates")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let resolved = resolve_candidates(raw_cands);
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
