//! Open Design 模型目录归一化、种子元数据、Design Plan 额度扣除倍率与输出上限修正。
//!
//! 与 Magpie `@magpie-community/opencode-opendesign-auth`（`models.mjs`、`rates.mjs`、`index.mjs`）对齐：
//! - `GET https://amr-link.open-design.ai/v1/models` 返回当前账号套餐可用的模型列表；
//! - 合并内置种子表（展示名、实测思考档位 `efforts`、缺失时的上下限与输入模态并集，如 `deepseek-v4.1-flash-eco`
//!   保留 `image` 输入模态）；
//! - 对目录中声明偏高的模型应用实测输出上限（`glm-5.3-flash` → `131_072`，`gemini-3.8-flash` → `65_536`）；
//! - 过滤掉纯视频 / 纯图像等输出不含 `text` 的媒体模型（网关无对应视频/生图入口）；
//! - 为每个对话模型标注 `preferred_api`、`preferred_protocol`、`supported_apis`、`protocols`、`limit`、
//!   归一化 `capabilities`、`reasoning_efforts` 以及 Design Plan 扣除倍率 `rate` / `rate_multiplier`。

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    canonical_supported_api, extract_model_protocols_and_apis, is_passthrough_protocol,
};

const DEFAULT_CONTEXT_LIMIT: u64 = 200_000;
const DEFAULT_OUTPUT_LIMIT: u64 = 32_000;
const INPUT_MODALITIES: &[&str] = &["text", "image", "audio", "video", "file"];
const SERVED_APIS: [&str; 3] = ["chat.completions", "responses", "messages"];

fn protocols_for_apis(apis: &[&str]) -> Vec<&'static str> {
    let mut out = Vec::new();
    if apis.contains(&"chat.completions") {
        out.push("openai");
    }
    if apis.contains(&"responses") {
        out.push("openai_responses");
    }
    if apis.contains(&"messages") {
        out.push("anthropic");
    }
    out
}

/// 内置种子模型元数据（来自 Magpie `models.mjs`）。
#[derive(Debug, Clone, Copy)]
pub struct SeedModel {
    /// 模型 ID。
    pub id: &'static str,
    /// 友好展示名。
    pub name: &'static str,
    /// 上下文窗口上限。
    pub context: u64,
    /// 输出上限（应用 [`OUTPUT_CAPS`] 前的原始目录值）。
    pub output: u64,
    /// 除 `text` 外的输入模态。
    pub input: &'static [&'static str],
    /// 厂商成本词（仅作未知模型的倍率兜底）。
    pub cost: &'static str,
    /// 厂商能力词（`advanced` / `standard`）。
    pub capability: &'static str,
    /// 实测可用的 `reasoning_effort` 档位（空数组表示不思考）。
    pub efforts: &'static [&'static str],
}

const EFFORTS_LHM: &[&str] = &["low", "high", "max"];
const EFFORTS_NONE: &[&str] = &[];

