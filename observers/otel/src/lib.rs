//! `observer-otel`：OTLP/HTTP JSON 批量 Trace 与 Metric 导出器（`observer` 多例槽位）。
//!
//! 将网关观察者事件缓存在插件隔离存储（`otel-queue-v1.json`），达到 `batch_size` 或宿主触发
//! `observer#flush` 时批量组装为标准 OTLP/HTTP JSON（`/v1/traces` 与 `/v1/metrics`）经 `http_send` 上报。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{join_url, sha256_hex, str_of};

mod ui;
pub use ui::{actions, build_status_view, build_ui_describe, config_schema};

pub const PLUGIN_VERSION: &str = "0.0.6";
/// 队列在宿主易失内存存储中的键名（避免每条事件频繁落盘）。
pub const QUEUE_STORAGE_KEY: &str = "mem.otel.queue";
/// 统计信息在宿主易失内存存储中的键名。
pub const STATS_STORAGE_KEY: &str = "mem.otel.stats";
/// 可选 OTLP 鉴权令牌所在的 KeyPool 名。
pub const AUTH_SECRET_POOL: &str = "observer-otel-auth";
/// 默认批大小。
pub const DEFAULT_BATCH_SIZE: usize = 20;
/// 默认最大本地队列长度。
pub const DEFAULT_MAX_QUEUE: usize = 256;
/// 默认上报超时（毫秒）。
pub const DEFAULT_TIMEOUT_MS: u32 = 5_000;
/// 单次 HTTP 上报超时上限（traces + metrics 两次串行请求控制在 15 秒调用时限内）。
pub const MAX_TIMEOUT_MS: u32 = 6_000;

/// OTLP 导出设置（模块 `default`）。
#[derive(Debug, Clone, PartialEq)]
pub struct OtelSettings {
    /// OTLP HTTP 根地址（例如 `https://otlp.example.com`，插件自动拼 `/v1/traces` 与 `/v1/metrics`）。
    pub endpoint: Option<String>,
    /// OTLP `service.name` 资源属性。
    pub service_name: String,
    /// 附加资源属性。
    pub resource_attributes: BTreeMap<String, String>,
    /// 鉴权请求头名称（默认 `authorization`）。
    pub auth_header: String,
    /// 是否为鉴权值自动加 `Bearer ` 前缀（默认 `true`）。
    pub auth_bearer_prefix: bool,
    /// 是否导出 `/v1/traces`。
    pub export_traces: bool,
    /// 是否导出 `/v1/metrics`。
    pub export_metrics: bool,
    /// 自动触发批量上报的条数阈值（`1..=200`）。
    pub batch_size: usize,
    /// 队列最大缓存条数（`16..=2048`，超出时丢弃最旧条目）。
    pub max_queue_size: usize,
    /// 单次 HTTP 导出超时（毫秒，`500..=30000`）。
    pub timeout_ms: u32,
}

