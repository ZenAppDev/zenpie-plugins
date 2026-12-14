//! Volcengine Ark 模型目录解析、原生搜索能力注入（`ark_minimal_tool`）与
//! Plan 种子目录（`arkPlanModels` + `arkPlanImages`）。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    catalog::{MediaKind, apply_media_metadata},
    extract_model_protocols_and_apis, is_passthrough_protocol,
    provider::{apply_pure_passthrough_metadata, parse_scoped_allowlist, positive_u64},
};

use crate::ProviderSpec;

const DEFAULT_CONTEXT_LIMIT: u64 = 128_000;
const DEFAULT_OUTPUT_LIMIT: u64 = 16_384;

struct SeedModel {
    id: &'static str,
    context: u64,
    output: u64,
    reasoning: bool,
    supports_images: bool,
    media_kind: Option<MediaKind>,
    efforts: &'static [&'static str],
}

/// Magpie `arkPlanModels`（Coding / Agent Plan 对话与推理模型）。
const ARK_PLAN_MODELS: &[SeedModel] = &[
    SeedModel {
        id: "ark-code-latest",
        context: 256_000,
        output: 32_768,
        reasoning: true,
        supports_images: true,
        media_kind: None,
        efforts: &["minimal", "low", "medium", "high"],
    },
    SeedModel {
        id: "doubao-seed-2.0-pro",
        context: 256_000,
        output: 32_768,
        reasoning: true,
        supports_images: true,
        media_kind: None,
        efforts: &["minimal", "low", "medium", "high"],
    },
    SeedModel {
        id: "doubao-seed-2.0-lite",
        context: 256_000,
        output: 32_768,
        reasoning: true,
        supports_images: true,
        media_kind: None,
        efforts: &["minimal", "low", "medium", "high"],
    },
    SeedModel {
        id: "doubao-seed-2.0-code",
        context: 256_000,
        output: 32_768,
        reasoning: true,
        supports_images: false,
        media_kind: None,
        efforts: &["minimal", "low", "medium", "high"],
    },
    SeedModel {
        id: "doubao-seed-1.8",
        context: 256_000,
        output: 32_768,
        reasoning: true,
        supports_images: true,
        media_kind: None,
        efforts: &["minimal", "low", "medium", "high"],
    },
    SeedModel {
        id: "deepseek-v3.2",
        context: 128_000,
        output: 32_768,
        reasoning: true,
        supports_images: false,
        media_kind: None,
        efforts: &["none", "high"],
    },
    SeedModel {
        id: "glm-4.7",
        context: 200_000,
        output: 128_000,
        reasoning: true,
        supports_images: false,
        media_kind: None,
        efforts: &["none", "high"],
    },
    SeedModel {
        id: "kimi-k2.5",
        context: 262_144,
        output: 32_768,
        reasoning: true,
        supports_images: true,
        media_kind: None,
        efforts: &["none", "high"],
    },
];

/// Magpie `arkPlanImages`（Plan 图像生成模型）。
const ARK_PLAN_IMAGES: &[SeedModel] = &[
    SeedModel {
        id: "doubao-seedream-5-0-260128",
        context: 32_768,
        output: 4_096,
        reasoning: false,
        supports_images: true,
        media_kind: Some(MediaKind::Image),
        efforts: &[],
    },
    SeedModel {
        id: "doubao-seedream-4-5-251128",
        context: 32_768,
        output: 4_096,
        reasoning: false,
        supports_images: true,
        media_kind: Some(MediaKind::Image),
        efforts: &[],
    },
];

/// Volcengine Ark Seedance 视频生成种子模型。
const ARK_PLAN_VIDEOS: &[SeedModel] = &[
    SeedModel {
        id: "doubao-seedance-1-0-pro-250528",
        context: 32_768,
        output: 4_096,
        reasoning: false,
        supports_images: true,
        media_kind: Some(MediaKind::Video),
        efforts: &[],
    },
    SeedModel {
        id: "doubao-seedance-1-0-lite-t2v-250428",
        context: 32_768,
        output: 4_096,
        reasoning: false,
        supports_images: true,
        media_kind: Some(MediaKind::Video),
        efforts: &[],
    },
];

fn find_known(id: &str) -> Option<&'static SeedModel> {
    let lower = id.trim().to_ascii_lowercase();
    if let Some(m) = ARK_PLAN_MODELS
        .iter()
        .chain(ARK_PLAN_IMAGES.iter())
        .chain(ARK_PLAN_VIDEOS.iter())
        .find(|m| m.id == lower)
    {
        return Some(m);
    }
    if lower.starts_with("doubao-seed-2") || lower.starts_with("doubao-seed-code") {
        return Some(&ARK_PLAN_MODELS[1]);
    }
    if lower.starts_with("doubao-seed-1.8") || lower.starts_with("doubao-seed-1-8") {
        return Some(&ARK_PLAN_MODELS[4]);
    }
    if lower.contains("seedream") {
        return Some(&ARK_PLAN_IMAGES[0]);
    }
    if lower.contains("seedance") {
        return Some(&ARK_PLAN_VIDEOS[0]);
    }
    None
}

/// 校验模型 ID 格式。
/// 校验非空且仅含可见 ASCII 字符的模型 ID。
pub use zenpie_plugins_kit::provider::is_valid_model_id as is_model_id;

