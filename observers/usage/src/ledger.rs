//! 本地用量账本、请求追踪环形缓冲、费用估算与查询聚合引擎。
//!
//! - 持久化键 `ledger-v1.json` 与 `traces-v1.json` 仅存名称、标签、计数与校准后 Token，不存任何原文。
//! - 易失预览索引 `mem.preview_index` 仅跟踪 `mem.preview.<key>` 内存键，绝不落盘。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zenpie_plugins_kit::{fnv1a_64, str_of, utc_date_from_secs};

use crate::calibrate::{ContextBreakdown, ContextPreviewSection};
pub use crate::mcp::{
    MergeDelta, is_legacy_mcp_noise_trace, is_mcp_control_method, is_mcp_noise_target,
};
use crate::mcp::{extract_mcp_tool_name, has_mcp_control_hint, is_mcp_event};

/// 账本持久化存储键。
pub const LEDGER_STORAGE_KEY: &str = "ledger-v1.json";
/// 请求追踪环形缓冲持久化存储键。
pub const TRACES_STORAGE_KEY: &str = "traces-v1.json";
/// 内存易失预览索引键（`mem.` 前缀由宿主严格保存在进程内存，绝不落盘）。
pub const PREVIEW_INDEX_KEY: &str = "mem.preview_index";
/// 单个请求内存易失预览键前缀。
pub const PREVIEW_KEY_PREFIX: &str = "mem.preview.";

/// 默认按天统计保留天数。
pub const DEFAULT_RETENTION_DAYS: usize = 30;
/// 最大按天统计保留天数。
pub const MAX_RETENTION_DAYS: usize = 90;
/// 默认保留的最近请求记录数。
pub const DEFAULT_MAX_TRACES: usize = 500;
/// 最大允许保留的最近请求记录数。
pub const MAX_TRACES_CAP: usize = 2_000;
/// 默认内存中保留的已脱敏预览请求条数。
pub const DEFAULT_MAX_PREVIEWS: usize = 10;
/// 最大允许内存中保留的预览请求条数。
pub const MAX_PREVIEWS_CAP: usize = 32;
/// 按模型 / 供应商 / Agent / 工具分桶上限（防止高基数膨胀）。
pub const MAX_BUCKETS: usize = 128;

/// 插件模块配置（`default`）。
#[derive(Debug, Clone, PartialEq)]
pub struct UsageSettings {
    /// 按天统计保留天数（`1..=90`）。
    pub retention_days: usize,
    /// 最近请求历史环形容量（`50..=2000`）。
    pub max_traces: usize,
    /// 是否在宿主易失内存中暂存最近 N 条已脱敏请求上下文预览（绝不落盘）。
    pub capture_prompt_preview: bool,
    /// 内存中最多保留的上下文预览条数（`1..=32`）。
    pub max_preview_entries: usize,
    /// 上游未带价格时的缺省输入单价（USD / 1M tokens）。
    pub default_input_per_1m: f64,
    /// 上游未带价格时的缺省输出单价（USD / 1M tokens）。
    pub default_output_per_1m: f64,
}

impl Default for UsageSettings {
    fn default() -> Self {
        Self {
            retention_days: DEFAULT_RETENTION_DAYS,
            max_traces: DEFAULT_MAX_TRACES,
            capture_prompt_preview: true,
            max_preview_entries: DEFAULT_MAX_PREVIEWS,
            default_input_per_1m: 0.0,
            default_output_per_1m: 0.0,
        }
    }
}

