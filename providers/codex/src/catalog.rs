//! ChatGPT Codex 模型目录解析、能力元数据补全与种子目录回退。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::{is_valid_model_id, parse_scoped_allowlist, positive_u64};

const DEFAULT_CONTEXT_LIMIT: u64 = 272_000;
const DEFAULT_OUTPUT_LIMIT: u64 = 128_000;

#[derive(Clone, Copy)]
struct SeedModel {
    id: &'static str,
    name: &'static str,
    context: u64,
    output: u64,
    supports_images: bool,
    efforts: &'static [&'static str],
    default_effort: &'static str,
}

const CODEX_SEED_MODELS: &[SeedModel] = &[
    SeedModel {
        id: "gpt-5.4",
        name: "GPT-5.4",
        context: 1_050_000,
        output: 128_000,
        supports_images: true,
        efforts: &["low", "medium", "high", "xhigh"],
        default_effort: "high",
    },
    SeedModel {
        id: "gpt-5.3-codex",
        name: "GPT-5.3 Codex",
        context: 400_000,
        output: 128_000,
        supports_images: true,
        efforts: &["low", "medium", "high", "xhigh"],
        default_effort: "medium",
    },
    SeedModel {
        id: "gpt-5.2-codex",
        name: "GPT-5.2 Codex",
        context: 400_000,
        output: 128_000,
        supports_images: true,
        efforts: &["low", "medium", "high", "xhigh"],
        default_effort: "medium",
    },
    SeedModel {
        id: "gpt-5.2",
        name: "GPT-5.2",
        context: 400_000,
        output: 128_000,
        supports_images: true,
        efforts: &["low", "medium", "high", "xhigh"],
        default_effort: "medium",
    },
    SeedModel {
        id: "gpt-5.1-codex-max",
        name: "GPT-5.1 Codex Max",
        context: 400_000,
        output: 128_000,
        supports_images: true,
        efforts: &["low", "medium", "high", "xhigh"],
        default_effort: "high",
    },
    SeedModel {
        id: "gpt-5.1-codex-mini",
        name: "GPT-5.1 Codex Mini",
        context: 400_000,
        output: 128_000,
        supports_images: true,
        efforts: &["low", "medium", "high"],
        default_effort: "medium",
    },
];

fn find_seed(id: &str) -> Option<SeedModel> {
    let lower = id.trim().to_ascii_lowercase();
    CODEX_SEED_MODELS
        .iter()
        .copied()
        .find(|m| lower == m.id || lower.starts_with(&format!("{}-", m.id)))
}

/// 从模块设置解析可选模型白名单。
pub fn parse_allowlist(settings: &Value) -> Result<Option<Vec<String>>, PluginError> {
    parse_scoped_allowlist(
        settings,
        "provider-codex",
        &[],
        true,
        is_valid_model_id,
        "`models` 里的每一项都必须是合法的非空模型 ID",
    )
}

fn extract_reasoning_efforts(obj: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = obj
        .get("supported_reasoning_levels")
        .or_else(|| obj.get("reasoning_efforts"))
        .and_then(Value::as_array)
    {
        for item in arr {
            let raw = item
                .as_str()
                .or_else(|| item.get("effort").and_then(Value::as_str));
            if let Some(s) = raw {
                let norm = s.trim().to_ascii_lowercase();
                if !norm.is_empty() && !out.contains(&norm) {
                    out.push(norm);
                }
            }
        }
    }
    out
}

fn supports_image_input(obj: &Map<String, Value>, seed: Option<SeedModel>) -> bool {
    if let Some(arr) = obj.get("input_modalities").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("image"));
    }
    seed.is_none_or(|s| s.supports_images)
}

