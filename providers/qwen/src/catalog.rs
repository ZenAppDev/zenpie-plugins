//! Alibaba Qwen / Bailian 模型目录解析与 Token Plan 种子目录回退（`alibabaPlanModels`）。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    canonical_supported_api, extract_model_protocols_and_apis, is_passthrough_protocol,
};

use crate::ProviderSpec;

const DEFAULT_CONTEXT_LIMIT: u64 = 131_072;
const DEFAULT_OUTPUT_LIMIT: u64 = 16_384;
const CHAT_APIS: [&str; 2] = ["chat.completions", "messages"];
const CHAT_PROTOCOLS: [&str; 2] = ["openai", "anthropic"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaKind {
    Image,
    Video,
}

struct MediaSeed {
    id: &'static str,
    kind: MediaKind,
}

const DASHSCOPE_MEDIA_SEEDS: &[MediaSeed] = &[
    MediaSeed {
        id: "wanx2.1-t2i-turbo",
        kind: MediaKind::Image,
    },
    MediaSeed {
        id: "wanx2.1-t2i-plus",
        kind: MediaKind::Image,
    },
    MediaSeed {
        id: "qwen-image",
        kind: MediaKind::Image,
    },
    MediaSeed {
        id: "wan2.1-t2v-turbo",
        kind: MediaKind::Video,
    },
    MediaSeed {
        id: "wan2.1-t2v-plus",
        kind: MediaKind::Video,
    },
    MediaSeed {
        id: "wan2.1-i2v-turbo",
        kind: MediaKind::Video,
    },
];

fn classify_media_model(id: &str) -> Option<MediaKind> {
    let lower = id.trim().to_ascii_lowercase();
    if lower.starts_with("wan2")
        || lower.starts_with("wanx") && (lower.contains("t2v") || lower.contains("i2v"))
        || lower.contains("-t2v")
        || lower.contains("-i2v")
        || lower.contains("-kf2v")
    {
        if lower.contains("t2i") || lower.contains("i2i") {
            return Some(MediaKind::Image);
        }
        return Some(MediaKind::Video);
    }
    if lower.starts_with("wanx")
        || lower == "qwen-image"
        || lower.starts_with("qwen-image-")
        || lower.contains("-t2i")
        || lower.contains("-i2i")
    {
        return Some(MediaKind::Image);
    }
    None
}

struct KnownModel {
    id: &'static str,
    context: u64,
    output: u64,
    reasoning: bool,
    supports_images: bool,
    efforts: &'static [&'static str],
}

const ALIBABA_PLAN_MODELS: &[KnownModel] = &[
    KnownModel {
        id: "qwen3.5-plus",
        context: 1_000_000,
        output: 65_536,
        reasoning: true,
        supports_images: true,
        efforts: &["none", "low", "medium", "high"],
    },
    KnownModel {
        id: "qwen3-max-2026-01-23",
        context: 262_144,
        output: 65_536,
        reasoning: true,
        supports_images: false,
        efforts: &["none", "low", "medium", "high"],
    },
    KnownModel {
        id: "qwen3-coder-next",
        context: 262_144,
        output: 65_536,
        reasoning: true,
        supports_images: false,
        efforts: &["none", "low", "medium", "high"],
    },
    KnownModel {
        id: "qwen3-coder-plus",
        context: 1_000_000,
        output: 65_536,
        reasoning: true,
        supports_images: false,
        efforts: &["none", "low", "medium", "high"],
    },
    KnownModel {
        id: "glm-5",
        context: 202_752,
        output: 16_384,
        reasoning: true,
        supports_images: false,
        efforts: &["none", "high"],
    },
    KnownModel {
        id: "glm-4.7",
        context: 200_000,
        output: 128_000,
        reasoning: true,
        supports_images: false,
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
    KnownModel {
        id: "MiniMax-M2.5",
        context: 204_800,
        output: 131_072,
        reasoning: true,
        supports_images: false,
        efforts: &[],
    },
];

fn find_known(id: &str) -> Option<KnownModel> {
    let lower = id.trim().to_ascii_lowercase();
    if let Some(exact) = ALIBABA_PLAN_MODELS
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(&lower))
    {
        return Some(KnownModel {
            id: exact.id,
            context: exact.context,
            output: exact.output,
            reasoning: exact.reasoning,
            supports_images: exact.supports_images,
            efforts: exact.efforts,
        });
    }
    if lower.starts_with("qwen4") || lower.starts_with("qwen-4") {
        return Some(KnownModel {
            id: "qwen4",
            context: 262_144,
            output: 65_536,
            reasoning: true,
            supports_images: lower.contains("vl"),
            efforts: &["none", "low", "high", "xhigh"],
        });
    }
    if lower.starts_with("qwen3.8") || lower.starts_with("qwen3-8") {
        return Some(KnownModel {
            id: "qwen3.8",
            context: 262_144,
            output: 65_536,
            reasoning: true,
            supports_images: lower.contains("vl"),
            efforts: &["low", "medium", "xhigh"],
        });
    }
    if lower.starts_with("qwen3") || lower.starts_with("qwq") || lower.starts_with("qvq") {
        return Some(KnownModel {
            id: "qwen3",
            context: 131_072,
            output: 32_768,
            reasoning: true,
            supports_images: lower.contains("vl") || lower.starts_with("qvq"),
            efforts: &["none", "low", "medium", "high"],
        });
    }
    if lower.starts_with("qwen-vl") || lower.contains("-vl-") {
        return Some(KnownModel {
            id: "qwen-vl",
            context: 131_072,
            output: 8_192,
            reasoning: false,
            supports_images: true,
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
            "provider-qwen 设置必须是 JSON 对象",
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

    if let Some(media_kind) = classify_media_model(&id) {
        let (proto, modality, is_image, is_video) = match media_kind {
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

/// 当 Token Plan `/models` 不可用或为空时的 `alibabaPlanModels` 种子目录回退。
pub fn alibaba_plan_models(allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> = allowlist.map(|l| l.iter().map(String::as_str).collect());
    ALIBABA_PLAN_MODELS
        .iter()
        .filter(|m| allowed.as_ref().is_none_or(|s| s.contains(m.id)))
        .map(|m| {
            let mut obj = Map::new();
            obj.insert("id".into(), json!(m.id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!("alibaba"));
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

    for seed in DASHSCOPE_MEDIA_SEEDS {
        if !by_id.contains_key(seed.id) {
            order.push(seed.id.to_string());
            let mut obj = Map::new();
            obj.insert("id".into(), json!(seed.id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!("alibaba"));
            let modality = match seed.kind {
                MediaKind::Image => "image",
                MediaKind::Video => "video",
            };
            obj.insert("output_modalities".into(), json!([modality]));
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