impl Default for OtelSettings {
    fn default() -> Self {
        Self {
            endpoint: None,
            service_name: "zenpie-gateway".into(),
            resource_attributes: BTreeMap::new(),
            auth_header: "authorization".into(),
            auth_bearer_prefix: true,
            export_traces: true,
            export_metrics: true,
            batch_size: DEFAULT_BATCH_SIZE,
            max_queue_size: DEFAULT_MAX_QUEUE,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

impl OtelSettings {
    /// 从模块设置 JSON 解析并钳制边界值。
    pub fn from_json(v: &Value) -> Self {
        let mut out = Self::default();
        if let Some(ep) = v.get("endpoint").and_then(Value::as_str) {
            let trimmed = ep.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                out.endpoint = Some(trimmed.to_string());
            }
        }
        if let Some(svc) = v.get("service_name").and_then(Value::as_str) {
            let trimmed = svc.trim();
            if !trimmed.is_empty() {
                out.service_name = trimmed.to_string();
            }
        }
        if let Some(hdr) = v.get("auth_header").and_then(Value::as_str) {
            let trimmed = hdr.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                out.auth_header = trimmed;
            }
        }
        if let Some(b) = v.get("auth_bearer_prefix").and_then(Value::as_bool) {
            out.auth_bearer_prefix = b;
        }
        if let Some(b) = v.get("export_traces").and_then(Value::as_bool) {
            out.export_traces = b;
        }
        if let Some(b) = v.get("export_metrics").and_then(Value::as_bool) {
            out.export_metrics = b;
        }
        if let Some(n) = v.get("batch_size").and_then(Value::as_u64) {
            out.batch_size = (n as usize).clamp(1, 200);
        }
        if let Some(n) = v.get("max_queue_size").and_then(Value::as_u64) {
            out.max_queue_size = (n as usize).clamp(16, 2048);
        }
        if let Some(n) = v.get("timeout_ms").and_then(Value::as_u64) {
            out.timeout_ms = (n as u32).clamp(500, MAX_TIMEOUT_MS);
        }
        if let Some(attrs) = v.get("resource_attributes").and_then(Value::as_object) {
            for (k, val) in attrs {
                let key = k.trim();
                if key.is_empty() {
                    continue;
                }
                let text = match val {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                out.resource_attributes.insert(key.to_string(), text);
            }
        }
        out
    }

    /// 校验 OTLP Collector 根地址（支持 `http://` 与 `https://`，含自建内网与本机 `http://otel-collector:4318`）。
    pub fn valid_endpoint(&self) -> Result<Option<&str>, String> {
        let Some(ep) = self.endpoint.as_deref() else {
            return Ok(None);
        };
        let _ = zenpie_plugins_kit::net::validate_user_http_url(ep, 2048, "接收端地址")?;
        Ok(Some(ep))
    }

    /// 推导 `/v1/traces` 目标地址（若用户已填 `/v1/traces` 则不重复拼接）。
    pub fn traces_url(&self) -> Option<String> {
        let ep = self.valid_endpoint().ok()??;
        if ep.ends_with("/v1/traces") {
            Some(ep.to_string())
        } else {
            Some(join_url(ep, "/v1/traces"))
        }
    }

    /// 推导 `/v1/metrics` 目标地址（若用户填的是 `/v1/traces` 则替换为 `/v1/metrics`）。
    pub fn metrics_url(&self) -> Option<String> {
        let ep = self.valid_endpoint().ok()??;
        if let Some(base) = ep.strip_suffix("/v1/traces") {
            Some(join_url(base, "/v1/metrics"))
        } else if ep.ends_with("/v1/metrics") {
            Some(ep.to_string())
        } else {
            Some(join_url(ep, "/v1/metrics"))
        }
    }
}

/// 缓存在队列中的单条原始观察事件。
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedEvent {
    pub event_type: String,
    pub payload: Value,
}

impl QueuedEvent {
    fn from_json(v: &Value) -> Option<Self> {
        let event_type = v.get("event_type")?.as_str()?.to_string();
        let payload = v.get("payload").cloned().unwrap_or(Value::Null);
        Some(Self {
            event_type,
            payload,
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "event_type": self.event_type,
            "payload": self.payload,
        })
    }
}

/// 持久化运行指标。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportStats {
    pub exported_spans: u64,
    pub exported_batches: u64,
    pub dropped_events: u64,
    pub export_errors: u64,
    pub last_export_status: String,
    pub last_error: Option<String>,
}

impl ExportStats {
    /// 从存储 JSON 读取统计。
    pub fn from_json(v: &Value) -> Self {
        Self {
            exported_spans: v.get("exported_spans").and_then(Value::as_u64).unwrap_or(0),
            exported_batches: v
                .get("exported_batches")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            dropped_events: v.get("dropped_events").and_then(Value::as_u64).unwrap_or(0),
            export_errors: v.get("export_errors").and_then(Value::as_u64).unwrap_or(0),
            last_export_status: str_of(v, "last_export_status").to_string(),
            last_error: v
                .get("last_error")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }

    /// 序列化为存储 JSON。
    pub fn to_json(&self) -> Value {
        json!({
            "exported_spans": self.exported_spans,
            "exported_batches": self.exported_batches,
            "dropped_events": self.dropped_events,
            "export_errors": self.export_errors,
            "last_export_status": self.last_export_status,
            "last_error": self.last_error,
        })
    }
}

/// 解析队列 JSON 数组。
pub fn decode_queue(v: &Value) -> Vec<QueuedEvent> {
    v.as_array()
        .map(|arr| arr.iter().filter_map(QueuedEvent::from_json).collect())
        .unwrap_or_default()
}

/// 序列化队列 JSON 数组。
pub fn encode_queue(queue: &[QueuedEvent]) -> Value {
    Value::Array(queue.iter().map(QueuedEvent::to_json).collect())
}

/// 追加事件到有界队列，超出容量时丢弃最旧条目并返回丢弃数。
pub fn enqueue_bounded(
    queue: &mut Vec<QueuedEvent>,
    ev: QueuedEvent,
    max_queue_size: usize,
) -> u64 {
    queue.push(ev);
    let mut dropped = 0u64;
    if queue.len() > max_queue_size {
        let excess = queue.len() - max_queue_size;
        queue.drain(0..excess);
        dropped = excess as u64;
    }
    dropped
}

fn otlp_attr_str(key: &str, value: &str) -> Value {
    json!({
        "key": key,
        "value": { "stringValue": value }
    })
}

fn otlp_attr_int(key: &str, value: i64) -> Value {
    json!({
        "key": key,
        "value": { "intValue": value.to_string() }
    })
}

fn otlp_attr_bool(key: &str, value: bool) -> Value {
    json!({
        "key": key,
        "value": { "boolValue": value }
    })
}

fn otlp_attr_double(key: &str, value: f64) -> Value {
    json!({
        "key": key,
        "value": { "doubleValue": value }
    })
}

fn resource_attrs(cfg: &OtelSettings) -> Vec<Value> {
    let mut attrs = vec![
        otlp_attr_str("service.name", &cfg.service_name),
        otlp_attr_str("telemetry.sdk.name", "zenpie-observer-otel"),
        otlp_attr_str("telemetry.sdk.version", PLUGIN_VERSION),
    ];
    for (k, v) in &cfg.resource_attributes {
        if k != "service.name" {
            attrs.push(otlp_attr_str(k, v));
        }
    }
    attrs
}

/// 从 `request_id` 与事件元数据派生标准 32 字符 Trace ID（16 字节）与 16 字符 Span ID（8 字节）。
pub fn derive_trace_and_span_ids(
    event_type: &str,
    payload: &Value,
    index: usize,
) -> (String, String) {
    let req_id = str_of(payload, "request_id");
    let ts_ms = payload
        .get("timestamp_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let trace_seed = if req_id.is_empty() {
        format!("{event_type}:{ts_ms}:{index}")
    } else {
        format!("trace:{req_id}")
    };
    let span_seed = format!("span:{trace_seed}:{event_type}:{ts_ms}:{index}");
    let trace_id = sha256_hex(trace_seed.as_bytes())[..32].to_string();
    let span_id = sha256_hex(span_seed.as_bytes())[..16].to_string();
    (trace_id, span_id)
}

/// 将一批观察者事件组装为标准 OTLP/HTTP JSON `/v1/traces` 载荷。
pub fn build_otlp_traces(cfg: &OtelSettings, batch: &[QueuedEvent]) -> Value {
    let spans: Vec<Value> = batch
        .iter()
        .enumerate()
        .map(|(idx, ev)| event_to_span(ev, idx))
        .collect();
    json!({
        "resourceSpans": [{
            "resource": { "attributes": resource_attrs(cfg) },
            "scopeSpans": [{
                "scope": {
                    "name": "zenpie.observer.otel",
                    "version": PLUGIN_VERSION,
                },
                "spans": spans,
            }]
        }]
    })
}

fn read_usage_i64(usage: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|k| usage.get(*k).and_then(Value::as_i64))
}

fn read_nonneg_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0)
}