/// Open Design 聊天模型种子表（与 Magpie `models.mjs` 对齐）。
pub const SEED_MODELS: &[SeedModel] = &[
    SeedModel {
        id: "claude-haiku-5.5",
        name: "Claude Haiku 5.5",
        context: 1_000_000,
        output: 132_000,
        input: &["image", "file"],
        cost: "low",
        capability: "standard",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "deepseek-v4-flash",
        name: "DeepSeek V4 Flash",
        context: 1_048_000,
        output: 232_000,
        input: &[],
        cost: "medium",
        capability: "standard",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "deepseek-v4-flash-vision-exp",
        name: "DeepSeek V4 Flash Vision (exp)",
        context: 1_048_000,
        output: 232_000,
        input: &["image"],
        cost: "medium",
        capability: "standard",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "deepseek-v4-pro",
        name: "DeepSeek V4 Pro",
        context: 1_048_000,
        output: 232_000,
        input: &[],
        cost: "high",
        capability: "advanced",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "deepseek-v4.1-flash",
        name: "DeepSeek V4.1 Flash",
        context: 1_048_000,
        output: 232_000,
        input: &["image"],
        cost: "low",
        capability: "advanced",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "deepseek-v4.1-flash-eco",
        name: "DeepSeek V4.1 Flash Eco",
        context: 1_048_000,
        output: 232_000,
        input: &["image"],
        cost: "low",
        capability: "advanced",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "glm-5.3-flash",
        name: "GLM 5.3 Flash",
        context: 1_048_000,
        output: 232_000,
        input: &["image", "video"],
        cost: "low",
        capability: "advanced",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "glm-5.3-flashx",
        name: "GLM 5.3 FlashX",
        context: 1_000_000,
        output: 232_000,
        input: &["image", "file", "video"],
        cost: "medium",
        capability: "advanced",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "gpt-6-luna",
        name: "GPT-6 Luna",
        context: 1_050_000,
        output: 304_000,
        input: &["image", "file"],
        cost: "low",
        capability: "standard",
        efforts: EFFORTS_NONE,
    },
    SeedModel {
        id: "kimi-k2.7-code",
        name: "Kimi K2.7 Code",
        context: 262_000,
        output: 262_000,
        input: &["image"],
        cost: "medium",
        capability: "advanced",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "mimo-v2.6-flash",
        name: "MiMo V2.6 Flash",
        context: 1_048_000,
        output: 232_000,
        input: &["image", "audio", "video"],
        cost: "low",
        capability: "standard",
        efforts: EFFORTS_LHM,
    },
    SeedModel {
        id: "mimo-v2.6-pro",
        name: "MiMo V2.6 Pro",
        context: 1_048_000,
        output: 232_000,
        input: &["image", "audio", "video"],
        cost: "medium",
        capability: "advanced",
        efforts: EFFORTS_LHM,
    },
];

/// Design Plan 官方公布的额度扣除倍率表（`https://open-design.ai/zh/model-credits/`，与 `rates.mjs` 对齐）。
pub const RATES: &[(&str, f64)] = &[
    ("claude-haiku-5.5", 2.0),
    ("deepseek-v4-flash", 1.0),
    ("deepseek-v4-flash-vision-exp", 1.0),
    ("deepseek-v4-pro", 1.0),
    ("deepseek-v4.1-flash", 0.5),
    ("deepseek-v4.1-flash-eco", 0.27),
    ("glm-5.3-flash", 1.0),
    ("glm-5.3-flashx", 2.0),
    ("gpt-6-luna", 4.0),
    ("hy4-preview", 1.0),
    ("kimi-k2.7-code", 1.0),
    ("mimo-v2.6-flash", 1.0),
    ("mimo-v2.6-pro", 1.0),
    ("minimax-m3.1-flash", 1.0),
];

/// 实测低于目录声明值的模型输出上限（Magpie #827）。
pub const OUTPUT_CAPS: &[(&str, u64)] = &[("glm-5.3-flash", 131_072), ("gemini-3.8-flash", 65_536)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaKind {
    Image,
    Video,
}

/// 按 ID 查种子模型。
pub fn seed_model(id: &str) -> Option<&'static SeedModel> {
    SEED_MODELS.iter().find(|m| m.id == id)
}

/// 每个模型首选的 `amr-link` API（与 Magpie `MODEL_WIRE` 对齐；所有模型均同时支持全部三条 API）。
pub fn preferred_api(model_id: &str) -> &'static str {
    match model_id {
        "claude-haiku-5.5" | "deepseek-v4-pro" => "responses",
        "glm-5.3-flash" => "messages",
        _ => "chat.completions",
    }
}

/// 首选 API 对应的 ZenPie 协议名。
pub fn api_to_protocol(api: &str) -> &'static str {
    match api {
        "messages" => "anthropic",
        "responses" => "openai_responses",
        _ => "openai",
    }
}

