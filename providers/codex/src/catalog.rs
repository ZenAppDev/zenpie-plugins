//! ChatGPT Codex 模型目录解析、能力元数据补全与种子目录回退。

use std::collections::BTreeMap;

use serde_json::{Map, Value};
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

fn supports_modality(obj: &Map<String, Value>, target: &str) -> Option<bool> {
    let arr = obj.get("input_modalities").and_then(Value::as_array)?;
    Some(
        arr.iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case(target)),
    )
}

fn supports_image_input(obj: &Map<String, Value>, seed: Option<SeedModel>) -> bool {
    supports_modality(obj, "image").unwrap_or_else(|| seed.is_none_or(|s| s.supports_images))
}

fn extract_service_tiers(obj: &Map<String, Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(arr) = obj.get("service_tiers").and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        let raw = item
            .as_str()
            .or_else(|| item.get("id").and_then(Value::as_str));
        if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty())
            && !out.iter().any(|v: &Value| v.as_str() == Some(s))
        {
            out.push(Value::String(s.to_string()));
        }
    }
    out
}

fn str_arr(items: &[&str]) -> Value {
    Value::Array(items.iter().map(|s| Value::String((*s).into())).collect())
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
    let max_context = positive_u64(raw.and_then(|o| o.get("max_context_window")), 0);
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
    let audio = raw.and_then(|o| supports_modality(o, "audio")) == Some(true);
    let service_tiers = raw.map(extract_service_tiers).unwrap_or_default();

    let mut limit = Map::new();
    limit.insert("context".into(), Value::from(context));
    limit.insert("output".into(), Value::from(output));
    if max_context > context {
        limit.insert("max_context".into(), Value::from(max_context));
    }

    let mut cap_in = Map::new();
    cap_in.insert("text".into(), Value::Bool(true));
    cap_in.insert("image".into(), Value::Bool(vision));
    if audio {
        cap_in.insert("audio".into(), Value::Bool(true));
    }
    let mut cap_out = Map::new();
    cap_out.insert("text".into(), Value::Bool(true));

    let mut caps = Map::new();
    caps.insert("reasoning".into(), Value::Bool(reasoning));
    caps.insert("tool_call".into(), Value::Bool(true));
    caps.insert("supports_images".into(), Value::Bool(vision));
    caps.insert("attachment".into(), Value::Bool(vision));
    caps.insert("input".into(), Value::Object(cap_in));
    caps.insert("output".into(), Value::Object(cap_out));

    let mut web_search = Map::new();
    web_search.insert("protocols".into(), str_arr(&["openai_responses"]));
    web_search.insert("with_function_tools".into(), Value::Bool(true));
    web_search.insert("quirks".into(), Value::Array(Vec::new()));

    let mut entry = Map::new();
    entry.insert("id".into(), Value::String(id.into()));
    entry.insert("name".into(), Value::String(name.into()));
    entry.insert("object".into(), Value::String("model".into()));
    entry.insert("owned_by".into(), Value::String("openai-codex".into()));
    entry.insert("protocols".into(), str_arr(&["openai_responses"]));
    entry.insert("supported_apis".into(), str_arr(&["responses"]));
    entry.insert("preferred_api".into(), Value::String("responses".into()));
    entry.insert(
        "preferred_protocol".into(),
        Value::String("openai_responses".into()),
    );
    entry.insert("limit".into(), Value::Object(limit));
    entry.insert("capabilities".into(), Value::Object(caps));
    if !efforts.is_empty() {
        entry.insert(
            "reasoning_efforts".into(),
            Value::Array(efforts.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(def) = default_effort {
        entry.insert("default_reasoning_effort".into(), Value::String(def));
    }
    if !service_tiers.is_empty() {
        entry.insert("service_tiers".into(), Value::Array(service_tiers));
    }
    entry.insert("web_search".into(), Value::Object(web_search));
    Value::Object(entry)
}

fn is_allowed(allowlist: Option<&[String]>, id: &str) -> bool {
    allowlist.is_none_or(|list| list.iter().any(|item| item == id))
}

/// 当上游 `/backend-api/codex/models` 不可用或返回空列表时的内置种子模型目录。
pub fn seed_models(allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    CODEX_SEED_MODELS
        .iter()
        .filter(|m| is_allowed(allowlist, m.id))
        .map(|m| build_model_entry(m.id, None))
        .collect()
}

/// 解析 `/backend-api/codex/models`（`{"models": [...]}`）或兼容 `{"data": [...]}` 响应并应用白名单过滤。
pub fn catalog_models(body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let Some(items) = body
        .get("models")
        .and_then(Value::as_array)
        .or_else(|| body.get("data").and_then(Value::as_array))
        .or_else(|| body.as_array())
    else {
        return Vec::new();
    };

    let mut entries: Vec<(String, i64, &Map<String, Value>)> = Vec::new();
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
        let priority = obj
            .get("priority")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        if let Some(existing) = entries.iter_mut().find(|(k, _, _)| k == id) {
            existing.1 = priority;
            existing.2 = obj;
        } else {
            entries.push((id.to_string(), priority, obj));
        }
    }
    // 稳定插入排序（按 priority 升序），避免引入标准库 DriftSort 单态化膨胀 Wasm 体积
    for i in 1..entries.len() {
        let mut j = i;
        while j > 0 && entries[j - 1].1 > entries[j].1 {
            entries.swap(j - 1, j);
            j -= 1;
        }
    }

    let mut out = Vec::with_capacity(entries.len());
    for (id, _, obj) in entries {
        if !is_allowed(allowlist, &id) {
            continue;
        }
        out.push(build_model_entry(&id, Some(obj)));
    }
    out
}

/// 从上游 `/backend-api/codex/models` 响应提取按模型 slug 索引的官方指令 JSON 对象
/// （优先 `model_messages.instructions_template`，缺失时回退 `base_instructions`）。
pub fn extract_base_instructions_object(body: &Value) -> Map<String, Value> {
    let mut out = Map::new();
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
            .get("model_messages")
            .and_then(|m| m.get("instructions_template"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                obj.get("base_instructions")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        if let Some(text) = instr {
            out.insert(id.to_string(), Value::String(text.to_string()));
        }
    }
    out
}

/// 从上游 `/backend-api/codex/models` 响应提取按模型 slug 索引的官方指令 `BTreeMap`。
pub fn extract_base_instructions_map(body: &Value) -> BTreeMap<String, String> {
    extract_base_instructions_object(body)
        .into_iter()
        .filter_map(|(k, v)| match v {
            Value::String(s) => Some((k, s)),
            _ => None,
        })
        .collect()
}

/// 在缓存的模型指令映射中查找 `model_id` 对应的官方指令：优先精确匹配，其次最长前缀匹配（对齐 `codex-rs`）。
pub fn lookup_base_instructions(map: &Map<String, Value>, model_id: &str) -> Option<String> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = map
        .get(trimmed)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(exact.to_string());
    }
    let slug = trimmed
        .rsplit_once('/')
        .map_or(trimmed, |(_, rest)| rest)
        .to_ascii_lowercase();
    let mut best: Option<(usize, &str)> = None;
    for (k, v) in map {
        let Some(text) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let k_lower = k.trim().to_ascii_lowercase();
        if k_lower.is_empty() || !slug.starts_with(&k_lower) {
            continue;
        }
        if best.is_none_or(|(best_len, _)| k_lower.len() > best_len) {
            best = Some((k_lower.len(), text));
        }
    }
    best.map(|(_, text)| text.to_string())
}
