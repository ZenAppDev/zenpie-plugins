use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::str_of;

pub use crate::mcp::{
    MergeDelta, is_legacy_mcp_noise_trace, is_mcp_control_method, is_mcp_noise_target,
};
pub use crate::preview::{
    PreviewIndex, extract_preview_sections, preview_storage_key, store_preview_with_eviction,
};
pub use crate::settings::{
    DEFAULT_MAX_PREVIEWS, DEFAULT_MAX_TRACES, DEFAULT_RETENTION_DAYS, LEGACY_LEDGER_STORAGE_KEY,
    LEGACY_TRACES_STORAGE_KEY, MAX_BUCKETS, MAX_CELLS_PER_HOUR, MAX_HOUR_SAMPLES, MAX_KEY_LABELS,
    MAX_PREVIEWS_CAP, MAX_RETENTION_DAYS, MAX_TRACES_CAP, PREVIEW_INDEX_KEY, PREVIEW_KEY_PREFIX,
    TRACES_STORAGE_KEY, USAGE_STORAGE_KEY, UsageSettings, format_usd, round_usd,
};
pub use crate::trace::{TraceRing, TraceToolCall, UsageTraceRecord};

use crate::settings::{non_empty, nonneg_f64, normalize_bucket_key};

const LEDGER_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageBucket {
    pub label: Option<String>,
    pub requests: u64,
    pub failed_requests: u64,
    pub mcp_calls: u64,
    pub tool_call_requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub latency_ms_sum: u64,
    pub ttft_ms_sum: u64,
    pub ttft_samples: u64,
    pub thinking_ms_sum: u64,
    pub thinking_samples: u64,
    pub generation_ms_sum: u64,
    pub billed_cost_usd: f64,
    pub list_cost_usd: f64,
    pub cache_saved_usd: f64,
    pub estimated_cost_usd: f64,
    pub unpriced_requests: u64,
}