fn build_model_entry(id: &str, raw: Option<&Map<String, Value>>) -> Value {
    let seed = find_seed(id);
    let name = raw
        .and_then(|o| o.get("display_name").or_else(|| o.get("name")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| seed.map(|s| s.name))
        .unwrap_or(id);

    let context = positive_u64(
        raw.and_then(|o| o.get("context_window").or_else(|| o.get("context_length"))),
        seed.map_or(DEFAULT_CONTEXT_LIMIT, |s| s.context),
    );
    let output = positive_u64(
        raw.and_then(|o| o.get("max_output_tokens").or_else(|| o.get("max_tokens"))),
        seed.map_or(DEFAULT_OUTPUT_LIMIT, |s| s.output),
    )
    .min(context);

    let mut efforts = raw.map(extract_reasoning_efforts).unwrap_or_default();
    if efforts.is_empty()
        && let Some(s) = seed
    {
        efforts = s.efforts.iter().map(|e| (*e).to_string()).collect();
    }
    let default_effort = raw
        .and_then(|o| {
            o.get("default_reasoning_level")
                .or_else(|| o.get("default_reasoning_effort"))
        })
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .or_else(|| seed.map(|s| s.default_effort.to_string()));
    let reasoning = !efforts.is_empty() || default_effort.is_some();
    let vision = raw.map_or_else(
        || seed.is_none_or(|s| s.supports_images),
        |o| supports_image_input(o, seed),
    );

    let mut entry = Map::new();
    entry.insert("id".into(), json!(id));
    entry.insert("name".into(), json!(name));
    entry.insert("object".into(), json!("model"));
    entry.insert("owned_by".into(), json!("openai-codex"));
    entry.insert("protocols".into(), json!(["openai_responses"]));
    entry.insert("supported_apis".into(), json!(["responses"]));
    entry.insert("preferred_api".into(), json!("responses"));
    entry.insert("preferred_protocol".into(), json!("openai_responses"));
    entry.insert(
        "limit".into(),
        json!({ "context": context, "output": output }),
    );
    entry.insert(
        "capabilities".into(),
        json!({
            "reasoning": reasoning,
            "tool_call": true,
            "supports_images": vision,
            "attachment": vision,
            "input": { "text": true, "image": vision },
            "output": { "text": true },
        }),
    );
    if !efforts.is_empty() {
        entry.insert("reasoning_efforts".into(), json!(efforts));
    }
    if let Some(def) = default_effort {
        entry.insert("default_reasoning_effort".into(), json!(def));
    }
    entry.insert(
        "web_search".into(),
        json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": [],
        }),
    );
    Value::Object(entry)
}

/// 当上游 `/backend-api/codex/models` 不可用或返回空列表时的内置种子模型目录。
pub fn seed_models(allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    CODEX_SEED_MODELS
        .iter()
        .filter(|m| allowed.as_ref().is_none_or(|s| s.contains(m.id)))
        .map(|m| build_model_entry(m.id, None))
        .collect()
}

/// 解析 `/backend-api/codex/models`（`{"models": [...]}`）或兼容 `{"data": [...]}` 响应并应用白名单过滤。
pub fn catalog_models(body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    let Some(items) = body
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| body.get("data").and_then(Value::as_array))
        .or_else(|| body.as_array())
    else {
        return Vec::new();
    };

    let mut order = Vec::new();
    let mut by_id: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj
            .get("visibility")
            .and_then(Value::as_str)
            .is_some_and(|v| v.eq_ignore_ascii_case("hide") || v.eq_ignore_ascii_case("hidden"))
        {
            continue;
        }
        if obj.get("supported_in_api") == Some(&Value::Bool(false)) {
            continue;
        }
        let Some(id) = obj
            .get("slug")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| is_valid_model_id(s))
        else {
            continue;
        };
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
            out.push(build_model_entry(&id, Some(&obj)));
        }
    }
    out
}

/// 从上游 `/backend-api/codex/models` 响应提取按模型 slug 索引的 `base_instructions`。
pub fn extract_base_instructions_map(body: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(items) = body
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| body.get("data").and_then(Value::as_array))
        .or_else(|| body.as_array())
    else {
        return out;
    };
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("slug")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| is_valid_model_id(s))
        else {
            continue;
        };
        let instr = obj
            .get("base_instructions")
            .and_then(Value::as_str)
            .or_else(|| {
                obj.get("model_messages")
                    .and_then(|m| m.get("instructions_template"))
                    .and_then(Value::as_str)
            })
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(text) = instr {
            out.insert(id.to_string(), text.to_string());
        }
    }
    out
}
