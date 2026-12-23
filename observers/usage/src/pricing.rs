//! 本地模型单价规则与费用估算：支持 provider/model 通配规则、阶梯阈值与缓存/推理单价拆分。

use serde_json::Value;

use crate::settings::{nonneg_f64, round_usd};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostTokenInput {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_1h_tokens: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct FlatRates {
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    cache_write_1h: Option<f64>,
    reasoning: Option<f64>,
}

impl FlatRates {
    fn from_object(obj: &Value) -> Self {
        Self {
            input: nonneg_f64(obj.get("input")).or_else(|| nonneg_f64(obj.get("input_per_1m"))),
            output: nonneg_f64(obj.get("output")).or_else(|| nonneg_f64(obj.get("output_per_1m"))),
            cache_read: nonneg_f64(obj.get("cache_read")),
            cache_write: nonneg_f64(obj.get("cache_write")),
            cache_write_1h: nonneg_f64(obj.get("cache_write_1h")),
            reasoning: nonneg_f64(obj.get("reasoning")),
        }
    }

    fn from_array(arr: &[Value]) -> Self {
        Self {
            input: nonneg_f64(arr.first()),
            output: nonneg_f64(arr.get(1)),
            cache_read: nonneg_f64(arr.get(2)),
            cache_write: nonneg_f64(arr.get(3)),
            cache_write_1h: nonneg_f64(arr.get(4)),
            reasoning: None,
        }
    }

    fn from_value(v: &Value) -> Self {
        match v {
            Value::Object(_) => Self::from_object(v),
            Value::Array(arr) => Self::from_array(arr),
            _ => Self::default(),
        }
    }

    fn merge_missing(&mut self, over: &Self) {
        self.input = self.input.or(over.input);
        self.output = self.output.or(over.output);
        self.cache_read = self.cache_read.or(over.cache_read);
        self.cache_write = self.cache_write.or(over.cache_write);
        self.cache_write_1h = self.cache_write_1h.or(over.cache_write_1h);
        self.reasoning = self.reasoning.or(over.reasoning);
    }

    fn compute(&self, billing_mode: &str, model_id: &str, t: &CostTokenInput) -> (f64, f64) {
        let r_in = self.input.unwrap_or(0.0);
        let r_out = self.output.unwrap_or(0.0);
        let r_cr = self.cache_read.unwrap_or(r_in);
        let r_cw = self.cache_write.unwrap_or(r_in);
        let r_cw_1h =
            self.cache_write_1h
                .unwrap_or(if model_id.to_ascii_lowercase().contains("claude-") {
                    r_in * 2.0
                } else {
                    r_cw
                });
        let r_reason = self.reasoning.unwrap_or(r_out);

        let total_cw = t.cache_write_tokens.max(t.cache_write_1h_tokens);
        let cache_sum = t.cache_read_tokens.saturating_add(total_cw);
        let cw_1h = t.cache_write_1h_tokens.min(total_cw);
        let cw_5m = total_cw.saturating_sub(cw_1h);
        let uncached_in = t.input_tokens.saturating_sub(cache_sum);
        let reason = t.reasoning_tokens.min(t.output_tokens);
        let visible_out = t.output_tokens.saturating_sub(reason);

        let list = (uncached_in as f64 * r_in
            + visible_out as f64 * r_out
            + t.cache_read_tokens as f64 * r_cr
            + cw_5m as f64 * r_cw
            + cw_1h as f64 * r_cw_1h
            + reason as f64 * r_reason)
            / 1_000_000.0;
        let list = round_usd(list);
        let billed = if billing_mode.eq_ignore_ascii_case("payg") {
            list
        } else {
            0.0
        };
        (billed, list)
    }
}

struct RateSet {
    base: FlatRates,
    tiers: Vec<(u64, FlatRates)>,
}

impl RateSet {
    fn from_pricing(v: &Value) -> Self {
        let mut tiers: Vec<(u64, FlatRates)> = Vec::new();
        for key in ["over_200k", "context_over_200k"] {
            if let Some(t) = v.get(key) {
                tiers.push((200_000, FlatRates::from_value(t)));
            }
        }
        for key in ["over_272k", "context_over_272k"] {
            if let Some(t) = v.get(key) {
                tiers.push((272_000, FlatRates::from_value(t)));
            }
        }
        if let Some(arr) = v.get("tiers").and_then(Value::as_array) {
            for item in arr {
                let above = item
                    .get("above")
                    .or_else(|| item.get("above_tokens"))
                    .or_else(|| item.get("context_above"))
                    .and_then(Value::as_u64)
                    .unwrap_or(200_000);
                tiers.push((above, FlatRates::from_value(item)));
            }
        }
        tiers.sort_by_key(|(above, _)| *above);
        Self {
            base: FlatRates::from_object(v),
            tiers,
        }
    }

    fn has_rate(&self) -> bool {
        self.base.input.is_some() || self.base.output.is_some()
    }

    fn resolve(&self, t: &CostTokenInput) -> FlatRates {
        let mut out = self.base;
        let prompt = t.input_tokens.max(
            t.cache_read_tokens
                .saturating_add(t.cache_write_tokens.max(t.cache_write_1h_tokens)),
        );
        for (above, tier) in &self.tiers {
            if prompt > *above {
                let mut next = *tier;
                next.merge_missing(&out);
                out = next;
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelPriceRule {
    prov_filter: Option<String>,
    model_pat: String,
    rates: FlatRates,
    rank: u32,
}

impl ModelPriceRule {
    fn from_parts(raw: &str, value: &Value) -> Option<Self> {
        let raw = raw.trim().to_ascii_lowercase();
        if raw.is_empty() || value.is_null() {
            return None;
        }
        let rates = FlatRates::from_value(value);
        if rates.input.is_none() && rates.output.is_none() {
            return None;
        }
        let (prov_filter, model_pat) = match raw.split_once("/") {
            Some((p, m)) if !p.is_empty() && !m.is_empty() && p != "*" => {
                (Some(p.to_string()), m.to_string())
            }
            Some((_, m)) if !m.is_empty() => (None, m.to_string()),
            _ if !raw.contains("/") => (None, raw.clone()),
            _ => return None,
        };
        let exact_model = !model_pat.contains("*");
        let base_rank = match (&prov_filter, exact_model, model_pat.as_str()) {
            (Some(_), true, _) => 3_000_000,
            (Some(_), false, m) if m != "*" => 2_500_000,
            (None, true, _) => 2_000_000,
            (Some(_), _, "*") => 500_000,
            (None, false, _) => 1_000_000,
            _ => 0,
        };
        Some(Self {
            prov_filter,
            model_pat: model_pat.clone(),
            rates,
            rank: base_rank + (model_pat.len().min(10_000) as u32),
        })
    }

    fn matches(&self, prov_l: &str, full_l: &str, bare_l: &str) -> bool {
        if let Some(want_p) = &self.prov_filter
            && want_p != prov_l
        {
            return false;
        }
        if self.model_pat == "*" {
            return true;
        }
        if let Some(prefix) = self.model_pat.strip_suffix("*") {
            return full_l.starts_with(prefix) || bare_l.starts_with(prefix);
        }
        full_l == self.model_pat || bare_l == self.model_pat
    }
}

pub fn parse_model_price_rules(raw: Option<&Value>) -> Vec<ModelPriceRule> {
    let owned;
    let Some(v) = raw else {
        return Vec::new();
    };
    let v = if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(parsed) = serde_json::from_slice::<Value>(trimmed.as_bytes()) else {
            return Vec::new();
        };
        owned = parsed;
        &owned
    } else {
        v
    };
    let mut out: Vec<ModelPriceRule> = match v {
        Value::Object(map) => map
            .iter()
            .filter_map(|(k, val)| ModelPriceRule::from_parts(k, val))
            .collect(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                let key = item
                    .get("model")
                    .or_else(|| item.get("pattern"))
                    .and_then(Value::as_str)?;
                ModelPriceRule::from_parts(key, item)
            })
            .collect(),
        _ => Vec::new(),
    };
    out.sort_by_key(|r| std::cmp::Reverse(r.rank));
    out
}

fn find_rule<'a>(
    rules: &'a [ModelPriceRule],
    provider: &str,
    model_id: &str,
) -> Option<&'a ModelPriceRule> {
    if rules.is_empty() || model_id.trim().is_empty() {
        return None;
    }
    let prov_l = provider.trim().to_ascii_lowercase();
    let full = model_id.trim().to_ascii_lowercase();
    let bare = full.rsplit("/").next().unwrap_or(&full);
    rules.iter().find(|r| r.matches(&prov_l, &full, bare))
}

pub struct CostResolution {
    pub billed: f64,
    pub list: f64,
    pub cache_saved: f64,
    pub known_price: bool,
}

fn rate_resolution(
    base: FlatRates,
    billing_mode: &str,
    model_id: &str,
    t: &CostTokenInput,
) -> CostResolution {
    let r_cr = base.cache_read.unwrap_or(base.input.unwrap_or(0.0));
    let saved =
        (t.cache_read_tokens as f64 * (base.input.unwrap_or(0.0) - r_cr).max(0.0)) / 1_000_000.0;
    let (billed, list) = base.compute(billing_mode, model_id, t);
    CostResolution {
        billed,
        list,
        cache_saved: round_usd(saved),
        known_price: true,
    }
}

pub struct FallbackPricing<'a> {
    pub rules: &'a [ModelPriceRule],
    pub default_input_per_1m: f64,
    pub default_output_per_1m: f64,
}

