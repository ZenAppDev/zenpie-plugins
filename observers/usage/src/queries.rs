//! `observer-usage` 只读查询与聚合动作实现（`usage-recorder-info` / `usage-summary` /
//! `usage-list-traces` / `usage-get-trace-detail` / `usage-flow-metrics`）。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zenpie_plugins_kit::str_of;

use crate::ledger::{
    PreviewIndex, TraceRing, UsageBucket, UsageLedger, UsageSettings, UsageTraceRecord,
    is_legacy_mcp_noise_trace, is_mcp_noise_target, non_empty, normalize_bucket_key, round_usd,
    upsert_bucket,
};
use crate::mcp::clean_mcp_tool_name;

/// 构造 `usage-recorder-info` 能力探测响应（供宿主动态发现 `capability == "usage-recorder"`）。
pub fn build_recorder_info(cfg: &UsageSettings, ledger: &UsageLedger, ring: &TraceRing) -> Value {
    json!({
        "capability": "usage-recorder",
        "version": 1,
        "label": "用量记录与上下文分析",
        "capture_prompt_preview": cfg.capture_prompt_preview,
        "retention_days": cfg.retention_days,
        "max_traces": cfg.max_traces,
        "total_requests": ledger.effective_total_requests(),
        "stored_traces": ring.valid_len(),
    })
}

