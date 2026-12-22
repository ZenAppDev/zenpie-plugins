//! `models.dev/api.json` 零 DOM 流式反序列化器与紧凑目录序列化编解码。
//!
//! 直接从实现 `std::io::Read` 的分块读取器流式解析，跳过未知字段（`IgnoredAny`），
//! 不构造整棵 `serde_json::Value` 树，防止 Wasm 沙箱 OOM；同时兼容上游字段类型漂移。

mod storage_de;

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};

use crate::matrix::{efforts_vec, normalize_effort_list};

/// `models.dev` 推理能力分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsDevReasoning {
    Effort { values: Vec<String> },
    ToggleOnly,
    BudgetOnly { toggle: bool },
    Levelless,
    Disabled,
}

/// `models.dev` 匹配结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsDevMatch {
    Reasoning { efforts: Vec<String> },
    Disabled,
}

impl ModelsDevReasoning {
    pub fn to_match(&self) -> ModelsDevMatch {
        match self {
            Self::Effort { values } => ModelsDevMatch::Reasoning {
                efforts: normalize_effort_list(values),
            },
            Self::ToggleOnly => ModelsDevMatch::Reasoning {
                efforts: efforts_vec(&["none", "high"]),
            },
            Self::BudgetOnly { toggle: true } => ModelsDevMatch::Reasoning {
                efforts: efforts_vec(&["none", "low", "medium", "high", "max"]),
            },
            Self::BudgetOnly { toggle: false } => ModelsDevMatch::Reasoning {
                efforts: efforts_vec(&["low", "medium", "high", "max"]),
            },
            Self::Levelless => ModelsDevMatch::Reasoning {
                efforts: Vec::new(),
            },
            Self::Disabled => ModelsDevMatch::Disabled,
        }
    }

    pub fn is_inheritable_kin(&self) -> bool {
        matches!(
            self,
            Self::Effort { .. } | Self::ToggleOnly | Self::BudgetOnly { .. }
        )
    }

    fn to_compact_json(&self) -> Value {
        match self {
            Self::Effort { values } => json!({"k": "e", "v": values}),
            Self::ToggleOnly => json!({"k": "t"}),
            Self::BudgetOnly { toggle } => json!({"k": "b", "g": toggle}),
            Self::Levelless => json!({"k": "l"}),
            Self::Disabled => json!({"k": "d"}),
        }
    }
}

/// 归一化上下文与输出 Token 上限。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelLimit {
    pub context: Option<u64>,
    pub output: Option<u64>,
}

/// 归一化输入/输出模态。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelModalities {
    pub input: Vec<String>,
    pub output: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelPricingTier {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
    pub cache_write_1h: Option<f64>,
    pub reasoning: Option<f64>,
}

impl ModelPricingTier {
    pub fn is_empty(&self) -> bool {
        self.input.is_none()
            && self.output.is_none()
            && self.cache_read.is_none()
            && self.cache_write.is_none()
            && self.cache_write_1h.is_none()
            && self.reasoning.is_none()
    }

    pub(crate) fn write_fields(&self, obj: &mut Map<String, Value>) {
        for (k, val) in [
            ("input", self.input),
            ("output", self.output),
            ("cache_read", self.cache_read),
            ("cache_write", self.cache_write),
            ("cache_write_1h", self.cache_write_1h),
            ("reasoning", self.reasoning),
        ] {
            if let Some(v) = val {
                obj.insert(k.into(), json!(v));
            }
        }
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        self.write_fields(&mut obj);
        Value::Object(obj)
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let pick = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| obj.get(*k).and_then(Value::as_f64))
                .filter(|n| n.is_finite() && *n >= 0.0)
        };
        let t = Self {
            input: pick(&["input", "input_per_1m", "prompt"]),
            output: pick(&["output", "output_per_1m", "completion"]),
            cache_read: pick(&["cache_read", "cache_read_per_1m"]),
            cache_write: pick(&["cache_write", "cache_write_per_1m"]),
            cache_write_1h: pick(&[
                "cache_write_1h",
                "cache_write_1h_per_1m",
                "input_cache_write_1h",
            ]),
            reasoning: pick(&["reasoning", "reasoning_per_1m"]),
        };
        (!t.is_empty()).then_some(t)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelPricing {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
    pub cache_write_1h: Option<f64>,
    pub reasoning: Option<f64>,
    pub over_200k: Option<Box<ModelPricingTier>>,
    pub over_272k: Option<Box<ModelPricingTier>>,
    pub currency: Option<String>,
    pub source: Option<String>,
}