impl UsageSettings {
    /// 从模块设置 JSON 解析并安全钳制。
    pub fn from_json(v: &Value) -> Self {
        let mut out = Self::default();
        if let Some(d) = v.get("retention_days").and_then(Value::as_u64) {
            out.retention_days = (d as usize).clamp(1, MAX_RETENTION_DAYS);
        }
        if let Some(n) = v.get("max_traces").and_then(Value::as_u64) {
            out.max_traces = (n as usize).clamp(50, MAX_TRACES_CAP);
        }
        if let Some(b) = v.get("capture_prompt_preview").and_then(Value::as_bool) {
            out.capture_prompt_preview = b;
        }
        if let Some(n) = v.get("max_preview_entries").and_then(Value::as_u64) {
            out.max_preview_entries = (n as usize).clamp(1, MAX_PREVIEWS_CAP);
        }
        if let Some(f) = v.get("default_input_per_1m").and_then(Value::as_f64)
            && f.is_finite()
            && f >= 0.0
        {
            out.default_input_per_1m = f;
        }
        if let Some(f) = v.get("default_output_per_1m").and_then(Value::as_f64)
            && f.is_finite()
            && f >= 0.0
        {
            out.default_output_per_1m = f;
        }
        out
    }
}

/// 聚合统计分桶（按天、按模型、按供应商、按 Agent 或按工具复用）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageBucket {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub failed_requests: u64,
    #[serde(default)]
    pub mcp_calls: u64,
    #[serde(default)]
    pub tool_call_requests: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub latency_ms_sum: u64,
    #[serde(default)]
    pub ttft_ms_sum: u64,
    #[serde(default)]
    pub ttft_samples: u64,
    #[serde(default)]
    pub estimated_cost_usd: f64,
}