/// 计算模型的 Design Plan 额度扣除倍率（优先查 [`RATES`]，未知模型回退到目录 `cost` 词）。
pub fn rate_multiplier(model_id: &str, catalog_cost: Option<&str>) -> Option<f64> {
    if let Some(&(_, r)) = RATES.iter().find(|&&(id, _)| id == model_id) {
        return Some(r);
    }
    match catalog_cost.map(str::trim) {
        Some("low") => Some(0.5),
        Some("medium") => Some(1.0),
        Some("high") => Some(2.0),
        Some("very_high") => Some(4.0),
        _ => None,
    }
}

/// 格式化倍率标签（如 `0.5` → `"x0.5"`、`2.0` → `"x2"`、`0.27` → `"x0.27"`）。
pub fn format_rate(rate: f64) -> String {
    if (rate - rate.round()).abs() < 1e-9 {
        format!("x{}", rate.round() as i64)
    } else {
        format!("x{rate}")
    }
}

/// 查找某模型的实测输出上限。
pub fn output_cap(model_id: &str) -> Option<u64> {
    OUTPUT_CAPS
        .iter()
        .find(|&&(id, _)| id == model_id)
        .map(|&(_, cap)| cap)
}

/// 从模块设置中解析可选模型白名单（`{"models": [...]}`）；未配置返回 `Ok(None)`。
pub fn parse_allowlist(settings: &Value) -> Result<Option<Vec<String>>, PluginError> {
    let Some(obj) = settings.as_object() else {
        if settings.is_null() {
            return Ok(None);
        }
        return Err(PluginError::invalid_input(
            "provider-opendesign 设置必须是 JSON 对象",
        ));
    };
    let Some(models_val) = obj.get("models") else {
        return Ok(None);
    };
    if models_val.is_null() {
        return Ok(None);
    }
    let Some(arr) = models_val.as_array() else {
        return Err(PluginError::invalid_input(
            "`models` 必须是模型 ID 字符串数组",
        ));
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(id) = entry
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_whitespace))
        else {
            return Err(PluginError::invalid_input(
                "`models` 中的每一项都必须是非空且不含空白的模型 ID",
            ));
        };
        out.push(id.to_string());
    }
    Ok(Some(out))
}

fn positive_u64(v: Option<&Value>) -> Option<u64> {
    v.and_then(|val| {
        val.as_u64().or_else(|| {
            val.as_f64()
                .filter(|n| n.is_finite() && *n > 0.0)
                .map(|n| n as u64)
        })
    })
    .filter(|&n| n > 0)
}

fn classify_media_model(id: &str, item: Option<&Value>) -> Option<MediaKind> {
    let lower = id.trim().to_ascii_lowercase();
    let bare = lower.rsplit_once('/').map_or(lower.as_str(), |(_, b)| b);
    if bare.starts_with("seedream")
        || bare.contains("seedream")
        || bare.starts_with("gpt-image")
        || bare.starts_with("imagen")
        || bare.starts_with("nano-banana")
    {
        return Some(MediaKind::Image);
    }
    if bare.starts_with("veo")
        || bare.starts_with("sora")
        || bare.contains("seedance")
        || bare.starts_with("wan-")
        || bare.starts_with("wan2")
        || bare.starts_with("magi-")
    {
        return Some(MediaKind::Video);
    }
    if let Some(v) = item
        && let Some(outputs) = v
            .pointer("/architecture/output_modalities")
            .or_else(|| v.get("output_modalities"))
            .and_then(Value::as_array)
        && !outputs.is_empty()
        && !outputs
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("text"))
    {
        if outputs
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("video"))
        {
            return Some(MediaKind::Video);
        }
        if outputs
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("image"))
        {
            return Some(MediaKind::Image);
        }
    }
    None
}