fn event_cost_usd(payload: &Value) -> (Option<f64>, Option<f64>) {
    let cost_obj = payload.get("cost").and_then(Value::as_object);
    let billed = cost_obj
        .and_then(|c| read_nonneg_f64(c.get("billed_usd").or_else(|| c.get("billed_cost_usd"))))
        .or_else(|| read_nonneg_f64(payload.get("billed_cost_usd")))
        .or_else(|| read_nonneg_f64(payload.get("cost_usd")));
    let list = cost_obj
        .and_then(|c| read_nonneg_f64(c.get("list_usd").or_else(|| c.get("list_cost_usd"))))
        .or_else(|| read_nonneg_f64(payload.get("list_cost_usd")));
    (billed, list)
}

fn event_attr_str<'a>(payload: &'a Value, field: &str) -> &'a str {
    let top = str_of(payload, field);
    if !top.is_empty() {
        return top;
    }
    payload
        .get("attribution")
        .map_or("", |attr| str_of(attr, field))
}

fn event_to_span(ev: &QueuedEvent, idx: usize) -> Value {
    let p = &ev.payload;
    let (trace_id, span_id) = derive_trace_and_span_ids(&ev.event_type, p, idx);
    let end_ms = p.get("timestamp_ms").and_then(Value::as_u64).unwrap_or(0);
    let latency_ms = p.get("latency_ms").and_then(Value::as_u64).unwrap_or(0);
    let start_ms = end_ms.saturating_sub(latency_ms);
    let start_ns = u128::from(start_ms) * 1_000_000;
    let end_ns = u128::from(end_ms) * 1_000_000;

    let mut attrs = vec![otlp_attr_str("zenpie.event_type", &ev.event_type)];
    for (field, attr_key) in [
        ("request_id", "zenpie.request_id"),
        ("surface", "zenpie.surface"),
        ("agent_id", "zenpie.agent_id"),
        ("model", "gen_ai.request.model"),
        ("actual_model", "gen_ai.response.model"),
        ("provider", "zenpie.provider"),
        ("purpose", "zenpie.purpose"),
        ("purpose_tag", "zenpie.purpose_tag"),
        ("billing_mode", "zenpie.billing_mode"),
        ("route", "zenpie.route"),
        ("route_name", "zenpie.route"),
        ("route_kind", "zenpie.route_kind"),
        ("session_id", "zenpie.session_id"),
        ("subagent", "zenpie.subagent"),
        ("parent_agent", "zenpie.parent_agent"),
        ("key_id", "zenpie.key_id"),
        ("key_label", "zenpie.key_label"),
        ("asked_effort", "zenpie.asked_effort"),
        ("reasoning_effort", "zenpie.reasoning_effort"),
        ("sent_effort", "zenpie.sent_effort"),
        ("service_tier", "zenpie.service_tier"),
        ("target_type", "zenpie.target_type"),
        ("target_id", "zenpie.target_id"),
        ("zone", "zenpie.zone"),
        ("tool_id", "zenpie.mcp.tool_id"),
        ("pool_id", "zenpie.keypool.id"),
        ("outcome", "zenpie.keypool.outcome"),
        ("plugin_id", "zenpie.plugin_id"),
        ("error_code", "error.type"),
    ] {
        let val = event_attr_str(p, field);
        if !val.is_empty() && !attrs.iter().any(|a| a["key"] == attr_key) {
            attrs.push(otlp_attr_str(attr_key, val));
        }
    }
    if let Some(status) = p.get("status").and_then(Value::as_i64) {
        attrs.push(otlp_attr_int("http.response.status_code", status));
    }
    if let Some(ttft) = p.get("ttft_ms").and_then(Value::as_i64) {
        attrs.push(otlp_attr_int("zenpie.ttft_ms", ttft));
    }
    if let Some(first_text) = p.get("first_text_ms").and_then(Value::as_i64) {
        attrs.push(otlp_attr_int("zenpie.first_text_ms", first_text));
    }
    if let Some(gen_ms) = p.get("generation_ms").and_then(Value::as_i64) {
        attrs.push(otlp_attr_int("zenpie.generation_ms", gen_ms));
    }
    if let Some(cross) = p.get("cross_zone_fallback").and_then(Value::as_bool) {
        attrs.push(otlp_attr_bool("zenpie.cross_zone_fallback", cross));
    }
    if let Some(usage) = p.get("usage") {
        if let Some(inp) = read_usage_i64(usage, &["input_tokens", "prompt_tokens"]) {
            attrs.push(otlp_attr_int("gen_ai.usage.input_tokens", inp));
        }
        if let Some(outp) = read_usage_i64(usage, &["output_tokens", "completion_tokens"]) {
            attrs.push(otlp_attr_int("gen_ai.usage.output_tokens", outp));
        }
        if let Some(cached) = read_usage_i64(
            usage,
            &[
                "cache_read_tokens",
                "cached_tokens",
                "cache_read_input_tokens",
            ],
        )
        .filter(|n| *n > 0)
        {
            attrs.push(otlp_attr_int("gen_ai.usage.cache_read_tokens", cached));
        }
        if let Some(cache_w) = read_usage_i64(
            usage,
            &["cache_write_tokens", "cache_creation_input_tokens"],
        )
        .filter(|n| *n > 0)
        {
            attrs.push(otlp_attr_int("gen_ai.usage.cache_creation_tokens", cache_w));
        }
        if let Some(cache_w_1h) =
            read_usage_i64(usage, &["cache_write_1h_tokens"]).filter(|n| *n > 0)
        {
            attrs.push(otlp_attr_int(
                "gen_ai.usage.cache_creation_1h_tokens",
                cache_w_1h,
            ));
        }
        if let Some(reason) = read_usage_i64(usage, &["reasoning_tokens"]).filter(|n| *n > 0) {
            attrs.push(otlp_attr_int("gen_ai.usage.reasoning_tokens", reason));
        }
    }
    let (billed_cost, list_cost) = event_cost_usd(p);
    if let Some(cost) = billed_cost.or(list_cost) {
        attrs.push(otlp_attr_double("gen_ai.usage.cost_usd", cost));
    }
    if let Some(billed) = billed_cost {
        attrs.push(otlp_attr_double("zenpie.cost.billed_usd", billed));
    }
    if let Some(list) = list_cost {
        attrs.push(otlp_attr_double("zenpie.cost.list_usd", list));
    }

    let is_error = ev.event_type == "request.failed"
        || p.get("ok").and_then(Value::as_bool) == Some(false)
        || p.get("status")
            .and_then(Value::as_u64)
            .is_some_and(|s| s >= 400);
    let status = if is_error {
        json!({
            "code": 2,
            "message": str_of(p, "error_code"),
        })
    } else {
        json!({ "code": 1 })
    };

    let name = match ev.event_type.as_str() {
        "request.completed" | "request.failed" => {
            let model = str_of(p, "model");
            if model.is_empty() {
                format!("zenpie.{}", ev.event_type)
            } else {
                format!("chat {model}")
            }
        }
        "mcp.tool_called" => {
            let tool = str_of(p, "tool_id");
            if tool.is_empty() {
                "mcp.tool_called".into()
            } else {
                format!("mcp.tool {tool}")
            }
        }
        other => format!("zenpie.{other}"),
    };

    json!({
        "traceId": trace_id,
        "spanId": span_id,
        "name": name,
        "kind": 2,
        "startTimeUnixNano": start_ns.to_string(),
        "endTimeUnixNano": end_ns.to_string(),
        "attributes": attrs,
        "status": status,
    })
}

