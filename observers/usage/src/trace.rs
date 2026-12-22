use serde_json::{Map, Value, json};
use zenpie_plugins_kit::str_of;

use crate::calibrate::ContextBreakdown;
use crate::mcp::{
    MergeDelta, extract_mcp_tool_name, has_mcp_control_hint, is_legacy_mcp_noise_trace,
    is_mcp_event, is_mcp_noise_target,
};
use crate::queries::effective_gen_ms;
use crate::settings::{
    MAX_TRACES_CAP, UsageSettings, event_attr_bool, event_attr_opt, non_empty, nonneg_f64,
    round_usd,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceToolCall {
    pub name: String,
    pub kind: String,
    pub count: u32,
}

impl TraceToolCall {
    pub fn from_json(v: &Value) -> Option<Self> {
        let name = v.get("name").and_then(Value::as_str)?.to_string();
        let kind = str_of(v, "kind").to_string();
        let count = v
            .get("count")
            .and_then(Value::as_u64)
            .map(|c| c.min(u64::from(u32::MAX)) as u32)
            .unwrap_or(1);
        Some(Self { name, kind, count })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(3);
        obj.insert("name".into(), Value::String(self.name.clone()));
        if !self.kind.is_empty() {
            obj.insert("kind".into(), Value::String(self.kind.clone()));
        }
        obj.insert("count".into(), Value::from(self.count));
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageTraceRecord {
    pub request_id: String,
    pub instance_id: String,
    pub started_at_ms: u64,
    pub kind: String,
    pub purpose: String,
    pub purpose_tag: Option<String>,
    pub agent: Option<String>,
    pub parent_agent: Option<String>,
    pub subagent: Option<String>,
    pub key_id: Option<String>,
    pub key_label: Option<String>,
    pub session_id: Option<String>,
    pub route_name: Option<String>,
    pub route_kind: Option<String>,
    pub model: Option<String>,
    pub actual_model: Option<String>,
    pub served_model: Option<String>,
    pub provider: Option<String>,
    pub provider_plugin: Option<String>,
    pub pool: Option<String>,
    pub billing_mode: String,
    pub has_images: bool,
    pub is_compact: bool,
    pub protocol: Option<String>,
    pub upstream_protocol: Option<String>,
    pub translated: bool,
    pub translation_warnings: Vec<String>,
    pub status: u16,
    pub total_ms: u64,
    pub ttft_ms: Option<u64>,
    pub first_text_ms: Option<u64>,
    pub generation_ms: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub reasoning_observed: bool,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub cache_write_1h_tokens: Option<u64>,
    pub asked_effort: Option<String>,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
    pub stop_reason: Option<String>,
    pub error_summary: Option<String>,
    pub web_search_requests: Option<u32>,
    pub web_search_mode: Option<String>,
    pub tools_offered: Option<u32>,
    pub tool_calls: Vec<TraceToolCall>,
    pub hops: Vec<Value>,
    pub via: Vec<String>,
    pub cross_zone_fallback: bool,
    pub decision: Option<Value>,
    pub billed_cost_usd: f64,
    pub list_cost_usd: f64,
    pub cache_saved_usd: f64,
    pub estimated_cost_usd: f64,
    pub context_breakdown: Option<ContextBreakdown>,
}

fn opt_str_raw(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

fn opt_u32(v: &Value, k: &str) -> Option<u32> {
    v.get(k)
        .and_then(Value::as_u64)
        .map(|n| n.min(u64::from(u32::MAX)) as u32)
}

fn str_vec(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn put_nonempty_str(obj: &mut Map<String, Value>, k: &str, s: &str) {
    if !s.is_empty() {
        obj.insert(k.into(), Value::String(s.to_string()));
    }
}

fn put_opt_str(obj: &mut Map<String, Value>, k: &str, v: &Option<String>) {
    if let Some(s) = v {
        obj.insert(k.into(), Value::String(s.clone()));
    }
}

fn put_opt_u64(obj: &mut Map<String, Value>, k: &str, v: Option<u64>) {
    if let Some(n) = v {
        obj.insert(k.into(), Value::from(n));
    }
}

fn put_opt_u32(obj: &mut Map<String, Value>, k: &str, v: Option<u32>) {
    if let Some(n) = v {
        obj.insert(k.into(), Value::from(n));
    }
}

fn put_bool_true(obj: &mut Map<String, Value>, k: &str, b: bool) {
    if b {
        obj.insert(k.into(), Value::Bool(true));
    }
}

fn put_f64_nonzero(obj: &mut Map<String, Value>, k: &str, n: f64) {
    if n != 0.0 {
        obj.insert(k.into(), json!(n));
    }
}

fn put_str_vec(obj: &mut Map<String, Value>, k: &str, items: &[String]) {
    if !items.is_empty() {
        obj.insert(
            k.into(),
            Value::Array(items.iter().cloned().map(Value::String).collect()),
        );
    }
}

impl UsageTraceRecord {
    pub fn from_json(v: &Value) -> Option<Self> {
        let request_id = v.get("request_id").and_then(Value::as_str)?.to_string();
        let tool_calls = v
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(TraceToolCall::from_json).collect())
            .unwrap_or_default();
        let hops = v
            .get("hops")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Some(Self {
            request_id,
            instance_id: str_of(v, "instance_id").to_string(),
            started_at_ms: v.get("started_at_ms").and_then(Value::as_u64).unwrap_or(0),
            kind: str_of(v, "kind").to_string(),
            purpose: str_of(v, "purpose").to_string(),
            purpose_tag: opt_str_raw(v, "purpose_tag"),
            agent: opt_str_raw(v, "agent"),
            parent_agent: opt_str_raw(v, "parent_agent"),
            subagent: opt_str_raw(v, "subagent"),
            key_id: opt_str_raw(v, "key_id"),
            key_label: opt_str_raw(v, "key_label"),
            session_id: opt_str_raw(v, "session_id"),
            route_name: opt_str_raw(v, "route_name"),
            route_kind: opt_str_raw(v, "route_kind"),
            model: opt_str_raw(v, "model"),
            actual_model: opt_str_raw(v, "actual_model"),
            served_model: opt_str_raw(v, "served_model"),
            provider: opt_str_raw(v, "provider"),
            provider_plugin: opt_str_raw(v, "provider_plugin"),
            pool: opt_str_raw(v, "pool"),
            billing_mode: str_of(v, "billing_mode").to_string(),
            has_images: v
                .get("has_images")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            is_compact: v
                .get("is_compact")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            protocol: opt_str_raw(v, "protocol"),
            upstream_protocol: opt_str_raw(v, "upstream_protocol"),
            translated: v
                .get("translated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            translation_warnings: str_vec(v, "translation_warnings"),
            status: v
                .get("status")
                .and_then(Value::as_u64)
                .map(|n| n.min(u64::from(u16::MAX)) as u16)
                .unwrap_or(0),
            total_ms: v.get("total_ms").and_then(Value::as_u64).unwrap_or(0),
            ttft_ms: v.get("ttft_ms").and_then(Value::as_u64),
            first_text_ms: v.get("first_text_ms").and_then(Value::as_u64),
            generation_ms: v.get("generation_ms").and_then(Value::as_u64),
            input_tokens: v.get("input_tokens").and_then(Value::as_u64),
            output_tokens: v.get("output_tokens").and_then(Value::as_u64),
            reasoning_tokens: v.get("reasoning_tokens").and_then(Value::as_u64),
            reasoning_observed: v
                .get("reasoning_observed")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            cache_read_tokens: v.get("cache_read_tokens").and_then(Value::as_u64),
            cache_write_tokens: v.get("cache_write_tokens").and_then(Value::as_u64),
            cache_write_1h_tokens: v.get("cache_write_1h_tokens").and_then(Value::as_u64),
            asked_effort: opt_str_raw(v, "asked_effort"),
            reasoning_effort: opt_str_raw(v, "reasoning_effort"),
            service_tier: opt_str_raw(v, "service_tier"),
            stop_reason: opt_str_raw(v, "stop_reason"),
            error_summary: opt_str_raw(v, "error_summary"),
            web_search_requests: opt_u32(v, "web_search_requests"),
            web_search_mode: opt_str_raw(v, "web_search_mode"),
            tools_offered: opt_u32(v, "tools_offered"),
            tool_calls,
            hops,
            via: str_vec(v, "via"),
            cross_zone_fallback: v
                .get("cross_zone_fallback")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            decision: v.get("decision").filter(|x| !x.is_null()).cloned(),
            billed_cost_usd: nonneg_f64(v.get("billed_cost_usd")).unwrap_or(0.0),
            list_cost_usd: nonneg_f64(v.get("list_cost_usd")).unwrap_or(0.0),
            cache_saved_usd: nonneg_f64(v.get("cache_saved_usd")).unwrap_or(0.0),
            estimated_cost_usd: nonneg_f64(v.get("estimated_cost_usd")).unwrap_or(0.0),
            context_breakdown: v
                .get("context_breakdown")
                .and_then(ContextBreakdown::from_value),
        })
    }

    fn encode_object(&self, summary_breakdown: bool) -> Map<String, Value> {
        let mut obj = Map::with_capacity(32);
        obj.insert("request_id".into(), Value::String(self.request_id.clone()));
        put_nonempty_str(&mut obj, "instance_id", &self.instance_id);
        obj.insert("started_at_ms".into(), Value::from(self.started_at_ms));
        obj.insert("kind".into(), Value::String(self.kind.clone()));
        put_nonempty_str(&mut obj, "purpose", &self.purpose);
        put_opt_str(&mut obj, "purpose_tag", &self.purpose_tag);
        put_opt_str(&mut obj, "agent", &self.agent);
        put_opt_str(&mut obj, "parent_agent", &self.parent_agent);
        put_opt_str(&mut obj, "subagent", &self.subagent);
        put_opt_str(&mut obj, "key_id", &self.key_id);
        put_opt_str(&mut obj, "key_label", &self.key_label);
        put_opt_str(&mut obj, "session_id", &self.session_id);
        put_opt_str(&mut obj, "route_name", &self.route_name);
        put_opt_str(&mut obj, "route_kind", &self.route_kind);
        put_opt_str(&mut obj, "model", &self.model);
        put_opt_str(&mut obj, "actual_model", &self.actual_model);
        put_opt_str(&mut obj, "served_model", &self.served_model);
        put_opt_str(&mut obj, "provider", &self.provider);
        put_opt_str(&mut obj, "provider_plugin", &self.provider_plugin);
        put_opt_str(&mut obj, "pool", &self.pool);
        put_nonempty_str(&mut obj, "billing_mode", &self.billing_mode);
        put_bool_true(&mut obj, "has_images", self.has_images);
        put_bool_true(&mut obj, "is_compact", self.is_compact);
        put_opt_str(&mut obj, "protocol", &self.protocol);
        put_opt_str(&mut obj, "upstream_protocol", &self.upstream_protocol);
        put_bool_true(&mut obj, "translated", self.translated);
        put_str_vec(&mut obj, "translation_warnings", &self.translation_warnings);
        obj.insert("status".into(), Value::from(self.status));
        obj.insert("total_ms".into(), Value::from(self.total_ms));
        put_opt_u64(&mut obj, "ttft_ms", self.ttft_ms);
        put_opt_u64(&mut obj, "first_text_ms", self.first_text_ms);
        put_opt_u64(&mut obj, "generation_ms", self.generation_ms);
        put_opt_u64(&mut obj, "input_tokens", self.input_tokens);
        put_opt_u64(&mut obj, "output_tokens", self.output_tokens);
        put_opt_u64(&mut obj, "reasoning_tokens", self.reasoning_tokens);
        put_bool_true(&mut obj, "reasoning_observed", self.reasoning_observed);
        put_opt_u64(&mut obj, "cache_read_tokens", self.cache_read_tokens);
        put_opt_u64(&mut obj, "cache_write_tokens", self.cache_write_tokens);
        put_opt_u64(
            &mut obj,
            "cache_write_1h_tokens",
            self.cache_write_1h_tokens,
        );
        put_opt_str(&mut obj, "asked_effort", &self.asked_effort);
        put_opt_str(&mut obj, "reasoning_effort", &self.reasoning_effort);
        put_opt_str(&mut obj, "service_tier", &self.service_tier);
        put_opt_str(&mut obj, "stop_reason", &self.stop_reason);
        put_opt_str(&mut obj, "error_summary", &self.error_summary);
        put_opt_u32(&mut obj, "web_search_requests", self.web_search_requests);
        put_opt_str(&mut obj, "web_search_mode", &self.web_search_mode);
        put_opt_u32(&mut obj, "tools_offered", self.tools_offered);
        if !self.tool_calls.is_empty() {
            obj.insert(
                "tool_calls".into(),
                Value::Array(self.tool_calls.iter().map(TraceToolCall::to_json).collect()),
            );
        }
        if !self.hops.is_empty() {
            obj.insert("hops".into(), Value::Array(self.hops.clone()));
        }
        put_str_vec(&mut obj, "via", &self.via);
        obj.insert(
            "cross_zone_fallback".into(),
            Value::Bool(self.cross_zone_fallback),
        );
        if let Some(d) = &self.decision {
            obj.insert("decision".into(), d.clone());
        }
        put_f64_nonzero(&mut obj, "billed_cost_usd", self.billed_cost_usd);
        put_f64_nonzero(&mut obj, "list_cost_usd", self.list_cost_usd);
        put_f64_nonzero(&mut obj, "cache_saved_usd", self.cache_saved_usd);
        obj.insert("estimated_cost_usd".into(), json!(self.estimated_cost_usd));
        if let Some(bd) = &self.context_breakdown {
            let val = if summary_breakdown {
                bd.summary_only().to_json()
            } else {
                bd.to_json()
            };
            obj.insert("context_breakdown".into(), val);
        }
        obj
    }

    pub fn to_json(&self) -> Value {
        Value::Object(self.encode_object(false))
    }

    pub fn is_error(&self) -> bool {
        self.status >= 400 || self.error_summary.is_some()
    }

    pub fn is_tool_call_request(&self) -> bool {
        self.kind != "mcp"
            && (!self.tool_calls.is_empty()
                || matches!(self.stop_reason.as_deref(), Some("tool_use" | "tool_calls")))
    }

    pub fn effective_purpose(&self) -> &str {
        if !self.purpose.is_empty() {
            return &self.purpose;
        }
        if self.kind == "mcp" {
            "mcp_tool"
        } else if self.is_compact {
            "compaction"
        } else if self.web_search_requests.unwrap_or(0) > 0 {
            "web_search"
        } else if self.is_tool_call_request() {
            "tool_use"
        } else {
            "chat"
        }
    }

    pub fn effective_billing_mode(&self) -> &str {
        if self.billing_mode.is_empty() {
            "payg"
        } else {
            &self.billing_mode
        }
    }

    pub fn effective_billed_cost(&self) -> f64 {
        if self.billed_cost_usd > 0.0 {
            self.billed_cost_usd
        } else {
            self.estimated_cost_usd
        }
    }

    pub fn effective_list_cost(&self) -> f64 {
        if self.list_cost_usd > 0.0 {
            self.list_cost_usd
        } else {
            self.effective_billed_cost()
        }
    }

    pub fn effective_generation_ms(&self) -> u64 {
        if let Some(g) = self.generation_ms.filter(|&v| v > 0) {
            return g;
        }
        let out = self.output_tokens.unwrap_or(0);
        effective_gen_ms(self.ttft_ms, self.total_ms, out)
    }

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

    pub fn to_list_summary(&self, has_preview: bool) -> Value {
        let mut obj = self.encode_object(true);
        obj.insert("has_preview".into(), Value::Bool(has_preview));
        Value::Object(obj)
    }

    pub fn from_observer_event(
        event_type: &str,
        payload: &Value,
        cfg: &UsageSettings,
    ) -> Option<Self> {
        Self::parse_event_inner(event_type, payload, cfg, false)
    }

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
        let pick_u64 = |keys: &[&str]| {
            keys.iter().find_map(|k| {
                usage
                    .get(*k)
                    .or_else(|| payload.get(*k))
                    .and_then(Value::as_u64)
            })
        };
        let input_tokens = pick_u64(&["input_tokens", "prompt_tokens"]);
        let output_tokens = pick_u64(&["output_tokens", "completion_tokens"]);
        let reasoning_tokens = pick_u64(&["reasoning_tokens"]);
        let cache_read_tokens = pick_u64(&[
            "cache_read_tokens",
            "cached_tokens",
            "cache_read_input_tokens",
        ]);
        let cache_write_tokens = pick_u64(&["cache_write_tokens", "cache_creation_input_tokens"]);
        let cache_write_1h_tokens = pick_u64(&["cache_write_1h_tokens"]);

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
            event_attr_opt(payload, "model").or_else(|| non_empty(payload.get("tool")))
        };
        let actual_model =
            event_attr_opt(payload, "actual_model").filter(|m| !is_mcp || !is_mcp_noise_target(m));
        let served_model = event_attr_opt(payload, "served_model");
        let provider = if is_mcp {
            event_attr_opt(payload, "provider")
                .filter(|p| !is_mcp_noise_target(p))
                .or_else(|| non_empty(payload.get("source")).filter(|s| s.starts_with("peer:")))
        } else {
            event_attr_opt(payload, "provider").or_else(|| event_attr_opt(payload, "target_id"))
        };

        let tool_calls: Vec<TraceToolCall> = payload
            .get("tool_calls")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(TraceToolCall::from_json).collect())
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
        let translation_warnings = str_vec(payload, "translation_warnings");

        let web_search_requests = opt_u32(payload, "web_search_requests");
        let stop_reason = non_empty(payload.get("stop_reason"));
        let is_compact = event_attr_bool(payload, "is_compact");
        let has_images = event_attr_bool(payload, "has_images");

        let billing_mode = payload
            .get("cost")
            .and_then(|c| non_empty(c.get("billing_mode")))
            .or_else(|| event_attr_opt(payload, "billing_mode"))
            .unwrap_or_else(|| "payg".to_string());

        let purpose = event_attr_opt(payload, "purpose").unwrap_or_else(|| {
            if is_mcp {
                "mcp_tool".to_string()
            } else if is_compact {
                "compaction".to_string()
            } else if web_search_requests.unwrap_or(0) > 0 {
                "web_search".to_string()
            } else if !tool_calls.is_empty()
                || matches!(stop_reason.as_deref(), Some("tool_use" | "tool_calls"))
            {
                "tool_use".to_string()
            } else {
                "chat".to_string()
            }
        });

        let cost_tokens = CostTokenInput {
            input_tokens: input_tokens.unwrap_or(0),
            output_tokens: output_tokens.unwrap_or(0),
            reasoning_tokens: reasoning_tokens.unwrap_or(0),
            cache_read_tokens: cache_read_tokens.unwrap_or(0),
            cache_write_tokens: cache_write_tokens.unwrap_or(0),
            cache_write_1h_tokens: cache_write_1h_tokens.unwrap_or(0),
        };
        let (billed_cost_usd, list_cost_usd, cache_saved_usd) =
            resolve_event_costs(payload, &billing_mode, cost_tokens, cfg);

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
            purpose,
            purpose_tag: event_attr_opt(payload, "purpose_tag"),
            agent: event_attr_opt(payload, "agent_id").or_else(|| non_empty(payload.get("agent"))),
            parent_agent: event_attr_opt(payload, "parent_agent"),
            subagent: event_attr_opt(payload, "subagent"),
            key_id: event_attr_opt(payload, "key_id"),
            key_label: event_attr_opt(payload, "key_label"),
            session_id: event_attr_opt(payload, "session_id"),
            route_name: event_attr_opt(payload, "route_name")
                .or_else(|| event_attr_opt(payload, "route")),
            route_kind: event_attr_opt(payload, "route_kind"),
            model,
            actual_model,
            served_model,
            provider,
            provider_plugin: event_attr_opt(payload, "provider_plugin"),
            pool: event_attr_opt(payload, "pool"),
            billing_mode,
            has_images,
            is_compact,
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
            first_text_ms: payload.get("first_text_ms").and_then(Value::as_u64),
            generation_ms: payload.get("generation_ms").and_then(Value::as_u64),
            input_tokens,
            output_tokens,
            reasoning_tokens,
            reasoning_observed: payload
                .get("reasoning_observed")
                .and_then(Value::as_bool)
                .unwrap_or(reasoning_tokens.is_some_and(|v| v > 0)),
            cache_read_tokens,
            cache_write_tokens,
            cache_write_1h_tokens,
            asked_effort: non_empty(payload.get("asked_effort")),
            reasoning_effort: non_empty(payload.get("reasoning_effort")),
            service_tier: non_empty(payload.get("service_tier")),
            stop_reason,
            error_summary,
            web_search_requests,
            web_search_mode: non_empty(payload.get("web_search_mode")),
            tools_offered: opt_u32(payload, "tools_offered"),
            tool_calls,
            hops,
            via,
            cross_zone_fallback,
            decision: payload.get("decision").filter(|v| !v.is_null()).cloned(),
            billed_cost_usd,
            list_cost_usd,
            cache_saved_usd,
            estimated_cost_usd: billed_cost_usd,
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

struct CostTokenInput {
    input_tokens: u64,
    output_tokens: u64,
    reasoning_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    cache_write_1h_tokens: u64,
}

fn resolve_event_costs(
    payload: &Value,
    billing_mode: &str,
    tokens: CostTokenInput,
    cfg: &UsageSettings,
) -> (f64, f64, f64) {
    let CostTokenInput {
        input_tokens,
        output_tokens,
        reasoning_tokens,
        cache_read_tokens,
        cache_write_tokens,
        cache_write_1h_tokens,
    } = tokens;
    if let Some(cost_obj) = payload.get("cost").and_then(Value::as_object) {
        let billed = nonneg_f64(cost_obj.get("billed_usd")).unwrap_or(0.0);
        let list = nonneg_f64(cost_obj.get("list_usd")).unwrap_or(billed);
        let saved = nonneg_f64(cost_obj.get("cache_saved_usd")).unwrap_or(0.0);
        return (round_usd(billed), round_usd(list), round_usd(saved));
    }
    if let Some(direct) = nonneg_f64(payload.get("cost_usd")) {
        let list = nonneg_f64(payload.get("list_cost_usd")).unwrap_or(direct);
        let saved = nonneg_f64(payload.get("cache_saved_usd")).unwrap_or(0.0);
        return (round_usd(direct), round_usd(list), round_usd(saved));
    }
    if let Some(pricing) = payload.get("pricing").and_then(Value::as_object) {
        let tier = if input_tokens > 272_000 {
            pricing
                .get("over_272k")
                .or_else(|| pricing.get("context_over_272k"))
                .or_else(|| pricing.get("over_200k"))
                .or_else(|| pricing.get("context_over_200k"))
                .and_then(Value::as_object)
        } else if input_tokens > 200_000 {
            pricing
                .get("over_200k")
                .or_else(|| pricing.get("context_over_200k"))
                .and_then(Value::as_object)
        } else {
            None
        };
        let rate = |keys: &[&str]| -> Option<f64> {
            tier.and_then(|t| keys.iter().find_map(|k| nonneg_f64(t.get(*k))))
                .or_else(|| keys.iter().find_map(|k| nonneg_f64(pricing.get(*k))))
        };
        let in_rate = rate(&["input", "input_per_1m", "prompt"]).unwrap_or(0.0);
        let out_rate = rate(&["output", "output_per_1m", "completion"]).unwrap_or(0.0);
        let cr_rate = rate(&["cache_read", "cache_read_per_1m"]).unwrap_or(in_rate * 0.1);
        let cw_rate = rate(&["cache_write", "cache_write_per_1m"]).unwrap_or(in_rate * 1.25);
        let cw_1h_rate = rate(&[
            "cache_write_1h",
            "cache_write_1h_per_1m",
            "input_cache_write_1h",
        ])
        .unwrap_or(in_rate * 2.0);
        let rs_rate = rate(&["reasoning", "reasoning_per_1m"]).unwrap_or(out_rate);
        if in_rate > 0.0 || out_rate > 0.0 || cr_rate > 0.0 || cw_rate > 0.0 || cw_1h_rate > 0.0 {
            let cw_1h = cache_write_1h_tokens.min(cache_write_tokens);
            let cw_5m = cache_write_tokens.saturating_sub(cw_1h);
            let uncached_in = input_tokens
                .saturating_sub(cache_read_tokens)
                .saturating_sub(cache_write_tokens);
            let reason = reasoning_tokens.min(output_tokens);
            let non_reason_out = output_tokens.saturating_sub(reason);
            let list = (uncached_in as f64 * in_rate
                + cache_read_tokens as f64 * cr_rate
                + cw_5m as f64 * cw_rate
                + cw_1h as f64 * cw_1h_rate
                + non_reason_out as f64 * out_rate
                + reason as f64 * rs_rate)
                / 1_000_000.0;
            let saved = (cache_read_tokens as f64 * (in_rate - cr_rate).max(0.0)) / 1_000_000.0;
            let billed = if billing_mode.eq_ignore_ascii_case("payg") {
                list
            } else {
                0.0
            };
            return (round_usd(billed), round_usd(list), round_usd(saved));
        }
    }
    if cfg.default_input_per_1m > 0.0 || cfg.default_output_per_1m > 0.0 {
        let list = (input_tokens as f64 * cfg.default_input_per_1m
            + output_tokens as f64 * cfg.default_output_per_1m)
            / 1_000_000.0;
        let billed = if billing_mode.eq_ignore_ascii_case("payg") {
            list
        } else {
            0.0
        };
        return (round_usd(billed), round_usd(list), 0.0);
    }
    (0.0, 0.0, 0.0)
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TraceRing {
    pub items: Vec<UsageTraceRecord>,
}

impl TraceRing {
    pub fn from_json(v: &Value) -> Self {
        let items = v
            .get("items")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(UsageTraceRecord::from_json).collect())
            .unwrap_or_default();
        Self { items }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "items": self.items.iter().map(UsageTraceRecord::to_json).collect::<Vec<_>>(),
        })
    }

    pub fn push_or_replace(&mut self, rec: UsageTraceRecord, max_traces: usize) -> bool {
        self.upsert_with_delta(rec, max_traces).0
    }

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

    pub fn find(&self, request_id: &str) -> Option<&UsageTraceRecord> {
        self.items.iter().rev().find(|t| t.request_id == request_id)
    }

    pub fn valid_len(&self) -> usize {
        self.items
            .iter()
            .filter(|tr| !is_legacy_mcp_noise_trace(tr))
            .count()
    }
}