impl UsageBucket {
    pub(crate) fn add_trace(&mut self, tr: &UsageTraceRecord) {
        self.requests = self.requests.saturating_add(1);
        if tr.is_error() {
            self.failed_requests = self.failed_requests.saturating_add(1);
        }
        if tr.kind == "mcp" {
            self.mcp_calls = self.mcp_calls.saturating_add(1);
        } else if !tr.tool_calls.is_empty()
            || matches!(tr.stop_reason.as_deref(), Some("tool_use" | "tool_calls"))
        {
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
        self.latency_ms_sum = self.latency_ms_sum.saturating_add(tr.total_ms);
        if let Some(ttft) = tr.ttft_ms {
            self.ttft_ms_sum = self.ttft_ms_sum.saturating_add(ttft);
            self.ttft_samples = self.ttft_samples.saturating_add(1);
        }
        self.estimated_cost_usd = round_usd(self.estimated_cost_usd + tr.estimated_cost_usd);
    }

    pub(crate) fn apply_delta(&mut self, d: &MergeDelta) {
        if d.newly_failed {
            self.failed_requests = self.failed_requests.saturating_add(1);
        }
        self.input_tokens = self.input_tokens.saturating_add(d.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(d.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(d.reasoning_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(d.cache_read_tokens);
        self.cache_write_tokens = self.cache_write_tokens.saturating_add(d.cache_write_tokens);
        self.latency_ms_sum = self.latency_ms_sum.saturating_add(d.latency_ms);
        if d.cost_usd > 0.0 {
            self.estimated_cost_usd = round_usd(self.estimated_cost_usd + d.cost_usd);
        }
    }
}

/// 一次响应中模型触发的工具调用摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceToolCall {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(default = "one_u32")]
    pub count: u32,
}

fn one_u32() -> u32 {
    1
}

/// 单条持久化请求追踪记录（不含任何提示词原文）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTraceRecord {
    pub request_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instance_id: String,
    #[serde(default)]
    pub started_at_ms: u64,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_protocol: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub translated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub translation_warnings: Vec<String>,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub total_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub reasoning_observed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search_requests: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_offered: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<TraceToolCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hops: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub via: Vec<String>,
    #[serde(default)]
    pub cross_zone_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Value>,
    #[serde(default)]
    pub estimated_cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_breakdown: Option<ContextBreakdown>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl UsageTraceRecord {
    /// 是否属于错误/异常请求。
    pub fn is_error(&self) -> bool {
        self.status >= 400 || self.error_summary.is_some()
    }

    /// 归一化后的总输入 Token（确保不小于 `cache_read + cache_write`）。
    pub fn normalized_input_tokens(&self) -> u64 {
        let inp = self.input_tokens.unwrap_or(0);
        let cache_sum = self
            .cache_read_tokens
            .unwrap_or(0)
            .saturating_add(self.cache_write_tokens.unwrap_or(0));
        if inp < cache_sum {
            inp.saturating_add(cache_sum)
        } else {
            inp
        }
    }

    /// 返回列表页精简副本（折叠 `context_breakdown.parts[*].items` 减小载荷体积）。
    pub fn to_list_summary(&self, has_preview: bool) -> Value {
        let mut copy = self.clone();
        if let Some(bd) = &mut copy.context_breakdown {
            *bd = bd.summary_only();
        }
        let mut val = serde_json::to_value(&copy).unwrap_or(Value::Null);
        if let Value::Object(ref mut m) = val {
            m.insert("has_preview".into(), Value::Bool(has_preview));
        }
        val
    }

    /// 从网关标准观察者事件构造一条追踪记录（并在有上游实测输入时自动校准上下文构成）。
    pub fn from_observer_event(
        event_type: &str,
        payload: &Value,
        cfg: &UsageSettings,
    ) -> Option<Self> {
        Self::parse_event_inner(event_type, payload, cfg, false)
    }

    /// 当 `request.completed` 仅携带通用 `target_id = "tools/call"`（无工具名）时，构造仅用于归并已有
    /// `mcp.tool_called` 记录的补丁（绝不单独新建行）。
    pub fn mcp_completion_patch(
        event_type: &str,
        payload: &Value,
        cfg: &UsageSettings,
    ) -> Option<Self> {
        if event_type != "request.completed" || non_empty(payload.get("request_id")).is_none() {
            return None;
        }
        if !is_mcp_event(event_type, payload) || has_mcp_control_hint(payload) {
            return None;
        }
        Self::parse_event_inner(event_type, payload, cfg, true)
    }

    fn parse_event_inner(
        event_type: &str,
        payload: &Value,
        cfg: &UsageSettings,
        allow_nameless_mcp_patch: bool,
    ) -> Option<Self> {
        if !matches!(
            event_type,
            "request.completed" | "request.failed" | "mcp.tool_called"
        ) {
            return None;
        }
        let is_mcp = is_mcp_event(event_type, payload);
        if is_mcp && has_mcp_control_hint(payload) {
            return None;
        }

        let started_at_ms = payload
            .get("started_at_ms")
            .or_else(|| payload.get("timestamp_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let req_id =
            non_empty(payload.get("request_id")).unwrap_or_else(|| format!("req_{started_at_ms}"));
        let kind = if is_mcp {
            "mcp".to_string()
        } else {
            "inference".to_string()
        };

        let usage = payload.get("usage").unwrap_or(&Value::Null);
        let input_tokens = usage
            .get("input_tokens")
            .or_else(|| payload.get("input_tokens"))
            .and_then(Value::as_u64);
        let output_tokens = usage
            .get("output_tokens")
            .or_else(|| payload.get("output_tokens"))
            .and_then(Value::as_u64);
        let reasoning_tokens = usage
            .get("reasoning_tokens")
            .or_else(|| payload.get("reasoning_tokens"))
            .and_then(Value::as_u64);
        let cache_read_tokens = usage
            .get("cache_read_tokens")
            .or_else(|| payload.get("cache_read_tokens"))
            .and_then(Value::as_u64);
        let cache_write_tokens = usage
            .get("cache_write_tokens")
            .or_else(|| payload.get("cache_write_tokens"))
            .and_then(Value::as_u64);

        let status = payload
            .get("status")
            .and_then(Value::as_u64)
            .map(|v| v.min(u64::from(u16::MAX)) as u16)
            .unwrap_or(if event_type == "request.failed" {
                500
            } else {
                200
            });
        let mut error_summary = non_empty(payload.get("error_summary"))
            .or_else(|| non_empty(payload.get("error_code")));
        if is_mcp
            && payload.get("ok").and_then(Value::as_bool) == Some(false)
            && status < 400
            && error_summary.is_none()
        {
            error_summary = Some("mcp_tool_error".to_string());
        }

        let hops: Vec<Value> = payload
            .get("hops")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let model = if is_mcp {
            match extract_mcp_tool_name(payload, &hops) {
                Some(tool_name) => Some(tool_name),
                None if allow_nameless_mcp_patch => None,
                None if status >= 400 || error_summary.is_some() => Some(
                    non_empty(payload.get("plugin_id"))
                        .or_else(|| non_empty(payload.get("error_code")))
                        .unwrap_or_else(|| "mcp_error".to_string()),
                ),
                None => return None,
            }
        } else {
            non_empty(payload.get("model")).or_else(|| non_empty(payload.get("tool")))
        };
        let actual_model =
            non_empty(payload.get("actual_model")).filter(|m| !is_mcp || !is_mcp_noise_target(m));
        let served_model = non_empty(payload.get("served_model"));
        let provider = if is_mcp {
            non_empty(payload.get("provider"))
                .filter(|p| !is_mcp_noise_target(p))
                .or_else(|| non_empty(payload.get("source")).filter(|s| s.starts_with("peer:")))
        } else {
            non_empty(payload.get("provider")).or_else(|| non_empty(payload.get("target_id")))
        };

        let tool_calls: Vec<TraceToolCall> = payload
            .get("tool_calls")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let via: Vec<String> = payload
            .get("via")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let cross_zone_fallback = payload
            .get("cross_zone_fallback")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let translation_warnings: Vec<String> = payload
            .get("translation_warnings")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        let estimated_cost_usd = estimate_event_cost(
            payload,
            input_tokens.unwrap_or(0),
            output_tokens.unwrap_or(0),
            reasoning_tokens.unwrap_or(0),
            cache_read_tokens.unwrap_or(0),
            cache_write_tokens.unwrap_or(0),
            cfg,
        );

        let context_window = payload
            .get("context_window")
            .and_then(Value::as_u64)
            .filter(|&w| w > 0);
        let mut context_breakdown = payload
            .get("context_breakdown")
            .and_then(ContextBreakdown::from_value);

        let mut rec = Self {
            request_id: req_id,
            instance_id: str_of(payload, "instance_id").to_string(),
            started_at_ms,
            kind,
            agent: non_empty(payload.get("agent_id")).or_else(|| non_empty(payload.get("agent"))),
            key_id: non_empty(payload.get("key_id")),
            model,
            actual_model,
            served_model,
            provider,
            protocol: non_empty(payload.get("inbound_protocol"))
                .or_else(|| non_empty(payload.get("protocol")))
                .or_else(|| is_mcp.then(|| "mcp".to_string())),
            upstream_protocol: non_empty(payload.get("upstream_protocol")),
            translated: payload
                .get("translated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            translation_warnings,
            status,
            total_ms: payload
                .get("latency_ms")
                .or_else(|| payload.get("total_ms"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            ttft_ms: payload.get("ttft_ms").and_then(Value::as_u64),
            input_tokens,
            output_tokens,
            reasoning_tokens,
            reasoning_observed: payload
                .get("reasoning_observed")
                .and_then(Value::as_bool)
                .unwrap_or(reasoning_tokens.is_some_and(|v| v > 0)),
            cache_read_tokens,
            cache_write_tokens,
            reasoning_effort: non_empty(payload.get("reasoning_effort")),
            stop_reason: non_empty(payload.get("stop_reason")),
            error_summary,
            web_search_requests: payload
                .get("web_search_requests")
                .and_then(Value::as_u64)
                .map(|v| v.min(u64::from(u32::MAX)) as u32),
            web_search_mode: non_empty(payload.get("web_search_mode")),
            tools_offered: payload
                .get("tools_offered")
                .and_then(Value::as_u64)
                .map(|v| v.min(u64::from(u32::MAX)) as u32),
            tool_calls,
            hops,
            via,
            cross_zone_fallback,
            decision: payload.get("decision").filter(|v| !v.is_null()).cloned(),
            estimated_cost_usd,
            context_breakdown: None,
        };

        if let Some(bd) = &mut context_breakdown {
            let norm_in = rec.normalized_input_tokens();
            bd.calibrate((norm_in > 0).then_some(norm_in), context_window);
        }
        rec.context_breakdown = context_breakdown;
        Some(rec)
    }
}

/// 持久化聚合账本（`ledger-v1.json`）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageLedger {
    #[serde(default)]
    pub total: UsageBucket,
    #[serde(default)]
    pub daily: BTreeMap<String, UsageBucket>,
    #[serde(default)]
    pub by_model: BTreeMap<String, UsageBucket>,
    #[serde(default)]
    pub by_provider: BTreeMap<String, UsageBucket>,
    #[serde(default)]
    pub by_agent: BTreeMap<String, UsageBucket>,
    #[serde(default)]
    pub by_tool: BTreeMap<String, UsageBucket>,
    #[serde(default)]
    pub last_day: String,
}

impl UsageLedger {
    pub fn from_json(v: &Value) -> Self {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }

    /// 吸收一条已完成/失败追踪记录，并按 `retention_days` 自动滚动清理旧天。
    pub fn record(&mut self, tr: &UsageTraceRecord, retention_days: usize) {
        if is_legacy_mcp_noise_trace(tr) {
            return;
        }
        let day = day_from_ms(tr.started_at_ms);
        if day > self.last_day {
            self.last_day = day.clone();
        }
        self.total.add_trace(tr);
        self.daily.entry(day).or_default().add_trace(tr);

        let model_key = normalize_bucket_key(
            tr.actual_model
                .as_deref()
                .or(tr.model.as_deref())
                .unwrap_or("unknown"),
        );
        upsert_bucket(&mut self.by_model, &model_key).add_trace(tr);

        let provider_key =
            normalize_bucket_key(tr.provider.as_deref().unwrap_or(if tr.kind == "mcp" {
                "mcp"
            } else {
                "unknown"
            }));
        upsert_bucket(&mut self.by_provider, &provider_key).add_trace(tr);

        let agent_key = normalize_bucket_key(tr.agent.as_deref().unwrap_or("direct"));
        upsert_bucket(&mut self.by_agent, &agent_key).add_trace(tr);

        for tc in &tr.tool_calls {
            let tool_key = normalize_bucket_key(&tc.name);
            let b = upsert_bucket(&mut self.by_tool, &tool_key);
            b.requests = b.requests.saturating_add(u64::from(tc.count.max(1)));
        }
        if tr.kind == "mcp"
            && tr.tool_calls.is_empty()
            && let Some(tool_name) = tr.model.as_deref().filter(|m| !is_mcp_noise_target(m))
        {
            let tool_key = normalize_bucket_key(tool_name);
            upsert_bucket(&mut self.by_tool, &tool_key).add_trace(tr);
        }
        self.prune_days(retention_days);
    }

    /// 将同一请求的归并增量应用到账本，不重复累加请求数与 MCP 调用数。
    pub fn apply_merge_delta(&mut self, tr: &UsageTraceRecord, delta: &MergeDelta) {
        if delta.is_zero() || is_legacy_mcp_noise_trace(tr) {
            return;
        }
        let day = day_from_ms(tr.started_at_ms);
        self.total.apply_delta(delta);
        if let Some(b) = self.daily.get_mut(&day) {
            b.apply_delta(delta);
        }
        let model_key = normalize_bucket_key(
            tr.actual_model
                .as_deref()
                .or(tr.model.as_deref())
                .unwrap_or("unknown"),
        );
        if let Some(b) = self.by_model.get_mut(&model_key) {
            b.apply_delta(delta);
        }
        let provider_key =
            normalize_bucket_key(tr.provider.as_deref().unwrap_or(if tr.kind == "mcp" {
                "mcp"
            } else {
                "unknown"
            }));
        if let Some(b) = self.by_provider.get_mut(&provider_key) {
            b.apply_delta(delta);
        }
        let agent_key = normalize_bucket_key(tr.agent.as_deref().unwrap_or("direct"));
        if let Some(b) = self.by_agent.get_mut(&agent_key) {
            b.apply_delta(delta);
        }
    }

    /// 统计历史持久化账本中混入的 MCP 握手/无工具名噪声调用条数。
    pub fn legacy_mcp_noise_count(&self) -> u64 {
        self.by_model
            .iter()
            .filter(|(k, _)| k.as_str() == "unknown" || is_mcp_noise_target(k))
            .map(|(_, b)| b.mcp_calls)
            .sum()
    }

    /// 统计历史持久化账本中混入的 MCP 噪声异常计数（上限不超过对应噪声桶的 `mcp_calls`）。
    pub fn legacy_mcp_noise_failed_count(&self) -> u64 {
        self.by_model
            .iter()
            .filter(|(k, _)| k.as_str() == "unknown" || is_mcp_noise_target(k))
            .map(|(_, b)| b.failed_requests.min(b.mcp_calls))
            .sum()
    }

    /// 返回剔除历史 MCP 噪声后的累计有效请求总数。
    pub fn effective_total_requests(&self) -> u64 {
        self.total
            .requests
            .saturating_sub(self.legacy_mcp_noise_count())
    }

    /// 返回剔除历史 MCP 噪声后的累计有效 MCP 工具调用总数。
    pub fn effective_total_mcp_calls(&self) -> u64 {
        self.total
            .mcp_calls
            .saturating_sub(self.legacy_mcp_noise_count())
    }

    /// 返回剔除历史 MCP 噪声后的累计有效异常请求数。
    pub fn effective_total_failed_requests(&self) -> u64 {
        self.total
            .failed_requests
            .saturating_sub(self.legacy_mcp_noise_failed_count())
    }

    fn prune_days(&mut self, retention_days: usize) {
        let keep = retention_days.clamp(1, MAX_RETENTION_DAYS);
        while self.daily.len() > keep {
            if let Some(oldest) = self.daily.keys().next().cloned() {
                self.daily.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// 持久化最近请求追踪环形表（`traces-v1.json`，最新在末尾）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TraceRing {
    #[serde(default)]
    pub items: Vec<UsageTraceRecord>,
}

impl TraceRing {
    pub fn from_json(v: &Value) -> Self {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({"items": []}))
    }

    /// 写入或非破坏性归并更新（同 `request_id` 去重合并）一条请求记录并按 `max_traces` 截断。
    pub fn push_or_replace(&mut self, rec: UsageTraceRecord, max_traces: usize) -> bool {
        self.upsert_with_delta(rec, max_traces).0
    }

    /// 写入或归并一条请求记录，返回 `(是否新建条目, 归并增量)`。
    pub fn upsert_with_delta(
        &mut self,
        rec: UsageTraceRecord,
        max_traces: usize,
    ) -> (bool, MergeDelta) {
        let cap = max_traces.clamp(50, MAX_TRACES_CAP);
        if let Some(existing) = self.items.iter_mut().rev().find(|t| {
            t.request_id == rec.request_id
                && (t.instance_id == rec.instance_id
                    || t.instance_id.is_empty()
                    || rec.instance_id.is_empty())
        }) {
            let before = existing.clone();
            existing.merge_from(rec);
            let delta = MergeDelta::between(&before, existing);
            return (false, delta);
        }
        self.items.push(rec);
        if self.items.len() > cap {
            let excess = self.items.len() - cap;
            self.items.drain(0..excess);
        }
        (true, MergeDelta::default())
    }

    /// 仅当环形表中已存在同 `request_id` 记录时才归并补丁，绝不新建记录。
    pub fn merge_existing(&mut self, patch: UsageTraceRecord) -> (bool, MergeDelta) {
        if let Some(existing) = self.items.iter_mut().rev().find(|t| {
            t.request_id == patch.request_id
                && (t.instance_id == patch.instance_id
                    || t.instance_id.is_empty()
                    || patch.instance_id.is_empty())
        }) {
            let before = existing.clone();
            existing.merge_from(patch);
            let delta = MergeDelta::between(&before, existing);
            return (true, delta);
        }
        (false, MergeDelta::default())
    }

    /// 按 `request_id` 查找最新匹配记录。
    pub fn find(&self, request_id: &str) -> Option<&UsageTraceRecord> {
        self.items.iter().rev().find(|t| t.request_id == request_id)
    }

    /// 统计环形表中剔除历史 MCP 噪声后的有效记录条数。
    pub fn valid_len(&self) -> usize {
        self.items
            .iter()
            .filter(|tr| !is_legacy_mcp_noise_trace(tr))
            .count()
    }
}

/// 纯函数摄入一条观察者事件到内存 `(ledger, ring)`，自动忽略 MCP 握手噪声并对同 `request_id` 去重归并。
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

/// 内存中易失预览的 FIFO 索引（仅存于 `mem.preview_index`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewIndex {
    #[serde(default)]
    pub ids: Vec<String>,
}

impl PreviewIndex {
    pub fn from_json(v: &Value) -> Self {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({"ids": []}))
    }

    pub fn contains(&self, request_id: &str) -> bool {
        self.ids.iter().any(|id| id == request_id)
    }

    /// 记录新预览 ID 并返回需要淘汰删除的旧 ID 列表。
    pub fn push(&mut self, request_id: &str, max_entries: usize) -> Vec<String> {
        let cap = max_entries.clamp(1, MAX_PREVIEWS_CAP);
        self.ids.retain(|id| id != request_id);
        self.ids.push(request_id.to_string());
        let mut evicted = Vec::new();
        while self.ids.len() > cap {
            evicted.push(self.ids.remove(0));
        }
        evicted
    }

    /// 弹出最早写入且不等于 `exclude_id` 的预览 ID（用于易失配额触顶时腾挪空间给最新请求）。
    pub fn pop_oldest_excluding(&mut self, exclude_id: &str) -> Option<String> {
        let pos = self.ids.iter().position(|id| id != exclude_id)?;
        Some(self.ids.remove(pos))
    }

    /// 移除指定请求的索引项（写入失败时避免残留虚假 `has_preview = true`）。
    pub fn remove(&mut self, request_id: &str) -> bool {
        let before = self.ids.len();
        self.ids.retain(|id| id != request_id);
        self.ids.len() != before
    }
}

/// 将单条请求预览写入易失存储并维护 FIFO 索引：
/// - 若写入因易失存储配额不足失败，逐条淘汰最旧预览键腾挪空间后重试，保障最新请求优先保留；
/// - 仅当写入真正成功时才登记进 [`PreviewIndex`]；彻底失败时清理过期键与索引，绝不虚报 `has_preview`。
pub fn store_preview_with_eviction<W, D, M, E>(
    req_id: &str,
    bytes: &[u8],
    max_entries: usize,
    mut write_entry: W,
    mut delete_entry: D,
    mut mutate_index: M,
) -> bool
where
    W: FnMut(&str, &[u8]) -> Result<(), E>,
    D: FnMut(&str),
    M: FnMut(&mut dyn FnMut(&mut PreviewIndex) -> Vec<String>) -> Result<Vec<String>, E>,
{
    let key = preview_storage_key(req_id);
    let mut wrote = write_entry(&key, bytes).is_ok();
    if !wrote {
        for _ in 0..MAX_PREVIEWS_CAP {
            let evicted =
                mutate_index(&mut |idx| idx.pop_oldest_excluding(req_id).into_iter().collect())
                    .unwrap_or_default();
            if evicted.is_empty() {
                break;
            }
            for old_id in evicted {
                delete_entry(&preview_storage_key(&old_id));
            }
            if write_entry(&key, bytes).is_ok() {
                wrote = true;
                break;
            }
        }
    }
    if wrote {
        if let Ok(evicted) = mutate_index(&mut |idx| idx.push(req_id, max_entries)) {
            for old_id in evicted {
                delete_entry(&preview_storage_key(&old_id));
            }
        }
        true
    } else {
        let _ = mutate_index(&mut |idx| {
            idx.remove(req_id);
            Vec::new()
        });
        delete_entry(&key);
        false
    }
}

/// 将任意 `request_id` 转为符合宿主键名规则（`[A-Za-z0-9._-]`，`<= 128` 字节）的易失预览键。
pub fn preview_storage_key(request_id: &str) -> String {
    let hash = fnv1a_64(request_id.as_bytes());
    format!("{PREVIEW_KEY_PREFIX}{hash:016x}")
}

/// 从事件载荷提取可选的已脱敏预览段落（当未启用预览或无数据时返回 `None`）。
pub fn extract_preview_sections(
    payload: &Value,
    cfg: &UsageSettings,
) -> Option<Vec<ContextPreviewSection>> {
    if !cfg.capture_prompt_preview {
        return None;
    }
    let arr = payload.get("preview_sections")?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut sections: Vec<ContextPreviewSection> =
        serde_json::from_value(Value::Array(arr.clone())).ok()?;
    for sec in &mut sections {
        for pc in &mut sec.pieces {
            if pc.role != "sealed" && !pc.text.is_empty() {
                pc.text = crate::scrub::scrub_preview_secrets(&pc.text);
            }
        }
    }
    (!sections.is_empty()).then_some(sections)
}

fn estimate_event_cost(
    payload: &Value,
    input_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    cfg: &UsageSettings,
) -> f64 {
    if let Some(direct) = payload
        .get("cost_usd")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        return round_usd(direct);
    }
    if let Some(pricing) = payload.get("pricing").and_then(Value::as_object) {
        let rate = |keys: &[&str]| -> Option<f64> {
            keys.iter()
                .find_map(|k| pricing.get(*k).and_then(Value::as_f64))
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        let in_rate = rate(&["input_per_1m", "input", "prompt"]).unwrap_or(0.0);
        let out_rate = rate(&["output_per_1m", "output", "completion"]).unwrap_or(0.0);
        let cr_rate = rate(&["cache_read_per_1m", "cache_read"]).unwrap_or(in_rate * 0.1);
        let cw_rate = rate(&["cache_write_per_1m", "cache_write"]).unwrap_or(in_rate * 1.25);
        let rs_rate = rate(&["reasoning_per_1m", "reasoning"]).unwrap_or(out_rate);
        if in_rate > 0.0 || out_rate > 0.0 || cr_rate > 0.0 || cw_rate > 0.0 {
            let uncached_in = input_tokens
                .saturating_sub(cache_read_tokens)
                .saturating_sub(cache_write_tokens);
            let non_reason_out = output_tokens.saturating_sub(reasoning_tokens);
            let total = (uncached_in as f64 * in_rate
                + cache_read_tokens as f64 * cr_rate
                + cache_write_tokens as f64 * cw_rate
                + non_reason_out as f64 * out_rate
                + reasoning_tokens as f64 * rs_rate)
                / 1_000_000.0;
            return round_usd(total);
        }
    }
    if cfg.default_input_per_1m > 0.0 || cfg.default_output_per_1m > 0.0 {
        let total = (input_tokens as f64 * cfg.default_input_per_1m
            + output_tokens as f64 * cfg.default_output_per_1m)
            / 1_000_000.0;
        return round_usd(total);
    }
    0.0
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

pub(crate) fn normalize_bucket_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.chars().take(96).collect()
    }
}

pub(crate) fn non_empty(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn day_from_ms(ts_ms: u64) -> String {
    if ts_ms == 0 {
        "1970-01-01".to_string()
    } else {
        utc_date_from_secs((ts_ms / 1_000) as i64)
    }
}

pub fn round_usd(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else {
        (v * 10_000.0).round() / 10_000.0
    }
}

pub fn format_usd(v: f64) -> String {
    format!("${v:.4}")
}
