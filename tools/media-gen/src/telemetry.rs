//! `tools-media-gen` 结构化执行遥测（`_meta["zenpie/telemetry"]`）。
//!
//! 将实际命中的供应商插件、供应商 ID、模型、协议、上游状态码、结束原因与多模态 Token 用量
//! 通过 `_meta["zenpie/telemetry"]` 回传给网关，由网关写入请求轨迹并在返还 MCP 客户端前剥离。

use serde_json::{Map, Value, json};

use crate::{AvailableMediaModel, META_TELEMETRY};

/// 从响应体中提取上游实际返回的模型名（兼容 OpenAI `model` 与 Gemini `modelVersion`）。
fn extract_served_model(body: Option<&Value>) -> Option<String> {
    let b = body?;
    b.get("model")
        .or_else(|| b.get("modelVersion"))
        .or_else(|| b.get("model_version"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 从响应体中提取结束原因（兼容 OpenAI `choices[0].finish_reason` 与 Gemini `candidates[0].finishReason`）。
fn extract_stop_reason(body: Option<&Value>) -> Option<String> {
    let b = body?;
    b.pointer("/choices/0/finish_reason")
        .or_else(|| b.pointer("/candidates/0/finishReason"))
        .or_else(|| b.pointer("/candidates/0/finish_reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 从响应体中提取输入/输出 Token 用量（兼容 OpenAI `usage` 与 Gemini `usageMetadata`）。
fn extract_usage_tokens(body: Option<&Value>) -> (Option<u64>, Option<u64>) {
    let Some(b) = body else {
        return (None, None);
    };
    if let Some(usage) = b.get("usage").filter(|v| v.is_object()) {
        let input = usage
            .get("prompt_tokens")
            .or_else(|| usage.get("input_tokens"))
            .and_then(Value::as_u64);
        let output = usage
            .get("completion_tokens")
            .or_else(|| usage.get("output_tokens"))
            .and_then(Value::as_u64);
        if input.is_some() || output.is_some() {
            return (input, output);
        }
    }
    if let Some(um) = b
        .get("usageMetadata")
        .or_else(|| b.get("usage_metadata"))
        .filter(|v| v.is_object())
    {
        let input = um
            .get("promptTokenCount")
            .or_else(|| um.get("prompt_token_count"))
            .and_then(Value::as_u64);
        let cand = um
            .get("candidatesTokenCount")
            .or_else(|| um.get("candidates_token_count"))
            .and_then(Value::as_u64);
        let thoughts = um
            .get("thoughtsTokenCount")
            .or_else(|| um.get("thoughts_token_count"))
            .and_then(Value::as_u64);
        let output = match (cand, thoughts) {
            (Some(c), Some(t)) => Some(c.saturating_add(t)),
            (Some(c), None) => Some(c),
            (None, Some(t)) => Some(t),
            (None, None) => None,
        };
        return (input, output);
    }
    (None, None)
}

/// 推导发往上游的模型名（优先使用显式 `upstream_model`，缺失时剥离 `<provider_id>/` 前缀）。
pub fn effective_upstream_model(model: &AvailableMediaModel) -> &str {
    let explicit = model.upstream_model.trim();
    if !explicit.is_empty() {
        return explicit;
    }
    if let Some(prefix) = model.id.strip_prefix(&model.provider_id)
        && let Some(rest) = prefix.strip_prefix('/')
        && !rest.is_empty()
    {
        return rest;
    }
    model
        .id
        .split_once('/')
        .map_or(model.id.as_str(), |(_, tail)| tail)
}

/// 若标准 `/v1/images/*` 路径直接返回了原生 Gemini 或 OpenAI Chat 多模态响应体，细化遥测协议标识。
pub fn refine_image_protocol<'a>(base_protocol: &'a str, body: &Value) -> &'a str {
    if matches!(base_protocol, "images_generations" | "images_edits")
        && body.get("data").and_then(Value::as_array).is_none()
    {
        if body.get("candidates").is_some() {
            return "gemini";
        }
        if body.get("choices").is_some() {
            return "openai_chat";
        }
    }
    base_protocol
}

/// 构造 `_meta["zenpie/telemetry"]` 结构化载荷。
pub fn build_telemetry(
    model: &AvailableMediaModel,
    protocol: &str,
    upstream_status: Option<u16>,
    body: Option<&Value>,
    default_stop_reason: &str,
) -> Value {
    let upstream_model = effective_upstream_model(model);
    let served_model = extract_served_model(body).unwrap_or_else(|| {
        if !upstream_model.is_empty() {
            upstream_model.to_string()
        } else {
            model.id.clone()
        }
    });
    let stop_reason = extract_stop_reason(body).unwrap_or_else(|| default_stop_reason.to_string());
    let (input_tokens, output_tokens) = extract_usage_tokens(body);

    let mut obj = Map::new();
    obj.insert("provider_plugin_id".into(), json!(model.provider_plugin_id));
    obj.insert("provider_id".into(), json!(model.provider_id));
    obj.insert("actual_model".into(), json!(model.id));
    obj.insert("upstream_model".into(), json!(upstream_model));
    obj.insert("served_model".into(), json!(served_model));
    obj.insert("protocol".into(), json!(protocol));
    if let Some(st) = upstream_status {
        obj.insert("upstream_status".into(), json!(st));
    }
    obj.insert("stop_reason".into(), json!(stop_reason));
    if let Some(in_tok) = input_tokens {
        obj.insert("input_tokens".into(), json!(in_tok));
    }
    if let Some(out_tok) = output_tokens {
        obj.insert("output_tokens".into(), json!(out_tok));
    }
    Value::Object(obj)
}

/// 构造附带 `_meta["zenpie/telemetry"]` 的 MCP 工具错误结果。
pub fn mcp_err_with_telemetry(msg: impl Into<String>, telemetry: Value) -> Value {
    json!({
        "content": [{"type": "text", "text": msg.into()}],
        "isError": true,
        "_meta": {
            META_TELEMETRY: telemetry,
        }
    })
}