impl UsageBucket {
    pub fn from_json(v: &Value) -> Self {
        let u = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        let f = |k: &str| nonneg_f64(v.get(k)).unwrap_or(0.0);
        let billed = f("billed_cost_usd");
        let est = f("estimated_cost_usd");
        let billed_eff = if billed > 0.0 { billed } else { est };
        let list = f("list_cost_usd");
        Self {
            label: non_empty(v.get("label")),
            requests: u("requests"),
            failed_requests: u("failed_requests"),
            mcp_calls: u("mcp_calls"),
            tool_call_requests: u("tool_call_requests"),
            input_tokens: u("input_tokens"),
            output_tokens: u("output_tokens"),
            reasoning_tokens: u("reasoning_tokens"),
            cache_read_tokens: u("cache_read_tokens"),
            cache_write_tokens: u("cache_write_tokens"),
            cache_write_1h_tokens: u("cache_write_1h_tokens"),
            latency_ms_sum: u("latency_ms_sum"),
            ttft_ms_sum: u("ttft_ms_sum"),
            ttft_samples: u("ttft_samples"),
            thinking_ms_sum: u("thinking_ms_sum"),
            thinking_samples: u("thinking_samples"),
            generation_ms_sum: u("generation_ms_sum"),
            billed_cost_usd: billed_eff,
            list_cost_usd: if list > 0.0 { list } else { billed_eff },
            cache_saved_usd: f("cache_saved_usd"),
            estimated_cost_usd: billed_eff,
            unpriced_requests: u("unpriced_requests"),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(19);
        if let Some(ref l) = self.label {
            obj.insert("label".into(), Value::String(l.clone()));
        }
        for (k, val) in [
            ("requests", self.requests),
            ("failed_requests", self.failed_requests),
            ("mcp_calls", self.mcp_calls),
            ("tool_call_requests", self.tool_call_requests),
            ("input_tokens", self.input_tokens),
            ("output_tokens", self.output_tokens),
            ("reasoning_tokens", self.reasoning_tokens),
            ("cache_read_tokens", self.cache_read_tokens),
            ("cache_write_tokens", self.cache_write_tokens),
            ("cache_write_1h_tokens", self.cache_write_1h_tokens),
            ("latency_ms_sum", self.latency_ms_sum),
            ("ttft_ms_sum", self.ttft_ms_sum),
            ("ttft_samples", self.ttft_samples),
            ("thinking_ms_sum", self.thinking_ms_sum),
            ("thinking_samples", self.thinking_samples),
            ("generation_ms_sum", self.generation_ms_sum),
            ("unpriced_requests", self.unpriced_requests),
        ] {
            obj.insert(k.into(), json!(val));
        }
        obj.insert(
            "billed_cost_usd".into(),
            json!(round_usd(self.billed_cost_usd)),
        );
        obj.insert("list_cost_usd".into(), json!(round_usd(self.list_cost_usd)));
        obj.insert(
            "cache_saved_usd".into(),
            json!(round_usd(self.cache_saved_usd)),
        );
        obj.insert(
            "estimated_cost_usd".into(),
            json!(round_usd(self.estimated_cost_usd)),
        );
        Value::Object(obj)
    }

    pub fn add_trace(&mut self, tr: &UsageTraceRecord) {
        self.requests = self.requests.saturating_add(1);
        if tr.is_error() {
            self.failed_requests = self.failed_requests.saturating_add(1);
        }
        if tr.kind == "mcp" {
            self.mcp_calls = self.mcp_calls.saturating_add(1);
        } else if tr.is_tool_call_request() {
            self.tool_call_requests = self.tool_call_requests.saturating_add(1);
        }
        self.input_tokens = self
            .input_tokens
            .saturating_add(tr.input_tokens.unwrap_or(0));
        self.output_tokens = self
            .output_tokens
            .saturating_add(tr.output_tokens.unwrap_or(0));
        self.reasoning_tokens = self
            .reasoning_tokens
            .saturating_add(tr.reasoning_tokens.unwrap_or(0));
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(tr.cache_read_tokens.unwrap_or(0));
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(tr.cache_write_tokens.unwrap_or(0));
        self.cache_write_1h_tokens = self
            .cache_write_1h_tokens
            .saturating_add(tr.cache_write_1h_tokens.unwrap_or(0));
        self.latency_ms_sum = self.latency_ms_sum.saturating_add(tr.total_ms);
        if let Some(ttft) = tr.ttft_ms {
            self.ttft_ms_sum = self.ttft_ms_sum.saturating_add(ttft);
            self.ttft_samples = self.ttft_samples.saturating_add(1);
            if (tr.reasoning_observed || tr.reasoning_tokens.unwrap_or(0) > 0)
                && let Some(first_text) = tr.first_text_ms
                && first_text > ttft
            {
                self.thinking_ms_sum = self.thinking_ms_sum.saturating_add(first_text - ttft);
                self.thinking_samples = self.thinking_samples.saturating_add(1);
            }
        }
        if tr.kind != "mcp" && tr.output_tokens.unwrap_or(0) > 0 {
            self.generation_ms_sum = self
                .generation_ms_sum
                .saturating_add(tr.effective_generation_ms());
        }
        self.billed_cost_usd = round_usd(self.billed_cost_usd + tr.effective_billed_cost());
        self.list_cost_usd = round_usd(self.list_cost_usd + tr.effective_list_cost());
        self.cache_saved_usd = round_usd(self.cache_saved_usd + tr.cache_saved_usd);
        self.estimated_cost_usd = self.billed_cost_usd;
        if !tr.has_pricing {
            self.unpriced_requests = self.unpriced_requests.saturating_add(1);
        }
    }

    pub fn merge_bucket(&mut self, other: &Self) {
        if self.label.is_none() && other.label.is_some() {
            self.label = other.label.clone();
        }
        self.requests = self.requests.saturating_add(other.requests);
        self.failed_requests = self.failed_requests.saturating_add(other.failed_requests);
        self.mcp_calls = self.mcp_calls.saturating_add(other.mcp_calls);
        self.tool_call_requests = self
            .tool_call_requests
            .saturating_add(other.tool_call_requests);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(other.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
        self.cache_write_1h_tokens = self
            .cache_write_1h_tokens
            .saturating_add(other.cache_write_1h_tokens);
        self.latency_ms_sum = self.latency_ms_sum.saturating_add(other.latency_ms_sum);
        self.ttft_ms_sum = self.ttft_ms_sum.saturating_add(other.ttft_ms_sum);
        self.ttft_samples = self.ttft_samples.saturating_add(other.ttft_samples);
        self.thinking_ms_sum = self.thinking_ms_sum.saturating_add(other.thinking_ms_sum);
        self.thinking_samples = self.thinking_samples.saturating_add(other.thinking_samples);
        self.generation_ms_sum = self
            .generation_ms_sum
            .saturating_add(other.generation_ms_sum);
        self.billed_cost_usd = round_usd(self.billed_cost_usd + other.billed_cost_usd);
        self.list_cost_usd = round_usd(self.list_cost_usd + other.list_cost_usd);
        self.cache_saved_usd = round_usd(self.cache_saved_usd + other.cache_saved_usd);
        self.estimated_cost_usd = self.billed_cost_usd;
        self.unpriced_requests = self
            .unpriced_requests
            .saturating_add(other.unpriced_requests);
    }

    pub fn apply_delta(&mut self, d: &MergeDelta) {
        if d.newly_failed {
            self.failed_requests = self.failed_requests.saturating_add(1);
        }
        self.input_tokens = self.input_tokens.saturating_add(d.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(d.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(d.reasoning_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(d.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(d.cache_write_tokens);
        self.cache_write_1h_tokens = self
            .cache_write_1h_tokens
            .saturating_add(d.cache_write_1h_tokens);
        self.latency_ms_sum = self.latency_ms_sum.saturating_add(d.latency_ms);
        self.generation_ms_sum = self.generation_ms_sum.saturating_add(d.generation_ms);
        if d.billed_cost_usd > 0.0 {
            self.billed_cost_usd = round_usd(self.billed_cost_usd + d.billed_cost_usd);
            self.estimated_cost_usd = self.billed_cost_usd;
        }
        if d.list_cost_usd > 0.0 {
            self.list_cost_usd = round_usd(self.list_cost_usd + d.list_cost_usd);
        }
        if d.cache_saved_usd > 0.0 {
            self.cache_saved_usd = round_usd(self.cache_saved_usd + d.cache_saved_usd);
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CellKey {
    pub kind: String,
    pub purpose: String,
    pub purpose_tag: String,
    pub billing_mode: String,
    pub agent: String,
    pub provider: String,
    pub model: String,
    pub route: String,
    pub key_id: String,
}

impl CellKey {
    fn from_json(v: &Value) -> Self {
        Self {
            kind: str_of(v, "kind").to_string(),
            purpose: str_of(v, "purpose").to_string(),
            purpose_tag: str_of(v, "purpose_tag").to_string(),
            billing_mode: str_of(v, "billing_mode").to_string(),
            agent: str_of(v, "agent").to_string(),
            provider: str_of(v, "provider").to_string(),
            model: str_of(v, "model").to_string(),
            route: str_of(v, "route").to_string(),
            key_id: str_of(v, "key_id").to_string(),
        }
    }

    fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(9);
        obj.insert("kind".into(), Value::String(self.kind.clone()));
        obj.insert("purpose".into(), Value::String(self.purpose.clone()));
        if !self.purpose_tag.is_empty() {
            obj.insert(
                "purpose_tag".into(),
                Value::String(self.purpose_tag.clone()),
            );
        }
        obj.insert(
            "billing_mode".into(),
            Value::String(self.billing_mode.clone()),
        );
        obj.insert("agent".into(), Value::String(self.agent.clone()));
        obj.insert("provider".into(), Value::String(self.provider.clone()));
        obj.insert("model".into(), Value::String(self.model.clone()));
        if !self.route.is_empty() {
            obj.insert("route".into(), Value::String(self.route.clone()));
        }
        if !self.key_id.is_empty() {
            obj.insert("key_id".into(), Value::String(self.key_id.clone()));
        }
        Value::Object(obj)
    }

    pub fn from_trace(tr: &UsageTraceRecord) -> Self {
        let model = normalize_bucket_key(
            tr.actual_model
                .as_deref()
                .or(tr.model.as_deref())
                .unwrap_or("unknown"),
        );
        let provider =
            normalize_bucket_key(tr.provider.as_deref().unwrap_or(if tr.kind == "mcp" {
                "mcp"
            } else {
                "unknown"
            }));
        let agent = normalize_bucket_key(tr.agent.as_deref().unwrap_or("direct"));
        let route = tr
            .route_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(96).collect())
            .unwrap_or_default();
        let key_id = tr
            .key_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect())
            .unwrap_or_default();
        let purpose_tag = tr
            .purpose_tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect())
            .unwrap_or_default();
        Self {
            kind: if tr.kind.is_empty() {
                "inference".to_string()
            } else {
                tr.kind.clone()
            },
            purpose: tr.effective_purpose().to_string(),
            purpose_tag,
            billing_mode: tr.effective_billing_mode().to_string(),
            agent,
            provider,
            model,
            route,
            key_id,
        }
    }

    fn overflow_key(kind: &str, purpose: &str, billing_mode: &str) -> Self {
        Self {
            kind: kind.to_string(),
            purpose: purpose.to_string(),
            purpose_tag: String::new(),
            billing_mode: billing_mode.to_string(),
            agent: "(other)".to_string(),
            provider: "(other)".to_string(),
            model: "(other)".to_string(),
            route: String::new(),
            key_id: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RollupCell {
    pub key: CellKey,
    pub bucket: UsageBucket,
    pub tps_tokens: u64,
    pub tps_gen_ms: u64,
    pub effective_input_sum: u64,
    pub has_token_data: bool,
    pub has_cache_data: bool,
}

impl RollupCell {
    fn from_json(v: &Value) -> Self {
        Self {
            key: v.get("key").map(CellKey::from_json).unwrap_or_default(),
            bucket: v
                .get("bucket")
                .map(UsageBucket::from_json)
                .unwrap_or_default(),
            tps_tokens: v.get("tps_tokens").and_then(Value::as_u64).unwrap_or(0),
            tps_gen_ms: v.get("tps_gen_ms").and_then(Value::as_u64).unwrap_or(0),
            effective_input_sum: v
                .get("effective_input_sum")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            has_token_data: v
                .get("has_token_data")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            has_cache_data: v
                .get("has_cache_data")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(7);
        obj.insert("key".into(), self.key.to_json());
        obj.insert("bucket".into(), self.bucket.to_json());
        obj.insert("tps_tokens".into(), json!(self.tps_tokens));
        obj.insert("tps_gen_ms".into(), json!(self.tps_gen_ms));
        obj.insert(
            "effective_input_sum".into(),
            json!(self.effective_input_sum),
        );
        if self.has_token_data {
            obj.insert("has_token_data".into(), Value::Bool(true));
        }
        if self.has_cache_data {
            obj.insert("has_cache_data".into(), Value::Bool(true));
        }
        Value::Object(obj)
    }

    fn add_trace(&mut self, tr: &UsageTraceRecord) {
        self.bucket.add_trace(tr);
        if tr.input_tokens.is_some() || tr.output_tokens.is_some() {
            self.has_token_data = true;
        }
        if tr.kind != "mcp" {
            if let Some(out) = tr.output_tokens.filter(|&v| v > 0) {
                let gen_ms = tr.effective_generation_ms();
                if gen_ms > 0 {
                    self.tps_tokens = self.tps_tokens.saturating_add(out);
                    self.tps_gen_ms = self.tps_gen_ms.saturating_add(gen_ms);
                }
            }
            if tr.cache_read_tokens.is_some() || tr.cache_write_tokens.is_some() {
                self.has_cache_data = true;
            }
            if tr.input_tokens.is_some()
                || tr.cache_read_tokens.is_some()
                || tr.cache_write_tokens.is_some()
            {
                self.effective_input_sum = self
                    .effective_input_sum
                    .saturating_add(tr.normalized_input_tokens());
            }
        }
    }

    fn apply_delta(&mut self, d: &MergeDelta) {
        self.bucket.apply_delta(d);
        if d.input_tokens > 0 || d.output_tokens > 0 {
            self.has_token_data = true;
        }
        if d.cache_read_tokens > 0 || d.cache_write_tokens > 0 {
            self.has_cache_data = true;
        }
        if self.key.kind != "mcp" {
            self.effective_input_sum = self.effective_input_sum.saturating_add(
                d.input_tokens
                    .max(d.cache_read_tokens + d.cache_write_tokens),
            );
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HourRollup {
    pub cells: Vec<RollupCell>,
    pub by_tool: BTreeMap<String, UsageBucket>,
    pub by_context_part: BTreeMap<String, UsageBucket>,
    pub latency_samples: Vec<u64>,
    pub ttft_samples: Vec<u64>,
}

fn parse_bucket_map(v: Option<&Value>) -> BTreeMap<String, UsageBucket> {
    v.and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, val)| (k.clone(), UsageBucket::from_json(val)))
                .collect()
        })
        .unwrap_or_default()
}

fn encode_bucket_map(map: &BTreeMap<String, UsageBucket>) -> Value {
    let mut obj = Map::with_capacity(map.len());
    for (k, b) in map {
        obj.insert(k.clone(), b.to_json());
    }
    Value::Object(obj)
}

fn parse_u64_vec(v: Option<&Value>) -> Vec<u64> {
    v.and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default()
}

impl HourRollup {
    fn from_json(v: &Value) -> Self {
        let cells = v
            .get("cells")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(RollupCell::from_json).collect())
            .unwrap_or_default();
        Self {
            cells,
            by_tool: parse_bucket_map(v.get("by_tool")),
            by_context_part: parse_bucket_map(v.get("by_context_part")),
            latency_samples: parse_u64_vec(v.get("latency_samples")),
            ttft_samples: parse_u64_vec(v.get("ttft_samples")),
        }
    }

    fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(5);
        obj.insert(
            "cells".into(),
            Value::Array(self.cells.iter().map(RollupCell::to_json).collect()),
        );
        if !self.by_tool.is_empty() {
            obj.insert("by_tool".into(), encode_bucket_map(&self.by_tool));
        }
        if !self.by_context_part.is_empty() {
            obj.insert(
                "by_context_part".into(),
                encode_bucket_map(&self.by_context_part),
            );
        }
        if !self.latency_samples.is_empty() {
            obj.insert("latency_samples".into(), json!(self.latency_samples));
        }
        if !self.ttft_samples.is_empty() {
            obj.insert("ttft_samples".into(), json!(self.ttft_samples));
        }
        Value::Object(obj)
    }

    pub fn record_trace(&mut self, tr: &UsageTraceRecord) {
        let key = CellKey::from_trace(tr);
        let cell = self.find_or_insert_cell(key);
        cell.add_trace(tr);

        if tr.kind != "mcp" {
            push_bounded_sample(&mut self.latency_samples, tr.total_ms);
            if let Some(ttft) = tr.ttft_ms {
                push_bounded_sample(&mut self.ttft_samples, ttft);
            }
            record_context_parts(&mut self.by_context_part, tr);
        }
        record_tools(&mut self.by_tool, tr);
    }

    fn find_or_insert_cell(&mut self, key: CellKey) -> &mut RollupCell {
        if let Some(idx) = self.cells.iter().position(|c| c.key == key) {
            return &mut self.cells[idx];
        }
        if self.cells.len() >= MAX_CELLS_PER_HOUR {
            let overflow = CellKey::overflow_key(&key.kind, &key.purpose, &key.billing_mode);
            if let Some(idx) = self.cells.iter().position(|c| c.key == overflow) {
                return &mut self.cells[idx];
            }
            self.cells.push(RollupCell {
                key: overflow,
                ..RollupCell::default()
            });
            let idx = self.cells.len() - 1;
            return &mut self.cells[idx];
        }
        self.cells.push(RollupCell {
            key,
            ..RollupCell::default()
        });
        let idx = self.cells.len() - 1;
        &mut self.cells[idx]
    }

    fn apply_delta(&mut self, tr: &UsageTraceRecord, d: &MergeDelta) {
        let key = CellKey::from_trace(tr);
        if let Some(cell) = self.cells.iter_mut().find(|c| c.key == key) {
            cell.apply_delta(d);
            return;
        }
        let overflow = CellKey::overflow_key(&key.kind, &key.purpose, &key.billing_mode);
        if let Some(cell) = self.cells.iter_mut().find(|c| c.key == overflow) {
            cell.apply_delta(d);
        }
    }
}

fn push_bounded_sample(samples: &mut Vec<u64>, val: u64) {
    if samples.len() < MAX_HOUR_SAMPLES {
        samples.push(val);
    } else {
        samples.remove(0);
        samples.push(val);
    }
}

pub(crate) fn record_tools(by_tool: &mut BTreeMap<String, UsageBucket>, tr: &UsageTraceRecord) {
    for tc in &tr.tool_calls {
        let tk = normalize_bucket_key(&tc.name);
        let b = upsert_bucket(by_tool, &tk);
        b.requests = b.requests.saturating_add(u64::from(tc.count.max(1)));
    }
    if tr.kind == "mcp"
        && tr.tool_calls.is_empty()
        && let Some(tool_name) = tr.model.as_deref().filter(|m| !is_mcp_noise_target(m))
    {
        let tk = normalize_bucket_key(tool_name);
        upsert_bucket(by_tool, &tk).add_trace(tr);
    }
}

pub(crate) fn record_context_parts(
    by_part: &mut BTreeMap<String, UsageBucket>,
    tr: &UsageTraceRecord,
) {
    let Some(bd) = tr.context_breakdown.as_ref() else {
        return;
    };
    let total_bd = bd.tokens.max(1) as f64;
    let billed = tr.effective_billed_cost();
    let list = tr.effective_list_cost();
    for part in &bd.parts {
        if part.tokens == 0 || part.kind.trim().is_empty() {
            continue;
        }
        let share = (part.tokens as f64 / total_bd).clamp(0.0, 1.0);
        let b = by_part.entry(part.kind.clone()).or_default();
        b.requests = b.requests.saturating_add(1);
        b.input_tokens = b.input_tokens.saturating_add(part.tokens);
        b.billed_cost_usd = round_usd(b.billed_cost_usd + billed * share);
        b.list_cost_usd = round_usd(b.list_cost_usd + list * share);
        b.estimated_cost_usd = b.billed_cost_usd;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageLedger {
    pub schema_version: u32,
    pub total: UsageBucket,
    pub hours: BTreeMap<u64, HourRollup>,
    pub key_labels: BTreeMap<String, String>,
}

impl Default for UsageLedger {
    fn default() -> Self {
        Self {
            schema_version: LEDGER_SCHEMA_VERSION,
            total: UsageBucket::default(),
            hours: BTreeMap::new(),
            key_labels: BTreeMap::new(),
        }
    }
}

impl UsageLedger {
    pub fn from_json(v: &Value) -> Self {
        let ver = v.get("schema_version").and_then(Value::as_u64).unwrap_or(0);
        if ver != 2 && ver != u64::from(LEDGER_SCHEMA_VERSION) {
            return Self::default();
        }
        let hours: BTreeMap<u64, HourRollup> = v
            .get("hours")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, val)| {
                        Some((k.parse::<u64>().ok()?, HourRollup::from_json(val)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let key_labels = v
            .get("key_labels")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, val)| Some((k.clone(), val.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let mut ledger = Self {
            schema_version: LEDGER_SCHEMA_VERSION,
            total: v
                .get("total")
                .map(UsageBucket::from_json)
                .unwrap_or_default(),
            hours,
            key_labels,
        };
        if ver == 2 {
            let mut new_total = UsageBucket::default();
            for hr in ledger.hours.values_mut() {
                let mut merged_cells: Vec<RollupCell> = Vec::with_capacity(hr.cells.len());
                for mut cell in std::mem::take(&mut hr.cells) {
                    let next_mode = crate::pricing::reconcile_billing_mode(
                        &cell.key.provider,
                        &cell.key.kind,
                        &cell.key.billing_mode,
                    );
                    if next_mode != cell.key.billing_mode {
                        cell.key.billing_mode = next_mode;
                        if cell.key.billing_mode != "payg" {
                            cell.bucket.list_cost_usd = cell
                                .bucket
                                .list_cost_usd
                                .max(cell.bucket.billed_cost_usd)
                                .max(cell.bucket.estimated_cost_usd);
                            cell.bucket.billed_cost_usd = 0.0;
                            cell.bucket.estimated_cost_usd = 0.0;
                            cell.bucket.unpriced_requests = 0;
                        }
                    }
                    if cell.key.purpose == "tool_use" && cell.bucket.tool_call_requests == 0 {
                        cell.key.purpose = "chat".to_string();
                    }
                    if let Some(existing) = merged_cells.iter_mut().find(|c| c.key == cell.key) {
                        existing.bucket.merge_bucket(&cell.bucket);
                        existing.tps_tokens = existing.tps_tokens.saturating_add(cell.tps_tokens);
                        existing.tps_gen_ms = existing.tps_gen_ms.saturating_add(cell.tps_gen_ms);
                        existing.effective_input_sum = existing
                            .effective_input_sum
                            .saturating_add(cell.effective_input_sum);
                        existing.has_token_data |= cell.has_token_data;
                        existing.has_cache_data |= cell.has_cache_data;
                    } else {
                        merged_cells.push(cell);
                    }
                }
                for cell in &merged_cells {
                    new_total.merge_bucket(&cell.bucket);
                }
                hr.cells = merged_cells;
            }
            ledger.total = new_total;
        }
        ledger
    }

    pub fn to_json(&self) -> Value {
        let mut hours_obj = Map::with_capacity(self.hours.len());
        for (h, hr) in &self.hours {
            hours_obj.insert(h.to_string(), hr.to_json());
        }
        let mut obj = Map::with_capacity(4);
        obj.insert("schema_version".into(), json!(self.schema_version));
        obj.insert("total".into(), self.total.to_json());
        obj.insert("hours".into(), Value::Object(hours_obj));
        if !self.key_labels.is_empty() {
            let mut kl = Map::with_capacity(self.key_labels.len());
            for (k, v) in &self.key_labels {
                kl.insert(k.clone(), Value::String(v.clone()));
            }
            obj.insert("key_labels".into(), Value::Object(kl));
        }
        Value::Object(obj)
    }

    pub fn record(&mut self, tr: &UsageTraceRecord, retention_days: usize) {
        if is_legacy_mcp_noise_trace(tr) {
            return;
        }
        self.total.add_trace(tr);
        if let (Some(kid), Some(label)) = (tr.key_id.as_deref(), tr.key_label.as_deref()) {
            let k = kid.trim();
            let l = label.trim();
            if !k.is_empty()
                && !l.is_empty()
                && (self.key_labels.contains_key(k) || self.key_labels.len() < MAX_KEY_LABELS)
            {
                self.key_labels.insert(k.to_string(), l.to_string());
            }
        }
        let hour = tr.started_at_ms / 3_600_000;
        self.hours.entry(hour).or_default().record_trace(tr);
        self.prune_hours(retention_days);
    }

    pub fn apply_merge_delta(&mut self, tr: &UsageTraceRecord, delta: &MergeDelta) {
        if delta.is_zero() || is_legacy_mcp_noise_trace(tr) {
            return;
        }
        self.total.apply_delta(delta);
        let hour = tr.started_at_ms / 3_600_000;
        if let Some(hr) = self.hours.get_mut(&hour) {
            hr.apply_delta(tr, delta);
        }
    }

    pub fn effective_total_requests(&self) -> u64 {
        self.total.requests
    }

    pub fn effective_total_mcp_calls(&self) -> u64 {
        self.total.mcp_calls
    }

    pub fn effective_total_failed_requests(&self) -> u64 {
        self.total.failed_requests
    }

    pub fn by_model_summary(&self) -> BTreeMap<String, UsageBucket> {
        let mut out = BTreeMap::new();
        for hr in self.hours.values() {
            for cell in &hr.cells {
                upsert_bucket(&mut out, &cell.key.model).merge_bucket(&cell.bucket);
            }
        }
        out
    }

    fn prune_hours(&mut self, retention_days: usize) {
        let keep_hours = retention_days.clamp(1, MAX_RETENTION_DAYS) * 24;
        if let Some(&newest) = self.hours.keys().next_back() {
            let min_hour = newest.saturating_sub(keep_hours as u64);
            self.hours.retain(|&h, _| h == 0 || h >= min_hour);
        }
        while self.hours.len() > keep_hours {
            if let Some(&oldest) = self.hours.keys().next() {
                self.hours.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

pub fn ingest_observer_event(
    event_type: &str,
    payload: &Value,
    cfg: &UsageSettings,
    ledger: &mut UsageLedger,
    ring: &mut TraceRing,
) -> bool {
    if let Some(rec) = UsageTraceRecord::from_observer_event(event_type, payload, cfg) {
        let (inserted, delta) = ring.upsert_with_delta(rec.clone(), cfg.max_traces);
        if inserted {
            ledger.record(&rec, cfg.retention_days);
        } else if !delta.is_zero()
            && let Some(merged) = ring.find(&rec.request_id).cloned()
        {
            ledger.apply_merge_delta(&merged, &delta);
        }
        return true;
    }
    if let Some(patch) = UsageTraceRecord::mcp_completion_patch(event_type, payload, cfg) {
        let req_id = patch.request_id.clone();
        let (matched, delta) = ring.merge_existing(patch);
        if matched
            && !delta.is_zero()
            && let Some(merged) = ring.find(&req_id).cloned()
        {
            ledger.apply_merge_delta(&merged, &delta);
        }
        return matched;
    }
    false
}

pub(crate) fn upsert_bucket<'a>(
    map: &'a mut BTreeMap<String, UsageBucket>,
    key: &str,
) -> &'a mut UsageBucket {
    if !map.contains_key(key) && map.len() >= MAX_BUCKETS {
        return map.entry("(other)".to_string()).or_default();
    }
    map.entry(key.to_string()).or_default()
}
