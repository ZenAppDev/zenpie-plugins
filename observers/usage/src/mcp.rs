use serde_json::Value;
use zenpie_plugins_kit::str_of;

use crate::settings::round_usd;
use crate::trace::UsageTraceRecord;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MergeDelta {
    pub newly_failed: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub latency_ms: u64,
    pub generation_ms: u64,
    pub billed_cost_usd: f64,
    pub list_cost_usd: f64,
    pub cache_saved_usd: f64,
}

impl MergeDelta {
    pub fn between(before: &UsageTraceRecord, after: &UsageTraceRecord) -> Self {
        Self {
            newly_failed: !before.is_error() && after.is_error(),
            input_tokens: after
                .input_tokens
                .unwrap_or(0)
                .saturating_sub(before.input_tokens.unwrap_or(0)),
            output_tokens: after
                .output_tokens
                .unwrap_or(0)
                .saturating_sub(before.output_tokens.unwrap_or(0)),
            reasoning_tokens: after
                .reasoning_tokens
                .unwrap_or(0)
                .saturating_sub(before.reasoning_tokens.unwrap_or(0)),
            cache_read_tokens: after
                .cache_read_tokens
                .unwrap_or(0)
                .saturating_sub(before.cache_read_tokens.unwrap_or(0)),
            cache_write_tokens: after
                .cache_write_tokens
                .unwrap_or(0)
                .saturating_sub(before.cache_write_tokens.unwrap_or(0)),
            cache_write_1h_tokens: after
                .cache_write_1h_tokens
                .unwrap_or(0)
                .saturating_sub(before.cache_write_1h_tokens.unwrap_or(0)),
            latency_ms: after.total_ms.saturating_sub(before.total_ms),
            generation_ms: after
                .generation_ms
                .unwrap_or(0)
                .saturating_sub(before.generation_ms.unwrap_or(0)),
            billed_cost_usd: round_usd(
                (after.effective_billed_cost() - before.effective_billed_cost()).max(0.0),
            ),
            list_cost_usd: round_usd(
                (after.effective_list_cost() - before.effective_list_cost()).max(0.0),
            ),
            cache_saved_usd: round_usd((after.cache_saved_usd - before.cache_saved_usd).max(0.0)),
        }
    }

    pub fn is_zero(&self) -> bool {
        !self.newly_failed
            && self.input_tokens == 0
            && self.output_tokens == 0
            && self.reasoning_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_write_tokens == 0
            && self.cache_write_1h_tokens == 0
            && self.latency_ms == 0
            && self.generation_ms == 0
            && self.billed_cost_usd <= 0.0
            && self.list_cost_usd <= 0.0
            && self.cache_saved_usd <= 0.0
    }
}

pub fn is_mcp_control_method(raw: &str) -> bool {
    let s = raw.trim();
    matches!(
        s,
        "initialize"
            | "ping"
            | "tools/list"
            | "resources/list"
            | "resources/templates/list"
            | "prompts/list"
            | "roots/list"
            | "logging/setLevel"
            | "completion/complete"
    ) || s.starts_with("notifications/")
}

pub fn is_mcp_noise_target(raw: &str) -> bool {
    let s = raw.trim();
    s.is_empty()
        || matches!(s, "—" | "–" | "-" | "tools/call" | "zenpie_find_tools")
        || is_mcp_control_method(s)
}

pub fn is_legacy_mcp_noise_trace(tr: &UsageTraceRecord) -> bool {
    if tr.kind != "mcp" {
        return false;
    }
    if tr.provider.as_deref().is_some_and(is_mcp_control_method) {
        return true;
    }
    let target = tr
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            tr.actual_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("");
    clean_mcp_tool_name(target).is_none()
}

pub(crate) fn clean_mcp_tool_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let cleaned = if let Some(rest) = trimmed.strip_prefix("tool:")
        && let Some((_plugin, tool_name)) = rest.split_once("::")
        && !tool_name.trim().is_empty()
    {
        tool_name.trim()
    } else {
        trimmed
    };
    (!is_mcp_noise_target(cleaned)).then(|| cleaned.to_string())
}

