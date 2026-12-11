//! MiniMax 模型目录解析、能力元数据补全与按站点白名单过滤。
//!
//! 实时拉取 `GET https://{host}/v1/models`（带站点 Key），过滤纯媒体 / 向量类非对话模型，
//! 并结合 MiniMax 官方与 Magpie 目录中已实测的上下文 / 输出上限、多模态输入和推理能力做元数据补全：
//!
//! - `MiniMax-M4`：1M 上下文（1,048,536）、262,144 输出、支持文本 / 图片 / 视频输入、支持思考与工具调用；
//! - `MiniMax-M3` / `MiniMax-M3.1-Flash`（含 Preview）：1M 上下文（1,048,576）、524,288 输出、支持文本 / 图片 / 视频输入；
//! - `MiniMax-M2.7` / `M2.5` / `M2.1`（含 `-highspeed`）及 `MiniMax-M2`：204,800 上下文、131,072 输出、文本输入；
//! - 未来新模型：保留上游原始字段并赋予合理缺省值，避免新上线模型被过滤掉。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    canonical_supported_api, extract_model_protocols_and_apis, is_passthrough_protocol,
};

use crate::{Region, Site};

/// 未知未来对话模型的缺省上下文窗口。
const DEFAULT_CONTEXT_LIMIT: u64 = 204_800;
/// 未知未来对话模型的缺省输出上限。
const DEFAULT_OUTPUT_LIMIT: u64 = 131_072;

/// MiniMax 对话模型支持的兼容推理 API 列表。
const SUPPORTED_APIS: [&str; 3] = ["chat.completions", "responses", "messages"];

/// 已知 MiniMax 对话模型的静态能力元数据。
#[derive(Debug, Clone, Copy)]
struct KnownModel {
    context: u64,
    output: u64,
    image_input: bool,
    video_input: bool,
    reasoning: bool,
    tool_call: bool,
    preferred_api: &'static str,
    efforts: &'static [&'static str],
}

fn known_model(id: &str) -> Option<KnownModel> {
    let lower = id.to_ascii_lowercase();
    if lower == "minimax-m4" || lower.starts_with("minimax-m4-") || lower.starts_with("minimax-m4.")
    {
        return Some(KnownModel {
            context: 1_048_536,
            output: 262_144,
            image_input: true,
            video_input: true,
            reasoning: true,
            tool_call: true,
            preferred_api: "messages",
            efforts: &["low", "medium", "high", "xhigh", "max"],
        });
    }
    if lower.starts_with("minimax-m3.1") || lower.starts_with("minimax-m3-1") {
        return Some(KnownModel {
            context: 1_048_576,
            output: 524_288,
            image_input: true,
            video_input: true,
            reasoning: true,
            tool_call: true,
            preferred_api: "messages",
            efforts: &["low", "medium", "high", "xhigh", "max"],
        });
    }
    if lower == "minimax-m3" || lower.starts_with("minimax-m3-") || lower.starts_with("minimax-m3.")
    {
        return Some(KnownModel {
            context: 1_048_576,
            output: 524_288,
            image_input: true,
            video_input: true,
            reasoning: true,
            tool_call: true,
            preferred_api: "messages",
            efforts: &["none", "high"],
        });
    }
    if lower == "minimax-m2" || lower.starts_with("minimax-m2.") || lower.starts_with("minimax-m2-")
    {
        return Some(KnownModel {
            context: 204_800,
            output: 131_072,
            image_input: false,
            video_input: false,
            reasoning: true,
            tool_call: true,
            preferred_api: "messages",
            efforts: &[],
        });
    }
    None
}

/// 校验模型 ID 格式（非空、不含空白或控制字符）。
pub fn is_model_id(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaKind {
    Image,
    Video,
}

const MEDIA_SEEDS: &[(&str, MediaKind)] = &[
    ("image-01", MediaKind::Image),
    ("MiniMax-Hailuo-02", MediaKind::Video),
    ("T2V-01", MediaKind::Video),
    ("I2V-01", MediaKind::Video),
];

fn classify_media_model(id: &str) -> Option<MediaKind> {
    let lower = id.trim().to_ascii_lowercase();
    if lower.starts_with("image-") {
        return Some(MediaKind::Image);
    }
    if lower.starts_with("minimax-hailuo")
        || lower.starts_with("hailuo-")
        || lower.starts_with("video-")
        || lower.starts_with("t2v-")
        || lower.starts_with("i2v-")
        || lower.starts_with("s2v-")
    {
        return Some(MediaKind::Video);
    }
    None
}

/// 过滤明显不是文本对话、图像/视频生成或透传推理的纯音频/音乐模型。
fn is_non_chat_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    for prefix in ["speech-", "music-", "t2a-"] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    false
}