fn matches_any_ci(s: &str, list: &[&str]) -> bool {
    list.iter().any(|item| s.eq_ignore_ascii_case(item))
}

const SUB_MODES: &[&str] = &[
    "subscription",
    "coding",
    "coding_plan",
    "coding-plan",
    "design_plan",
    "design-plan",
    "token_plan",
    "token-plan",
    "agent_plan",
    "agent-plan",
    "step_plan",
    "step-plan",
    "builder",
    "personal",
    "nexus",
    "plan",
    "pro",
    "plus",
    "team",
    "enterprise",
    "oauth",
];

const FREE_MODES: &[&str] = &["free", "free_tier", "free-tier"];
const LOCAL_MODES: &[&str] = &["local", "ollama", "self_hosted", "self-hosted"];
const SUB_PROVIDERS: &[&str] = &[
    "kimi-code-cn",
    "kimi-code-global",
    "glm-bigmodel-coding",
    "glm-zai-coding",
    "zenmux-builder",
    "baidu-qianfan-personal",
    "stepfun-plan-cn",
    "stepfun-plan-global",
    "volcengine-agent",
    "fireworks-nexus",
];

pub fn normalize_billing_mode(raw: &str) -> &'static str {
    let s = raw.trim();
    if matches_any_ci(s, SUB_MODES) {
        "subscription"
    } else if matches_any_ci(s, FREE_MODES) {
        "free"
    } else if matches_any_ci(s, LOCAL_MODES) {
        "local"
    } else {
        "payg"
    }
}

