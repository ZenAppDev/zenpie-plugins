//! OpenCode 推理模型列表解析与静态兜底目录。

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::catalog::{normalize_effort_list, upstream_model_name};
use zenpie_plugins_kit::provider::{is_valid_model_id, normalize_efforts};

use crate::Channel;

pub use crate::oauth::check_api_key;

pub fn parse_allowlist(
    settings: &Value,
    channel: Channel,
) -> Result<Option<Vec<String>>, PluginError> {
    if settings.is_null() {
        return Ok(None);
    }
    let Some(obj) = settings.as_object() else {
        return Err(PluginError::invalid_input(
            "provider-opencode 设置必须是 JSON 对象",
        ));
    };
    let section_key = channel.provider_id();
    let section_val = obj.get(section_key).and_then(Value::as_object);
    let raw = section_val
        .and_then(|sec| sec.get("models"))
        .or_else(|| obj.get("models"));
    let Some(val) = raw else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(arr) = val.as_array() else {
        return Err(PluginError::invalid_input("`models` 必须是字符串数组"));
    };
    let mut out = Vec::new();
    for item in arr {
        let id = item
            .as_str()
            .map(str::trim)
            .filter(|s| is_valid_model_id(s))
            .ok_or_else(|| PluginError::invalid_input("`models` 中存在非法模型 ID"))?;
        if !out.contains(&id.to_string()) {
            out.push(id.to_string());
        }
    }
    Ok(Some(out))
}

pub fn catalog_models(
    body: &Value,
    allowlist: Option<&[String]>,
    include_free: bool,
) -> Result<Vec<Value>, PluginError> {
    let items = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::internal("OpenCode 模型列表缺少 data 数组"))?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| is_valid_model_id(s))
        else {
            continue;
        };
        if let Some(list) = allowlist
            && !list.iter().any(|m| m == id)
        {
            continue;
        }
        if !seen.insert(id.to_string()) {
            continue;
        }
        if kind_is_free_chat(obj) && !include_free {
            continue;
        }
        if let Some(entry) = convert_model(obj, id) {
            out.push(entry);
        }
    }
    Ok(out)
}

fn kind_is_free_chat(obj: &Map<String, Value>) -> bool {
    if obj.get("type").and_then(Value::as_str).unwrap_or("chat") != "chat" {
        return false;
    }
    let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
    if id.ends_with("-free") {
        return true;
    }
    obj.get("cost")
        .and_then(|c| c.get("text"))
        .and_then(|t| t.get("input"))
        .and_then(|i| i.get("price"))
        .and_then(Value::as_f64)
        == Some(0.0)
        && obj
            .get("cost")
            .and_then(|c| c.get("text"))
            .and_then(|t| t.get("output"))
            .and_then(|o| o.get("price"))
            .and_then(Value::as_f64)
            == Some(0.0)
}

fn convert_model(obj: &Map<String, Value>, id: &str) -> Option<Value> {
    let api = obj.get("api").and_then(Value::as_object);
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("chat");
    let mut protocols: Vec<&'static str> = Vec::new();
    let mut apis: Vec<&'static str> = Vec::new();
    let mut preferred_proto = "openai";
    let mut preferred_api = "chat.completions";

    match kind {
        "chat" => {
            let rec = obj
                .get("recommended_api")
                .and_then(Value::as_str)
                .unwrap_or("");
            let has = |k: &str| api.is_some_and(|m| m.get(k).is_some());
            let mut push = |proto: &'static str, api_name: &'static str| {
                if !protocols.contains(&proto) {
                    protocols.push(proto);
                    apis.push(api_name);
                }
            };
            push("openai", "chat.completions");
            if has("responses") {
                push("openai_responses", "responses");
            }
            if has("messages") {
                push("anthropic", "messages");
            }
            if has("generate-content") {
                push("gemini", "gemini");
            }
            match rec {
                "responses" if protocols.contains(&"openai_responses") => {
                    preferred_proto = "openai_responses";
                    preferred_api = "responses";
                }
                "messages" if protocols.contains(&"anthropic") => {
                    preferred_proto = "anthropic";
                    preferred_api = "messages";
                }
                "interactions" | "generate-content" if protocols.contains(&"gemini") => {
                    preferred_proto = "gemini";
                    preferred_api = "gemini";
                }
                _ => {}
            }
        }
        "embedding" => {
            protocols.push("embeddings");
            apis.push("embeddings");
            preferred_proto = "embeddings";
            preferred_api = "embeddings";
        }
        "decision" => {
            protocols.push("systemone");
            apis.push("systemone");
            preferred_proto = "systemone";
            preferred_api = "systemone";
        }
        _ => return None,
    }

    let label = upstream_model_name(obj, id);
    let mut entry = json!({
        "id": id,
        "object": "model",
        "owned_by": "opencode",
        "name": label,
        "protocols": protocols,
        "preferred_protocol": preferred_proto,
        "preferred_api": preferred_api,
        "supported_apis": apis,
    });
    let map = entry.as_object_mut().expect("entry object");

    if let Some(limit) = obj.get("limit").and_then(Value::as_object) {
        let mut l = Map::new();
        if let Some(ctx) = limit
            .get("context")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
        {
            l.insert("context".into(), json!(ctx));
        }
        if let Some(out) = limit
            .get("output")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0)
        {
            l.insert("output".into(), json!(out));
        }
        if !l.is_empty() {
            if let Some(ctx) = l.get("context").and_then(Value::as_u64) {
                map.insert("max_tokens".into(), json!(ctx));
            }
            if let Some(out) = l.get("output").and_then(Value::as_u64) {
                map.insert("max_output_tokens".into(), json!(out));
            }
            map.insert("limit".into(), Value::Object(l));
        }
    }

    if preferred_proto != "embeddings" && preferred_proto != "systemone" {
        let caps = obj.get("capabilities").and_then(Value::as_object);
        let reasoning_cap = caps.and_then(|c| c.get("reasoning"));
        let reasoning_on = reasoning_cap
            .and_then(Value::as_object)
            .and_then(|r| r.get("supported"))
            .and_then(Value::as_bool)
            .or_else(|| reasoning_cap.and_then(Value::as_bool))
            .unwrap_or(false);
        let tool_on = caps
            .and_then(|c| c.get("tools"))
            .and_then(|t| {
                t.get("supported")
                    .and_then(Value::as_bool)
                    .or_else(|| t.as_bool())
            })
            .unwrap_or(true);
        let inputs = obj
            .get("modalities")
            .and_then(|m| m.get("input"))
            .and_then(Value::as_array);
        let supports_images = inputs.is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|m| m.starts_with("image"))
        });
        map.insert(
            "capabilities".into(),
            json!({
                "reasoning": reasoning_on,
                "tool_call": tool_on,
                "supports_images": supports_images,
            }),
        );
        if reasoning_on && let Some(efforts) = reasoning_cap.and_then(|r| r.get("effort")) {
            let norm = normalize_effort_list(&normalize_efforts(Some(efforts)));
            if !norm.is_empty() {
                map.insert("reasoning_efforts".into(), json!(norm));
            }
        }
        if let Some(desc) = obj
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            map.insert("description".into(), json!(desc));
        }
    } else {
        map.insert(
            "capabilities".into(),
            json!({"reasoning": false, "tool_call": false, "supports_images": false}),
        );
    }

    if let Some(cost) = text_cost(obj.get("cost")) {
        map.insert("cost".into(), cost.clone());
        map.insert("pricing".into(), cost);
    }
    if kind == "chat"
        && (id.ends_with("-free")
            || obj
                .get("cost")
                .and_then(|c| c.get("text"))
                .and_then(|t| t.get("input"))
                .and_then(|i| i.get("price"))
                .and_then(Value::as_f64)
                == Some(0.0))
    {
        map.insert("free".into(), json!(true));
    }
    Some(entry)
}