/// 将一批观察者事件汇总为标准 OTLP/HTTP JSON `/v1/metrics` 载荷。
pub fn build_otlp_metrics(cfg: &OtelSettings, batch: &[QueuedEvent]) -> Value {
    let mut completed = 0i64;
    let mut failed = 0i64;
    let mut input_tokens = 0i64;
    let mut output_tokens = 0i64;
    let mut cached_tokens = 0i64;
    let mut cache_write_tokens = 0i64;
    let mut cache_write_1h_tokens = 0i64;
    let mut reasoning_tokens = 0i64;
    let mut cost_usd = 0.0f64;
    let mut list_cost_usd = 0.0f64;
    let mut latency_sum = 0i64;
    let mut latest_ts_ms = 0u64;

    for ev in batch {
        let p = &ev.payload;
        latest_ts_ms = latest_ts_ms.max(p.get("timestamp_ms").and_then(Value::as_u64).unwrap_or(0));
        match ev.event_type.as_str() {
            "request.completed" => {
                completed += 1;
                latency_sum += p.get("latency_ms").and_then(Value::as_i64).unwrap_or(0);
                let (billed, list) = event_cost_usd(p);
                if let Some(c) = billed {
                    cost_usd += c;
                }
                if let Some(l) = list {
                    list_cost_usd += l;
                }
                if let Some(usage) = p.get("usage") {
                    input_tokens +=
                        read_usage_i64(usage, &["input_tokens", "prompt_tokens"]).unwrap_or(0);
                    output_tokens +=
                        read_usage_i64(usage, &["output_tokens", "completion_tokens"]).unwrap_or(0);
                    cached_tokens += read_usage_i64(
                        usage,
                        &[
                            "cache_read_tokens",
                            "cached_tokens",
                            "cache_read_input_tokens",
                        ],
                    )
                    .unwrap_or(0);
                    cache_write_tokens += read_usage_i64(
                        usage,
                        &["cache_write_tokens", "cache_creation_input_tokens"],
                    )
                    .unwrap_or(0);
                    cache_write_1h_tokens +=
                        read_usage_i64(usage, &["cache_write_1h_tokens"]).unwrap_or(0);
                    reasoning_tokens += read_usage_i64(usage, &["reasoning_tokens"]).unwrap_or(0);
                }
            }
            "request.failed" => {
                failed += 1;
                latency_sum += p.get("latency_ms").and_then(Value::as_i64).unwrap_or(0);
            }
            _ => {}
        }
    }

    let time_ns = (u128::from(latest_ts_ms) * 1_000_000).to_string();
    let sum_metric = |name: &str, unit: &str, value: i64| -> Value {
        json!({
            "name": name,
            "unit": unit,
            "sum": {
                "aggregationTemporality": 1,
                "isMonotonic": true,
                "dataPoints": [{
                    "timeUnixNano": time_ns,
                    "asInt": value.to_string(),
                }]
            }
        })
    };
    let mut metrics = vec![
        sum_metric("zenpie.requests.completed", "{request}", completed),
        sum_metric("zenpie.requests.failed", "{request}", failed),
        sum_metric("zenpie.tokens.input", "{token}", input_tokens),
        sum_metric("zenpie.tokens.output", "{token}", output_tokens),
        sum_metric("zenpie.request.latency_ms", "ms", latency_sum),
    ];
    if cached_tokens > 0 {
        metrics.push(sum_metric("zenpie.tokens.cached", "{token}", cached_tokens));
    }
    if cache_write_tokens > 0 {
        metrics.push(sum_metric(
            "zenpie.tokens.cache_write",
            "{token}",
            cache_write_tokens,
        ));
    }
    if cache_write_1h_tokens > 0 {
        metrics.push(sum_metric(
            "zenpie.tokens.cache_write_1h",
            "{token}",
            cache_write_1h_tokens,
        ));
    }
    if reasoning_tokens > 0 {
        metrics.push(sum_metric(
            "zenpie.tokens.reasoning",
            "{token}",
            reasoning_tokens,
        ));
    }
    if cost_usd > 0.0 {
        metrics.push(json!({
            "name": "zenpie.cost.usd",
            "unit": "USD",
            "sum": {
                "aggregationTemporality": 1,
                "isMonotonic": true,
                "dataPoints": [{
                    "timeUnixNano": time_ns,
                    "asDouble": cost_usd,
                }]
            }
        }));
    }
    if list_cost_usd > 0.0 {
        metrics.push(json!({
            "name": "zenpie.cost.list_usd",
            "unit": "USD",
            "sum": {
                "aggregationTemporality": 1,
                "isMonotonic": true,
                "dataPoints": [{
                    "timeUnixNano": time_ns,
                    "asDouble": list_cost_usd,
                }]
            }
        }));
    }

    json!({
        "resourceMetrics": [{
            "resource": { "attributes": resource_attrs(cfg) },
            "scopeMetrics": [{
                "scope": {
                    "name": "zenpie.observer.otel",
                    "version": PLUGIN_VERSION,
                },
                "metrics": metrics
            }]
        }]
    })
}

