//! Moonshot Kimi 模型目录解析、能力元数据补全与种子目录回退。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    canonical_supported_api, extract_model_protocols_and_apis, is_passthrough_protocol,
};

use crate::ProviderSpec;

const DEFAULT_CONTEXT_LIMIT: u64 = 131_072;
const DEFAULT_OUTPUT_LIMIT: u64 = 32_768;
const CHAT_APIS: [&str; 2] = ["chat.completions", "messages"];
const CHAT_PROTOCOLS: [&str; 2] = ["openai", "anthropic"];

#[derive(Clone, Copy)]
struct KnownModel {
    id: &'static str,
    context: u64,
    output: u64,
    reasoning: bool,
    supports_images: bool,
    efforts: &'static [&'static str],
}

const CODING_SEED_MODELS: &[KnownModel] = &[
    KnownModel {
        id: "kimi-for-coding",
        context: 262_144,
        output: 32_768,
        reasoning: true,
        supports_images: true,
        efforts: &["none", "high"],
    },
    KnownModel {
        id: "kimi-k2.5",
        context: 262_144,
        output: 32_768,
        reasoning: true,
        supports_images: true,
        efforts: &["none", "high"],
    },
];

fn find_known(id: &str) -> Option<KnownModel> {
    let lower = id.trim().to_ascii_lowercase();
    if lower.starts_with("kimi-for-coding") {
        return Some(CODING_SEED_MODELS[0]);
    }
    if lower.starts_with("kimi-k2.5")
        || lower.starts_with("kimi-k2-5")
        || lower.starts_with("kimi-k2.6")
        || lower.starts_with("kimi-k2-6")
    {
        return Some(KnownModel {
            id: "kimi-k2.5",
            context: 262_144,
            output: 32_768,
            reasoning: true,
            supports_images: true,
            efforts: &["none", "high"],
        });
    }
    if lower.starts_with("kimi-k3.1") || lower.starts_with("kimi-k3-1") {
        return Some(KnownModel {
            id: "kimi-k3.1",
            context: 262_144,
            output: 65_536,
            reasoning: true,
            supports_images: true,
            efforts: &["low", "medium", "high", "max"],
        });
    }
    if lower.starts_with("kimi-k3") {
        return Some(KnownModel {
            id: "kimi-k3",
            context: 262_144,
            output: 65_536,
            reasoning: true,
            supports_images: true,
            efforts: &["low", "high", "max"],
        });
    }
    if lower.starts_with("kimi-k2")
        && (lower.contains("thinking") || lower.starts_with("kimi-k2.7"))
    {
        return Some(KnownModel {
            id: "kimi-k2-thinking",
            context: 262_144,
            output: 65_536,
            reasoning: true,
            supports_images: false,
            efforts: &[],
        });
    }
    if lower.starts_with("kimi-k2") {
        return Some(KnownModel {
            id: "kimi-k2",
            context: 262_144,
            output: 32_768,
            reasoning: false,
            supports_images: false,
            efforts: &[],
        });
    }
    if lower == "moonshot-v1-128k" || lower.contains("128k") {
        return Some(KnownModel {
            id: "moonshot-v1-128k",
            context: 131_072,
            output: 16_384,
            reasoning: false,
            supports_images: lower.contains("vision"),
            efforts: &[],
        });
    }
    if lower == "moonshot-v1-32k" || lower.contains("32k") {
        return Some(KnownModel {
            id: "moonshot-v1-32k",
            context: 32_768,
            output: 8_192,
            reasoning: false,
            supports_images: lower.contains("vision"),
            efforts: &[],
        });
    }
    if lower == "moonshot-v1-8k" || lower.contains("8k") {
        return Some(KnownModel {
            id: "moonshot-v1-8k",
            context: 8_192,
            output: 4_096,
            reasoning: false,
            supports_images: lower.contains("vision"),
            efforts: &[],
        });
    }
    None
}

/// 校验模型 ID 格式。
pub fn is_model_id(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic())
}

/// 从模块设置解析该渠道的可选模型白名单。
pub fn parse_allowlist(
    settings: &Value,
    spec: &ProviderSpec,
) -> Result<Option<Vec<String>>, PluginError> {
    if settings.is_null() {
        return Ok(None);
    }
    let Some(obj) = settings.as_object() else {
        return Err(PluginError::invalid_input(
            "provider-kimi 设置必须是 JSON 对象",
        ));
    };
    let models_val = obj
        .get(spec.id)
        .and_then(|s| s.get("models"))
        .or_else(|| obj.get("models"));
    let Some(val) = models_val else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(arr) = val.as_array() else {
        return Err(PluginError::invalid_input(
            "`models` 必须是模型 ID 字符串数组",
        ));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = item.as_str().map(str::trim).filter(|s| is_model_id(s)) else {
            return Err(PluginError::invalid_input(
                "`models` 里的每一项都必须是合法的非空模型 ID",
            ));
        };
        out.push(id.to_string());
    }
    Ok(Some(out))
}