pub fn reconcile_billing_mode(provider: &str, kind: &str, current: &str) -> String {
    let norm = normalize_billing_mode(current);
    if norm != "payg" {
        return norm.to_string();
    }
    let prov = provider.trim();
    if matches_any_ci(prov, SUB_PROVIDERS) {
        return "subscription".to_string();
    }
    if prov.eq_ignore_ascii_case("ollama") {
        return "local".to_string();
    }
    if kind == "mcp" && (prov.is_empty() || prov.eq_ignore_ascii_case("mcp")) {
        return "free".to_string();
    }
    "payg".to_string()
}

pub fn resolve_event_costs(
    payload: &Value,
    billing_mode: &str,
    provider: &str,
    model_candidates: &[String],
    token_in: &CostTokenInput,
    fallback: &FallbackPricing<'_>,
) -> CostResolution {
    for name in model_candidates {
        if let Some(rule) = find_rule(fallback.rules, provider, name) {
            return rate_resolution(rule.rates, billing_mode, name, token_in);
        }
    }
    let is_payg = billing_mode.eq_ignore_ascii_case("payg");
    let cost_obj = payload.get("cost").filter(|c| c.is_object());
    let has_pricing_flag = payload
        .get("has_pricing")
        .or_else(|| cost_obj.and_then(|c| c.get("has_pricing")))
        .and_then(Value::as_bool);
    if let Some(cost_obj) = cost_obj {
        let billed_raw = nonneg_f64(cost_obj.get("billed_usd")).unwrap_or(0.0);
        let list = nonneg_f64(cost_obj.get("list_usd")).unwrap_or(0.0);
        let saved = nonneg_f64(cost_obj.get("cache_saved_usd")).unwrap_or(0.0);
        let usable = has_pricing_flag == Some(true)
            || billing_mode.eq_ignore_ascii_case("local")
            || (has_pricing_flag.is_none() && (billed_raw > 0.0 || list > 0.0 || saved > 0.0));
        if usable {
            return CostResolution {
                billed: if is_payg { billed_raw } else { 0.0 },
                list: if list > 0.0 { list } else { billed_raw },
                cache_saved: saved,
                known_price: true,
            };
        }
    }
    if let Some(direct) = nonneg_f64(payload.get("cost_usd")).filter(|v| *v > 0.0) {
        return CostResolution {
            billed: if is_payg { direct } else { 0.0 },
            list: direct,
            cache_saved: 0.0,
            known_price: true,
        };
    }
    if let Some(pr) = payload.get("pricing") {
        let rs = RateSet::from_pricing(pr);
        if rs.has_rate() {
            return rate_resolution(
                rs.resolve(token_in),
                billing_mode,
                model_candidates.first().map(String::as_str).unwrap_or(""),
                token_in,
            );
        }
    }
    if fallback.default_input_per_1m > 0.0 || fallback.default_output_per_1m > 0.0 {
        let base = FlatRates {
            input: Some(fallback.default_input_per_1m),
            output: Some(fallback.default_output_per_1m),
            ..FlatRates::default()
        };
        return rate_resolution(base, billing_mode, "", token_in);
    }
    CostResolution {
        billed: 0.0,
        list: 0.0,
        cache_saved: 0.0,
        known_price: false,
    }
}