fn text_cost(cost: Option<&Value>) -> Option<Value> {
    let text = cost?.get("text")?.as_object()?;
    let input = text.get("input")?.get("price")?.as_f64()?;
    let output = text
        .get("output")
        .and_then(|o| o.get("price"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if !input.is_finite() || !output.is_finite() || input < 0.0 || output < 0.0 {
        return None;
    }
    if text.get("input").and_then(|i| i.get("overrides")).is_some()
        || text
            .get("output")
            .and_then(|o| o.get("overrides"))
            .is_some()
        || cost
            .and_then(|c| c.get("multipliers"))
            .and_then(Value::as_array)
            .is_some_and(|m| !m.is_empty())
    {
        return None;
    }
    let mut obj = serde_json::Map::new();
    obj.insert("input".into(), json!(input));
    obj.insert("output".into(), json!(output));
    let cache = text.get("input").and_then(|i| i.get("cache"));
    if let Some(cr) = cache.and_then(|c| c.get("read")).and_then(Value::as_f64) {
        obj.entry("cache".to_string()).or_insert_with(|| json!({}))["read"] = json!(cr);
    }
    if let Some(cw) = cache.and_then(|c| c.get("write")).and_then(Value::as_f64) {
        obj.entry("cache".to_string()).or_insert_with(|| json!({}))["write"] = json!(cw);
    }
    Some(Value::Object(obj))
}

pub fn seed_models(allowlist: Option<&[String]>) -> Vec<Value> {
    let presets: [(&str, &str, &str, u64, u64); 6] = [
        ("glm-5.3", "GLM-5.3", "chat.completions", 200_000, 128_000),
        ("kimi-k3", "Kimi K3", "chat.completions", 262_144, 65_536),
        (
            "deepseek-v4.1-flash",
            "DeepSeek V4.1 Flash",
            "chat.completions",
            1_000_000,
            384_000,
        ),
        ("minimax-m3", "MiniMax M3", "messages", 1_000_000, 128_000),
        (
            "text-embedding-3-small",
            "text-embedding-3-small",
            "embeddings",
            8_192,
            0,
        ),
        ("jev-1.16", "Jev 1.16", "systemone", 64_000, 0),
    ];
    presets
        .into_iter()
        .filter(|(id, _, _, _, _)| allowlist.is_none_or(|l| l.iter().any(|m| m == id)))
        .map(|(id, name, api, ctx, out)| {
            if api == "embeddings" {
                return json!({
                    "id": id, "name": name, "owned_by": "opencode",
                    "protocols": ["embeddings"], "preferred_protocol": "embeddings", "preferred_api": "embeddings",
                    "limit": {"context": ctx}, "max_tokens": ctx,
                    "capabilities": {"reasoning": false, "tool_call": false, "supports_images": false}
                });
            }
            if api == "systemone" {
                return json!({
                    "id": id, "name": name, "owned_by": "opencode",
                    "protocols": ["systemone"], "preferred_protocol": "systemone", "preferred_api": "systemone",
                    "limit": {"context": ctx}, "max_tokens": ctx,
                    "capabilities": {"reasoning": false, "tool_call": false, "supports_images": false}
                });
            }
            let proto = if api == "messages" { "anthropic" } else { "openai" };
            json!({
                "id": id, "name": name, "owned_by": "opencode",
                "protocols": ["openai", "openai_responses", proto], "preferred_protocol": proto, "preferred_api": api,
                "limit": {"context": ctx, "output": out}, "max_tokens": ctx, "max_output_tokens": out,
                "capabilities": {"reasoning": true, "tool_call": true, "supports_images": false}
            })
        })
        .collect()
}