/// 处理 `usage-summary` 查询（支持 `today` / `24h` / `7d` / `30d` / `all`）。
pub fn query_summary(ledger: &UsageLedger, ring: &TraceRing, call: &Value) -> Value {
    let range = str_of(call, "range");
    let now_ms = call.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let day_start_ms = call
        .get("day_start_ms")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| now_ms.saturating_sub(86_400_000));

    let cutoff_ms = match range {
        "today" => day_start_ms,
        "24h" => now_ms.saturating_sub(86_400_000),
        "7d" => now_ms.saturating_sub(7 * 86_400_000),
        "30d" => now_ms.saturating_sub(30 * 86_400_000),
        _ => 0,
    };

    let mut total_reqs = 0u64;
    let mut today_reqs = 0u64;
    let mut inf_reqs = 0u64;
    let mut mcp_reqs = 0u64;
    let mut tool_call_reqs = 0u64;
    let mut err_reqs = 0u64;
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    let mut reasoning_tokens = 0u64;
    let mut cache_read_tokens = 0u64;
    let mut cache_write_tokens = 0u64;
    let mut effective_input_sum = 0u64;
    let mut has_token_data = false;
    let mut has_cache_data = false;
    let mut latency_sum = 0u64;
    let mut tps_tokens = 0u64;
    let mut tps_gen_ms = 0u64;
    let mut cost_usd = 0.0_f64;
    let mut ttfts: Vec<u64> = Vec::new();
    let mut by_agent: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_provider: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_model: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_tool: BTreeMap<String, UsageBucket> = BTreeMap::new();

    for tr in &ring.items {
        if is_legacy_mcp_noise_trace(tr) {
            continue;
        }
        if cutoff_ms > 0 && tr.started_at_ms > 0 && tr.started_at_ms < cutoff_ms {
            continue;
        }
        total_reqs += 1;
        if tr.started_at_ms == 0 || tr.started_at_ms >= day_start_ms {
            today_reqs += 1;
        }
        if tr.is_error() {
            err_reqs += 1;
        }
        cost_usd += tr.estimated_cost_usd;

        let ak = normalize_bucket_key(tr.agent.as_deref().unwrap_or("direct"));
        upsert_bucket(&mut by_agent, &ak).add_trace(tr);
        let pk = normalize_bucket_key(tr.provider.as_deref().unwrap_or(if tr.kind == "mcp" {
            "mcp"
        } else {
            "unknown"
        }));
        upsert_bucket(&mut by_provider, &pk).add_trace(tr);
        let mk = normalize_bucket_key(
            tr.actual_model
                .as_deref()
                .or(tr.model.as_deref())
                .unwrap_or("unknown"),
        );
        upsert_bucket(&mut by_model, &mk).add_trace(tr);
        for tc in &tr.tool_calls {
            let tk = normalize_bucket_key(&tc.name);
            let b = upsert_bucket(&mut by_tool, &tk);
            b.requests = b.requests.saturating_add(u64::from(tc.count.max(1)));
        }
        if tr.kind == "mcp"
            && tr.tool_calls.is_empty()
            && let Some(tool_name) = tr.model.as_deref().filter(|m| !is_mcp_noise_target(m))
        {
            let tk = normalize_bucket_key(tool_name);
            upsert_bucket(&mut by_tool, &tk).add_trace(tr);
        }

        if let Some(inp) = tr.input_tokens {
            has_token_data = true;
            input_tokens = input_tokens.saturating_add(inp);
        }
        if let Some(out) = tr.output_tokens {
            has_token_data = true;
            output_tokens = output_tokens.saturating_add(out);
            if tr.kind != "mcp" {
                let gen_ms = effective_gen_ms(tr.ttft_ms, tr.total_ms, out);
                if out > 0 && gen_ms > 0 {
                    tps_tokens = tps_tokens.saturating_add(out);
                    tps_gen_ms = tps_gen_ms.saturating_add(gen_ms);
                }
            }
        }
        if tr.kind == "mcp" {
            mcp_reqs += 1;
            continue;
        }
        inf_reqs += 1;
        if !tr.tool_calls.is_empty()
            || matches!(tr.stop_reason.as_deref(), Some("tool_use" | "tool_calls"))
        {
            tool_call_reqs += 1;
        }
        latency_sum = latency_sum.saturating_add(tr.total_ms);
        if let Some(ttft) = tr.ttft_ms {
            ttfts.push(ttft);
        }
        if let Some(r) = tr.reasoning_tokens {
            reasoning_tokens = reasoning_tokens.saturating_add(r);
        }
        if let Some(cr) = tr.cache_read_tokens {
            has_cache_data = true;
            cache_read_tokens = cache_read_tokens.saturating_add(cr);
        }
        if let Some(cw) = tr.cache_write_tokens {
            has_cache_data = true;
            cache_write_tokens = cache_write_tokens.saturating_add(cw);
        }
        if tr.input_tokens.is_some()
            || tr.cache_read_tokens.is_some()
            || tr.cache_write_tokens.is_some()
        {
            effective_input_sum = effective_input_sum.saturating_add(tr.normalized_input_tokens());
        }
    }

    let cache_hit_rate_pct = if has_cache_data && effective_input_sum > 0 {
        Some(((cache_read_tokens as f64 / effective_input_sum as f64) * 100.0).clamp(0.0, 100.0))
    } else {
        None
    };
    let (avg_ttft_ms, p50_ttft_ms) = compute_ttft_stats(&mut ttfts);
    let avg_latency_ms = latency_sum.checked_div(inf_reqs);
    let output_tps = if tps_tokens > 0 && tps_gen_ms > 0 {
        Some(tps_tokens as f64 / (tps_gen_ms as f64 / 1000.0))
    } else {
        None
    };

    json!({
        "available": true,
        "range": if range.is_empty() { "all" } else { range },
        "requests": total_reqs,
        "today_requests": today_reqs,
        "inference_requests": inf_reqs,
        "mcp_requests": mcp_reqs,
        "tool_call_requests": tool_call_reqs,
        "error_requests": err_reqs,
        "has_token_data": has_token_data,
        "has_cache_data": has_cache_data,
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "reasoning_tokens": reasoning_tokens,
        "cache_read_tokens": cache_read_tokens,
        "cache_write_tokens": cache_write_tokens,
        "cache_hit_rate_pct": cache_hit_rate_pct,
        "avg_ttft_ms": avg_ttft_ms,
        "p50_ttft_ms": p50_ttft_ms,
        "avg_latency_ms": avg_latency_ms,
        "output_tps": output_tps,
        "estimated_cost_usd": round_usd(cost_usd),
        "lifetime_requests": ledger.effective_total_requests(),
        "lifetime_cost_usd": round_usd(ledger.total.estimated_cost_usd),
        "by_agent": by_agent,
        "by_provider": by_provider,
        "by_model": by_model,
        "by_tool": by_tool,
    })
}

