use serde_json::Value;

pub const USAGE_STORAGE_KEY: &str = "usage-v2.json";
pub const TRACES_STORAGE_KEY: &str = "traces-v2.json";
pub const LEGACY_LEDGER_STORAGE_KEY: &str = "ledger-v1.json";
pub const LEGACY_TRACES_STORAGE_KEY: &str = "traces-v1.json";
pub const PREVIEW_INDEX_KEY: &str = "mem.preview_index";
pub const PREVIEW_KEY_PREFIX: &str = "mem.preview.";

pub const DEFAULT_RETENTION_DAYS: usize = 30;
pub const MAX_RETENTION_DAYS: usize = 90;
pub const DEFAULT_MAX_TRACES: usize = 500;
pub const MAX_TRACES_CAP: usize = 2_000;
pub const DEFAULT_MAX_PREVIEWS: usize = 10;
pub const MAX_PREVIEWS_CAP: usize = 32;
pub const MAX_BUCKETS: usize = 128;
pub const MAX_CELLS_PER_HOUR: usize = 96;
pub const MAX_HOUR_SAMPLES: usize = 32;
pub const MAX_KEY_LABELS: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub struct UsageSettings {
    pub retention_days: usize,
    pub max_traces: usize,
    pub capture_prompt_preview: bool,
    pub max_preview_entries: usize,
    pub default_input_per_1m: f64,
    pub default_output_per_1m: f64,
    pub model_prices: Vec<crate::pricing::ModelPriceRule>,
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
            model_prices: Vec::new(),
        }
    }
}

impl UsageSettings {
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
        out.model_prices = crate::pricing::parse_model_price_rules(v.get("model_prices"));
        out
    }
}

pub(crate) fn non_empty(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn nonneg_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n >= 0.0)
}

pub(crate) fn event_attr_opt(payload: &Value, field: &str) -> Option<String> {
    non_empty(payload.get(field)).or_else(|| {
        payload
            .get("attribution")
            .and_then(|a| non_empty(a.get(field)))
    })
}

pub(crate) fn event_attr_bool(payload: &Value, field: &str) -> bool {
    payload
        .get(field)
        .and_then(Value::as_bool)
        .or_else(|| {
            payload
                .get("attribution")
                .and_then(|a| a.get(field))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false)
}

pub(crate) fn normalize_bucket_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.chars().take(96).collect()
    }
}

pub fn round_usd(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else {
        (v * 1_000_000.0).round() / 1_000_000.0
    }
}

pub fn format_usd(v: f64) -> String {
    format!("${v:.4}")
}

pub(crate) fn filter_field(call: &Value, key: &str) -> Option<String> {
    let filter = call.get("filter").unwrap_or(call);
    non_empty(filter.get(key)).or_else(|| non_empty(call.get(key)))
}