/// 若条目既不是对话/透传模型，也不是生图/视频生成模型（例如纯音频/TTS），则跳过。
fn is_unsupported_model(id: &str, item: &Value) -> bool {
    if classify_media_model(id, Some(item)).is_some() {
        return false;
    }
    if let Some(obj) = item.as_object() {
        let (protos, _) = extract_model_protocols_and_apis(id, obj);
        if protos.iter().any(|p| is_passthrough_protocol(p)) {
            return false;
        }
    }
    if let Some(outputs) = item
        .pointer("/architecture/output_modalities")
        .or_else(|| item.get("output_modalities"))
        .and_then(Value::as_array)
        && !outputs.is_empty()
        && !outputs
            .iter()
            .filter_map(Value::as_str)
            .any(|m| m.eq_ignore_ascii_case("text"))
    {
        return true;
    }
    let lower = id.trim().to_ascii_lowercase();
    lower.starts_with("whisper-") || lower.starts_with("tts-") || lower.contains("-tts")
}

/// 将 `GET /v1/models` 响应合并种子表与倍率表，输出本插件可服务的对话模型列表。
pub fn catalog_models(models_body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> =
        allowlist.map(|list| list.iter().map(String::as_str).collect());
    let Some(items) = models_body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for item in items {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        if let Some(set) = &allowed
            && !set.contains(id)
        {
            continue;
        }
        if is_unsupported_model(id, item) {
            continue;
        }
        out.push(normalize_model(id, Some(item)));
    }
    out
}

/// 离线种子目录（未登录或测试对比用）。
pub fn seed_catalog() -> Vec<Value> {
    SEED_MODELS
        .iter()
        .map(|s| normalize_model(s.id, None))
        .collect()
}