/// 处理 `usage-list-traces` 分页筛选查询（最新在前）。
pub fn query_list_traces(ring: &TraceRing, previews: &PreviewIndex, call: &Value) -> Value {
    let limit = call
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(100)
        .clamp(1, 500) as usize;
    let offset = call.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let filter = call.get("filter").unwrap_or(call);
    let f_kind = non_empty(filter.get("kind"));
    let f_agent = non_empty(filter.get("agent"));
    let f_provider = non_empty(filter.get("provider"));
    let f_model = non_empty(filter.get("model"));
    let f_status = non_empty(filter.get("status_class"));
    let f_req_id = non_empty(filter.get("request_id"));

    let matched: Vec<&UsageTraceRecord> = ring
        .items
        .iter()
        .rev()
        .filter(|tr| {
            if is_legacy_mcp_noise_trace(tr) {
                return false;
            }
            if let Some(id) = f_req_id.as_deref()
                && tr.request_id != id
            {
                return false;
            }
            if let Some(k) = f_kind.as_deref() {
                match k {
                    "tool_calls" => {
                        let has_tc = tr.kind == "mcp"
                            || !tr.tool_calls.is_empty()
                            || matches!(tr.stop_reason.as_deref(), Some("tool_use" | "tool_calls"));
                        if !has_tc {
                            return false;
                        }
                    }
                    other if tr.kind != other => return false,
                    _ => {}
                }
            }
            if let Some(a) = f_agent.as_deref()
                && !tr
                    .agent
                    .as_deref()
                    .unwrap_or("direct")
                    .eq_ignore_ascii_case(a)
            {
                return false;
            }
            if let Some(p) = f_provider.as_deref()
                && !tr
                    .provider
                    .as_deref()
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(p)
            {
                return false;
            }
            if let Some(m) = f_model.as_deref() {
                let needle = m.to_ascii_lowercase();
                let matches_any = [
                    tr.model.as_deref(),
                    tr.actual_model.as_deref(),
                    tr.served_model.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|cand| cand.to_ascii_lowercase().contains(&needle));
                if !matches_any {
                    return false;
                }
            }
            if let Some(sc) = f_status.as_deref() {
                match sc {
                    "error" if !tr.is_error() => return false,
                    "ok" if tr.is_error() => return false,
                    _ => {}
                }
            }
            true
        })
        .collect();

    let total = matched.len();
    let items: Vec<Value> = matched
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|tr| tr.to_list_summary(previews.contains(&tr.request_id)))
        .collect();

    json!({
        "available": true,
        "total": total,
        "offset": offset,
        "limit": limit,
        "items": items,
    })
}

/// 处理 `usage-get-trace-detail` 单条完整详情查询（含 8 分区所有 items）。
pub fn query_trace_detail(ring: &TraceRing, previews: &PreviewIndex, call: &Value) -> Value {
    let req_id = str_of(call, "request_id").trim();
    if req_id.is_empty() {
        return json!({ "available": true, "found": false });
    }
    match ring
        .find(req_id)
        .filter(|tr| !is_legacy_mcp_noise_trace(tr))
    {
        Some(tr) => json!({
            "available": true,
            "found": true,
            "has_preview": previews.contains(req_id),
            "trace": tr,
        }),
        None => json!({
            "available": true,
            "found": false,
        }),
    }
}