pub(crate) fn is_mcp_event(event_type: &str, payload: &Value) -> bool {
    event_type == "mcp.tool_called"
        || str_of(payload, "surface") == "mcp"
        || str_of(payload, "kind") == "mcp"
        || str_of(payload, "target_type") == "mcp"
}

pub(crate) fn has_mcp_control_hint(payload: &Value) -> bool {
    [
        payload.get("method"),
        payload.get("target_id"),
        payload.get("tool"),
        payload.get("model"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .any(is_mcp_control_method)
}

pub(crate) fn extract_mcp_tool_name(payload: &Value, hops: &[Value]) -> Option<String> {
    let target_type = str_of(payload, "target_type");
    if let Some(name) = [
        payload.get("tool"),
        payload.get("model"),
        payload.get("tool_name"),
        payload.get("tool_id"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(clean_mcp_tool_name)
    {
        return Some(name);
    }
    if target_type != "short_circuit"
        && let Some(name) = payload
            .get("target_id")
            .and_then(Value::as_str)
            .and_then(clean_mcp_tool_name)
    {
        return Some(name);
    }
    hops.iter().find_map(|h| {
        matches!(str_of(h, "target"), "tools" | "mcp" | "peer")
            .then(|| {
                h.get("model")
                    .and_then(Value::as_str)
                    .and_then(clean_mcp_tool_name)
            })
            .flatten()
    })
}

impl UsageTraceRecord {
    pub fn merge_from(&mut self, incoming: Self) {
        if self.instance_id.is_empty() && !incoming.instance_id.is_empty() {
            self.instance_id = incoming.instance_id;
        }
        if self.started_at_ms == 0
            || (incoming.started_at_ms > 0 && incoming.started_at_ms < self.started_at_ms)
        {
            self.started_at_ms = incoming.started_at_ms;
        }
        if incoming.kind == "mcp"
            || self.kind.is_empty()
            || (self.kind != "mcp" && !incoming.kind.is_empty())
        {
            self.kind = incoming.kind;
        }
        if !incoming.purpose.is_empty() && (self.purpose.is_empty() || self.purpose == "other") {
            self.purpose = incoming.purpose;
        }
        if let Some(v) = incoming.purpose_tag {
            self.purpose_tag = Some(v);
        }
        if let Some(v) = incoming.agent {
            self.agent = Some(v);
        }
        if let Some(v) = incoming.parent_agent {
            self.parent_agent = Some(v);
        }
        if let Some(v) = incoming.subagent {
            self.subagent = Some(v);
        }
        if let Some(v) = incoming.key_id {
            self.key_id = Some(v);
        }
        if let Some(v) = incoming.key_label {
            self.key_label = Some(v);
        }
        if let Some(v) = incoming.session_id {
            self.session_id = Some(v);
        }
        if let Some(v) = incoming.route_name {
            self.route_name = Some(v);
        }
        if let Some(v) = incoming.route_kind {
            self.route_kind = Some(v);
        }
        if self.kind == "mcp" {
            if let Some(v) = incoming.model.filter(|m| !is_mcp_noise_target(m)) {
                self.model = Some(v);
            }
            if let Some(v) = incoming.actual_model.filter(|m| !is_mcp_noise_target(m)) {
                self.actual_model = Some(v);
            }
            if let Some(v) = incoming.provider.filter(|p| !is_mcp_noise_target(p)) {
                self.provider = Some(v);
            }
            if let Some(v) = incoming.protocol {
                let keep_specific = self
                    .protocol
                    .as_deref()
                    .is_some_and(|cur| cur != "mcp" && v == "mcp");
                if !keep_specific {
                    self.protocol = Some(v);
                }
            }
        } else {
            if let Some(v) = incoming.model {
                self.model = Some(v);
            }
            if let Some(v) = incoming.actual_model {
                self.actual_model = Some(v);
            }
            if let Some(v) = incoming.provider {
                self.provider = Some(v);
            }
            if let Some(v) = incoming.protocol {
                self.protocol = Some(v);
            }
        }
        if let Some(v) = incoming.served_model {
            self.served_model = Some(v);
        }
        if let Some(v) = incoming.provider_plugin {
            self.provider_plugin = Some(v);
        }
        if let Some(v) = incoming.pool {
            self.pool = Some(v);
        }
        if !incoming.billing_mode.is_empty() && self.billing_mode.is_empty() {
            self.billing_mode = incoming.billing_mode;
        }
        self.has_images |= incoming.has_images;
        self.is_compact |= incoming.is_compact;
        if let Some(v) = incoming.upstream_protocol {
            self.upstream_protocol = Some(v);
        }
        self.translated |= incoming.translated;
        if !incoming.translation_warnings.is_empty() {
            self.translation_warnings = incoming.translation_warnings;
        }
        if incoming.status >= 400 || self.status == 0 || (self.status < 400 && incoming.status > 0)
        {
            self.status = incoming.status;
        }
        self.total_ms = self.total_ms.max(incoming.total_ms);
        if let Some(v) = incoming.ttft_ms {
            self.ttft_ms = Some(v);
        }
        if let Some(v) = incoming.first_text_ms {
            self.first_text_ms = Some(v);
        }
        if let Some(v) = incoming.generation_ms {
            self.generation_ms = Some(v);
        }
        if let Some(v) = incoming.input_tokens {
            self.input_tokens = Some(v);
        }
        if let Some(v) = incoming.output_tokens {
            self.output_tokens = Some(v);
        }
        if let Some(v) = incoming.reasoning_tokens {
            self.reasoning_tokens = Some(v);
        }
        self.reasoning_observed |= incoming.reasoning_observed;
        if let Some(v) = incoming.cache_read_tokens {
            self.cache_read_tokens = Some(v);
        }
        if let Some(v) = incoming.cache_write_tokens {
            self.cache_write_tokens = Some(v);
        }
        if let Some(v) = incoming.cache_write_1h_tokens {
            self.cache_write_1h_tokens = Some(v);
        }
        if let Some(v) = incoming.asked_effort {
            self.asked_effort = Some(v);
        }
        if let Some(v) = incoming.reasoning_effort {
            self.reasoning_effort = Some(v);
        }
        if let Some(v) = incoming.service_tier {
            self.service_tier = Some(v);
        }
        if let Some(v) = incoming.stop_reason {
            self.stop_reason = Some(v);
        }
        if let Some(v) = incoming.error_summary {
            self.error_summary = Some(v);
        }
        if let Some(v) = incoming.web_search_requests {
            self.web_search_requests = Some(v);
        }
        if let Some(v) = incoming.web_search_mode {
            self.web_search_mode = Some(v);
        }
        if let Some(v) = incoming.tools_offered {
            self.tools_offered = Some(v);
        }
        if !incoming.tool_calls.is_empty() {
            self.tool_calls = incoming.tool_calls;
        }
        if !incoming.hops.is_empty() {
            self.hops = incoming.hops;
        }
        if !incoming.via.is_empty() {
            self.via = incoming.via;
        }
        self.cross_zone_fallback |= incoming.cross_zone_fallback;
        if let Some(v) = incoming.decision {
            self.decision = Some(v);
        }
        if incoming.billed_cost_usd > self.billed_cost_usd {
            self.billed_cost_usd = incoming.billed_cost_usd;
        }
        if incoming.list_cost_usd > self.list_cost_usd {
            self.list_cost_usd = incoming.list_cost_usd;
        }
        if incoming.cache_saved_usd > self.cache_saved_usd {
            self.cache_saved_usd = incoming.cache_saved_usd;
        }
        self.estimated_cost_usd = self.effective_billed_cost();
        if let Some(v) = incoming.context_breakdown {
            self.context_breakdown = Some(v);
        }
    }
}