fn normalize_model(id: &str, item: Option<&Value>) -> Value {
    let seed = seed_model(id);
    let meta = item.and_then(|v| v.get("metadata")).unwrap_or(&Value::Null);

    let context = positive_u64(meta.get("context_limit"))
        .or_else(|| item.and_then(|v| positive_u64(v.get("context_length"))))
        .or_else(|| seed.map(|s| s.context))
        .unwrap_or(DEFAULT_CONTEXT_LIMIT);

    let raw_output = positive_u64(meta.get("context_budget"))
        .or_else(|| item.and_then(|v| positive_u64(v.get("max_tokens"))))
        .or_else(|| seed.map(|s| s.output))
        .unwrap_or(DEFAULT_OUTPUT_LIMIT);
    let output = output_cap(id)
        .map_or(raw_output, |cap| raw_output.min(cap))
        .min(context);

    // 输入模态取种子与实时目录的并集（Magpie #829：实时目录漏报 image 时不抹掉种子已验证的模态）
    let mut extra_inputs = BTreeSet::new();
    if let Some(s) = seed {
        for &m in s.input {
            if m != "text" {
                extra_inputs.insert(m.to_string());
            }
        }
    }
    if let Some(arr) = item
        .and_then(|v| {
            v.pointer("/architecture/input_modalities")
                .or_else(|| v.get("input_modalities"))
        })
        .and_then(Value::as_array)
    {
        for m in arr.iter().filter_map(Value::as_str) {
            if m != "text" && !m.is_empty() {
                extra_inputs.insert(m.to_string());
            }
        }
    }

    let mut input_list = vec!["text".to_string()];
    for m in &extra_inputs {
        input_list.push(m.clone());
    }
    let mut input_map = Map::new();
    for &modality in INPUT_MODALITIES {
        let present = modality == "text" || extra_inputs.contains(modality);
        input_map.insert(modality.into(), json!(present));
    }

    let cost_word = meta
        .get("cost")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| seed.map(|s| s.cost));
    let capability_word = meta
        .get("capability")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| seed.map(|s| s.capability));

    let efforts: Vec<&str> = seed.map_or_else(Vec::new, |s| s.efforts.to_vec());
    let reasoning = if seed.is_some() {
        !efforts.is_empty()
    } else {
        capability_word == Some("advanced")
    };

    let (extracted_protos, extracted_apis) = item
        .and_then(Value::as_object)
        .map(|obj| extract_model_protocols_and_apis(id, obj))
        .unwrap_or_default();
    let pure_passthrough =
        !extracted_protos.is_empty() && extracted_protos.iter().all(|p| is_passthrough_protocol(p));

    let display_name = seed.map_or(id, |s| s.name);
    let attachment = input_map["image"].as_bool().unwrap_or(false)
        || input_map["file"].as_bool().unwrap_or(false);

    if let Some(media_kind) = classify_media_model(id, item) {
        let (proto, modality, is_image, is_video) = match media_kind {
            MediaKind::Image => ("images", "image", true, false),
            MediaKind::Video => ("videos", "video", false, true),
        };
        let mut out = json!({
            "id": id,
            "display_name": display_name,
            "preferred_api": proto,
            "preferred_protocol": proto,
            "supported_apis": [proto],
            "protocols": [proto],
            "limit": {
                "context": context,
                "output": output,
            },
            "input_modalities": input_list,
            "output_modalities": [modality],
            "capabilities": {
                "reasoning": false,
                "tool_call": false,
                "attachment": attachment,
                "output_modalities": [modality],
                "input": Value::Object(input_map),
                "output": {"text": false, "image": is_image, "video": is_video},
            },
            "web_search": {
                "protocols": [],
                "with_function_tools": false,
                "quirks": [],
            },
            "reasoning_efforts": [],
        });
        if let Some(mult) = rate_multiplier(id, cost_word) {
            out["rate"] = json!(format_rate(mult));
            out["rate_multiplier"] = json!(mult);
        }
        return out;
    }

    if pure_passthrough {
        let pref_proto = extracted_protos[0].clone();
        let pref_api = canonical_supported_api(&pref_proto).unwrap_or("embeddings");
        let output_mods = item
            .and_then(|v| {
                v.pointer("/architecture/output_modalities")
                    .or_else(|| v.get("output_modalities"))
            })
            .filter(|v| v.is_array())
            .cloned()
            .unwrap_or_else(|| json!([]));
        let mut out = json!({
            "id": id,
            "display_name": display_name,
            "preferred_api": pref_api,
            "preferred_protocol": pref_proto,
            "supported_apis": extracted_apis,
            "protocols": extracted_protos,
            "limit": {
                "context": context,
                "output": output,
            },
            "input_modalities": input_list,
            "output_modalities": output_mods,
            "capabilities": {
                "reasoning": false,
                "tool_call": false,
                "attachment": attachment,
                "input": Value::Object(input_map),
                "output": {"text": false, "image": false, "video": false},
            },
            "reasoning_efforts": [],
        });
        if let Some(mult) = rate_multiplier(id, cost_word) {
            out["rate"] = json!(format_rate(mult));
            out["rate_multiplier"] = json!(mult);
        }
        return out;
    }

    let pref_api = preferred_api(id);
    let pref_proto = api_to_protocol(pref_api);
    let mut apis: Vec<String> = SERVED_APIS.iter().map(|s| (*s).to_string()).collect();
    for api in extracted_apis {
        if !apis.iter().any(|x| x == &api) {
            apis.push(api);
        }
    }
    let mut protos: Vec<String> = protocols_for_apis(&SERVED_APIS)
        .into_iter()
        .map(str::to_string)
        .collect();
    for p in extracted_protos {
        if !protos.iter().any(|x| x == &p) {
            protos.push(p);
        }
    }

    let mut out = json!({
        "id": id,
        "display_name": display_name,
        "preferred_api": pref_api,
        "preferred_protocol": pref_proto,
        "supported_apis": apis,
        "protocols": protos,
        "limit": {
            "context": context,
            "output": output,
        },
        "input_modalities": input_list,
        "output_modalities": ["text"],
        "capabilities": {
            "reasoning": reasoning,
            "tool_call": true,
            "attachment": attachment,
            "input": Value::Object(input_map),
            "output": {"text": true, "image": false, "video": false},
        },
        "web_search": {
            "protocols": [],
            "with_function_tools": false,
            "quirks": [],
        },
        "reasoning_efforts": efforts,
    });
    if let Some(mult) = rate_multiplier(id, cost_word) {
        out["rate"] = json!(format_rate(mult));
        out["rate_multiplier"] = json!(mult);
    }
    out
}
