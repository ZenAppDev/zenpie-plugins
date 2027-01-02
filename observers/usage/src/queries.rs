use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::str_of;

use crate::ledger::{
    CellKey, HourRollup, PreviewIndex, TraceRing, UsageBucket, UsageLedger, UsageSettings,
    UsageTraceRecord, is_legacy_mcp_noise_trace, record_context_parts, record_tools, round_usd,
    upsert_bucket,
};
use crate::mcp::clean_mcp_tool_name;
use crate::settings::{filter_field, normalize_bucket_key};

const SCHEMA_VERSION: u32 = 2;
const MIN_DECODE_MS: u64 = 100;
const SUSPICIOUS_COLLAPSED_TPS: f64 = 2_000.0;

pub fn build_recorder_info(cfg: &UsageSettings, ledger: &UsageLedger, ring: &TraceRing) -> Value {
    json!({
        "capability": "usage-recorder",
        "schema_version": SCHEMA_VERSION,
        "version": SCHEMA_VERSION,
        "label": "用量记录与上下文分析",
        "source": "observer-usage",
        "capabilities": [
            "usage-summary",
            "usage-list-traces",
            "usage-get-trace-detail",
            "usage-get-prompt-text",
            "usage-flow-metrics",
            "usage-clear"
        ],
        "capture_prompt_preview": cfg.capture_prompt_preview,
        "retention_days": cfg.retention_days,
        "max_traces": cfg.max_traces,
        "total_requests": ledger.effective_total_requests(),
        "stored_traces": ring.valid_len(),
    })
}

#[derive(Default)]
struct SummaryFilter {
    purpose: Option<String>,
    purpose_tag: Option<String>,
    billing_mode: Option<String>,
    agent: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    route: Option<String>,
    key_id: Option<String>,
    session_id: Option<String>,
}

impl SummaryFilter {
    fn from_call(call: &Value) -> Self {
        Self {
            purpose: filter_field(call, "purpose"),
            purpose_tag: filter_field(call, "purpose_tag"),
            billing_mode: filter_field(call, "billing_mode"),
            agent: filter_field(call, "agent"),
            provider: filter_field(call, "provider"),
            model: filter_field(call, "model"),
            route: filter_field(call, "route").or_else(|| filter_field(call, "route_name")),
            key_id: filter_field(call, "key_id"),
            session_id: filter_field(call, "session_id"),
        }
    }

    fn has_dimension_filter(&self) -> bool {
        self.purpose.is_some()
            || self.purpose_tag.is_some()
            || self.billing_mode.is_some()
            || self.agent.is_some()
            || self.provider.is_some()
            || self.model.is_some()
            || self.route.is_some()
            || self.key_id.is_some()
            || self.session_id.is_some()
    }

    fn matches_cell(&self, key: &CellKey) -> bool {
        if let Some(p) = self.purpose.as_deref()
            && !key.purpose.eq_ignore_ascii_case(p)
        {
            return false;
        }
        if let Some(pt) = self.purpose_tag.as_deref()
            && !key.purpose_tag.eq_ignore_ascii_case(pt)
        {
            return false;
        }
        if let Some(bm) = self.billing_mode.as_deref()
            && !key.billing_mode.eq_ignore_ascii_case(bm)
        {
            return false;
        }
        if let Some(a) = self.agent.as_deref()
            && !key.agent.eq_ignore_ascii_case(a)
        {
            return false;
        }
        if let Some(p) = self.provider.as_deref()
            && !key.provider.eq_ignore_ascii_case(p)
        {
            return false;
        }
        if let Some(m) = self.model.as_deref()
            && !key
                .model
                .to_ascii_lowercase()
                .contains(&m.to_ascii_lowercase())
        {
            return false;
        }
        if let Some(r) = self.route.as_deref() {
            if r.eq_ignore_ascii_case("direct") {
                if !key.route.is_empty() && !key.route.eq_ignore_ascii_case("direct") {
                    return false;
                }
            } else if !key.route.eq_ignore_ascii_case(r) {
                return false;
            }
        }
        if let Some(k) = self.key_id.as_deref()
            && !key.key_id.eq_ignore_ascii_case(k)
        {
            return false;
        }
        true
    }