fn positive_u64(val: Option<&Value>, fallback: u64) -> u64 {
    val.and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(fallback)
}

fn enrich_entry(mut obj: Map<String, Value>) -> Value {
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if obj
        .get("name")
        .and_then(Value::as_str)
        .is_none_or(|s| s.trim().is_empty())
    {
        obj.insert("name".into(), json!(id));
    }

    let (extracted_protos, extracted_apis) = extract_model_protocols_and_apis(&id, &obj);
    let pure_passthrough =
        !extracted_protos.is_empty() && extracted_protos.iter().all(|p| is_passthrough_protocol(p));

    let meta = find_known(&id);
    let ctx = positive_u64(
        obj.get("context_length"),
        meta.as_ref().map_or(DEFAULT_CONTEXT_LIMIT, |m| m.context),
    );
    let out_lim = positive_u64(
        obj.get("max_tokens"),
        meta.as_ref().map_or(DEFAULT_OUTPUT_LIMIT, |m| m.output),
    )
    .min(ctx);
    obj.insert("limit".into(), json!({"context": ctx, "output": out_lim}));

    if pure_passthrough {
        let pref_proto = extracted_protos[0].clone();
        let pref_api = canonical_supported_api(&pref_proto).unwrap_or("embeddings");
        obj.insert(
            "capabilities".into(),
            json!({"reasoning": false, "tool_call": false, "supports_images": false}),
        );
        if !obj.get("supported_apis").is_some_and(Value::is_array) && !extracted_apis.is_empty() {
            obj.insert("supported_apis".into(), json!(extracted_apis));
        }
        obj.insert("protocols".into(), json!(extracted_protos));
        obj.insert("preferred_api".into(), json!(pref_api));
        obj.insert("preferred_protocol".into(), json!(pref_proto));
        return Value::Object(obj);
    }

    let reasoning = meta.as_ref().is_some_and(|m| m.reasoning);
    let supports_images = meta.as_ref().is_some_and(|m| m.supports_images);

    obj.insert(
        "capabilities".into(),
        json!({
            "reasoning": reasoning,
            "tool_call": true,
            "supports_images": supports_images,
            "attachment": supports_images,
        }),
    );

    if let Some(m) = &meta
        && !m.efforts.is_empty()
        && !obj.contains_key("reasoning_efforts")
    {
        obj.insert("reasoning_efforts".into(), json!(m.efforts));
    }

    let mut apis: Vec<String> = CHAT_APIS.iter().map(|s| (*s).to_string()).collect();
    for api in extracted_apis {
        if !apis.iter().any(|x| x == &api) {
            apis.push(api);
        }
    }
    let mut protos: Vec<String> = CHAT_PROTOCOLS.iter().map(|s| (*s).to_string()).collect();
    for p in extracted_protos {
        if !protos.iter().any(|x| x == &p) {
            protos.push(p);
        }
    }
    obj.insert("supported_apis".into(), json!(apis));
    obj.insert("protocols".into(), json!(protos));
    obj.insert("preferred_api".into(), json!("chat.completions"));
    obj.insert("preferred_protocol".into(), json!("openai"));
    obj.entry("web_search".to_string()).or_insert_with(|| {
        json!({
            "protocols": [],
            "with_function_tools": false,
            "quirks": [],
        })
    });

    Value::Object(obj)
}

/// 当 Kimi Coding `/models` 不可用或为空时的内置种子目录回退。
pub fn seed_models(allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    CODING_SEED_MODELS
        .iter()
        .filter(|m| allowed.as_ref().is_none_or(|s| s.contains(m.id)))
        .map(|m| {
            let mut obj = Map::new();
            obj.insert("id".into(), json!(m.id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!("moonshot"));
            enrich_entry(obj)
        })
        .collect()
}

/// 合并上游 `/models` 响应并应用白名单过滤。
pub fn catalog_models(models_body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    let Some(items) = models_body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut order = Vec::new();
    let mut by_id: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !is_model_id(id) {
            continue;
        }
        if !by_id.contains_key(id) {
            order.push(id.to_string());
        }
        by_id.insert(id.to_string(), obj.clone());
    }

    let mut out = Vec::with_capacity(order.len());
    for id in order {
        if let Some(set) = &allowed
            && !set.contains(id.as_str())
        {
            continue;
        }
        if let Some(obj) = by_id.remove(&id) {
            out.push(enrich_entry(obj));
        }
    }
    out
}