impl ModelPricing {
    pub fn is_empty(&self) -> bool {
        self.input.is_none()
            && self.output.is_none()
            && self.cache_read.is_none()
            && self.cache_write.is_none()
            && self.cache_write_1h.is_none()
            && self.reasoning.is_none()
            && self.over_200k.as_ref().is_none_or(|t| t.is_empty())
            && self.over_272k.as_ref().is_none_or(|t| t.is_empty())
    }

    pub fn merge_missing(&mut self, fallback: &Self) {
        if self.input.is_none() {
            self.input = fallback.input;
        }
        if self.output.is_none() {
            self.output = fallback.output;
        }
        if self.cache_read.is_none() {
            self.cache_read = fallback.cache_read;
        }
        if self.cache_write.is_none() {
            self.cache_write = fallback.cache_write;
        }
        if self.cache_write_1h.is_none() {
            self.cache_write_1h = fallback.cache_write_1h;
        }
        if self.reasoning.is_none() {
            self.reasoning = fallback.reasoning;
        }
        if self.over_200k.is_none() {
            self.over_200k = fallback.over_200k.clone();
        }
        if self.over_272k.is_none() {
            self.over_272k = fallback.over_272k.clone();
        }
        if self.currency.is_none() {
            self.currency = fallback.currency.clone();
        }
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        ModelPricingTier {
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            cache_write_1h: self.cache_write_1h,
            reasoning: self.reasoning,
        }
        .write_fields(&mut obj);
        if let Some(tier) = self.over_200k.as_ref().filter(|t| !t.is_empty()) {
            obj.insert("over_200k".into(), tier.to_json());
        }
        if let Some(tier) = self.over_272k.as_ref().filter(|t| !t.is_empty()) {
            obj.insert("over_272k".into(), tier.to_json());
        }
        if let Some(ref cur) = self.currency {
            obj.insert("currency".into(), json!(cur));
        }
        if let Some(ref src) = self.source {
            obj.insert("source".into(), json!(src));
        }
        Value::Object(obj)
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let base = ModelPricingTier::from_json(v).unwrap_or_default();
        let pick_str = |k: &str| {
            obj.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let over_200k = obj
            .get("over_200k")
            .or_else(|| obj.get("context_over_200k"))
            .and_then(ModelPricingTier::from_json)
            .map(Box::new);
        let over_272k = obj
            .get("over_272k")
            .or_else(|| obj.get("context_over_272k"))
            .and_then(ModelPricingTier::from_json)
            .map(Box::new);
        let p = Self {
            input: base.input,
            output: base.output,
            cache_read: base.cache_read,
            cache_write: base.cache_write,
            cache_write_1h: base.cache_write_1h,
            reasoning: base.reasoning,
            over_200k,
            over_272k,
            currency: pick_str("currency"),
            source: pick_str("source"),
        };
        (!p.is_empty()).then_some(p)
    }
}

/// 单条紧凑 `models.dev` 模型记录。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompactModelEntry {
    pub name: Option<String>,
    pub reasoning: Option<ModelsDevReasoning>,
    pub limit: Option<ModelLimit>,
    pub modalities: Option<ModelModalities>,
    pub pricing: Option<ModelPricing>,
    pub release_date: Option<String>,
    pub tool_call: Option<bool>,
    pub attachment: Option<bool>,
}

impl CompactModelEntry {
    pub(crate) fn is_useful(&self) -> bool {
        self.name.is_some() || self.has_metadata()
    }

    pub(crate) fn has_metadata(&self) -> bool {
        self.reasoning.is_some()
            || self.limit.is_some()
            || self.modalities.is_some()
            || self.pricing.is_some()
            || self.release_date.is_some()
            || self.tool_call.is_some()
            || self.attachment.is_some()
    }