    fn matches_trace(&self, tr: &UsageTraceRecord) -> bool {
        if let Some(sid) = self.session_id.as_deref()
            && !tr
                .session_id
                .as_deref()
                .unwrap_or_default()
                .eq_ignore_ascii_case(sid)
        {
            return false;
        }
        let cell = CellKey::from_trace(tr);
        if let Some(m) = self.model.as_deref() {
            let needle = m.to_ascii_lowercase();
            let hit = [
                tr.model.as_deref(),
                tr.actual_model.as_deref(),
                tr.served_model.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|cand| cand.to_ascii_lowercase().contains(&needle));
            if !hit {
                return false;
            }
        }
        if let Some(a) = self.agent.as_deref() {
            let matches_agent = tr
                .agent
                .as_deref()
                .unwrap_or("direct")
                .eq_ignore_ascii_case(a)
                || tr
                    .parent_agent
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(a));
            if !matches_agent {
                return false;
            }
        }
        let without_model_agent = Self {
            purpose: self.purpose.clone(),
            purpose_tag: self.purpose_tag.clone(),
            billing_mode: self.billing_mode.clone(),
            agent: None,
            provider: self.provider.clone(),
            model: None,
            route: self.route.clone(),
            key_id: self.key_id.clone(),
            session_id: None,
        };
        without_model_agent.matches_cell(&cell)
    }
}

#[derive(Default)]
struct TimeBucketAcc {
    requests: u64,
    error_requests: u64,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    reasoning_tokens: u64,
    billed_cost_usd: f64,
    list_cost_usd: f64,
    unpriced_requests: u64,
}

