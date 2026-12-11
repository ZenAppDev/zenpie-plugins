//! 小米 MiMo 模型目录解析、种子目录回退与能力元数据补全。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    canonical_supported_api, extract_model_protocols_and_apis, is_passthrough_protocol,
};

use crate::ProviderSpec;

const DEFAULT_CONTEXT_LIMIT: u64 = 262_144;
const DEFAULT_OUTPUT_LIMIT: u64 = 65_536;
/// 小米 MiMo-V2.6 实测与官方文档允许的最大输出 Token 上限（128K）。
pub const MAX_V26_OUTPUT_LIMIT: u64 = 131_072;
const CHAT_APIS: [&str; 3] = ["chat.completions", "responses", "messages"];
const CHAT_PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];
const TOGGLE_EFFORTS: &[&str] = &["none", "high"];

struct SeedModel {
    id: &'static str,
    context: u64,
    output: u64,
    reasoning: bool,
    supports_images: bool,
    efforts: &'static [&'static str],
}

const SEED_MODELS: &[SeedModel] = &[
    SeedModel {
        id: "mimo-v2.6-pro",
        context: 1_048_576,
        output: MAX_V26_OUTPUT_LIMIT,
        reasoning: true,
        supports_images: true,
        efforts: TOGGLE_EFFORTS,
    },
    SeedModel {
        id: "mimo-v2.6-flash",
        context: 1_048_576,
        output: MAX_V26_OUTPUT_LIMIT,
        reasoning: true,
        supports_images: true,
        efforts: TOGGLE_EFFORTS,
    },
    SeedModel {
        id: "mimo-v2.6-pro-ultraspeed",
        context: 1_048_576,
        output: MAX_V26_OUTPUT_LIMIT,
        reasoning: true,
        supports_images: true,
        efforts: TOGGLE_EFFORTS,
    },
];

/// 校验模型 ID 格式。
pub fn is_model_id(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic())
}

fn find_seed(id: &str) -> Option<&'static SeedModel> {
    let lower = id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, t)| t);
    SEED_MODELS.iter().find(|m| m.id == bare).or_else(|| {
        if bare.starts_with("mimo-v2.6") || bare.starts_with("mimo-v2-6") {
            Some(&SEED_MODELS[0])
        } else {
            None
        }
    })
}

/// 返回指定 MiMo 模型的真实最大输出 Token 上限（用于请求侧防御裁剪）。
pub fn model_max_output(model_id: &str) -> u64 {
    find_seed(model_id).map_or(MAX_V26_OUTPUT_LIMIT, |s| s.output)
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
            "provider-mimo 设置必须是 JSON 对象",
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

fn first_positive_u64(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_u64).filter(|&n| n > 0))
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

    let seed = find_seed(&id);
    let ctx = first_positive_u64(
        &obj,
        &["context_length", "context_window", "max_context_tokens"],
    )
    .unwrap_or_else(|| seed.map_or(DEFAULT_CONTEXT_LIMIT, |s| s.context));
    let raw_out = first_positive_u64(
        &obj,
        &["max_completion_tokens", "max_output_tokens", "max_tokens"],
    );
    // 谁小为准：已知 MiMo 模型的硬上限（131_072）与上游值取较小值，且绝不超过上下文窗口。
    let out_lim = match (raw_out, seed) {
        (Some(up), Some(s)) => up.min(s.output),
        (Some(up), None) => up,
        (None, Some(s)) => s.output,
        (None, None) => DEFAULT_OUTPUT_LIMIT,
    }
    .min(ctx);

    obj.insert("limit".into(), json!({"context": ctx, "output": out_lim}));

    if pure_passthrough {
        let pref_proto = extracted_protos[0].clone();
        let pref_api = canonical_supported_api(&pref_proto).unwrap_or("embeddings");
        obj.insert(
            "capabilities".into(),
            json!({
                "reasoning": false,
                "tool_call": false,
                "supports_images": false,
            }),
        );
        if !obj.get("supported_apis").is_some_and(Value::is_array) && !extracted_apis.is_empty() {
            obj.insert("supported_apis".into(), json!(extracted_apis));
        }
        obj.insert("protocols".into(), json!(extracted_protos));
        obj.insert("preferred_api".into(), json!(pref_api));
        obj.insert("preferred_protocol".into(), json!(pref_proto));
        return Value::Object(obj);
    }

    let reasoning = seed.map_or_else(
        || id.to_ascii_lowercase().starts_with("mimo-"),
        |s| s.reasoning,
    );
    let supports_images = seed.is_some_and(|s| s.supports_images);

    obj.insert(
        "capabilities".into(),
        json!({
            "reasoning": reasoning,
            "tool_call": true,
            "supports_images": supports_images,
            "attachment": supports_images,
            "input": {
                "text": true,
                "image": supports_images,
                "audio": false,
                "video": false,
                "file": false,
            },
            "output": {
                "text": true,
                "image": false,
                "video": false,
            },
        }),
    );

    let has_explicit_efforts = obj
        .get("reasoning_efforts")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    if !has_explicit_efforts {
        let efforts = seed
            .map(|s| s.efforts)
            .filter(|e| !e.is_empty())
            .or_else(|| reasoning.then_some(TOGGLE_EFFORTS));
        if let Some(efforts) = efforts {
            obj.insert("reasoning_efforts".into(), json!(efforts));
        }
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
    // MiMo Token Plan 无原生搜索；PAYG 原生搜索需控制台单独开通并走专有工具字段，
    // 显式声明为空数组让网关按统一策略走工具模拟，避免未知上游报错。
    obj.entry("web_search".to_string()).or_insert_with(|| {
        json!({
            "protocols": [],
            "with_function_tools": false,
            "quirks": [],
        })
    });

    Value::Object(obj)
}

/// 返回内置 MiMo 种子模型目录（Token Plan `/v1/models` 返回空或 404 时使用）。
pub fn seed_models(allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    SEED_MODELS
        .iter()
        .filter(|m| allowed.as_ref().is_none_or(|s| s.contains(m.id)))
        .map(|m| {
            let mut obj = Map::new();
            obj.insert("id".into(), json!(m.id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!("xiaomi"));
            enrich_entry(obj)
        })
        .collect()
}

/// 合并上游 `/v1/models` 响应与 MiMo 种子模型目录，应用白名单过滤。
pub fn catalog_models(
    _spec: &ProviderSpec,
    models_body: Option<&Value>,
    allowlist: Option<&[String]>,
) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());

    let mut order = Vec::new();
    let mut by_id: BTreeMap<String, Map<String, Value>> = BTreeMap::new();

    if let Some(items) = models_body
        .and_then(|b| b.get("data"))
        .and_then(Value::as_array)
    {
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
    }

    // 确保核心 v2.6 种子模型始终包含在目录中（含 Token Plan 缺失或空响应场景）
    for seed in SEED_MODELS {
        if !by_id.contains_key(seed.id) {
            order.push(seed.id.to_string());
            let mut obj = Map::new();
            obj.insert("id".into(), json!(seed.id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!("xiaomi"));
            by_id.insert(seed.id.to_string(), obj);
        }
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
