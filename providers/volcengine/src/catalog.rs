//! Volcengine Ark 模型目录解析、原生搜索能力注入（`ark_minimal_tool`）与
//! Plan 种子目录（`arkPlanModels` + `arkPlanImages`）。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    canonical_supported_api, extract_model_protocols_and_apis, is_passthrough_protocol,
};

use crate::ProviderSpec;

const DEFAULT_CONTEXT_LIMIT: u64 = 128_000;
const DEFAULT_OUTPUT_LIMIT: u64 = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaKind {
    Image,
    Video,
}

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
            "provider-volcengine 设置必须是 JSON 对象",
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

    if let Some(kind) = meta.and_then(|m| m.media_kind) {
        let (proto, modality, is_image, is_video) = match kind {
            MediaKind::Image => ("images", "image", true, false),
            MediaKind::Video => ("videos", "video", false, true),
        };
        obj.insert(
            "capabilities".into(),
            json!({
                "reasoning": false,
                "tool_call": false,
                "supports_images": true,
                "attachment": true,
                "output_modalities": [modality],
                "input": { "text": true, "image": true, "audio": false, "video": false, "file": false },
                "output": { "text": false, "image": is_image, "video": is_video },
            }),
        );
        obj.insert("supported_apis".into(), json!([proto]));
        obj.insert("protocols".into(), json!([proto]));
        obj.insert("preferred_api".into(), json!(proto));
        obj.insert("preferred_protocol".into(), json!(proto));
        obj.insert(
            "web_search".into(),
            json!({
                "protocols": [],
                "with_function_tools": false,
                "quirks": [],
            }),
        );
        obj.remove("reasoning_efforts");
        obj.remove("default_reasoning_effort");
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