/// 从模块设置解析该渠道的可选模型白名单。
pub fn parse_allowlist(
    settings: &Value,
    spec: &ProviderSpec,
) -> Result<Option<Vec<String>>, PluginError> {
    parse_scoped_allowlist(
        settings,
        "provider-volcengine",
        &[spec.id],
        true,
        is_model_id,
        "`models` 里的每一项都必须是合法的非空模型 ID",
    )
}

fn enrich_entry(spec: &ProviderSpec, mut obj: Map<String, Value>) -> Value {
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
        meta.map_or(DEFAULT_CONTEXT_LIMIT, |m| m.context),
    );
    let out_lim = positive_u64(
        obj.get("max_tokens"),
        meta.map_or(DEFAULT_OUTPUT_LIMIT, |m| m.output),
    )
    .min(ctx);
    obj.insert("limit".into(), json!({"context": ctx, "output": out_lim}));

    if pure_passthrough {
        apply_pure_passthrough_metadata(&mut obj, &extracted_protos, &extracted_apis);
        return Value::Object(obj);
    }

    if let Some(kind) = meta.and_then(|m| m.media_kind) {
        apply_media_metadata(&mut obj, kind);
        if let Some(caps) = obj.get_mut("capabilities").and_then(Value::as_object_mut) {
            caps.insert("supports_images".into(), json!(true));
            caps.insert("attachment".into(), json!(true));
            caps.insert(
                "input".into(),
                json!({ "text": true, "image": true, "audio": false, "video": false, "file": false }),
            );
        }
        return Value::Object(obj);
    }

    let reasoning = meta.is_some_and(|m| m.reasoning);
    let supports_images = meta.is_some_and(|m| m.supports_images);

    obj.insert(
        "capabilities".into(),
        json!({
            "reasoning": reasoning,
            "tool_call": true,
            "supports_images": supports_images,
            "attachment": supports_images,
        }),
    );

    // 所有对话模型在 Volcengine Ark 均支持 Responses 原生联网搜索（需携带 ark_minimal_tool）
    obj.insert(
        "web_search".into(),
        json!({
            "protocols": ["openai_responses"],
            "with_function_tools": true,
            "quirks": ["ark_minimal_tool"],
        }),
    );

    if let Some(m) = meta
        && !m.efforts.is_empty()
        && !obj.contains_key("reasoning_efforts")
    {
        obj.insert("reasoning_efforts".into(), json!(m.efforts));
    }

    let default_apis: &[&str] = if spec.anthropic_base.is_some() {
        &["chat.completions", "responses", "messages"]
    } else {
        &["chat.completions", "responses"]
    };
    let mut apis: Vec<String> = default_apis.iter().map(|s| (*s).to_string()).collect();
    for api in extracted_apis {
        if !apis.iter().any(|x| x == &api) {
            apis.push(api);
        }
    }
    let mut protos: Vec<String> = spec.protocols().iter().map(|s| (*s).to_string()).collect();
    for p in extracted_protos {
        if !protos.iter().any(|x| x == &p) {
            protos.push(p);
        }
    }
    obj.insert("supported_apis".into(), json!(apis));
    obj.insert("protocols".into(), json!(protos));
    obj.insert("preferred_api".into(), json!("responses"));
    obj.insert("preferred_protocol".into(), json!("openai_responses"));

    Value::Object(obj)
}

/// 返回 Coding / Agent Plan 种子目录（`arkPlanModels` + `arkPlanImages` + `arkPlanVideos`）。
pub fn ark_plan_seed_models(spec: &ProviderSpec, allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    ARK_PLAN_MODELS
        .iter()
        .chain(ARK_PLAN_IMAGES.iter())
        .chain(ARK_PLAN_VIDEOS.iter())
        .filter(|m| allowed.as_ref().is_none_or(|s| s.contains(m.id)))
        .map(|m| {
            let mut obj = Map::new();
            obj.insert("id".into(), json!(m.id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!("volcengine"));
            enrich_entry(spec, obj)
        })
        .collect()
}

/// 合并上游 `/models` 响应（Plan 渠道同时补充缺失的 `arkPlanModels` + `arkPlanImages`）。
pub fn catalog_models(
    spec: &ProviderSpec,
    models_body: &Value,
    allowlist: Option<&[String]>,
) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    let mut order = Vec::new();
    let mut by_id: BTreeMap<String, Map<String, Value>> = BTreeMap::new();

    if let Some(items) = models_body.get("data").and_then(Value::as_array) {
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

    if spec.is_plan {
        for seed in ARK_PLAN_MODELS
            .iter()
            .chain(ARK_PLAN_IMAGES.iter())
            .chain(ARK_PLAN_VIDEOS.iter())
        {
            if !by_id.contains_key(seed.id) {
                order.push(seed.id.to_string());
                let mut obj = Map::new();
                obj.insert("id".into(), json!(seed.id));
                obj.insert("object".into(), json!("model"));
                obj.insert("owned_by".into(), json!("volcengine"));
                by_id.insert(seed.id.to_string(), obj);
            }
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
            out.push(enrich_entry(spec, obj));
        }
    }
    out
}