/// 从模块设置解析该站点可选的模型白名单。
///
/// 支持 `{"minimax": {"models": [...]}, "minimax-cn": {"models": [...]}}`，
/// 亦兼容短键名 `"global"` 与 `"cn"`。未配置时返回 `Ok(None)`（不过滤）。
pub fn parse_allowlist(settings: &Value, site: &Site) -> Result<Option<Vec<String>>, PluginError> {
    let Some(obj) = settings.as_object() else {
        if settings.is_null() {
            return Ok(None);
        }
        return Err(PluginError::invalid_input(
            "provider-minimax 设置必须是 JSON 对象",
        ));
    };
    let short_key = match site.region {
        Region::Global => "global",
        Region::China => "cn",
    };
    let section = obj.get(site.id).or_else(|| obj.get(short_key));
    let Some(section) = section else {
        return Ok(None);
    };
    let Some(section_obj) = section.as_object() else {
        return Err(PluginError::invalid_input(format!(
            "`{}` 设置必须是 JSON 对象",
            site.id
        )));
    };
    let Some(models_val) = section_obj.get("models") else {
        return Ok(None);
    };
    if models_val.is_null() {
        return Ok(None);
    }
    let Some(arr) = models_val.as_array() else {
        return Err(PluginError::invalid_input(
            "`models` 必须是合法的模型 ID 字符串数组",
        ));
    };
    let mut allowlist = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(id) = entry.as_str().filter(|s| is_model_id(s)) else {
            return Err(PluginError::invalid_input(
                "`models` 里的每一项都必须是合法的非空模型 ID",
            ));
        };
        allowlist.push(id.to_string());
    }
    Ok(Some(allowlist))
}

fn positive_u64(value: Option<&Value>, fallback: u64) -> u64 {
    value
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(fallback)
}