zenpie_plugin::abi_section!("observer-plugin");
zenpie_plugin::export!("observer", "on-event", on_event);
zenpie_plugin::export!("observer", "flush", flush);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_render_view);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugin::{PluginError, result};
    use zenpie_plugins_kit::action_call;
    use zenpie_plugins_kit::net::{cas_pack, cas_unpack};
    use zenpie_plugins_kit::wasm::{http_post_json_with_optional_pool, settings};

    const CAS_MAX_RETRIES: usize = 8;

    fn current_settings() -> OtelSettings {
        OtelSettings::from_json(&settings("default"))
    }

    fn read_queue_cas() -> (u64, Vec<QueuedEvent>) {
        let Ok(Some(raw)) = host::storage_read(QUEUE_STORAGE_KEY) else {
            return (0, Vec::new());
        };
        let (ver, body) = cas_unpack(&raw);
        let q = serde_json::from_slice::<Value>(body)
            .map(|v| decode_queue(&v))
            .unwrap_or_default();
        (ver, q)
    }

    fn update_queue_cas<R>(
        mut f: impl FnMut(&mut Vec<QueuedEvent>) -> R,
    ) -> Result<R, PluginError> {
        for attempt in 0..CAS_MAX_RETRIES {
            let (ver, mut q) = read_queue_cas();
            let out = f(&mut q);
            let payload = serde_json::to_vec(&encode_queue(&q)).unwrap_or_default();
            match host::storage_write(QUEUE_STORAGE_KEY, &cas_pack(ver, &payload)) {
                Ok(()) => return Ok(out),
                Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
                Err(e) => return Err(e),
            }
        }
        Err(PluginError::internal("监控队列并发更新冲突次数过多"))
    }

    fn read_stats_cas() -> (u64, ExportStats) {
        let Ok(Some(raw)) = host::storage_read(STATS_STORAGE_KEY) else {
            return (0, ExportStats::default());
        };
        let (ver, body) = cas_unpack(&raw);
        let st = serde_json::from_slice::<Value>(body)
            .map(|v| ExportStats::from_json(&v))
            .unwrap_or_default();
        (ver, st)
    }

    fn update_stats_cas(mut f: impl FnMut(&mut ExportStats)) {
        for attempt in 0..CAS_MAX_RETRIES {
            let (ver, mut st) = read_stats_cas();
            f(&mut st);
            let payload = serde_json::to_vec(&st.to_json()).unwrap_or_default();
            match host::storage_write(STATS_STORAGE_KEY, &cas_pack(ver, &payload)) {
                Ok(()) => return,
                Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
                Err(_) => return,
            }
        }
    }

    fn post_otlp(cfg: &OtelSettings, url: &str, payload: &Value) -> Result<u16, String> {
        http_post_json_with_optional_pool(
            url,
            payload,
            AUTH_SECRET_POOL,
            &cfg.auth_header,
            cfg.auth_bearer_prefix,
            cfg.timeout_ms,
        )
    }

    fn export_batch_http(cfg: &OtelSettings, batch: &[QueuedEvent]) -> Result<usize, String> {
        if batch.is_empty() {
            return Ok(0);
        }
        let Some(_) = cfg.valid_endpoint()? else {
            return Err("未配置监控接收端地址".into());
        };
        if cfg.export_traces
            && let Some(url) = cfg.traces_url()
        {
            let traces = build_otlp_traces(cfg, batch);
            post_otlp(cfg, &url, &traces)?;
        }
        if cfg.export_metrics
            && let Some(url) = cfg.metrics_url()
        {
            let metrics = build_otlp_metrics(cfg, batch);
            post_otlp(cfg, &url, &metrics)?;
        }
        Ok(batch.len())
    }

    /// 导出失败时将未送达批次安全放回队列头部（受 `max_queue_size` 限制）。
    fn requeue_failed_batch(batch: &[QueuedEvent], max_queue_size: usize) -> u64 {
        let mut dropped_total = 0u64;
        let _ = update_queue_cas(|q| {
            let mut merged = Vec::with_capacity(batch.len() + q.len());
            merged.extend_from_slice(batch);
            merged.append(q);
            if merged.len() > max_queue_size {
                let excess = merged.len() - max_queue_size;
                merged.drain(0..excess);
                dropped_total = excess as u64;
            }
            *q = merged;
        });
        dropped_total
    }

    pub fn on_event(mut args: Value) -> Option<Value> {
        result((|| {
            let cfg = current_settings();
            let event_type = str_of(&args, "event-type").to_string();
            let payload = args
                .get_mut("payload")
                .map(std::mem::take)
                .unwrap_or(Value::Null);
            let ev = QueuedEvent {
                event_type,
                payload,
            };
            let endpoint_ready = cfg.valid_endpoint().ok().flatten().is_some();
            // 阶段 1：CAS 入队并在达到批大小时原子取出待发送批次（闭包内不做网络 IO）。
            let (dropped, batch_to_send) = update_queue_cas(|queue| {
                let dropped = enqueue_bounded(queue, ev.clone(), cfg.max_queue_size);
                let batch = if endpoint_ready && queue.len() >= cfg.batch_size {
                    std::mem::take(queue)
                } else {
                    Vec::new()
                };
                (dropped, batch)
            })?;
            if dropped > 0 {
                update_stats_cas(|st| {
                    st.dropped_events = st.dropped_events.saturating_add(dropped);
                });
            }
            // 阶段 2：在 CAS 之外执行 HTTP 上报，失败则放回队列并记录错误。
            if !batch_to_send.is_empty() {
                match export_batch_http(&cfg, &batch_to_send) {
                    Ok(count) => update_stats_cas(|st| {
                        st.exported_spans = st.exported_spans.saturating_add(count as u64);
                        st.exported_batches = st.exported_batches.saturating_add(1);
                        st.last_export_status = format!("已上报 {count} 条");
                        st.last_error = None;
                    }),
                    Err(err) => {
                        let extra_drop = requeue_failed_batch(&batch_to_send, cfg.max_queue_size);
                        update_stats_cas(|st| {
                            st.dropped_events = st.dropped_events.saturating_add(extra_drop);
                            st.export_errors = st.export_errors.saturating_add(1);
                            st.last_export_status = "上报失败".into();
                            st.last_error = Some(err.clone());
                        });
                    }
                }
            }
            Ok(Value::Null)
        })())
    }

    pub fn flush(_: Value) -> Option<Value> {
        result((|| {
            let cfg = current_settings();
            let batch = update_queue_cas(std::mem::take)?;
            if batch.is_empty() {
                return Ok(Value::Null);
            }
            match export_batch_http(&cfg, &batch) {
                Ok(count) => {
                    update_stats_cas(|st| {
                        st.exported_spans = st.exported_spans.saturating_add(count as u64);
                        st.exported_batches = st.exported_batches.saturating_add(1);
                        st.last_export_status = format!("已上报 {count} 条");
                        st.last_error = None;
                    });
                    Ok(Value::Null)
                }
                Err(err) => {
                    let extra_drop = requeue_failed_batch(&batch, cfg.max_queue_size);
                    update_stats_cas(|st| {
                        st.dropped_events = st.dropped_events.saturating_add(extra_drop);
                        st.export_errors = st.export_errors.saturating_add(1);
                        st.last_export_status = "上报失败".into();
                        st.last_error = Some(err.clone());
                    });
                    Err(PluginError::internal(format!("监控数据上报失败：{err}")))
                }
            }
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        let cfg = current_settings();
        let queue_len = read_queue_cas().1.len();
        let stats = read_stats_cas().1;
        result(
            serde_json::to_value(build_ui_describe(&cfg, queue_len, &stats))
                .map_err(|e| PluginError::internal(e.to_string())),
        )
    }

    pub fn ui_render_view(_: Value) -> Option<Value> {
        ui_describe(Value::Null)
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let (_call, action) = action_call(&args);
        result((|| match action {
            "flush_now" => {
                let cfg = current_settings();
                let batch = update_queue_cas(std::mem::take)?;
                if batch.is_empty() {
                    return Ok(json!({
                        "ok": true,
                        "exported": 0,
                        "message": "当前没有待上报的缓存事件。",
                    }));
                }
                match export_batch_http(&cfg, &batch) {
                    Ok(count) => {
                        update_stats_cas(|st| {
                            st.exported_spans = st.exported_spans.saturating_add(count as u64);
                            st.exported_batches = st.exported_batches.saturating_add(1);
                            st.last_export_status = format!("已上报 {count} 条");
                            st.last_error = None;
                        });
                        Ok(json!({
                            "ok": true,
                            "exported": count,
                            "message": format!("已成功上报 {count} 条缓存事件。"),
                        }))
                    }
                    Err(err) => {
                        let extra_drop = requeue_failed_batch(&batch, cfg.max_queue_size);
                        update_stats_cas(|st| {
                            st.dropped_events = st.dropped_events.saturating_add(extra_drop);
                            st.export_errors = st.export_errors.saturating_add(1);
                            st.last_export_status = "上报失败".into();
                            st.last_error = Some(err.clone());
                        });
                        Err(PluginError::internal(format!("监控数据上报失败：{err}")))
                    }
                }
            }
            "test_export" => {
                let cfg = current_settings();
                let url = cfg.traces_url().ok_or_else(|| {
                    PluginError::invalid_input("请先填写合法的 HTTPS 监控接收端地址")
                })?;
                let sample = QueuedEvent {
                    event_type: "otel.healthcheck".into(),
                    payload: json!({
                        "request_id": "healthcheck",
                        "surface": "healthcheck",
                        "timestamp_ms": 0,
                        "latency_ms": 1,
                    }),
                };
                let traces = build_otlp_traces(&cfg, &[sample]);
                match post_otlp(&cfg, &url, &traces) {
                    Ok(status) => {
                        update_stats_cas(|st| {
                            st.last_export_status = format!("测试数据已接收（HTTP {status}）");
                            st.last_error = None;
                        });
                        Ok(json!({
                            "ok": true,
                            "status": status,
                            "message": format!("测试链路已成功送达（HTTP {status}）。"),
                        }))
                    }
                    Err(err) => {
                        update_stats_cas(|st| {
                            st.export_errors = st.export_errors.saturating_add(1);
                            st.last_export_status = "测试上报失败".into();
                            st.last_error = Some(err.clone());
                        });
                        Err(PluginError::internal(format!("测试上报失败：{err}")))
                    }
                }
            }
            "clear_queue" => {
                let _ = host::storage_delete(QUEUE_STORAGE_KEY);
                Ok(json!({
                    "ok": true,
                    "message": "已清空待上报的监控缓存队列。",
                }))
            }
            other => Err(PluginError::invalid_input(format!(
                "监控上报插件不支持操作 `{other}`"
            ))),
        })())
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{flush, on_event, ui_describe, ui_invoke_action, ui_render_view};

#[cfg(not(target_arch = "wasm32"))]
fn on_event(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn flush(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_render_view(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests;