/// 处理 `usage-flow-metrics` 查询：为实时流转图与托盘小窗口提供吞吐、延迟及各节点今日累计。
pub fn query_flow_metrics(ring: &TraceRing, call: &Value) -> Value {
    let now_ms = call.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let window_ms = call
        .get("window_ms")
        .and_then(Value::as_u64)
        .unwrap_or(90_000)
        .clamp(10_000, 3_600_000);
    let day_start_ms = call
        .get("day_start_ms")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| now_ms.saturating_sub(86_400_000));

    let tps_cutoff = now_ms.saturating_sub(window_ms);
    let rpm_cutoff = now_ms.saturating_sub(60_000);

    let mut tps_tokens = 0u64;
    let mut tps_gen_ms = 0u64;
    let mut requests_last_min = 0u64;
    let mut ttfts: Vec<u64> = Vec::new();
    let mut by_agent: BTreeMap<String, Value> = BTreeMap::new();
    let mut by_provider: BTreeMap<String, Value> = BTreeMap::new();
    let mut agent_acc: BTreeMap<String, (u64, u64, f64)> = BTreeMap::new();
    let mut prov_acc: BTreeMap<String, (u64, u64, f64, Option<String>)> = BTreeMap::new();
    let mut recent_edges: Vec<(String, String)> = Vec::new();
    let mut seen_edges: BTreeSet<(String, String)> = BTreeSet::new();

    for (idx, tr) in ring
        .items
        .iter()
        .rev()
        .filter(|tr| !is_legacy_mcp_noise_trace(tr))
        .enumerate()
    {
        let act_ms = tr.started_at_ms.saturating_add(tr.total_ms);
        if act_ms >= rpm_cutoff && tr.started_at_ms > 0 {
            requests_last_min += 1;
        }
        if idx < 24
            && let Some(ttft) = tr.ttft_ms
        {
            ttfts.push(ttft);
        }
        if act_ms >= tps_cutoff
            && tr.started_at_ms > 0
            && tr.kind != "mcp"
            && let Some(out) = tr.output_tokens.filter(|&v| v > 0)
        {
            let gen_ms = effective_gen_ms(tr.ttft_ms, tr.total_ms, out);
            if gen_ms > 0 {
                tps_tokens = tps_tokens.saturating_add(out);
                tps_gen_ms = tps_gen_ms.saturating_add(gen_ms);
            }
        }
        if tr.started_at_ms == 0 || tr.started_at_ms >= day_start_ms {
            let ak = normalize_bucket_key(tr.agent.as_deref().unwrap_or("direct"));
            let tok = tr
                .input_tokens
                .unwrap_or(0)
                .saturating_add(tr.output_tokens.unwrap_or(0));
            let ae = agent_acc.entry(ak.clone()).or_insert((0, 0, 0.0));
            ae.0 += 1;
            ae.1 = ae.1.saturating_add(tok);
            ae.2 += tr.estimated_cost_usd;

            let pk = if tr.kind == "mcp" {
                normalize_bucket_key(
                    tr.provider
                        .as_deref()
                        .map(str::trim)
                        .filter(|p| !p.is_empty() && !is_mcp_noise_target(p))
                        .unwrap_or("mcp"),
                )
            } else {
                normalize_bucket_key(tr.provider.as_deref().unwrap_or("unknown"))
            };
            let pe = prov_acc.entry(pk.clone()).or_insert((0, 0, 0.0, None));
            pe.0 += 1;
            pe.1 = pe.1.saturating_add(tok);
            pe.2 += tr.estimated_cost_usd;
            if pe.3.is_none() {
                pe.3 = if tr.kind == "mcp" {
                    tr.model
                        .as_deref()
                        .and_then(clean_mcp_tool_name)
                        .or_else(|| tr.actual_model.as_deref().and_then(clean_mcp_tool_name))
                } else {
                    tr.actual_model.clone().or_else(|| tr.model.clone())
                };
            }
            if recent_edges.len() < 16 && seen_edges.insert((ak.clone(), pk.clone())) {
                recent_edges.push((ak, pk));
            }
        }
    }

    for (k, (reqs, tokens, cost)) in agent_acc {
        by_agent.insert(
            k,
            json!({
                "today_requests": reqs,
                "today_tokens": tokens,
                "cost_usd": round_usd(cost),
            }),
        );
    }
    for (k, (reqs, tokens, cost, latest_model)) in prov_acc {
        by_provider.insert(
            k,
            json!({
                "today_requests": reqs,
                "today_tokens": tokens,
                "cost_usd": round_usd(cost),
                "latest_model": latest_model,
            }),
        );
    }

    let tok_per_sec = if tps_tokens > 0 && tps_gen_ms > 0 {
        tps_tokens as f64 / (tps_gen_ms as f64 / 1000.0)
    } else {
        0.0
    };
    let (_, p50_ttft_ms) = compute_ttft_stats(&mut ttfts);

    json!({
        "available": true,
        "tok_per_sec": (tok_per_sec * 10.0).round() / 10.0,
        "p50_ttft_ms": p50_ttft_ms,
        "requests_last_min": requests_last_min,
        "by_agent": by_agent,
        "by_provider": by_provider,
        "recent_edges": recent_edges,
    })
}

fn compute_ttft_stats(ttfts: &mut [u64]) -> (Option<u64>, Option<u64>) {
    if ttfts.is_empty() {
        return (None, None);
    }
    ttfts.sort_unstable();
    let sum: u64 = ttfts.iter().copied().sum();
    let avg = sum / ttfts.len() as u64;
    let mid = ttfts.len() / 2;
    let p50 = if ttfts.len() % 2 == 1 {
        ttfts[mid]
    } else {
        (ttfts[mid - 1] + ttfts[mid]) / 2
    };
    (Some(avg), Some(p50))
}

/// 从总耗时中扣除 TTFT 前所需的最小流式生成窗口（毫秒）；更小差值多为网络读包噪声或整包缓冲响应。
const MIN_DECODE_MS: u64 = 100;
/// 当 TTFT 占总耗时 75% 及以上时，用于识别隐藏思考或缓冲流突发的异常吞吐阈值（tok/s）。
const SUSPICIOUS_COLLAPSED_TPS: f64 = 2_000.0;

/// 计算用于吞吐率（`tok/s`）的有效生成耗时（毫秒），避免非流式、整包缓冲或隐藏思考导致速率飙升。
pub(crate) fn effective_gen_ms(ttft_ms: Option<u64>, total_ms: u64, output_tokens: u64) -> u64 {
    if total_ms == 0 || output_tokens <= 1 {
        return total_ms;
    }
    match ttft_ms {
        Some(ttft) if total_ms > ttft => {
            let decode_ms = total_ms - ttft;
            if decode_ms < MIN_DECODE_MS {
                return total_ms;
            }
            let decode_tps = output_tokens as f64 / (decode_ms as f64 / 1000.0);
            if decode_tps > SUSPICIOUS_COLLAPSED_TPS
                && ttft.saturating_mul(4) >= total_ms.saturating_mul(3)
            {
                return total_ms;
            }
            decode_ms
        }
        _ => total_ms,
    }
}