    fn to_compact_json(&self) -> Value {
        let mut obj = Map::new();
        if let Some(name) = &self.name {
            obj.insert("n".into(), json!(name));
        }
        if let Some(r) = &self.reasoning {
            obj.insert("r".into(), r.to_compact_json());
        }
        if let Some(l) = &self.limit {
            obj.insert("l".into(), json!([l.context, l.output]));
        }
        if let Some(m) = &self.modalities {
            let mut mobj = Map::new();
            if !m.input.is_empty() {
                mobj.insert("i".into(), json!(m.input));
            }
            if !m.output.is_empty() {
                mobj.insert("o".into(), json!(m.output));
            }
            if !mobj.is_empty() {
                obj.insert("m".into(), Value::Object(mobj));
            }
        }
        if let Some(p) = &self.pricing
            && !p.is_empty()
        {
            obj.insert("p".into(), p.to_json());
        }
        if let Some(d) = &self.release_date {
            obj.insert("d".into(), json!(d));
        }
        if let Some(tc) = self.tool_call {
            obj.insert("tc".into(), json!(tc));
        }
        if let Some(att) = self.attachment {
            obj.insert("at".into(), json!(att));
        }
        Value::Object(obj)
    }
}

/// 紧凑解析后的 `models.dev` 目录索引。
#[derive(Debug, Clone, Default)]
pub struct ParsedCatalog {
    pub providers: BTreeMap<String, BTreeMap<String, CompactModelEntry>>,
}

impl ParsedCatalog {
    /// 统计目录中的统计摘要：`(provider_count, model_count, reasoning_count, limit_count)`。
    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let mut models = 0usize;
        let mut reasoning = 0usize;
        let mut limits = 0usize;
        for prov in self.providers.values() {
            models += prov.len();
            for entry in prov.values() {
                if entry.reasoning.is_some() {
                    reasoning += 1;
                }
                if entry.limit.is_some() {
                    limits += 1;
                }
            }
        }
        (self.providers.len(), models, reasoning, limits)
    }

    /// 序列化为紧凑 JSON 字节供插件 `storage` 持久化。
    pub fn encode_storage_bytes(&self) -> Vec<u8> {
        let mut root = Map::with_capacity(self.providers.len());
        for (prov_key, models) in &self.providers {
            let mut m_map = Map::with_capacity(models.len());
            for (model_key, entry) in models {
                m_map.insert(model_key.clone(), entry.to_compact_json());
            }
            root.insert(prov_key.clone(), Value::Object(m_map));
        }
        serde_json::to_vec(&json!({ "v": 1, "p": Value::Object(root) })).unwrap_or_default()
    }

    /// 从持久化存储字节零 DOM 流式反序列化紧凑索引（不构造中间 `serde_json::Value` 树）。
    pub fn decode_storage_bytes(raw: &[u8]) -> Option<Self> {
        storage_de::decode_storage_stream(raw)
    }
}

macro_rules! ignore_other_types {
    ($default:expr, $($kind:ident),* $(,)?) => {
        $(
            ignore_other_types!(@one $default, $kind);
        )*
    };
    (@one $default:expr, bool) => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> { Ok($default) }
    };
    (@one $default:expr, i64) => {
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> { Ok($default) }
    };
    (@one $default:expr, u64) => {
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> { Ok($default) }
    };
    (@one $default:expr, f64) => {
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> { Ok($default) }
    };
    (@one $default:expr, str) => {
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> { Ok($default) }
    };
    (@one $default:expr, unit) => {
        fn visit_none<E>(self) -> Result<Self::Value, E> { Ok($default) }
        fn visit_unit<E>(self) -> Result<Self::Value, E> { Ok($default) }
    };
    (@one $default:expr, seq) => {
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($default)
        }
    };
    (@one $default:expr, map) => {
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok($default)
        }
    };
}

pub(crate) use ignore_other_types;

pub(super) struct OptU64(pub(super) Option<u64>);

