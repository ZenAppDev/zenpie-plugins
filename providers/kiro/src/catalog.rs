//! AWS Kiro 动态模型目录解析（`ListAvailableModels` / `List-Available-Models`）与内置种子回退。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::{is_valid_model_id, parse_scoped_allowlist, positive_u64};

use crate::translate::{NativeEffort, thinking};

const DEFAULT_CONTEXT_LIMIT: u64 = 200_000;
const DEFAULT_OUTPUT_LIMIT: u64 = 64_000;

#[derive(Clone, Copy)]
struct SeedModel {
    id: &'static str,
    name: &'static str,
    context: u64,
    output: u64,
    supports_images: bool,
}

const KIRO_SEED_MODELS: &[SeedModel] = &[
    SeedModel {
        id: "claude-sonnet-4.5",
        name: "Claude Sonnet 4.5 (Kiro)",
        context: 200_000,
        output: 64_000,
        supports_images: true,
    },
    SeedModel {
        id: "claude-opus-4.5",
        name: "Claude Opus 4.5 (Kiro)",
        context: 200_000,
        output: 64_000,
        supports_images: true,
    },
    SeedModel {
        id: "claude-sonnet-4",
        name: "Claude Sonnet 4 (Kiro)",
        context: 200_000,
        output: 64_000,
        supports_images: true,
    },
    SeedModel {
        id: "claude-haiku-4.5",
        name: "Claude Haiku 4.5 (Kiro)",
        context: 200_000,
        output: 64_000,
        supports_images: true,
    },
    SeedModel {
        id: "claude-3.7-sonnet",
        name: "Claude 3.7 Sonnet (Kiro)",
        context: 200_000,
        output: 64_000,
        supports_images: true,
    },
];

fn find_seed(id: &str) -> Option<SeedModel> {
    let lower = id.trim().to_ascii_lowercase();
    KIRO_SEED_MODELS
        .iter()
        .copied()
        .find(|m| lower == m.id || lower.starts_with(&format!("{}-", m.id)))
}

/// 从模块设置解析可选模型白名单。
pub fn parse_allowlist(settings: &Value) -> Result<Option<Vec<String>>, PluginError> {
    parse_scoped_allowlist(
        settings,
        "provider-kiro",
        &[],
        true,
        is_valid_model_id,
        "`models` 里的每一项都必须是合法的非空模型 ID",
    )
}

fn supports_image_input(obj: &Map<String, Value>, seed: Option<SeedModel>) -> bool {
    if let Some(arr) = obj.get("supportedInputTypes").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(Value::as_str)
            .any(|t| t.eq_ignore_ascii_case("IMAGE"));
    }
    seed.is_none_or(|s| s.supports_images)
}

fn build_model_entry(id: &str, raw: Option<&Map<String, Value>>) -> Value {
    let seed = find_seed(id);
    let name = raw
        .and_then(|o| {
            o.get("modelName")
                .or_else(|| o.get("displayName"))
                .or_else(|| o.get("name"))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| seed.map(|s| s.name))
        .unwrap_or(id);

    let limits = raw
        .and_then(|o| o.get("tokenLimits"))
        .and_then(Value::as_object);
    let context = positive_u64(
        limits.and_then(|l| l.get("maxInputTokens")),
        seed.map_or(DEFAULT_CONTEXT_LIMIT, |s| s.context),
    );
    let output = positive_u64(
        limits.and_then(|l| l.get("maxOutputTokens")),
        seed.map_or(DEFAULT_OUTPUT_LIMIT, |s| s.output),
    )
    .min(context);

    let vision = raw.map_or_else(
        || seed.is_none_or(|s| s.supports_images),
        |o| supports_image_input(o, seed),
    );
    let native = raw.and_then(native_effort_of);
    let efforts = thinking::catalog_efforts(id, native.as_ref());
    let reasoning = !efforts.is_empty();

    let mut entry = Map::new();
    entry.insert("id".into(), json!(id));
    entry.insert("name".into(), json!(name));
    entry.insert("object".into(), json!("model"));
    entry.insert("owned_by".into(), json!("kiro"));
    entry.insert("protocols".into(), json!(["anthropic"]));
    entry.insert("supported_apis".into(), json!(["messages"]));
    entry.insert("preferred_api".into(), json!("messages"));
    entry.insert("preferred_protocol".into(), json!("anthropic"));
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
    if let Some(default) = native.as_ref().and_then(|n| n.default.as_deref()) {
        entry.insert("default_reasoning_effort".into(), json!(default));
    }
    if let Some(rate) = raw
        .and_then(|o| o.get("rateMultiplier"))
        .and_then(Value::as_f64)
    {
        entry.insert("rate_multiplier".into(), json!(rate));
    }
    Value::Object(entry)
}

/// 当上游模型接口不可用或返回空列表时的内置种子模型目录。
pub fn seed_models(allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    KIRO_SEED_MODELS
        .iter()
        .filter(|m| allowed.as_ref().is_none_or(|s| s.contains(m.id)))
        .map(|m| build_model_entry(m.id, None))
        .collect()
}

/// 解析 Kiro `ListAvailableModels` 响应（`{"models": [...]}`）并应用可选白名单过滤。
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
        let Some(id) = obj
            .get("modelId")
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

fn native_effort_of(obj: &Map<String, Value>) -> Option<NativeEffort> {
    NativeEffort::from_schema(obj.get("additionalModelRequestFieldsSchema"))
}

/// 从 `ListAvailableModels` 响应提取各模型的原生思考字段（`{modelId: NativeEffort::to_json}`），
/// 供推理时 [`crate::build_kiro_request`] 选择 `additionalModelRequestFields`。
pub fn native_efforts(body: &Value) -> Map<String, Value> {
    body.get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let id = obj.get("modelId").and_then(Value::as_str)?.trim();
            let native = native_effort_of(obj)?;
            Some((id.to_string(), native.to_json()))
        })
        .collect()
}
