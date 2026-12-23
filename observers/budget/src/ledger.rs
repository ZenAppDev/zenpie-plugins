use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::{str_of, utc_date_from_secs};

use crate::{
    BudgetSettings, MAX_BUCKETS, MAX_HOUR_BUCKETS, MAX_RECENT_MCP_IDS, MAX_RETENTION_DAYS,
    MAX_SCOPE_PER_HOUR, round_usd,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub reasoning_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bucket {
    pub requests: u64,
    pub failed_requests: u64,
    pub mcp_calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub reasoning_tokens: u64,
    pub estimated_cost_usd: f64,
}

impl Bucket {
    fn from_json(v: &Value) -> Self {
        Self {
            requests: v.get("requests").and_then(Value::as_u64).unwrap_or(0),
            failed_requests: v
                .get("failed_requests")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            mcp_calls: v.get("mcp_calls").and_then(Value::as_u64).unwrap_or(0),
            input_tokens: v.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: v.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
            cache_read_tokens: v
                .get("cache_read_tokens")
                .or_else(|| v.get("cached_tokens"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_write_tokens: v
                .get("cache_write_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_write_1h_tokens: v
                .get("cache_write_1h_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            reasoning_tokens: v
                .get("reasoning_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            estimated_cost_usd: nonneg_f64(v.get("estimated_cost_usd")).unwrap_or(0.0),
        }
    }

    fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(10);
        for (k, val) in [
            ("requests", self.requests),
            ("failed_requests", self.failed_requests),
            ("mcp_calls", self.mcp_calls),
            ("input_tokens", self.input_tokens),
            ("output_tokens", self.output_tokens),
            ("cache_read_tokens", self.cache_read_tokens),
            ("cache_write_tokens", self.cache_write_tokens),
            ("cache_write_1h_tokens", self.cache_write_1h_tokens),
            ("reasoning_tokens", self.reasoning_tokens),
        ] {
            obj.insert(k.into(), Value::from(val));
        }
        obj.insert(
            "estimated_cost_usd".into(),
            Value::from(round_usd(self.estimated_cost_usd)),
        );
        Value::Object(obj)
    }

    fn add_completed(&mut self, usage: TokenUsage, cost_usd: f64) {
        self.requests = self.requests.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(usage.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(usage.cache_write_tokens);
        self.cache_write_1h_tokens = self
            .cache_write_1h_tokens
            .saturating_add(usage.cache_write_1h_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(usage.reasoning_tokens);
        self.estimated_cost_usd += cost_usd;
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HourSpend {
    pub spend_usd: f64,
    pub by_agent: BTreeMap<String, f64>,
    pub by_provider: BTreeMap<String, f64>,
    pub by_model: BTreeMap<String, f64>,
    pub by_purpose: BTreeMap<String, f64>,
    pub by_key: BTreeMap<String, f64>,
}

impl HourSpend {
    fn from_json(v: &Value) -> Self {
        let parse_f64_map = |k: &str| -> BTreeMap<String, f64> {
            v.get(k)
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(name, val)| Some((name.clone(), nonneg_f64(Some(val))?)))
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            spend_usd: nonneg_f64(v.get("spend_usd")).unwrap_or(0.0),
            by_agent: parse_f64_map("by_agent"),
            by_provider: parse_f64_map("by_provider"),
            by_model: parse_f64_map("by_model"),
            by_purpose: parse_f64_map("by_purpose"),
            by_key: parse_f64_map("by_key"),
        }
    }

    fn to_json(&self) -> Value {
        let enc_map = |m: &BTreeMap<String, f64>| -> Value {
            let mut obj = Map::with_capacity(m.len());
            for (k, v) in m {
                obj.insert(k.clone(), Value::from(round_usd(*v)));
            }
            Value::Object(obj)
        };
        let mut obj = Map::with_capacity(6);
        obj.insert("spend_usd".into(), Value::from(round_usd(self.spend_usd)));
        obj.insert("by_agent".into(), enc_map(&self.by_agent));
        obj.insert("by_provider".into(), enc_map(&self.by_provider));
        obj.insert("by_model".into(), enc_map(&self.by_model));
        obj.insert("by_purpose".into(), enc_map(&self.by_purpose));
        obj.insert("by_key".into(), enc_map(&self.by_key));
        Value::Object(obj)
    }

    fn add_scope(map: &mut BTreeMap<String, f64>, key: &str, amount: f64) {
        if amount <= 0.0 || key.is_empty() {
            return;
        }
        if !map.contains_key(key) && map.len() >= MAX_SCOPE_PER_HOUR {
            *map.entry("(other)".to_string()).or_insert(0.0) += amount;
            return;
        }
        *map.entry(key.to_string()).or_insert(0.0) += amount;
    }

    fn record(
        &mut self,
        cost_usd: f64,
        agent: &str,
        provider: &str,
        model: &str,
        purpose: &str,
        key_id: &str,
    ) {
        if cost_usd <= 0.0 {
            return;
        }
        self.spend_usd += cost_usd;
        Self::add_scope(&mut self.by_agent, agent, cost_usd);
        Self::add_scope(&mut self.by_provider, provider, cost_usd);
        Self::add_scope(&mut self.by_model, model, cost_usd);
        Self::add_scope(&mut self.by_purpose, purpose, cost_usd);
        Self::add_scope(&mut self.by_key, key_id, cost_usd);
    }

    fn scope_spend(&self, scope: &str, target: &str) -> f64 {
        match scope {
            "global" => self.spend_usd,
            "agent" => lookup_ci(&self.by_agent, target),
            "provider" => lookup_ci(&self.by_provider, target),
            "model" => lookup_ci(&self.by_model, target),
            "purpose" => lookup_ci(&self.by_purpose, target),
            "key" => lookup_ci(&self.by_key, target),
            _ => 0.0,
        }
    }
}

fn lookup_ci(map: &BTreeMap<String, f64>, target: &str) -> f64 {
    if target.eq_ignore_ascii_case("all") || target == "*" {
        return map.values().sum();
    }
    if let Some(&v) = map.get(target) {
        return v;
    }
    map.iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(target))
        .map(|(_, v)| *v)
        .sum()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ledger {
    pub total: Bucket,
    pub daily: BTreeMap<String, Bucket>,
    pub hourly: BTreeMap<u64, HourSpend>,
    pub by_model: BTreeMap<String, Bucket>,
    pub by_agent: BTreeMap<String, Bucket>,
    pub recent_mcp_ids: Vec<String>,
    pub updated_at_ms: u64,
    pub last_day: String,
    pub last_alert_key: String,
    pub last_alert_status: String,
    pub last_alert_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BudgetAlert {
    pub dedup_key: String,
    pub period: &'static str,
    pub severity: &'static str,
    pub period_key: String,
    pub spend_usd: f64,
    pub budget_usd: f64,
}

impl BudgetAlert {
    pub fn to_webhook_payload(&self, ledger: &Ledger) -> Value {
        json!({
            "source": "observer-budget",
            "event": "budget.threshold_crossed",
            "period": self.period,
            "period_key": self.period_key,
            "severity": self.severity,
            "estimated_spend_usd": round_usd(self.spend_usd),
            "budget_usd": round_usd(self.budget_usd),
            "ratio": if self.budget_usd > 0.0 {
                (self.spend_usd / self.budget_usd * 1000.0).round() / 1000.0
            } else {
                0.0
            },
            "total_requests": ledger.total.requests,
            "total_tokens": ledger.total.input_tokens.saturating_add(ledger.total.output_tokens),
        })
    }
}

impl Ledger {
    pub fn from_json(v: &Value) -> Self {
        let Some(obj) = v.as_object() else {
            return Self::default();
        };
        let parse_map = |name: &str| -> BTreeMap<String, Bucket> {
            obj.get(name)
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .map(|(k, val)| (k.clone(), Bucket::from_json(val)))
                        .collect()
                })
                .unwrap_or_default()
        };
        let hourly = obj
            .get("hourly")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, val)| {
                        Some((k.parse::<u64>().ok()?, HourSpend::from_json(val)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let recent_mcp_ids = obj
            .get("recent_mcp_ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            total: obj.get("total").map(Bucket::from_json).unwrap_or_default(),
            daily: parse_map("daily"),
            hourly,
            by_model: parse_map("by_model"),
            by_agent: parse_map("by_agent"),
            recent_mcp_ids,
            updated_at_ms: obj
                .get("updated_at_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            last_day: str_of(v, "last_day").to_string(),
            last_alert_key: str_of(v, "last_alert_key").to_string(),
            last_alert_status: str_of(v, "last_alert_status").to_string(),
            last_alert_error: v
                .get("last_alert_error")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }

    pub fn to_json(&self) -> Value {
        let map_json = |m: &BTreeMap<String, Bucket>| -> Value {
            let mut out = Map::with_capacity(m.len());
            for (k, b) in m {
                out.insert(k.clone(), b.to_json());
            }
            Value::Object(out)
        };
        let mut hourly_obj = Map::with_capacity(self.hourly.len());
        for (h, spend) in &self.hourly {
            hourly_obj.insert(h.to_string(), spend.to_json());
        }
        let mut obj = Map::with_capacity(12);
        obj.insert("schema_version".into(), Value::from(2));
        obj.insert("total".into(), self.total.to_json());
        obj.insert("daily".into(), map_json(&self.daily));
        obj.insert("hourly".into(), Value::Object(hourly_obj));
        obj.insert("by_model".into(), map_json(&self.by_model));
        obj.insert("by_agent".into(), map_json(&self.by_agent));
        obj.insert(
            "recent_mcp_ids".into(),
            Value::Array(
                self.recent_mcp_ids
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        obj.insert("updated_at_ms".into(), Value::from(self.updated_at_ms));
        obj.insert("last_day".into(), Value::String(self.last_day.clone()));
        obj.insert(
            "last_alert_key".into(),
            Value::String(self.last_alert_key.clone()),
        );
        obj.insert(
            "last_alert_status".into(),
            Value::String(self.last_alert_status.clone()),
        );
        obj.insert(
            "last_alert_error".into(),
            self.last_alert_error
                .as_ref()
                .map_or(Value::Null, |s| Value::String(s.clone())),
        );
        Value::Object(obj)
    }

    pub fn apply_event(
        &mut self,
        event_type: &str,
        payload: &Value,
        cfg: &BudgetSettings,
    ) -> Option<BudgetAlert> {
        let is_mcp = is_mcp_event(event_type, payload);
        if is_mcp && is_mcp_noise_event(payload) {
            return None;
        }
        let req_id = str_of(payload, "request_id").trim();
        if is_mcp
            && event_type == "request.completed"
            && !req_id.is_empty()
            && (self.recent_mcp_ids.iter().any(|id| id == req_id) || is_nameless_mcp_call(payload))
        {
            return None;
        }

        let ts_ms = event_timestamp_ms(payload);
        if ts_ms > self.updated_at_ms {
            self.updated_at_ms = ts_ms;
        }
        let day = day_from_ms(ts_ms);
        if day > self.last_day {
            self.last_day = day.clone();
        }
        let hour = ts_ms / 3_600_000;

        match event_type {
            "request.completed" => {
                let model = resolve_event_model(payload);
                let agent = resolve_event_agent(payload);
                let provider = normalize_label(event_attr_str(payload, "provider"), "unknown");
                let purpose = normalize_label(event_attr_str(payload, "purpose"), "chat");
                let key_id = event_attr_str(payload, "key_id").trim();
                let usage = extract_usage(payload);
                let cost = resolve_event_cost(payload, &model, usage, cfg);
                self.total.add_completed(usage, cost);
                self.daily
                    .entry(day.clone())
                    .or_default()
                    .add_completed(usage, cost);
                if ts_ms > 0 && cost > 0.0 {
                    self.hourly
                        .entry(hour)
                        .or_default()
                        .record(cost, &agent, &provider, &model, &purpose, key_id);
                }
                upsert_bucket(&mut self.by_model, &model).add_completed(usage, cost);
                upsert_bucket(&mut self.by_agent, &agent).add_completed(usage, cost);
                self.prune(cfg.retention_days);
                self.check_alert(&day, cfg)
            }
            "request.failed" => {
                let model = resolve_event_model(payload);
                let agent = resolve_event_agent(payload);
                self.total.failed_requests = self.total.failed_requests.saturating_add(1);
                let d = self.daily.entry(day).or_default();
                d.failed_requests = d.failed_requests.saturating_add(1);
                upsert_bucket(&mut self.by_model, &model).failed_requests += 1;
                upsert_bucket(&mut self.by_agent, &agent).failed_requests += 1;
                self.prune(cfg.retention_days);
                None
            }
            "mcp.tool_called" => {
                if !req_id.is_empty() {
                    if self.recent_mcp_ids.iter().any(|id| id == req_id) {
                        return None;
                    }
                    self.recent_mcp_ids.push(req_id.to_string());
                    if self.recent_mcp_ids.len() > MAX_RECENT_MCP_IDS {
                        self.recent_mcp_ids.remove(0);
                    }
                }
                let agent = resolve_event_agent(payload);
                let provider = normalize_label(event_attr_str(payload, "provider"), "mcp");
                let model = resolve_event_model(payload);
                let key_id = event_attr_str(payload, "key_id").trim();
                let usage = extract_usage(payload);
                let cost = resolve_event_cost(payload, &model, usage, cfg);
                self.total.mcp_calls = self.total.mcp_calls.saturating_add(1);
                self.total.input_tokens =
                    self.total.input_tokens.saturating_add(usage.input_tokens);
                self.total.output_tokens =
                    self.total.output_tokens.saturating_add(usage.output_tokens);
                self.total.estimated_cost_usd += cost;
                let d = self.daily.entry(day.clone()).or_default();
                d.mcp_calls = d.mcp_calls.saturating_add(1);
                d.estimated_cost_usd += cost;
                if ts_ms > 0 && cost > 0.0 {
                    self.hourly
                        .entry(hour)
                        .or_default()
                        .record(cost, &agent, &provider, &model, "mcp_tool", key_id);
                }
                let ab = upsert_bucket(&mut self.by_agent, &agent);
                ab.mcp_calls = ab.mcp_calls.saturating_add(1);
                ab.estimated_cost_usd += cost;
                self.prune(cfg.retention_days);
                if cost > 0.0 {
                    self.check_alert(&day, cfg)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn prune(&mut self, retention_days: usize) {
        let keep_days = retention_days.clamp(1, MAX_RETENTION_DAYS);
        while self.daily.len() > keep_days {
            if let Some(oldest) = self.daily.keys().next().cloned() {
                self.daily.remove(&oldest);
            } else {
                break;
            }
        }
        let max_hours = (keep_days * 24).min(MAX_HOUR_BUCKETS);
        if let Some(&newest) = self.hourly.keys().next_back() {
            let min_hour = newest.saturating_sub(max_hours as u64);
            self.hourly.retain(|&h, _| h >= min_hour);
        }
        while self.hourly.len() > max_hours {
            if let Some(&oldest) = self.hourly.keys().next() {
                self.hourly.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn active_day_spend(&self) -> (String, f64) {
        if let Some((day, bucket)) = self.daily.iter().next_back() {
            (day.clone(), bucket.estimated_cost_usd)
        } else {
            (String::new(), 0.0)
        }
    }

    pub fn month_spend(&self, month_prefix: &str) -> f64 {
        if month_prefix.is_empty() {
            return 0.0;
        }
        self.daily
            .iter()
            .filter(|(day, _)| day.starts_with(month_prefix))
            .map(|(_, b)| b.estimated_cost_usd)
            .sum()
    }

    pub fn spend_for_window(
        &self,
        now_ms: u64,
        tz_offset_mins: i32,
        period: &str,
        scope: &str,
        target: &str,
    ) -> f64 {
        let eff_now_ms = if now_ms > 0 {
            now_ms
        } else {
            self.updated_at_ms
        };
        if !self.hourly.is_empty() && eff_now_ms > 0 {
            let ref_day = local_day_from_ms(eff_now_ms, tz_offset_mins);
            let ref_month = ref_day.get(..7).unwrap_or("");
            return self
                .hourly
                .iter()
                .filter(|(hour, _)| {
                    let h_day = local_day_from_secs(**hour * 3_600, tz_offset_mins);
                    match period {
                        "daily" => h_day == ref_day,
                        "monthly" => h_day.starts_with(ref_month),
                        _ => false,
                    }
                })
                .map(|(_, hs)| hs.scope_spend(scope, target))
                .sum();
        }
        if scope != "global" {
            return 0.0;
        }
        let ref_day = if eff_now_ms > 0 {
            local_day_from_ms(eff_now_ms, tz_offset_mins)
        } else {
            self.last_day.clone()
        };
        match period {
            "daily" => self
                .daily
                .get(&ref_day)
                .map_or(0.0, |b| b.estimated_cost_usd),
            "monthly" => self.month_spend(ref_day.get(..7).unwrap_or("")),
            _ => 0.0,
        }
    }

    fn check_alert(&self, day: &str, cfg: &BudgetSettings) -> Option<BudgetAlert> {
        let day_spend = self.daily.get(day).map_or(0.0, |b| b.estimated_cost_usd);
        let month_key = day.get(..7).unwrap_or(day);
        let month_spend = self.month_spend(month_key);

        let candidates = [
            (
                "daily",
                day.to_string(),
                day_spend,
                cfg.daily_budget_usd,
                "exceeded",
                1.0,
            ),
            (
                "monthly",
                month_key.to_string(),
                month_spend,
                cfg.monthly_budget_usd,
                "exceeded",
                1.0,
            ),
            (
                "daily",
                day.to_string(),
                day_spend,
                cfg.daily_budget_usd,
                "warn",
                cfg.warn_ratio,
            ),
            (
                "monthly",
                month_key.to_string(),
                month_spend,
                cfg.monthly_budget_usd,
                "warn",
                cfg.warn_ratio,
            ),
        ];

        for (period, period_key, spend, budget, severity, ratio) in candidates {
            if budget > 0.0 && spend >= budget * ratio {
                let dedup_key = format!("{period}:{period_key}:{severity}");
                if self.last_alert_key == dedup_key {
                    return None;
                }
                return Some(BudgetAlert {
                    dedup_key,
                    period,
                    severity,
                    period_key,
                    spend_usd: spend,
                    budget_usd: budget,
                });
            }
        }
        None
    }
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

fn resolve_event_model(payload: &Value) -> String {
    let actual = event_attr_str(payload, "actual_model").trim();
    if !actual.is_empty() {
        return normalize_label(actual, "unknown");
    }
    let model = event_attr_str(payload, "model").trim();
    if !model.is_empty() {
        return normalize_label(model, "unknown");
    }
    normalize_label(str_of(payload, "tool"), "unknown")
}

fn resolve_event_agent(payload: &Value) -> String {
    let agent = event_attr_str(payload, "agent_id").trim();
    if !agent.is_empty() {
        return normalize_label(agent, "direct");
    }
    normalize_label(str_of(payload, "agent"), "direct")
}

fn extract_usage(payload: &Value) -> TokenUsage {
    let u = payload.get("usage").unwrap_or(&Value::Null);
    let pick = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| u.get(*k).and_then(Value::as_u64))
            .unwrap_or(0)
    };
    TokenUsage {
        input_tokens: pick(&["input_tokens", "prompt_tokens"]),
        output_tokens: pick(&["output_tokens", "completion_tokens"]),
        cache_read_tokens: pick(&[
            "cache_read_tokens",
            "cached_tokens",
            "cache_read_input_tokens",
        ]),
        cache_write_tokens: pick(&["cache_write_tokens", "cache_creation_input_tokens"]),
        cache_write_1h_tokens: pick(&["cache_write_1h_tokens"]),
        reasoning_tokens: pick(&["reasoning_tokens"]),
    }
}

fn is_mcp_control_method(raw: &str) -> bool {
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
            | "zenpie_find_tools"
    ) || s.starts_with("notifications/")
}

fn is_mcp_event(event_type: &str, payload: &Value) -> bool {
    event_type == "mcp.tool_called"
        || str_of(payload, "surface") == "mcp"
        || str_of(payload, "target_type") == "mcp"
}

fn is_mcp_noise_event(payload: &Value) -> bool {
    [
        payload.get("method"),
        payload.get("target_id"),
        payload.get("tool"),
        payload.get("tool_id"),
        payload.get("model"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .any(|raw| {
        let cleaned = raw
            .trim()
            .strip_prefix("tool:")
            .and_then(|r| r.split_once("::").map(|(_, name)| name))
            .unwrap_or(raw.trim());
        is_mcp_control_method(cleaned)
    })
}

fn is_nameless_mcp_call(payload: &Value) -> bool {
    let target = str_of(payload, "target_id").trim();
    let tool = str_of(payload, "tool").trim();
    let tool_id = str_of(payload, "tool_id").trim();
    let model = str_of(payload, "model").trim();
    tool.is_empty()
        && tool_id.is_empty()
        && model.is_empty()
        && (target.is_empty() || target == "tools/call")
}

fn upsert_bucket<'a>(map: &'a mut BTreeMap<String, Bucket>, key: &str) -> &'a mut Bucket {
    if !map.contains_key(key) && map.len() >= MAX_BUCKETS {
        return map.entry("(other)".to_string()).or_default();
    }
    map.entry(key.to_string()).or_default()
}

fn normalize_label(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(96).collect()
    }
}

fn event_timestamp_ms(payload: &Value) -> u64 {
    payload
        .get("started_at_ms")
        .or_else(|| payload.get("timestamp_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn day_from_ms(ts_ms: u64) -> String {
    if ts_ms == 0 {
        "1970-01-01".to_string()
    } else {
        utc_date_from_secs((ts_ms / 1_000) as i64)
    }
}

fn local_day_from_secs(unix_secs: u64, tz_offset_mins: i32) -> String {
    let shifted = (unix_secs as i64).saturating_add(i64::from(tz_offset_mins) * 60);
    utc_date_from_secs(shifted)
}

fn local_day_from_ms(ts_ms: u64, tz_offset_mins: i32) -> String {
    local_day_from_secs(ts_ms / 1_000, tz_offset_mins)
}

fn nonneg_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0)
}

fn normalize_budget_billing_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "subscription" | "coding" | "coding_plan" | "design_plan" | "token_plan" | "agent_plan"
        | "step_plan" | "builder" | "personal" | "nexus" | "plan" | "pro" | "plus" | "team"
        | "enterprise" | "oauth" => "subscription",
        "free" | "free_tier" => "free",
        "local" | "ollama" | "self_hosted" => "local",
        _ => "payg",
    }
}

fn resolve_event_cost(
    payload: &Value,
    model: &str,
    usage: TokenUsage,
    cfg: &BudgetSettings,
) -> f64 {
    if let Some(cost_obj) = payload.get("cost").and_then(Value::as_object) {
        let raw_mode = cost_obj
            .get("billing_mode")
            .and_then(Value::as_str)
            .unwrap_or_else(|| event_attr_str(payload, "billing_mode"));
        let billing_mode = normalize_budget_billing_mode(raw_mode);
        let has_pricing = payload
            .get("has_pricing")
            .or_else(|| cost_obj.get("has_pricing"))
            .and_then(Value::as_bool);
        if billing_mode == "local" || billing_mode == "free" {
            return 0.0;
        }
        if billing_mode == "subscription" {
            if cfg.include_subscription_list_cost
                && let Some(list_usd) = nonneg_f64(cost_obj.get("list_usd"))
                && (has_pricing == Some(true) || list_usd > 0.0)
            {
                return list_usd;
            }
            return 0.0;
        }
        let billed_usd = nonneg_f64(cost_obj.get("billed_usd"));
        let usable = has_pricing == Some(true)
            || (has_pricing.is_none() && billed_usd.is_some_and(|v| v > 0.0));
        if usable && let Some(billed) = billed_usd {
            return billed;
        }
    }
    if let Some(explicit) = nonneg_f64(payload.get("cost_usd")).filter(|v| *v > 0.0) {
        return explicit;
    }
    if let Some(pricing) = payload.get("pricing").and_then(Value::as_object) {
        let tier = if usage.input_tokens > 272_000 {
            pricing
                .get("over_272k")
                .or_else(|| pricing.get("context_over_272k"))
                .or_else(|| pricing.get("over_200k"))
                .or_else(|| pricing.get("context_over_200k"))
                .and_then(Value::as_object)
        } else if usage.input_tokens > 200_000 {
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
        let r_in = rate(&["input", "input_per_1m", "prompt"]);
        let r_out = rate(&["output", "output_per_1m", "completion"]);
        let r_cache_r = rate(&["cache_read", "cache_read_per_1m"]);
        let r_cache_w = rate(&["cache_write", "cache_write_per_1m"]);
        let r_cache_w_1h = rate(&[
            "cache_write_1h",
            "cache_write_1h_per_1m",
            "input_cache_write_1h",
        ]);
        let r_reason = rate(&["reasoning", "reasoning_per_1m"]);
        if r_in.is_some()
            || r_out.is_some()
            || r_cache_r.is_some()
            || r_cache_w.is_some()
            || r_cache_w_1h.is_some()
            || r_reason.is_some()
        {
            let in_rate = r_in.unwrap_or(0.0);
            let out_rate = r_out.unwrap_or(0.0);
            let cr_rate = r_cache_r.unwrap_or(in_rate * 0.1);
            let cw_rate = r_cache_w.unwrap_or(in_rate * 1.25);
            let cw_1h_rate = r_cache_w_1h.unwrap_or(in_rate * 2.0);
            let rs_rate = r_reason.unwrap_or(out_rate);

            let cache_w_1h = usage.cache_write_1h_tokens.min(usage.cache_write_tokens);
            let cache_w_5m = usage.cache_write_tokens.saturating_sub(cache_w_1h);
            let cache_total = usage
                .cache_read_tokens
                .saturating_add(usage.cache_write_tokens);
            let uncached_in = usage.input_tokens.saturating_sub(cache_total);
            let reason = usage.reasoning_tokens.min(usage.output_tokens);
            let visible_out = usage.output_tokens.saturating_sub(reason);

            let total = uncached_in as f64 * in_rate
                + usage.cache_read_tokens as f64 * cr_rate
                + cache_w_5m as f64 * cw_rate
                + cache_w_1h as f64 * cw_1h_rate
                + visible_out as f64 * out_rate
                + reason as f64 * rs_rate;
            return total / 1_000_000.0;
        }
    }
    cfg.estimate_cost(model, usage.input_tokens, usage.output_tokens)
}