fn normalize_efforts(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let norm = raw.trim().to_ascii_lowercase();
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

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

/// 将 `/v1/models` 响应转换为归一化对话模型目录，保留上游顺序与原始字段。
pub fn catalog_models(models_body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    if allowlist.is_some_and(<[String]>::is_empty) {
        return Vec::new();
    }
    let allowed: Option<BTreeSet<&str>> =
        allowlist.map(|list| list.iter().map(String::as_str).collect());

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
        if !is_model_id(id) || is_non_chat_model(id) {
            continue;
        }
        if !by_id.contains_key(id) {
            order.push(id.to_string());
        }
        by_id.insert(id.to_string(), obj.clone());
    }

    for &(seed_id, _) in MEDIA_SEEDS {
        if !by_id.contains_key(seed_id) {
            order.push(seed_id.to_string());
            let mut obj = Map::new();
            obj.insert("id".into(), json!(seed_id));
            obj.insert("object".into(), json!("model"));
            obj.insert("owned_by".into(), json!("minimax"));
            by_id.insert(seed_id.to_string(), obj);
        }
    }

    let mut out = Vec::new();
    for id in order {
        if let Some(set) = &allowed
            && !set.contains(id.as_str())
        {
            continue;
        }
        let Some(mut obj) = by_id.remove(&id) else {
            continue;
        };

        if let Some(media_kind) = classify_media_model(&id) {
            if obj
                .get("display_name")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                obj.insert("display_name".into(), json!(id));
            }
            let (proto, modality, is_image, is_video) = match media_kind {
                MediaKind::Image => ("images", "image", true, false),
                MediaKind::Video => ("videos", "video", false, true),
            };
            obj.insert(
                "capabilities".into(),
                json!({
                    "reasoning": false,
                    "tool_call": false,
                    "attachment": true,
                    "output_modalities": [modality],
                    "input": {
                        "text": true,
                        "image": true,
                        "audio": false,
                        "video": false,
                        "file": false,
                    },
                    "output": {
                        "text": false,
                        "image": is_image,
                        "video": is_video,
                    },
                }),
            );
            obj.insert(
                "web_search".into(),
                json!({
                    "protocols": [],
                    "with_function_tools": false,
                    "quirks": [],
                }),
            );
            obj.insert("supported_apis".into(), json!([proto]));
            obj.insert("protocols".into(), json!([proto]));
            obj.insert("preferred_api".into(), json!(proto));
            obj.insert("preferred_protocol".into(), json!(proto));
            obj.remove("reasoning_efforts");
            obj.remove("default_reasoning_effort");
            out.push(Value::Object(obj));
            continue;
        }

        let meta = known_model(&id);
        let default_ctx = meta.map_or(DEFAULT_CONTEXT_LIMIT, |m| m.context);
        let default_out = meta.map_or(DEFAULT_OUTPUT_LIMIT, |m| m.output);
        let context = positive_u64(obj.get("context_length"), default_ctx);
        let output = positive_u64(obj.get("max_tokens"), default_out).min(context);

        if obj
            .get("display_name")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            obj.insert("display_name".into(), json!(id));
        }

        let (extracted_protos, extracted_apis) = extract_model_protocols_and_apis(&id, &obj);
        let pure_passthrough = !extracted_protos.is_empty()
            && extracted_protos.iter().all(|p| is_passthrough_protocol(p));
        if pure_passthrough {
            let pref_proto = extracted_protos[0].clone();
            let pref_api = canonical_supported_api(&pref_proto).unwrap_or("embeddings");
            obj.insert(
                "limit".into(),
                json!({"context": context, "output": output}),
            );
            obj.insert(
                "capabilities".into(),
                json!({
                    "reasoning": false,
                    "tool_call": false,
                    "attachment": false,
                    "input": {
                        "text": true,
                        "image": false,
                        "audio": false,
                        "video": false,
                        "file": false,
                    },
                    "output": {
                        "text": false,
                        "image": false,
                        "video": false,
                    },
                }),
            );
            if !obj.get("supported_apis").is_some_and(Value::is_array) && !extracted_apis.is_empty()
            {
                obj.insert("supported_apis".into(), json!(extracted_apis));
            }
            obj.insert("protocols".into(), json!(extracted_protos));
            obj.insert("preferred_api".into(), json!(pref_api));
            obj.insert("preferred_protocol".into(), json!(pref_proto));
            obj.remove("reasoning_efforts");
            obj.remove("default_reasoning_effort");
            out.push(Value::Object(obj));
            continue;
        }

        let image_in = meta.is_some_and(|m| m.image_input);
        let video_in = meta.is_some_and(|m| m.video_input);
        let reasoning = meta.is_none_or(|m| m.reasoning);
        let tool_call = meta.is_none_or(|m| m.tool_call);
        let preferred_api = meta.map_or("chat.completions", |m| m.preferred_api);
        let preferred_protocol = match preferred_api {
            "messages" => "anthropic",
            "responses" => "openai_responses",
            _ => "openai",
        };

        obj.insert(
            "limit".into(),
            json!({"context": context, "output": output}),
        );
        obj.insert(
            "capabilities".into(),
            json!({
                "reasoning": reasoning,
                "tool_call": tool_call,
                "attachment": image_in,
                "input": {
                    "text": true,
                    "image": image_in,
                    "audio": false,
                    "video": video_in,
                    "file": false,
                },
                "output": {
                    "text": true,
                    "image": false,
                    "video": false,
                },
            }),
        );
        // MiniMax 端点不支持原生 WebSearch 工具，显式声明空能力以便网关触发插件模拟
        obj.insert(
            "web_search".into(),
            json!({
                "protocols": [],
                "with_function_tools": false,
                "quirks": [],
            }),
        );
        let mut apis: Vec<String> = SUPPORTED_APIS.iter().map(|s| (*s).to_string()).collect();
        for api in extracted_apis {
            if !apis.iter().any(|x| x == &api) {
                apis.push(api);
            }
        }
        let mut protos: Vec<String> = protocols_for_apis(&SUPPORTED_APIS)
            .into_iter()
            .map(str::to_string)
            .collect();
        for p in extracted_protos {
            if !protos.iter().any(|x| x == &p) {
                protos.push(p);
            }
        }
        obj.insert("supported_apis".into(), json!(apis));
        obj.insert("protocols".into(), json!(protos));
        obj.insert("preferred_api".into(), json!(preferred_api));
        obj.insert("preferred_protocol".into(), json!(preferred_protocol));

        let upstream_efforts = normalize_efforts(
            obj.get("reasoning_efforts")
                .or_else(|| obj.get("supported_reasoning_efforts")),
        );
        if !upstream_efforts.is_empty() {
            obj.insert("reasoning_efforts".into(), json!(upstream_efforts));
        } else if let Some(m) = meta
            && !m.efforts.is_empty()
        {
            obj.insert("reasoning_efforts".into(), json!(m.efforts));
        }
        if let Some(default_effort) = obj
            .get("default_reasoning_effort")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            obj.insert("default_reasoning_effort".into(), json!(default_effort));
        }

        out.push(Value::Object(obj));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_upstream_reasoning_efforts_and_default_effort() {
        let body = json!({
            "data": [
                {
                    "id": "MiniMax-M4",
                    "supported_reasoning_efforts": ["Low", "high", "max"],
                    "default_reasoning_effort": "High"
                },
                {
                    "id": "MiniMax-M3.1-Flash"
                },
                {
                    "id": "MiniMax-M3"
                },
                {
                    "id": "MiniMax-M2.7"
                }
            ]
        });
        let out = catalog_models(&body, None);
        assert_eq!(out[0]["reasoning_efforts"], json!(["low", "high", "max"]));
        assert_eq!(out[0]["default_reasoning_effort"], json!("high"));
        assert_eq!(
            out[1]["reasoning_efforts"],
            json!(["low", "medium", "high", "xhigh", "max"])
        );
        assert_eq!(out[2]["reasoning_efforts"], json!(["none", "high"]));
        // M2.x is fixed always-on thinking with no effort levels.
        assert!(out[3].get("reasoning_efforts").is_none());
    }
}
