//! 紧凑目录持久化字节的零 DOM 流式反序列化器（供 `ParsedCatalog::decode_storage_bytes` 调用）。

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::{
    CompactModelEntry, ModelLimit, ModelModalities, ModelPricing, ModelsDevReasoning, OptBool,
    OptF64, OptString, OptStringVec, OptU64, ParsedCatalog,
};

macro_rules! ignore_storage_types {
    ($default:expr, $($kind:ident),* $(,)?) => {
        $(
            ignore_storage_types!(@one $default, $kind);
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

pub(super) fn decode_storage_stream(raw: &[u8]) -> Option<ParsedCatalog> {
    let mut de = serde_json::Deserializer::from_slice(raw);
    let root = StorageRootDe::deserialize(&mut de).ok()?;
    (root.version == Some(1)).then_some(ParsedCatalog {
        providers: root.providers,
    })
}

struct StorageReasoningDe(Option<ModelsDevReasoning>);

impl<'de> Deserialize<'de> for StorageReasoningDe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StorageReasoningDe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("compact reasoning object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut kind: Option<String> = None;
                let mut values: Vec<String> = Vec::new();
                let mut toggle = false;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "k" => kind = map.next_value::<OptString>()?.0,
                        "v" => values = map.next_value::<OptStringVec>()?.0,
                        "g" => toggle = map.next_value::<OptBool>()?.0.unwrap_or(false),
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                let parsed = match kind.as_deref() {
                    Some("e") => Some(ModelsDevReasoning::Effort { values }),
                    Some("t") => Some(ModelsDevReasoning::ToggleOnly),
                    Some("b") => Some(ModelsDevReasoning::BudgetOnly { toggle }),
                    Some("l") => Some(ModelsDevReasoning::Levelless),
                    Some("d") => Some(ModelsDevReasoning::Disabled),
                    _ => None,
                };
                Ok(StorageReasoningDe(parsed))
            }
            ignore_storage_types!(
                StorageReasoningDe(None),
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

struct StorageLimitDe(Option<ModelLimit>);

impl<'de> Deserialize<'de> for StorageLimitDe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StorageLimitDe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("compact limit pair")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let ctx = seq
                    .next_element::<OptU64>()?
                    .and_then(|v| v.0)
                    .filter(|&x| x > 0);
                let raw_out = seq
                    .next_element::<OptU64>()?
                    .and_then(|v| v.0)
                    .filter(|&x| x > 0);
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                let out = raw_out.map(|o| ctx.map_or(o, |c| o.min(c)));
                Ok(StorageLimitDe((ctx.is_some() || out.is_some()).then_some(
                    ModelLimit {
                        context: ctx,
                        output: out,
                    },
                )))
            }
            ignore_storage_types!(StorageLimitDe(None), bool, i64, u64, f64, str, unit, map);
        }
        deserializer.deserialize_any(V)
    }
}

struct StorageModalityDe(Option<ModelModalities>);

impl<'de> Deserialize<'de> for StorageModalityDe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StorageModalityDe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("compact modalities")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut input = Vec::new();
                let mut output = Vec::new();
                let norm = |raw: Vec<String>| -> Vec<String> {
                    raw.into_iter()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect()
                };
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "i" => input = norm(map.next_value::<OptStringVec>()?.0),
                        "o" => output = norm(map.next_value::<OptStringVec>()?.0),
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(StorageModalityDe(
                    (!input.is_empty() || !output.is_empty())
                        .then_some(ModelModalities { input, output }),
                ))
            }
            ignore_storage_types!(StorageModalityDe(None), bool, i64, u64, f64, str, unit, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct StoragePricingDe(Option<ModelPricing>);

impl<'de> Deserialize<'de> for StoragePricingDe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StoragePricingDe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("compact pricing")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut p = ModelPricing::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "input" => p.input = map.next_value::<OptF64>()?.0,
                        "output" => p.output = map.next_value::<OptF64>()?.0,
                        "cache_read" => p.cache_read = map.next_value::<OptF64>()?.0,
                        "cache_write" => p.cache_write = map.next_value::<OptF64>()?.0,
                        "reasoning" => p.reasoning = map.next_value::<OptF64>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(StoragePricingDe((!p.is_empty()).then_some(p)))
            }
            ignore_storage_types!(StoragePricingDe(None), bool, i64, u64, f64, str, unit, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct StorageEntryDe(Option<CompactModelEntry>);

impl<'de> Deserialize<'de> for StorageEntryDe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StorageEntryDe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("compact entry")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entry = CompactModelEntry::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "n" => entry.name = map.next_value::<OptString>()?.0,
                        "r" => entry.reasoning = map.next_value::<StorageReasoningDe>()?.0,
                        "l" => entry.limit = map.next_value::<StorageLimitDe>()?.0,
                        "m" => entry.modalities = map.next_value::<StorageModalityDe>()?.0,
                        "p" => entry.pricing = map.next_value::<StoragePricingDe>()?.0,
                        "d" => {
                            entry.release_date = map
                                .next_value::<OptString>()?
                                .0
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                        }
                        "tc" => entry.tool_call = map.next_value::<OptBool>()?.0,
                        "at" => entry.attachment = map.next_value::<OptBool>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(StorageEntryDe(entry.is_useful().then_some(entry)))
            }
            ignore_storage_types!(StorageEntryDe(None), bool, i64, u64, f64, str, unit, seq);
        }
        deserializer.deserialize_any(V)
    }
}

struct StorageProviderModelsDe(BTreeMap<String, CompactModelEntry>);

impl<'de> Deserialize<'de> for StorageProviderModelsDe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StorageProviderModelsDe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("compact provider models map")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut models = BTreeMap::new();
                while let Some((k, entry)) = map.next_entry::<String, StorageEntryDe>()? {
                    if let Some(e) = entry.0 {
                        models.insert(k, e);
                    }
                }
                Ok(StorageProviderModelsDe(models))
            }
            ignore_storage_types!(
                StorageProviderModelsDe(BTreeMap::new()),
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

struct StorageProvidersDe(BTreeMap<String, BTreeMap<String, CompactModelEntry>>);

impl<'de> Deserialize<'de> for StorageProvidersDe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StorageProvidersDe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("compact providers map")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut providers = BTreeMap::new();
                while let Some((k, m)) = map.next_entry::<String, StorageProviderModelsDe>()? {
                    if !m.0.is_empty() {
                        providers.insert(k, m.0);
                    }
                }
                Ok(StorageProvidersDe(providers))
            }
            ignore_storage_types!(
                StorageProvidersDe(BTreeMap::new()),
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

struct StorageRootDe {
    version: Option<u64>,
    providers: BTreeMap<String, BTreeMap<String, CompactModelEntry>>,
}

impl<'de> Deserialize<'de> for StorageRootDe {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = StorageRootDe;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("compact storage root")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut version = None;
                let mut providers = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "v" => version = map.next_value::<OptU64>()?.0,
                        "p" => providers = map.next_value::<StorageProvidersDe>()?.0,
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(StorageRootDe { version, providers })
            }
        }
        deserializer.deserialize_map(V)
    }
}
