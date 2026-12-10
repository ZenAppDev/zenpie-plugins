//! `observer-otel`：OTLP/HTTP JSON 批量 Trace 与 Metric 导出器（`observer` 多例槽位）。
//!
//! 将网关观察者事件缓存在插件隔离存储（`otel-queue-v1.json`），达到 `batch_size` 或宿主触发
//! `observer#flush` 时批量组装为标准 OTLP/HTTP JSON（`/v1/traces` 与 `/v1/metrics`）经 `http_send` 上报。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{join_url, sha256_hex, str_of};

mod ui;
pub use ui::{actions, build_status_view, build_ui_describe, config_schema};

/// 队列在插件存储中的键名。
pub const QUEUE_STORAGE_KEY: &str = "otel-queue-v1.json";
/// 统计信息在插件存储中的键名。
pub const STATS_STORAGE_KEY: &str = "otel-stats-v1.json";
/// 可选 OTLP 鉴权令牌所在的 KeyPool 名。
pub const AUTH_SECRET_POOL: &str = "observer-otel-auth";
/// 默认批大小。
pub const DEFAULT_BATCH_SIZE: usize = 20;
/// 默认最大本地队列长度。
pub const DEFAULT_MAX_QUEUE: usize = 256;
/// 默认上报超时（毫秒）。
pub const DEFAULT_TIMEOUT_MS: u32 = 5_000;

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
            out.timeout_ms = (n as u32).clamp(500, 30_000);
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

    /// 校验 OTLP Collector 根地址（标准 observer 必须走 `https://`）。
    pub fn valid_endpoint(&self) -> Result<Option<&str>, String> {
        let Some(ep) = self.endpoint.as_deref() else {
            return Ok(None);
        };
        if !ep.starts_with("https://") || ep.len() <= "https://".len() {
            return Err("endpoint 必须是以 https:// 开头的 OTLP/HTTP Collector 根地址".into());
        }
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

fn resource_attrs(cfg: &OtelSettings) -> Vec<Value> {
    let mut attrs = vec![
        otlp_attr_str("service.name", &cfg.service_name),
        otlp_attr_str("telemetry.sdk.name", "zenpie-observer-otel"),
        otlp_attr_str("telemetry.sdk.version", env!("CARGO_PKG_VERSION")),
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
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "spans": spans,
            }]
        }]
    })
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
        ("target_type", "zenpie.target_type"),
        ("target_id", "zenpie.target_id"),
        ("zone", "zenpie.zone"),
        ("tool_id", "zenpie.mcp.tool_id"),
        ("pool_id", "zenpie.keypool.id"),
        ("outcome", "zenpie.keypool.outcome"),
        ("plugin_id", "zenpie.plugin_id"),
        ("error_code", "error.type"),
    ] {
        let val = str_of(p, field);
        if !val.is_empty() {
            attrs.push(otlp_attr_str(attr_key, val));
        }
    }
    if let Some(status) = p.get("status").and_then(Value::as_i64) {
        attrs.push(otlp_attr_int("http.response.status_code", status));
    }
    if let Some(ttft) = p.get("ttft_ms").and_then(Value::as_i64) {
        attrs.push(otlp_attr_int("zenpie.ttft_ms", ttft));
    }
    if let Some(cross) = p.get("cross_zone_fallback").and_then(Value::as_bool) {
        attrs.push(otlp_attr_bool("zenpie.cross_zone_fallback", cross));
    }
    if let Some(usage) = p.get("usage") {
        if let Some(inp) = usage.get("input_tokens").and_then(Value::as_i64) {
            attrs.push(otlp_attr_int("gen_ai.usage.input_tokens", inp));
        }
        if let Some(outp) = usage.get("output_tokens").and_then(Value::as_i64) {
            attrs.push(otlp_attr_int("gen_ai.usage.output_tokens", outp));
        }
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
    let mut latency_sum = 0i64;
    let mut latest_ts_ms = 0u64;

    for ev in batch {
        let p = &ev.payload;
        latest_ts_ms = latest_ts_ms.max(p.get("timestamp_ms").and_then(Value::as_u64).unwrap_or(0));
        match ev.event_type.as_str() {
            "request.completed" => {
                completed += 1;
                latency_sum += p.get("latency_ms").and_then(Value::as_i64).unwrap_or(0);
                if let Some(usage) = p.get("usage") {
                    input_tokens += usage
                        .get("input_tokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    output_tokens += usage
                        .get("output_tokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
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

    json!({
        "resourceMetrics": [{
            "resource": { "attributes": resource_attrs(cfg) },
            "scopeMetrics": [{
                "scope": {
                    "name": "zenpie.observer.otel",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "metrics": [
                    sum_metric("zenpie.requests.completed", "{request}", completed),
                    sum_metric("zenpie.requests.failed", "{request}", failed),
                    sum_metric("zenpie.tokens.input", "{token}", input_tokens),
                    sum_metric("zenpie.tokens.output", "{token}", output_tokens),
                    sum_metric("zenpie.request.latency_ms", "ms", latency_sum),
                ]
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
    use zenpie_plugins_kit::header;
    use zenpie_plugins_kit::wasm::{http_json, load_json, save_json, settings};

    fn current_settings() -> OtelSettings {
        OtelSettings::from_json(&settings("default"))
    }

    fn load_queue() -> Vec<QueuedEvent> {
        decode_queue(&load_json(QUEUE_STORAGE_KEY))
    }

    fn save_queue(queue: &[QueuedEvent]) -> Result<(), PluginError> {
        save_json(QUEUE_STORAGE_KEY, &encode_queue(queue))
    }

    fn load_stats() -> ExportStats {
        ExportStats::from_json(&load_json(STATS_STORAGE_KEY))
    }

    fn save_stats(stats: &ExportStats) {
        let _ = save_json(STATS_STORAGE_KEY, &stats.to_json());
    }

    fn post_otlp(cfg: &OtelSettings, url: &str, payload: &Value) -> Result<u16, String> {
        let mut headers = Vec::new();
        if let Ok((key_id, secret)) = host::keypool_acquire(AUTH_SECRET_POOL) {
            let trimmed = secret.trim();
            let val = if cfg.auth_bearer_prefix {
                format!("Bearer {trimmed}")
            } else {
                trimmed.to_string()
            };
            headers.push(header(&cfg.auth_header, &val));
            match http_json("POST", url, headers, Some(payload), cfg.timeout_ms) {
                Ok((status, _, _)) => {
                    let outcome = match status {
                        401 | 403 => "unauthorized",
                        429 => "rate-limited",
                        500..=599 => "transient-error",
                        _ => "ok",
                    };
                    host::keypool_report(AUTH_SECRET_POOL, &key_id, outcome, None);
                    if (200..300).contains(&status) {
                        Ok(status)
                    } else {
                        Err(format!("HTTP {status}"))
                    }
                }
                Err(e) => {
                    host::keypool_report(AUTH_SECRET_POOL, &key_id, "transient-error", None);
                    Err(e.message)
                }
            }
        } else {
            let (status, _, _) = http_json("POST", url, headers, Some(payload), cfg.timeout_ms)
                .map_err(|e| e.message)?;
            if (200..300).contains(&status) {
                Ok(status)
            } else {
                Err(format!("HTTP {status}"))
            }
        }
    }

    fn export_batch(
        cfg: &OtelSettings,
        batch: &[QueuedEvent],
        stats: &mut ExportStats,
    ) -> Result<usize, String> {
        if batch.is_empty() {
            return Ok(0);
        }
        let Some(_) = cfg.valid_endpoint()? else {
            return Err("未配置 OTLP Collector 地址".into());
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
        stats.exported_spans = stats.exported_spans.saturating_add(batch.len() as u64);
        stats.exported_batches = stats.exported_batches.saturating_add(1);
        stats.last_export_status = format!("Exported {} spans", batch.len());
        stats.last_error = None;
        Ok(batch.len())
    }

    pub fn on_event(args: Value) -> Option<Value> {
        result((|| {
            let cfg = current_settings();
            let mut queue = load_queue();
            let mut stats = load_stats();
            let ev = QueuedEvent {
                event_type: str_of(&args, "event-type").to_string(),
                payload: args.get("payload").cloned().unwrap_or(Value::Null),
            };
            let dropped = enqueue_bounded(&mut queue, ev, cfg.max_queue_size);
            stats.dropped_events = stats.dropped_events.saturating_add(dropped);

            if queue.len() >= cfg.batch_size && cfg.valid_endpoint().ok().flatten().is_some() {
                match export_batch(&cfg, &queue, &mut stats) {
                    Ok(_) => queue.clear(),
                    Err(err) => {
                        stats.export_errors = stats.export_errors.saturating_add(1);
                        stats.last_export_status = "Export failed".into();
                        stats.last_error = Some(err);
                    }
                }
            }
            save_queue(&queue)?;
            save_stats(&stats);
            Ok(Value::Null)
        })())
    }

    pub fn flush(_: Value) -> Option<Value> {
        result((|| {
            let cfg = current_settings();
            let mut queue = load_queue();
            if queue.is_empty() {
                return Ok(Value::Null);
            }
            let mut stats = load_stats();
            match export_batch(&cfg, &queue, &mut stats) {
                Ok(_) => {
                    queue.clear();
                    save_queue(&queue)?;
                    save_stats(&stats);
                    Ok(Value::Null)
                }
                Err(err) => {
                    stats.export_errors = stats.export_errors.saturating_add(1);
                    stats.last_export_status = "Flush failed".into();
                    stats.last_error = Some(err.clone());
                    save_stats(&stats);
                    Err(PluginError::internal(format!("OTLP flush 失败：{err}")))
                }
            }
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        let cfg = current_settings();
        let queue = load_queue();
        let stats = load_stats();
        result(
            serde_json::to_value(build_ui_describe(&cfg, queue.len(), &stats))
                .map_err(|e| PluginError::internal(e.to_string())),
        )
    }

    pub fn ui_render_view(_: Value) -> Option<Value> {
        ui_describe(Value::Null)
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        let action = str_of(call, "action");
        result((|| match action {
            "flush_now" => {
                let cfg = current_settings();
                let mut queue = load_queue();
                let mut stats = load_stats();
                if queue.is_empty() {
                    return Ok(json!({
                        "ok": true,
                        "exported": 0,
                        "message": "Queue is empty.",
                    }));
                }
                match export_batch(&cfg, &queue, &mut stats) {
                    Ok(count) => {
                        queue.clear();
                        save_queue(&queue)?;
                        save_stats(&stats);
                        Ok(json!({
                            "ok": true,
                            "exported": count,
                            "message": format!("Exported {count} buffered spans."),
                        }))
                    }
                    Err(err) => {
                        stats.export_errors = stats.export_errors.saturating_add(1);
                        stats.last_export_status = "Flush failed".into();
                        stats.last_error = Some(err.clone());
                        save_stats(&stats);
                        Err(PluginError::internal(format!("OTLP flush 失败：{err}")))
                    }
                }
            }
            "test_export" => {
                let cfg = current_settings();
                let mut stats = load_stats();
                let url = cfg.traces_url().ok_or_else(|| {
                    PluginError::invalid_input("请先配置合法的 HTTPS OTLP endpoint")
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
                        stats.last_export_status = format!("Test span OK (HTTP {status})");
                        stats.last_error = None;
                        save_stats(&stats);
                        Ok(json!({
                            "ok": true,
                            "status": status,
                            "message": format!("Test span accepted (HTTP {status})."),
                        }))
                    }
                    Err(err) => {
                        stats.export_errors = stats.export_errors.saturating_add(1);
                        stats.last_export_status = "Test span failed".into();
                        stats.last_error = Some(err.clone());
                        save_stats(&stats);
                        Err(PluginError::internal(format!("OTLP 测试上报失败：{err}")))
                    }
                }
            }
            "clear_queue" => {
                let _ = host::storage_delete(QUEUE_STORAGE_KEY);
                Ok(json!({
                    "ok": true,
                    "message": "Buffered telemetry queue cleared.",
                }))
            }
            other => Err(PluginError::invalid_input(format!(
                "observer-otel 不支持操作 `{other}`"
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
mod tests {
    use super::*;
    use zenpie_decl::{
        validate_actions, validate_config_schema, validate_layout, validate_status_view,
    };

    #[test]
    fn otlp_traces_and_metrics_serialize_standard_envelopes() {
        let cfg = OtelSettings::from_json(&json!({
            "endpoint": "https://otlp.example.com",
            "service_name": "my-zenpie",
            "resource_attributes": { "deployment.environment": "dev" }
        }));
        let batch = vec![
            QueuedEvent {
                event_type: "request.completed".into(),
                payload: json!({
                    "request_id": "req_42",
                    "surface": "inference",
                    "agent_id": "claude",
                    "model": "claude-sonnet-4-5",
                    "status": 200,
                    "latency_ms": 250,
                    "timestamp_ms": 1_765_324_800_250u64,
                    "usage": { "input_tokens": 1200, "output_tokens": 300 }
                }),
            },
            QueuedEvent {
                event_type: "request.failed".into(),
                payload: json!({
                    "request_id": "req_43",
                    "surface": "inference",
                    "agent_id": "codex",
                    "error_code": "timeout",
                    "latency_ms": 500,
                    "timestamp_ms": 1_765_324_801_000u64,
                }),
            },
        ];

        let traces = build_otlp_traces(&cfg, &batch);
        let spans = traces["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .expect("spans");
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0]["traceId"].as_str().unwrap().len(), 32);
        assert_eq!(spans[0]["spanId"].as_str().unwrap().len(), 16);
        assert_eq!(spans[0]["name"], "chat claude-sonnet-4-5");
        assert_eq!(spans[0]["status"]["code"], 1);
        assert_eq!(spans[1]["status"]["code"], 2);

        let metrics = build_otlp_metrics(&cfg, &batch);
        let list = metrics["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
            .as_array()
            .expect("metrics");
        assert_eq!(list.len(), 5);
        assert_eq!(list[2]["sum"]["dataPoints"][0]["asInt"], "1200");
        assert_eq!(list[3]["sum"]["dataPoints"][0]["asInt"], "300");
    }

    #[test]
    fn bounded_queue_drops_oldest_and_ui_decl_is_valid() {
        let mut q = Vec::new();
        for i in 0..20 {
            let _ = enqueue_bounded(
                &mut q,
                QueuedEvent {
                    event_type: "request.completed".into(),
                    payload: json!({"seq": i}),
                },
                16,
            );
        }
        assert_eq!(q.len(), 16);
        assert_eq!(q[0].payload["seq"], 4);

        let cfg = OtelSettings::default();
        let desc = build_ui_describe(&cfg, q.len(), &ExportStats::default());
        validate_layout(desc.layout.as_ref().expect("layout")).expect("layout");
        validate_config_schema(desc.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&desc.actions).expect("actions");
        validate_status_view(desc.status.as_ref().expect("status")).expect("status");
    }
}