impl<'de> Deserialize<'de> for OptU64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptU64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional integer")
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OptU64(Some(v)))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OptU64(u64::try_from(v).ok()))
            }
            ignore_other_types!(OptU64(None), f64, bool, str, unit, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

pub(super) struct OptF64(pub(super) Option<f64>);

impl<'de> Deserialize<'de> for OptF64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptF64;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional float")
            }
            fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
                Ok(OptF64((v.is_finite() && v >= 0.0).then_some(v)))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OptF64(Some(v as f64)))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OptF64((v >= 0).then_some(v as f64)))
            }
            ignore_other_types!(OptF64(None), bool, str, unit, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

pub(super) struct OptBool(pub(super) Option<bool>);

impl<'de> Deserialize<'de> for OptBool {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptBool;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional bool")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
                Ok(OptBool(Some(v)))
            }
            ignore_other_types!(OptBool(None), i64, u64, f64, str, unit, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

pub(super) struct OptString(pub(super) Option<String>);

impl<'de> Deserialize<'de> for OptString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptString;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional string")
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptString(Some(v.to_string())))
            }
            fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptString(Some(v)))
            }
            ignore_other_types!(OptString(None), bool, i64, u64, f64, unit, seq, map);
        }
        deserializer.deserialize_any(V)
    }
}

pub(super) struct OptStringVec(pub(super) Vec<String>);

impl<'de> Deserialize<'de> for OptStringVec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptStringVec;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional string array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<OptString>()? {
                    if let Some(s) = item.0 {
                        out.push(s);
                    }
                }
                Ok(OptStringVec(out))
            }
            ignore_other_types!(
                OptStringVec(Vec::new()),
                bool,
                i64,
                u64,
                f64,
                str,
                unit,
                map
            );
        }
        deserializer.deserialize_any(V)
    }
}

struct ParsedLimitField(Option<ModelLimit>);

impl<'de> Deserialize<'de> for ParsedLimitField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ParsedLimitField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional limit object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut context = None;
                let mut raw_out = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "context" => context = map.next_value::<OptU64>()?.0.filter(|&v| v > 0),
                        "output" => raw_out = map.next_value::<OptU64>()?.0.filter(|&v| v > 0),
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let output = raw_out.map(|o| context.map_or(o, |c| o.min(c)));
                Ok(ParsedLimitField(
                    (context.is_some() || output.is_some())
                        .then_some(ModelLimit { context, output }),
                ))
            }
            ignore_other_types!(ParsedLimitField(None), bool, i64, u64, f64, str, unit, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct ParsedModalitiesField(Option<ModelModalities>);

impl<'de> Deserialize<'de> for ParsedModalitiesField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ParsedModalitiesField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional modalities object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut input = Vec::new();
                let mut output = Vec::new();
                let normalize = |raw: Vec<String>| -> Vec<String> {
                    let mut out = Vec::new();
                    for s in raw {
                        let low = s.trim().to_ascii_lowercase();
                        if !low.is_empty() && !out.contains(&low) {
                            out.push(low);
                        }
                    }
                    out
                };
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "input" => input = normalize(map.next_value::<OptStringVec>()?.0),
                        "output" => output = normalize(map.next_value::<OptStringVec>()?.0),
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(ParsedModalitiesField(
                    (!input.is_empty() || !output.is_empty())
                        .then_some(ModelModalities { input, output }),
                ))
            }
            ignore_other_types!(
                ParsedModalitiesField(None),
                bool,
                i64,
                u64,
                f64,
                str,
                unit,
                seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

pub(super) struct ParsedPricingTierField(pub(super) Option<ModelPricingTier>);

impl<'de> Deserialize<'de> for ParsedPricingTierField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ParsedPricingTierField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional pricing tier object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = ModelPricingTier::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "input" => out.input = map.next_value::<OptF64>()?.0,
                        "output" => out.output = map.next_value::<OptF64>()?.0,
                        "cache_read" => out.cache_read = map.next_value::<OptF64>()?.0,
                        "cache_write" => out.cache_write = map.next_value::<OptF64>()?.0,
                        "cache_write_1h" | "input_cache_write_1h" => {
                            out.cache_write_1h = map.next_value::<OptF64>()?.0;
                        }
                        "reasoning" => out.reasoning = map.next_value::<OptF64>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(ParsedPricingTierField((!out.is_empty()).then_some(out)))
            }
            ignore_other_types!(
                ParsedPricingTierField(None),
                bool,
                i64,
                u64,
                f64,
                str,
                unit,
                seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

pub(super) struct ParsedCostField(pub(super) Option<ModelPricing>);

impl<'de> Deserialize<'de> for ParsedCostField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ParsedCostField;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional cost object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = ModelPricing::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "input" => out.input = map.next_value::<OptF64>()?.0,
                        "output" => out.output = map.next_value::<OptF64>()?.0,
                        "cache_read" => out.cache_read = map.next_value::<OptF64>()?.0,
                        "cache_write" => out.cache_write = map.next_value::<OptF64>()?.0,
                        "cache_write_1h" | "input_cache_write_1h" => {
                            out.cache_write_1h = map.next_value::<OptF64>()?.0;
                        }
                        "reasoning" => out.reasoning = map.next_value::<OptF64>()?.0,
                        "context_over_200k" | "over_200k" => {
                            out.over_200k =
                                map.next_value::<ParsedPricingTierField>()?.0.map(Box::new);
                        }
                        "context_over_272k" | "over_272k" => {
                            out.over_272k =
                                map.next_value::<ParsedPricingTierField>()?.0.map(Box::new);
                        }
                        "currency" => {
                            out.currency = map
                                .next_value::<OptString>()?
                                .0
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                        }
                        "source" => {
                            out.source = map
                                .next_value::<OptString>()?
                                .0
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                        }
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(ParsedCostField((!out.is_empty()).then_some(out)))
            }
            ignore_other_types!(ParsedCostField(None), bool, i64, u64, f64, str, unit, seq);
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct RawReasoningOption {
    kind: Option<String>,
    values: Vec<String>,
}