impl TimeBucketAcc {
    fn merge_bucket(&mut self, b: &UsageBucket) {
        self.requests = self.requests.saturating_add(b.requests);
        self.error_requests = self.error_requests.saturating_add(b.failed_requests);
        self.input_tokens = self.input_tokens.saturating_add(b.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(b.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(b.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(b.cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(b.reasoning_tokens);
        self.billed_cost_usd = round_usd(self.billed_cost_usd + b.billed_cost_usd);
        self.list_cost_usd = round_usd(self.list_cost_usd + b.list_cost_usd);
        self.unpriced_requests = self.unpriced_requests.saturating_add(b.unpriced_requests);
    }
}

fn infer_tz_offset_mins(day_start_ms: u64) -> i32 {
    if day_start_ms == 0 {
        return 0;
    }
    let rem = (day_start_ms % 86_400_000) as i64;
    if rem == 0 {
        0
    } else if rem <= 43_200_000 {
        -(rem / 60_000) as i32
    } else {
        ((86_400_000 - rem) / 60_000) as i32
    }
}

fn local_day_start_ms(ts_ms: u64, tz_offset_mins: i32) -> u64 {
    let offset_ms = i64::from(tz_offset_mins) * 60_000;
    let shifted = (ts_ms as i64).saturating_add(offset_ms);
    let day_ms = 86_400_000_i64;
    let rem = shifted.rem_euclid(day_ms);
    shifted.saturating_sub(rem).saturating_sub(offset_ms).max(0) as u64
}

fn resolve_range_window(call: &Value) -> (&str, u64, u64, i32, u64) {
    let range_raw = str_of(call, "range").trim();
    let range = if range_raw.is_empty() {
        "all"
    } else {
        range_raw
    };
    let now_ms = call.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let explicit_day_start = call.get("day_start_ms").and_then(Value::as_u64);
    let tz_offset_mins = call
        .get("tz_offset_mins")
        .and_then(Value::as_i64)
        .map(|v| v.clamp(-840, 840) as i32)
        .unwrap_or_else(|| explicit_day_start.map_or(0, infer_tz_offset_mins));
    let day_start_ms = explicit_day_start.unwrap_or_else(|| {
        if now_ms > 0 {
            local_day_start_ms(now_ms, tz_offset_mins)
        } else {
            0
        }
    });
    // 多日范围按本地自然日包含今天，明细与小时汇总共用起点。
    let cutoff_ms = match range {
        "today" => day_start_ms,
        "24h" => now_ms.saturating_sub(86_400_000),
        "7d" => day_start_ms.saturating_sub(6 * 86_400_000),
        "30d" => day_start_ms.saturating_sub(29 * 86_400_000),
        "90d" => day_start_ms.saturating_sub(89 * 86_400_000),
        _ => 0,
    };
    (range, now_ms, day_start_ms, tz_offset_mins, cutoff_ms)
}

pub fn query_summary(ledger: &UsageLedger, ring: &TraceRing, call: &Value) -> Value {
    let (range, _now_ms, day_start_ms, tz_offset_mins, cutoff_ms) = resolve_range_window(call);
    let hourly_series = matches!(range, "today" | "24h");
    let bucket_secs: u64 = if hourly_series { 3_600 } else { 86_400 };
    let filter = SummaryFilter::from_call(call);

    let ephemeral_ring_ledger =
        if filter.session_id.is_some() || (ledger.hours.is_empty() && !ring.items.is_empty()) {
            let mut tmp = UsageLedger::default();
            for tr in &ring.items {
                if is_legacy_mcp_noise_trace(tr) {
                    continue;
                }
                if cutoff_ms > 0 && tr.started_at_ms > 0 && tr.started_at_ms < cutoff_ms {
                    continue;
                }
                if !filter.matches_trace(tr) {
                    continue;
                }
                tmp.record(tr, 90);
            }
            Some(tmp)
        } else {
            None
        };

    let source = ephemeral_ring_ledger.as_ref().unwrap_or(ledger);
    let use_pre_filtered = ephemeral_ring_ledger.is_some();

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
    let mut cache_write_1h_tokens = 0u64;
    let mut effective_input_sum = 0u64;
    let mut has_token_data = false;
    let mut has_cache_data = false;
    let mut inf_latency_sum = 0u64;
    let mut ttft_sum = 0u64;
    let mut ttft_count = 0u64;
    let mut thinking_ms_sum = 0u64;
    let mut thinking_count = 0u64;
    let mut tps_tokens = 0u64;
    let mut tps_gen_ms = 0u64;
    let mut billed_cost_usd = 0.0_f64;
    let mut list_cost_usd = 0.0_f64;
    let mut cache_saved_usd = 0.0_f64;
    let mut unpriced_requests = 0u64;
    let mut latencies: Vec<u64> = Vec::new();
    let mut ttfts: Vec<u64> = Vec::new();

    let mut timeseries_map: BTreeMap<u64, TimeBucketAcc> = BTreeMap::new();
    let mut by_purpose: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_billing_mode: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_agent: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_provider: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_model: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_route: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_key: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_tool: BTreeMap<String, UsageBucket> = BTreeMap::new();
    let mut by_context_part: BTreeMap<String, UsageBucket> = BTreeMap::new();

    let dim_filtered = !use_pre_filtered && filter.has_dimension_filter();

    for (&hour, hr) in &source.hours {
        let hour_start_ms = hour.saturating_mul(3_600_000);
        let hour_end_ms = hour_start_ms.saturating_add(3_600_000);
        let in_today = day_start_ms == 0 || hour == 0 || hour_end_ms > day_start_ms;
        let in_range = use_pre_filtered || cutoff_ms == 0 || hour == 0 || hour_end_ms > cutoff_ms;

        if !in_range && !in_today {
            continue;
        }

        let mut hour_matched_any = false;
        for cell in &hr.cells {
            if !use_pre_filtered && !filter.matches_cell(&cell.key) {
                continue;
            }
            if in_today {
                today_reqs = today_reqs.saturating_add(cell.bucket.requests);
            }
            if !in_range {
                continue;
            }
            hour_matched_any = true;
            let b = &cell.bucket;
            total_reqs = total_reqs.saturating_add(b.requests);
            err_reqs = err_reqs.saturating_add(b.failed_requests);
            if cell.key.kind == "mcp" {
                mcp_reqs = mcp_reqs.saturating_add(b.requests);
            } else {
                inf_reqs = inf_reqs.saturating_add(b.requests);
                tool_call_reqs = tool_call_reqs.saturating_add(b.tool_call_requests);
                inf_latency_sum = inf_latency_sum.saturating_add(b.latency_ms_sum);
                ttft_sum = ttft_sum.saturating_add(b.ttft_ms_sum);
                ttft_count = ttft_count.saturating_add(b.ttft_samples);
                thinking_ms_sum = thinking_ms_sum.saturating_add(b.thinking_ms_sum);
                thinking_count = thinking_count.saturating_add(b.thinking_samples);
            }

            input_tokens = input_tokens.saturating_add(b.input_tokens);
            output_tokens = output_tokens.saturating_add(b.output_tokens);
            reasoning_tokens = reasoning_tokens.saturating_add(b.reasoning_tokens);
            cache_read_tokens = cache_read_tokens.saturating_add(b.cache_read_tokens);
            cache_write_tokens = cache_write_tokens.saturating_add(b.cache_write_tokens);
            cache_write_1h_tokens = cache_write_1h_tokens.saturating_add(b.cache_write_1h_tokens);
            effective_input_sum = effective_input_sum.saturating_add(cell.effective_input_sum);
            has_token_data |= cell.has_token_data;
            has_cache_data |= cell.has_cache_data;
            tps_tokens = tps_tokens.saturating_add(cell.tps_tokens);
            tps_gen_ms = tps_gen_ms.saturating_add(cell.tps_gen_ms);
            billed_cost_usd += b.billed_cost_usd;
            list_cost_usd += b.list_cost_usd;
            cache_saved_usd += b.cache_saved_usd;
            unpriced_requests = unpriced_requests.saturating_add(b.unpriced_requests);

            let series_key = if hourly_series {
                hour_start_ms
            } else if hour > 0 {
                local_day_start_ms(hour_start_ms, tz_offset_mins)
            } else {
                0
            };
            timeseries_map
                .entry(series_key)
                .or_default()
                .merge_bucket(b);

            upsert_bucket(&mut by_purpose, &cell.key.purpose).merge_bucket(b);
            upsert_bucket(&mut by_billing_mode, &cell.key.billing_mode).merge_bucket(b);
            upsert_bucket(&mut by_agent, &cell.key.agent).merge_bucket(b);
            upsert_bucket(&mut by_provider, &cell.key.provider).merge_bucket(b);
            upsert_bucket(&mut by_model, &cell.key.model).merge_bucket(b);
            let route_key = if cell.key.route.is_empty() {
                "direct"
            } else {
                cell.key.route.as_str()
            };
            upsert_bucket(&mut by_route, route_key).merge_bucket(b);
            if !cell.key.key_id.is_empty() {
                let kb = upsert_bucket(&mut by_key, &cell.key.key_id);
                kb.merge_bucket(b);
                if kb.label.is_none() {
                    kb.label = source
                        .key_labels
                        .get(&cell.key.key_id)
                        .or_else(|| ledger.key_labels.get(&cell.key.key_id))
                        .cloned();
                }
            }
        }

        if in_range && hour_matched_any && !dim_filtered {
            merge_hour_extras(
                hr,
                &mut by_tool,
                &mut by_context_part,
                &mut latencies,
                &mut ttfts,
            );
        }
    }

    if dim_filtered {
        for tr in &ring.items {
            if is_legacy_mcp_noise_trace(tr) {
                continue;
            }
            if cutoff_ms > 0 && tr.started_at_ms > 0 && tr.started_at_ms < cutoff_ms {
                continue;
            }
            if !filter.matches_trace(tr) {
                continue;
            }
            record_tools(&mut by_tool, tr);
            if tr.kind != "mcp" {
                record_context_parts(&mut by_context_part, tr);
                latencies.push(tr.total_ms);
                if let Some(t) = tr.ttft_ms {
                    ttfts.push(t);
                }
            }
        }
    }

    let cache_hit_ratio = if has_cache_data && effective_input_sum > 0 {
        Some((cache_read_tokens as f64 / effective_input_sum as f64).clamp(0.0, 1.0))
    } else {
        None
    };
    let cache_hit_rate_pct = cache_hit_ratio.map(|r| (r * 100.0).clamp(0.0, 100.0));
    let avg_ttft_ms = ttft_sum.checked_div(ttft_count);
    let avg_thinking_ms = thinking_ms_sum.checked_div(thinking_count);
    let p50_ttft_ms = percentile(&mut ttfts, 50);
    let avg_latency_ms = inf_latency_sum.checked_div(inf_reqs);
    let p95_latency_ms = percentile(&mut latencies, 95);
    let output_tps = if tps_tokens > 0 && tps_gen_ms > 0 {
        Some(tps_tokens as f64 / (tps_gen_ms as f64 / 1000.0))
    } else {
        None
    };

    let timeseries: Vec<Value> = timeseries_map
        .into_iter()
        .map(|(bucket_start_ms, acc)| {
            json!({
                "bucket_start_ms": bucket_start_ms,
                "bucket_secs": bucket_secs,
                "requests": acc.requests,
                "error_requests": acc.error_requests,
                "input_tokens": acc.input_tokens,
                "output_tokens": acc.output_tokens,
                "cache_read_tokens": acc.cache_read_tokens,
                "cache_write_tokens": acc.cache_write_tokens,
                "reasoning_tokens": acc.reasoning_tokens,
                "billed_cost_usd": round_usd(acc.billed_cost_usd),
                "list_cost_usd": round_usd(acc.list_cost_usd),
            "unpriced_requests": acc.unpriced_requests,
            })
        })
        .collect();

    let total_tokens = input_tokens.saturating_add(output_tokens);
    let billed_rounded = round_usd(billed_cost_usd);
    let list_rounded = round_usd(list_cost_usd);
    let saved_rounded = round_usd(cache_saved_usd);
    let lifetime_billed = round_usd(ledger.total.billed_cost_usd);
    let lifetime_list = round_usd(ledger.total.list_cost_usd);

    let mut out = Map::with_capacity(44);
    out.insert("available".into(), Value::Bool(true));
    out.insert("schema_version".into(), json!(SCHEMA_VERSION));
    out.insert("range".into(), json!(range));
    out.insert("requests".into(), json!(total_reqs));
    out.insert("today_requests".into(), json!(today_reqs));
    out.insert("inference_requests".into(), json!(inf_reqs));
    out.insert("mcp_requests".into(), json!(mcp_reqs));
    out.insert("tool_call_requests".into(), json!(tool_call_reqs));
    out.insert("error_requests".into(), json!(err_reqs));
    out.insert("has_token_data".into(), Value::Bool(has_token_data));
    out.insert("has_cache_data".into(), Value::Bool(has_cache_data));
    out.insert("input_tokens".into(), json!(input_tokens));
    out.insert("output_tokens".into(), json!(output_tokens));
    out.insert("reasoning_tokens".into(), json!(reasoning_tokens));
    out.insert("cache_read_tokens".into(), json!(cache_read_tokens));
    out.insert("cache_write_tokens".into(), json!(cache_write_tokens));
    out.insert("cache_write_1h_tokens".into(), json!(cache_write_1h_tokens));
    out.insert("total_tokens".into(), json!(total_tokens));
    out.insert("cache_hit_rate_pct".into(), json!(cache_hit_rate_pct));
    out.insert("cache_hit_ratio".into(), json!(cache_hit_ratio));
    out.insert("avg_ttft_ms".into(), json!(avg_ttft_ms));
    out.insert("avg_thinking_ms".into(), json!(avg_thinking_ms));
    out.insert("p50_ttft_ms".into(), json!(p50_ttft_ms));
    out.insert("avg_latency_ms".into(), json!(avg_latency_ms));
    out.insert("p95_latency_ms".into(), json!(p95_latency_ms));
    out.insert("output_tps".into(), json!(output_tps));
    out.insert("avg_tokens_per_sec".into(), json!(output_tps));
    out.insert("billed_cost_usd".into(), json!(billed_rounded));
    out.insert("list_cost_usd".into(), json!(list_rounded));
    out.insert("cache_saved_usd".into(), json!(saved_rounded));
    out.insert("estimated_cost_usd".into(), json!(billed_rounded));
    out.insert("unpriced_requests".into(), json!(unpriced_requests));
    out.insert(
        "lifetime_requests".into(),
        json!(ledger.effective_total_requests()),
    );
    out.insert("lifetime_cost_usd".into(), json!(lifetime_billed));
    out.insert("lifetime_billed_cost_usd".into(), json!(lifetime_billed));
    out.insert("lifetime_list_cost_usd".into(), json!(lifetime_list));
    out.insert("timeseries".into(), Value::Array(timeseries));
    out.insert("by_purpose".into(), bucket_map_json(by_purpose));
    out.insert("by_billing_mode".into(), bucket_map_json(by_billing_mode));
    out.insert("by_agent".into(), bucket_map_json(by_agent));
    out.insert("by_provider".into(), bucket_map_json(by_provider));
    out.insert("by_model".into(), bucket_map_json(by_model));
    out.insert("by_route".into(), bucket_map_json(by_route));
    out.insert("by_key".into(), bucket_map_json(by_key));
    out.insert("by_tool".into(), bucket_map_json(by_tool));
    out.insert("by_context_part".into(), bucket_map_json(by_context_part));
    Value::Object(out)
}

fn bucket_map_json(map: BTreeMap<String, UsageBucket>) -> Value {
    let mut obj = Map::with_capacity(map.len());
    for (k, b) in map {
        obj.insert(k, b.to_json());
    }
    Value::Object(obj)
}

fn merge_hour_extras(
    hr: &HourRollup,
    by_tool: &mut BTreeMap<String, UsageBucket>,
    by_context_part: &mut BTreeMap<String, UsageBucket>,
    latencies: &mut Vec<u64>,
    ttfts: &mut Vec<u64>,
) {
    for (k, b) in &hr.by_tool {
        upsert_bucket(by_tool, k).merge_bucket(b);
    }
    for (k, b) in &hr.by_context_part {
        by_context_part
            .entry(k.clone())
            .or_default()
            .merge_bucket(b);
    }
    latencies.extend_from_slice(&hr.latency_samples);
    ttfts.extend_from_slice(&hr.ttft_samples);
}

pub fn query_list_traces(ring: &TraceRing, previews: &PreviewIndex, call: &Value) -> Value {
    let limit = call
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(100)
        .clamp(1, 500) as usize;
    let offset = call.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let f_kind = filter_field(call, "kind");
    let f_status = filter_field(call, "status_class");
    let f_req_id = filter_field(call, "request_id");
    let f_search = filter_field(call, "search").map(|s| s.to_ascii_lowercase());
    let (_, _, _, _, cutoff_ms) = resolve_range_window(call);
    let summary_filter = SummaryFilter::from_call(call);

    let matched: Vec<&UsageTraceRecord> = ring
        .items
        .iter()
        .rev()
        .filter(|tr| {
            if is_legacy_mcp_noise_trace(tr) {
                return false;
            }
            if cutoff_ms > 0 && tr.started_at_ms > 0 && tr.started_at_ms < cutoff_ms {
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
                        if tr.kind != "mcp" && !tr.is_tool_call_request() {
                            return false;
                        }
                    }
                    other if tr.kind != other => return false,
                    _ => {}
                }
            }
            if !summary_filter.matches_trace(tr) {
                return false;
            }
            if let Some(sc) = f_status.as_deref() {
                match sc {
                    "error" if !tr.is_error() => return false,
                    "ok" if tr.is_error() => return false,
                    _ => {}
                }
            }
            if let Some(needle) = f_search.as_deref()
                && !trace_matches_search(tr, needle)
            {
                return false;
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

fn trace_matches_search(tr: &UsageTraceRecord, needle: &str) -> bool {
    let fields: [Option<&str>; 15] = [
        Some(tr.request_id.as_str()),
        Some(tr.effective_purpose()),
        tr.purpose_tag.as_deref(),
        tr.agent.as_deref(),
        tr.parent_agent.as_deref(),
        tr.subagent.as_deref(),
        tr.model.as_deref(),
        tr.actual_model.as_deref(),
        tr.served_model.as_deref(),
        tr.provider.as_deref(),
        tr.route_name.as_deref(),
        tr.key_id.as_deref(),
        tr.key_label.as_deref(),
        tr.session_id.as_deref(),
        tr.error_summary.as_deref(),
    ];
    if fields
        .into_iter()
        .flatten()
        .any(|s| s.to_ascii_lowercase().contains(needle))
    {
        return true;
    }
    tr.tool_calls
        .iter()
        .any(|tc| tc.name.to_ascii_lowercase().contains(needle))
}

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
            "trace": tr.to_json(),
        }),
        None => json!({
            "available": true,
            "found": false,
        }),
    }
}

pub fn query_flow_metrics(ring: &TraceRing, call: &Value) -> Value {
    query_flow_with_ledger(&UsageLedger::default(), ring, call)
}

pub fn query_flow_with_ledger(ledger: &UsageLedger, ring: &TraceRing, call: &Value) -> Value {
    let now_ms = call.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
    let window_ms = call
        .get("window_ms")
        .and_then(Value::as_u64)
        .unwrap_or(90_000)
        .clamp(10_000, 3_600_000);
    let (_, _, day_start_ms, _, _) = resolve_range_window(call);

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

    // 今日累计取自完整账本，近期明细只提供滑动窗口、连接和最新模型。
    // 旧版只有明细时，按同一套归因规则重建。
    let mut fallback = UsageLedger::default();
    let source = if ledger.hours.is_empty() {
        for tr in &ring.items {
            fallback.record(tr, 90);
        }
        &fallback
    } else {
        ledger
    };
    for (&hour, hr) in &source.hours {
        if hour != 0 && hour < day_start_ms / 3_600_000 {
            continue;
        }
        for cell in &hr.cells {
            let b = &cell.bucket;
            let tokens = b.input_tokens.saturating_add(b.output_tokens);
            let a = agent_acc.entry(cell.key.agent.clone()).or_default();
            a.0 = a.0.saturating_add(b.requests);
            a.1 = a.1.saturating_add(tokens);
            a.2 += b.billed_cost_usd;
            let p = prov_acc.entry(cell.key.provider.clone()).or_default();
            p.0 = p.0.saturating_add(b.requests);
            p.1 = p.1.saturating_add(tokens);
            p.2 += b.billed_cost_usd;
        }
    }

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
            let gen_ms = tr.effective_generation_ms();
            if gen_ms > 0 {
                tps_tokens = tps_tokens.saturating_add(out);
                tps_gen_ms = tps_gen_ms.saturating_add(gen_ms);
            }
        }
        if tr.started_at_ms == 0 || tr.started_at_ms >= day_start_ms {
            let ak = normalize_bucket_key(tr.agent.as_deref().unwrap_or("direct"));
            let pk = normalize_bucket_key(tr.provider.as_deref().unwrap_or(if tr.kind == "mcp" {
                "mcp"
            } else {
                "unknown"
            }));
            if let Some(pe) = prov_acc.get_mut(&pk)
                && pe.3.is_none()
            {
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
    let p50_ttft_ms = percentile(&mut ttfts, 50);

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

fn percentile(samples: &mut [u64], pct: usize) -> Option<u64> {
    if samples.is_empty() {
        return None;
    }
    samples.sort_unstable();
    let n = samples.len();
    if pct == 50 {
        let mid = n / 2;
        return Some(if n % 2 == 1 {
            samples[mid]
        } else {
            (samples[mid - 1] + samples[mid]) / 2
        });
    }
    let idx = ((n * pct).div_ceil(100)).saturating_sub(1).min(n - 1);
    Some(samples[idx])
}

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