impl<'de> Deserialize<'de> for RawReasoningOption {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawReasoningOption;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("reasoning option object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = RawReasoningOption::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "type" => out.kind = map.next_value::<OptString>()?.0,
                        "values" => out.values = map.next_value::<OptStringVec>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            ignore_other_types!(
                RawReasoningOption::default(),
                bool,
                i64,
                u64,
                f64,
                str,
                unit,
                seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct OptReasoningOptions(Vec<RawReasoningOption>);

impl<'de> Deserialize<'de> for OptReasoningOptions {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptReasoningOptions;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("optional reasoning_options array")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<RawReasoningOption>()? {
                    out.push(item);
                }
                Ok(OptReasoningOptions(out))
            }
            ignore_other_types!(
                OptReasoningOptions::default(),
                bool,
                i64,
                u64,
                f64,
                str,
                unit,
                map
            );
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct StreamedModelEntry {
    name: Option<String>,
    id: Option<String>,
    limit: Option<ModelLimit>,
    reasoning: Option<bool>,
    reasoning_options: Vec<RawReasoningOption>,
    modalities: Option<ModelModalities>,
    cost: Option<ModelPricing>,
    release_date: Option<String>,
    tool_call: Option<bool>,
    attachment: Option<bool>,
}

impl<'de> Deserialize<'de> for StreamedModelEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StreamedModelEntry;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("model object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = StreamedModelEntry::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "id" => out.id = map.next_value::<OptString>()?.0,
                        "name" => out.name = map.next_value::<OptString>()?.0,
                        "limit" => out.limit = map.next_value::<ParsedLimitField>()?.0,
                        "reasoning" => out.reasoning = map.next_value::<OptBool>()?.0,
                        "reasoning_options" => {
                            out.reasoning_options = map.next_value::<OptReasoningOptions>()?.0;
                        }
                        "modalities" => {
                            out.modalities = map.next_value::<ParsedModalitiesField>()?.0;
                        }
                        "cost" => out.cost = map.next_value::<ParsedCostField>()?.0,
                        "release_date" => {
                            out.release_date = map
                                .next_value::<OptString>()?
                                .0
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                        }
                        "tool_call" => out.tool_call = map.next_value::<OptBool>()?.0,
                        "attachment" => out.attachment = map.next_value::<OptBool>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
            ignore_other_types!(
                StreamedModelEntry::default(),
                bool,
                i64,
                u64,
                f64,
                str,
                unit,
                seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

fn classify_reasoning(reasoning: bool, options: Vec<RawReasoningOption>) -> ModelsDevReasoning {
    if !reasoning {
        return ModelsDevReasoning::Disabled;
    }
    let mut effort_values: Vec<String> = Vec::new();
    let mut has_toggle = false;
    let mut has_budget = false;
    for opt in options {
        match opt.kind.as_deref() {
            Some("effort") => {
                let norm = normalize_effort_list(&opt.values);
                if !norm.is_empty() {
                    effort_values = norm;
                }
            }
            Some("toggle") => has_toggle = true,
            Some("budget") => has_budget = true,
            _ => {}
        }
    }
    if !effort_values.is_empty() {
        ModelsDevReasoning::Effort {
            values: effort_values,
        }
    } else if has_budget {
        ModelsDevReasoning::BudgetOnly { toggle: has_toggle }
    } else if has_toggle {
        ModelsDevReasoning::ToggleOnly
    } else {
        ModelsDevReasoning::Levelless
    }
}

#[derive(Default)]
struct StreamedProviderModels(BTreeMap<String, CompactModelEntry>);

impl<'de> Deserialize<'de> for StreamedProviderModels {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StreamedProviderModels;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("provider models map")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((model_key, model)) =
                    map.next_entry::<String, StreamedModelEntry>()?
                {
                    let key_lower = model_key.trim().to_ascii_lowercase();
                    let id_lower = model
                        .id
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty());
                    let reasoning = model
                        .reasoning
                        .map(|r| classify_reasoning(r, model.reasoning_options));
                    let entry = CompactModelEntry {
                        name: model
                            .name
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty() && !s.contains(char::is_control)),
                        reasoning,
                        limit: model.limit,
                        modalities: model.modalities,
                        pricing: model.cost,
                        release_date: model.release_date,
                        tool_call: model.tool_call,
                        attachment: model.attachment,
                    };
                    if !entry.is_useful() {
                        continue;
                    }
                    if !key_lower.is_empty() {
                        out.insert(key_lower.clone(), entry.clone());
                    }
                    if let Some(id_l) = id_lower
                        && id_l != key_lower
                    {
                        out.insert(id_l, entry);
                    }
                }
                Ok(StreamedProviderModels(out))
            }
            ignore_other_types!(
                StreamedProviderModels::default(),
                bool,
                i64,
                u64,
                f64,
                str,
                unit,
                seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct StreamedProviderEntry {
    models: StreamedProviderModels,
}

impl<'de> Deserialize<'de> for StreamedProviderEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StreamedProviderEntry;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("provider object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut models = StreamedProviderModels::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "models" {
                        models = map.next_value::<StreamedProviderModels>()?;
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(StreamedProviderEntry { models })
            }
            ignore_other_types!(
                StreamedProviderEntry::default(),
                bool,
                i64,
                u64,
                f64,
                str,
                unit,
                seq
            );
        }
        deserializer.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for ParsedCatalog {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = ParsedCatalog;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("models.dev root catalog object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = ParsedCatalog::default();
                while let Some((prov_key, prov)) =
                    map.next_entry::<String, StreamedProviderEntry>()?
                {
                    let prov_norm = prov_key.trim().to_ascii_lowercase();
                    if !prov_norm.is_empty() && !prov.models.0.is_empty() {
                        out.providers.insert(prov_norm, prov.models.0);
                    }
                }
                Ok(out)
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ParsedCatalog::default())
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ParsedCatalog::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ParsedCatalog::default())
            }
        }
        deserializer.deserialize_any(V)
    }
}

fn parse_models_dev_dyn(reader: &mut dyn Read) -> Result<ParsedCatalog, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_reader(reader);
    ParsedCatalog::deserialize(&mut de)
}

pub fn parse_models_dev_reader<R: Read>(mut reader: R) -> Result<ParsedCatalog, serde_json::Error> {
    parse_models_dev_dyn(&mut reader)
}

pub fn parse_models_dev_slice(bytes: &[u8]) -> Result<ParsedCatalog, serde_json::Error> {
    parse_models_dev_reader(bytes)
}
