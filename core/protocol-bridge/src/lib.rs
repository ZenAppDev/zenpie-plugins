//! `protocol-bridge`：ZenPie 官方 M×N 模型协议转换独占插件（`protocol` 槽位，`ABI 1.1`）。
//!
//! 内部采用星型架构 `M → Canonical IR → N`，完整支持：
//! - `openai_chat`（`POST /v1/chat/completions`）
//! - `openai_responses`（`POST /v1/responses`）
//! - `anthropic`（`POST /v1/messages`）
//! - `gemini`（`POST /v1beta/models/{model}:generateContent` / `:streamGenerateContent?alt=sse`）
//!
//! 零网络权限（`http_allow_hosts = []`），流式 SSE 经宿主 `early-return` + `BodyHandle` 管道逐事件实时改写。

pub mod catalog_ui;
pub mod codecs;
pub mod context_breakdown;
pub mod ir;
#[cfg(test)]
mod matrix_tests;
pub mod reasoning;
#[cfg(test)]
mod regression_tests;
mod response_pipeline;
#[cfg(test)]
mod round6_core_tests;
pub mod routing_inspect;
pub mod telemetry_spec;
pub mod web_search;
pub mod ws_emulate;

pub use response_pipeline::{
    gather_sse_to_canonical_response, translate_non_stream_to_sse_pure,
    translate_response_non_stream_pure, translate_response_stream_pure,
};

use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, without_headers};

use crate::ir::{
    LossyMode, ProtocolKind, RequestMeta, WarningSink, WebSearchMode, WebSearchQuirks,
};

const ENDPOINTS_JSON: &str = r#"[
  {"id":"openai_chat","label":"OpenAI Chat","aliases":["openai","openai_chat","openai-chat","chat_completions","chat"],"supported_api_aliases":["openai_chat","openai","chat_completions"],"method":"POST","path":"/v1/chat/completions","stream_path":null,"path_prefixes":[],"stream_action_suffix":null,"error_style":"openai","is_passthrough":false,"auth_headers":["authorization"],"allow_query_api_key":false,"supports_native_web_search_with_function_tools":true},
  {"id":"openai_responses","label":"OpenAI Responses","aliases":["responses","openai_responses","openai-responses"],"supported_api_aliases":["openai_responses","responses"],"method":"POST","path":"/v1/responses","stream_path":null,"path_prefixes":[],"stream_action_suffix":null,"error_style":"openai","is_passthrough":false,"auth_headers":["authorization"],"allow_query_api_key":false,"supports_native_web_search_with_function_tools":true},
  {"id":"anthropic","label":"Anthropic Claude","aliases":["anthropic","claude","anthropic_messages","anthropic-messages","messages"],"supported_api_aliases":["anthropic","anthropic_messages","messages"],"method":"POST","path":"/v1/messages","stream_path":null,"path_prefixes":[],"stream_action_suffix":null,"error_style":"openai","is_passthrough":false,"auth_headers":["x-api-key","authorization"],"allow_query_api_key":false,"supports_native_web_search_with_function_tools":true},
  {"id":"gemini","label":"Google Gemini","aliases":["gemini","google","google_gemini"],"supported_api_aliases":["gemini","google","google_gemini"],"method":"POST","path":"/v1beta/models/{model}:generateContent","stream_path":"/v1beta/models/{model}:streamGenerateContent","path_prefixes":["/v1beta/models/","/v1/models/","/v1beta/publishers/","/v1/publishers/"],"stream_action_suffix":":streamGenerateContent","error_style":"google_rpc","is_passthrough":false,"auth_headers":["x-goog-api-key","authorization"],"allow_query_api_key":true,"supports_native_web_search_with_function_tools":false},
  {"id":"embeddings","label":"Embeddings","aliases":["embeddings","embedding"],"supported_api_aliases":["embeddings"],"method":"POST","path":"/v1/embeddings","stream_path":null,"path_prefixes":[],"stream_action_suffix":null,"error_style":"openai","is_passthrough":true,"auth_headers":["authorization"],"allow_query_api_key":false,"supports_native_web_search_with_function_tools":false},
  {"id":"rerank","label":"Rerank","aliases":["rerank","cohere_rerank"],"supported_api_aliases":["rerank","cohere_rerank"],"method":"POST","path":"/v1/rerank","stream_path":null,"path_prefixes":[],"stream_action_suffix":null,"error_style":"openai","is_passthrough":true,"auth_headers":["authorization"],"allow_query_api_key":false,"supports_native_web_search_with_function_tools":false},
  {"id":"systemone","label":"SystemOne","aliases":["systemone","decisions","jev"],"supported_api_aliases":["systemone","decisions","jev"],"method":"POST","path":"/v1/systemone","stream_path":null,"path_prefixes":["/v1/decisions","/v1/jev"],"stream_action_suffix":null,"error_style":"openai","is_passthrough":true,"auth_headers":["authorization"],"allow_query_api_key":false,"supports_native_web_search_with_function_tools":false},
  {"id":"images","label":"Images","aliases":["images","image_generations","image_edits"],"supported_api_aliases":["images"],"method":"POST","path":"/v1/images/generations","stream_path":"/v1/images/edits","path_prefixes":["/v1/images/"],"stream_action_suffix":null,"error_style":"openai","is_passthrough":true,"auth_headers":["authorization"],"allow_query_api_key":false,"supports_native_web_search_with_function_tools":false},
  {"id":"videos","label":"Videos","aliases":["videos","video_generations"],"supported_api_aliases":["videos"],"method":"POST","path":"/v1/videos","stream_path":"/v1/videos/generations","path_prefixes":["/v1/videos"],"stream_action_suffix":null,"error_style":"openai","is_passthrough":true,"auth_headers":["authorization"],"allow_query_api_key":false,"supports_native_web_search_with_function_tools":false}
]"#;

const QUOTA_EXHAUSTED_MARKERS: &[&str] = &[
    "insufficient_quota",
    "exceeded your current quota",
    "quota exceeded",
    "credit balance is too low",
    "insufficient balance",
    "insufficient_balance",
    "billing_hard_limit_reached",
    "usage_limit_reached",
    "out of credits",
    "余额不足",
    "额度不足",
    "配额已用完",
];

const WEB_SEARCH_MARKERS: &[&str] = &[
    "web_search",
    "google_search",
    "googleSearch",
    "web_search_options",
    "web_search_call",
    "server_tool_use",
    "deepseek_web_search",
];

const REASONING_MARKERS: &[&str] = &[
    "reasoning",
    "thinking",
    "reasoning_effort",
    "reasoning_content",
    "thinkingConfig",
    "thinking_config",
    "budget_tokens",
    "enable_thinking",
    "thinking_budget",
    "output_config",
];

const DESCRIBE_JSON: &str = r#"{
  "layout":"form_settings",
  "nodes":[{"type":"section","title":"格式转换支持","children":[
    {"type":"key_value","label":"支持格式","value":"OpenAI Chat · OpenAI Responses · Anthropic · Gemini"},
    {"type":"key_value","label":"互转方向","value":"12 个方向（4 种格式两两互转，含流式回复）"},
    {"type":"key_value","label":"网络权限","value":"纯本地转换（不联网）"}
  ]}],
  "status":{
    "summary":"4 种对话格式 · 12 个方向实时互转",
    "tone":"ok",
    "items":[
      {"label":"支持格式","value":"OpenAI Chat · OpenAI Responses · Anthropic · Gemini","tone":"ok","mono":false},
      {"label":"互转方向","value":"12 个双向路径（流式与普通回复）","tone":"ok","mono":false},
      {"label":"不兼容参数处理","value":"支持严格拦截与自动降级","tone":"neutral","mono":false},
      {"label":"网络权限","value":"纯本地转换（不联网）","tone":"ok","mono":false}
    ],
    "notices":[]
  }
}"#;

/// 声明本插件支持的全部 4×4 跨协议转换对（12 条跨协议路径）、动态端点描述表、协议标记、声明式遥测规格与 UI 目录。
#[inline(never)]
pub fn capabilities_json() -> Value {
    static CAPS: OnceLock<Value> = OnceLock::new();
    CAPS.get_or_init(|| {
        let pairs = capabilities_pairs();
        let endpoints: Value = serde_json::from_str(ENDPOINTS_JSON).unwrap_or(Value::Null);
        json!({
            "schema_version": 1,
            "protocols": ProtocolKind::ALL.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
            "pairs": pairs,
            "endpoints": endpoints,
            "supports_strict": true,
            "quota_exhausted_markers": QUOTA_EXHAUSTED_MARKERS,
            "web_search_markers": WEB_SEARCH_MARKERS,
            "reasoning_markers": REASONING_MARKERS,
            "telemetry_specs": telemetry_spec::telemetry_specs_json(),
            "protocol_catalog": catalog_ui::protocol_catalog_items(None),
            "snippets": catalog_ui::protocol_snippets_items(None),
        })
    })
    .clone()
}

fn capabilities_pairs() -> Value {
    let mut pairs = Vec::with_capacity(12);
    for &from in &ProtocolKind::ALL {
        for &to in &ProtocolKind::ALL {
            if from == to {
                continue;
            }
            pairs.push(json!({
                "from": from.as_str(),
                "to": to.as_str(),
                "streaming": true,
            }));
        }
    }
    Value::Array(pairs)
}

/// 纯函数请求转换输出。
#[derive(Debug, Clone)]
pub struct PureRequestOut {
    pub url: String,
    pub headers: Vec<Value>,
    pub body: Vec<u8>,
    pub meta: Value,
    pub warnings: Vec<String>,
}

/// 请求转换纯函数：`from -> Canonical IR -> to`。
#[inline(never)]
pub fn translate_request_pure(
    ctx: &Value,
    req_headers: &Value,
    raw_body: &[u8],
) -> Result<PureRequestOut, PluginError> {
    let from = ProtocolKind::parse(
        ctx.get("from_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let to = ProtocolKind::parse(
        ctx.get("to_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let lossy = LossyMode::parse(ctx.get("lossy_mode").and_then(Value::as_str));
    let mut warnings = WarningSink::new(lossy);
    let web_search_mode = WebSearchMode::parse(ctx.get("web_search_mode").and_then(Value::as_str));
    let web_search_quirks = WebSearchQuirks::from_ctx(ctx);

    let inbound_model = ctx
        .get("inbound_model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let target_model = ir::get_non_empty_str_val(ctx, &["upstream_model", "target_model"])
        .unwrap_or(inbound_model);
    let ctx_stream = ctx.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let mut body_json: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::invalid_input(format!("invalid JSON request body: {e}")))?;
    web_search::sanitize_synthetic_search_history(from, &mut body_json);
    let mut canonical =
        codecs::decode_request(from, &body_json, inbound_model, ctx_stream, &mut warnings)?;
    canonical.web_search_quirks = web_search_quirks;

    let mut emulated_search_tool = None;
    let mut emulated_search_config = None;
    match web_search_mode {
        WebSearchMode::Native => {}
        WebSearchMode::Drop => {
            if let Some(ws) = canonical.web_search.take() {
                warnings.warn_or_reject(
                    &format!("dropped:hosted_tool:{}", ws.warning_name()),
                    "web_search is disabled or unsupported by upstream",
                )?;
            }
        }
        WebSearchMode::Emulate => {
            if let Some(ws) = canonical.web_search.take() {
                let standin_name = web_search::pick_standin_search_tool_name(&canonical.tools);
                let standin_tool = web_search::build_standin_search_tool(standin_name.clone(), &ws);
                canonical.tools.push(standin_tool);
                emulated_search_tool = Some(standin_name);
                emulated_search_config = Some(ws);
            }
        }
    }

    let effective_inbound_model = if !inbound_model.is_empty() {
        inbound_model.to_string()
    } else {
        canonical.model.clone()
    };
    let effective_target_model = if !target_model.is_empty() {
        target_model.to_string()
    } else {
        effective_inbound_model.clone()
    };
    canonical.model = effective_target_model.clone();

    let mut encoded = codecs::encode_request(to, &canonical, &mut warnings)?;
    reasoning::drop_unlisted_kimi_k2_effort(
        &mut encoded,
        to,
        &effective_target_model,
        ctx.get("model_capabilities"),
    );
    let warnings_vec = warnings.into_vec();
    let model_max_output = ctx.get("model_max_output").and_then(Value::as_u64);
    let effective_context_cap = ctx.get("effective_context_cap").and_then(Value::as_u64);
    let effective_output_cap = match (model_max_output, effective_context_cap) {
        (Some(o), Some(c)) if o > 0 && c > 0 => Some(o.min(c)),
        (Some(o), _) if o > 0 => Some(o),
        (_, Some(c)) if c > 0 => Some(c),
        _ => None,
    };

    if effective_output_cap.is_some() {
        reasoning::clamp_request_token_limits(
            to,
            &mut encoded,
            model_max_output,
            effective_context_cap,
        );
    }

    let mut applied_reasoning_effort = None;
    let mut reasoning_skipped_by_safety = false;
    if let Some(eff) = ir::get_non_empty_str_val(ctx, &["reasoning_effort"]) {
        if reasoning::should_skip_post_translation_effort(&warnings_vec, eff) {
            reasoning_skipped_by_safety = true;
        } else if reasoning::inject_reasoning_effort_with_caps(
            &mut encoded,
            to,
            &effective_target_model,
            effective_output_cap,
            eff,
            ctx.get("model_capabilities"),
        ) {
            applied_reasoning_effort = Some(eff.to_string());
            if effective_output_cap.is_some() {
                reasoning::clamp_request_token_limits(
                    to,
                    &mut encoded,
                    model_max_output,
                    effective_context_cap,
                );
            }
        }
    }

    let out_bytes = serde_json::to_vec(&encoded)
        .map_err(|e| PluginError::internal(format!("serialize target request: {e}")))?;
    let out_url = to.endpoint_path(&effective_target_model, canonical.stream);

    // 清理源协议专属头与协商/长度头，避免跨协议泄露给异构上游，并补齐目标协议必备内容类型
    let mut strip_names = vec![
        "content-type",
        "content-length",
        "accept",
        "anthropic-version",
        "anthropic-beta",
    ];
    if !matches!(to, ProtocolKind::OpenAiChat | ProtocolKind::OpenAiResponses) {
        strip_names.extend_from_slice(&["openai-beta", "openai-organization", "openai-project"]);
    }
    if to != ProtocolKind::Gemini {
        strip_names.extend_from_slice(&["x-goog-api-client", "x-goog-request-params"]);
    }
    let mut out_headers = without_headers(req_headers, &strip_names);
    out_headers.push(header("content-type", "application/json"));
    if to == ProtocolKind::Anthropic {
        out_headers.push(header("anthropic-version", "2023-06-01"));
    }

    let mut responses_tools = std::collections::BTreeMap::new();
    for t in &canonical.tools {
        if let Some(shape) = &t.responses_shape {
            responses_tools.insert(t.name.clone(), shape.clone());
        }
    }

    let meta = RequestMeta {
        inbound_model: effective_inbound_model,
        target_model: effective_target_model,
        stream: canonical.stream,
        response_id: format!(
            "zp_{}",
            ctx.get("request_id")
                .and_then(Value::as_str)
                .unwrap_or("resp")
        ),
        responses_tools,
        emulated_search_tool,
        emulated_search_config,
    };

    let mut meta_json = meta.to_json();
    if let Some(obj) = meta_json.as_object_mut() {
        if let Some(eff) = applied_reasoning_effort {
            obj.insert("applied_reasoning_effort".into(), json!(eff));
        }
        if reasoning_skipped_by_safety {
            obj.insert("reasoning_skipped_by_safety".into(), json!(true));
        }
    }

    Ok(PureRequestOut {
        url: out_url,
        headers: out_headers,
        body: out_bytes,
        meta: meta_json,
        warnings: warnings_vec,
    })
}

/// 声明式设置页（兼容 1.0 `layout`/`nodes` + `zenpie-decl 1.1` `status`）。
#[inline(never)]
pub fn describe() -> Value {
    static DESC: OnceLock<Value> = OnceLock::new();
    DESC.get_or_init(|| serde_json::from_str(DESCRIBE_JSON).unwrap_or(Value::Null))
        .clone()
}

/// 判定响应管道的传输模式（严格以 `ctx.stream` 决定返回给客户端的形态，同时探测上游真实负载形态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseWirePlan {
    /// 非流式返回 `application/json`（含错误状态码，或上游虽为 SSE 但客户端请求 `stream=false` 需聚合为 JSON）。
    ClientJson,
    /// 客户端请求 `stream=true`，但上游返回整包 `application/json`，需展开为目标协议标准 SSE 流。
    WholeJsonToClientSse,
    /// 客户端请求 `stream=true` 且上游为 SSE 流，经 `early_return` 增量流式管道转发。
    StreamPipeSse,
}

pub fn plan_response_wire(ctx: &Value, resp_headers: &Value, status: u16) -> ResponseWirePlan {
    if status >= 400 {
        return ResponseWirePlan::ClientJson;
    }
    let want_stream = ctx.get("stream").and_then(Value::as_bool).unwrap_or(false);
    if !want_stream {
        return ResponseWirePlan::ClientJson;
    }
    if let Some(ct) = zenpie_plugins_kit::header_value(resp_headers, "content-type") {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("application/json") && !lower.contains("text/event-stream") {
            return ResponseWirePlan::WholeJsonToClientSse;
        }
    }
    ResponseWirePlan::StreamPipeSse
}

/// 分发 `protocol.translate-request` 的全部控制与翻译操作（供宿主与单测共享）。
#[inline(never)]
pub fn dispatch_translate_request_pure(
    ctx: &Value,
    req_headers: &Value,
    raw_body: &[u8],
    default_url: &str,
) -> Result<PureRequestOut, PluginError> {
    let op = ctx
        .get("op")
        .and_then(Value::as_str)
        .unwrap_or("translate")
        .trim();
    let fallback_url = if default_url.trim().is_empty() {
        "/"
    } else {
        default_url
    };
    match op {
        "" | "translate" => translate_request_pure(ctx, req_headers, raw_body),
        "inspect-inbound" => {
            let meta = ws_emulate::handle_inspect_inbound_with_headers(ctx, req_headers, raw_body)?;
            Ok(PureRequestOut {
                url: fallback_url.to_string(),
                headers: req_headers.as_array().cloned().unwrap_or_default(),
                body: Vec::new(),
                meta,
                warnings: Vec::new(),
            })
        }
        "extract-prompt-texts" => {
            let proto_raw = ir::get_non_empty_str_val(ctx, &["protocol", "from_protocol"])
                .unwrap_or("openai_chat");
            let proto = ProtocolKind::parse(proto_raw)?;
            let body_json: Value = serde_json::from_slice(raw_body).map_err(|e| {
                PluginError::invalid_input(format!("invalid JSON request body: {e}"))
            })?;
            let meta = routing_inspect::extract_prompt_texts(proto, &body_json);
            Ok(PureRequestOut {
                url: fallback_url.to_string(),
                headers: req_headers.as_array().cloned().unwrap_or_default(),
                body: Vec::new(),
                meta,
                warnings: Vec::new(),
            })
        }
        "prepare-same-protocol" => ws_emulate::same_proto::prepare_same_protocol_pure_with_url(
            ctx,
            req_headers,
            raw_body,
            fallback_url,
        ),
        "ws-append-round" => {
            let body = ws_emulate::handle_ws_append_round(ctx, raw_body)?;
            Ok(PureRequestOut {
                url: fallback_url.to_string(),
                headers: req_headers.as_array().cloned().unwrap_or_default(),
                body,
                meta: json!({}),
                warnings: Vec::new(),
            })
        }
        other => Err(PluginError::invalid_input(format!(
            "unsupported protocol request op `{other}`"
        ))),
    }
}

/// 分发 `protocol.translate-response` 的非流式控制操作；若非控制操作则返回 `None` 走常规响应转译。
#[inline(never)]
pub fn dispatch_response_control_op(
    ctx: &Value,
    raw_body: &[u8],
) -> Option<Result<Vec<u8>, PluginError>> {
    let op = ctx.get("op").and_then(Value::as_str)?.trim();
    match op {
        "" | "translate" => None,
        "parse-effort-refusal" => {
            let sent = ctx
                .get("sent_effort")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let accepted = reasoning::parse_effort_refusal_accepted(raw_body, sent);
            Some(
                serde_json::to_vec(&json!({ "accepted": accepted }))
                    .map_err(|e| PluginError::internal(format!("serialize refusal parse: {e}"))),
            )
        }
        "ws-parse-emit-round" => Some(ws_emulate::handle_ws_parse_emit_round(raw_body)),
        "ws-emit-searches" => Some(ws_emulate::handle_ws_emit_searches(raw_body)),
        "ws-finish" => Some(ws_emulate::handle_ws_finish(raw_body)),
        "format-models-catalog" => Some(format_models_catalog_pure(ctx, raw_body)),
        other => Some(Err(PluginError::invalid_input(format!(
            "unsupported protocol response op `{other}`"
        )))),
    }
}

/// 将宿主聚合后的模型目录 JSON 格式化为目标协议 `/v1beta/models`（Gemini）等线缆格式。
#[inline(never)]
pub fn format_models_catalog_pure(ctx: &Value, raw_body: &[u8]) -> Result<Vec<u8>, PluginError> {
    let target_raw =
        ir::get_non_empty_str_val(ctx, &["to_protocol", "protocol"]).unwrap_or("gemini");
    let target = ProtocolKind::parse(target_raw)?;
    let input: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::invalid_input(format!("invalid models catalog JSON: {e}")))?;
    let items = input
        .get("models")
        .or_else(|| input.get("data"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let out = match target {
        ProtocolKind::Gemini => {
            let models: Vec<Value> = items
                .iter()
                .filter_map(|item| {
                    let raw_id = ir::get_non_empty_str_val(item, &["id", "baseModelId", "name"])?;
                    let bare_id = raw_id.strip_prefix("models/").unwrap_or(raw_id);
                    let display_name =
                        ir::get_non_empty_str_val(item, &["display_name", "displayName", "label"])
                            .unwrap_or(bare_id);
                    let mut entry = Map::new();
                    entry.insert("name".into(), json!(format!("models/{bare_id}")));
                    entry.insert("baseModelId".into(), json!(bare_id));
                    entry.insert("displayName".into(), json!(display_name));
                    entry.insert(
                        "supportedGenerationMethods".into(),
                        json!(["generateContent", "streamGenerateContent"]),
                    );
                    if let Some(desc) = ir::get_non_empty_str_val(item, &["description"]) {
                        entry.insert("description".into(), json!(desc));
                    }
                    if let Some(ctx_len) =
                        ir::get_u64_any(item, &["context_window", "inputTokenLimit"])
                    {
                        entry.insert("inputTokenLimit".into(), json!(ctx_len));
                    }
                    if let Some(max_out) =
                        ir::get_u64_any(item, &["max_output_tokens", "outputTokenLimit"])
                    {
                        entry.insert("outputTokenLimit".into(), json!(max_out));
                    }
                    Some(Value::Object(entry))
                })
                .collect();
            json!({ "models": models })
        }
        _ => {
            let data: Vec<Value> = items
                .iter()
                .filter_map(|item| {
                    let id = ir::get_non_empty_str_val(item, &["id", "baseModelId", "name"])?;
                    let bare = id.strip_prefix("models/").unwrap_or(id);
                    let owner = ir::get_non_empty_str_val(item, &["owned_by", "provider"])
                        .unwrap_or("zenpie");
                    Some(json!({
                        "id": bare,
                        "object": "model",
                        "owned_by": owner,
                    }))
                })
                .collect();
            json!({ "object": "list", "data": data })
        }
    };
    serde_json::to_vec(&out)
        .map_err(|e| PluginError::internal(format!("serialize formatted models catalog: {e}")))
}

// ---------------------------------------------------------------- WIT 1.1 导出

zenpie_plugin::abi_section_1_1!("protocol-plugin");
zenpie_plugin::export_1_1!("protocol", "capabilities", wasm_capabilities);
zenpie_plugin::export_1_1!("protocol", "translate-request", wasm_translate_request);
zenpie_plugin::export_1_1!("protocol", "translate-response", wasm_translate_response);
zenpie_plugin::export_1_1!("ui-decl", "describe", wasm_describe);
zenpie_plugin::export_1_1!("ui-decl", "render-view", wasm_describe);
zenpie_plugin::export_1_1!("ui-decl", "invoke-action", wasm_invoke_action);

fn wasm_capabilities(_: Value) -> Option<Value> {
    result(Ok(capabilities_json()))
}

fn wasm_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

/// 分发 `ui-decl#invoke-action` 控制动作（`protocol-catalog` / `protocol-snippets`）。
#[inline(never)]
pub fn invoke_action_pure(args: &Value) -> Result<Value, PluginError> {
    let call = args.get("call").unwrap_or(args);
    let action = call
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let base_url = call.get("base_url").and_then(Value::as_str);
    match action {
        "protocol-catalog" => Ok(catalog_ui::protocol_catalog_action_response(
            base_url,
            capabilities_pairs(),
        )),
        "protocol-snippets" => Ok(catalog_ui::protocol_snippets_action_response(base_url)),
        _ => Err(PluginError::unsupported(
            "协议转换插件无需单独操作；请在「模型与路由」中调整相关设置",
        )),
    }
}

fn wasm_invoke_action(args: Value) -> Option<Value> {
    result(invoke_action_pure(&args))
}

#[cfg(target_arch = "wasm32")]
fn wasm_translate_request(args: Value) -> Option<Value> {
    use zenpie_plugin::guest::v1_1::host;

    let ctx = &args["ctx"];
    let req = &args["req"];
    let body_h = req["body"].as_u64().unwrap_or(0) as u32;
    let raw = match host::body_read_all(body_h) {
        Ok(b) => b,
        Err(e) => {
            host::body_drop(body_h);
            return result(Err(e));
        }
    };
    host::body_drop(body_h);

    let default_url = req.get("url").and_then(Value::as_str).unwrap_or_default();
    let out = match dispatch_translate_request_pure(ctx, &req["headers"], &raw, default_url) {
        Ok(o) => o,
        Err(e) => return result(Err(e)),
    };
    let out_handle = host::body_from_bytes(&out.body);
    let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(600_000);
    result(Ok(json!({
        "req": {
            "method": method,
            "url": out.url,
            "headers": out.headers,
            "body": out_handle,
            "timeout-ms": timeout_ms,
        },
        "meta": out.meta,
        "warnings": out.warnings,
    })))
}

#[cfg(target_arch = "wasm32")]
fn wasm_translate_response(args: Value) -> Option<Value> {
    use zenpie_plugin::guest::v1_1::host;

    use crate::codecs::{SseParser, StreamDecoder, StreamEncoder};
    use crate::response_pipeline::raw_looks_like_sse;

    let ctx = &args["ctx"];
    let resp = &args["resp"];
    let status = resp.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
    let upstream_h = resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32;

    if let Some(op_name) = ctx
        .get("op")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "translate")
    {
        let _ = op_name;
        let raw = match host::body_read_all(upstream_h) {
            Ok(b) => b,
            Err(e) => {
                host::body_drop(upstream_h);
                return result(Err(e));
            }
        };
        host::body_drop(upstream_h);
        if let Some(res) = dispatch_response_control_op(ctx, &raw) {
            return match res {
                Ok(out_bytes) => {
                    let out_h = host::body_from_bytes(&out_bytes);
                    result(Ok(json!({
                        "resp": {
                            "status": status,
                            "headers": [header("content-type", "application/json")],
                            "body": out_h,
                        },
                        "warnings": [],
                    })))
                }
                Err(e) => result(Err(e)),
            };
        }
    }

    let from = match ProtocolKind::parse(
        ctx.get("from_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    ) {
        Ok(p) => p,
        Err(e) => {
            host::body_drop(upstream_h);
            return result(Err(e));
        }
    };
    let to = match ProtocolKind::parse(
        ctx.get("to_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    ) {
        Ok(p) => p,
        Err(e) => {
            host::body_drop(upstream_h);
            return result(Err(e));
        }
    };

    match plan_response_wire(ctx, &resp["headers"], status) {
        ResponseWirePlan::ClientJson => {
            let raw = match host::body_read_all(upstream_h) {
                Ok(b) => b,
                Err(e) => {
                    host::body_drop(upstream_h);
                    return result(Err(e));
                }
            };
            host::body_drop(upstream_h);
            let (out_bytes, warnings) = match translate_response_non_stream_pure(ctx, status, &raw)
            {
                Ok(v) => v,
                Err(e) => return result(Err(e)),
            };
            let out_h = host::body_from_bytes(&out_bytes);
            let mut out_headers = without_headers(
                &resp["headers"],
                &["content-type", "content-length", "transfer-encoding"],
            );
            out_headers.push(header("content-type", "application/json"));
            return result(Ok(json!({
                "resp": {
                    "status": status,
                    "headers": out_headers,
                    "body": out_h,
                },
                "warnings": warnings,
            })));
        }
        ResponseWirePlan::WholeJsonToClientSse => {
            let raw = match host::body_read_all(upstream_h) {
                Ok(b) => b,
                Err(e) => {
                    host::body_drop(upstream_h);
                    return result(Err(e));
                }
            };
            host::body_drop(upstream_h);
            let (out_bytes, warnings) = if raw_looks_like_sse(&raw) {
                let chunks = translate_response_stream_pure(ctx, &[&raw]);
                match chunks {
                    Ok(frames) => (frames.into_iter().flatten().collect(), Vec::new()),
                    Err(e) => return result(Err(e)),
                }
            } else {
                match translate_non_stream_to_sse_pure(ctx, &raw) {
                    Ok(v) => v,
                    Err(e) => return result(Err(e)),
                }
            };
            let out_h = host::body_from_bytes(&out_bytes);
            let mut out_headers = without_headers(
                &resp["headers"],
                &[
                    "content-type",
                    "content-length",
                    "transfer-encoding",
                    "cache-control",
                ],
            );
            out_headers.push(header("content-type", "text/event-stream; charset=utf-8"));
            out_headers.push(header("cache-control", "no-cache"));
            return result(Ok(json!({
                "resp": {
                    "status": status,
                    "headers": out_headers,
                    "body": out_h,
                },
                "warnings": warnings,
            })));
        }
        ResponseWirePlan::StreamPipeSse => {}
    }

    // 流式 SSE 路径：先通过 early_return 返回响应头 + 管道读端，再增量转换
    let fallback_model = ctx
        .get("inbound_model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let meta = RequestMeta::from_json(
        ctx.get("request_meta").unwrap_or(&Value::Null),
        fallback_model,
        true,
    );
    let (reader, writer) = host::body_new_pipe();
    let mut out_headers = without_headers(
        &resp["headers"],
        &[
            "content-type",
            "content-length",
            "transfer-encoding",
            "cache-control",
        ],
    );
    out_headers.push(header("content-type", "text/event-stream; charset=utf-8"));
    out_headers.push(header("cache-control", "no-cache"));

    host::early_return(&json!({
        "ok": {
            "resp": {
                "status": status,
                "headers": out_headers,
                "body": reader,
            },
            "warnings": [],
        }
    }));

    let mut parser = SseParser::default();
    let mut decoder = StreamDecoder::new(from);
    let mut encoder = StreamEncoder::new(to, meta);
    let mut buf = vec![0u8; 8192];
    let mut out_batch = Vec::with_capacity(4096);

    let flush_batch = |batch: &mut Vec<u8>| -> bool {
        if batch.is_empty() {
            return true;
        }
        let ok = host::body_write_chunk(writer, batch).is_ok();
        batch.clear();
        ok
    };

    loop {
        match host::body_read_chunk(upstream_h, &mut buf) {
            Ok(Some(n)) => {
                for frame in parser.push(&buf[..n]) {
                    for ev in decoder.decode_frame(&frame) {
                        for out_frame in encoder.encode_event(ev) {
                            out_batch.extend_from_slice(&out_frame);
                        }
                    }
                }
                if !flush_batch(&mut out_batch) {
                    host::body_drop(upstream_h);
                    host::body_finish(writer, None);
                    return None;
                }
            }
            Ok(None) => break,
            Err(e) => {
                host::body_drop(upstream_h);
                host::body_finish(writer, Some(&e));
                return None;
            }
        }
    }

    for frame in parser.finish() {
        for ev in decoder.decode_frame(&frame) {
            for out_frame in encoder.encode_event(ev) {
                out_batch.extend_from_slice(&out_frame);
            }
        }
    }
    for ev in decoder.finish() {
        for out_frame in encoder.encode_event(ev) {
            out_batch.extend_from_slice(&out_frame);
        }
    }
    for out_frame in encoder.finish() {
        out_batch.extend_from_slice(&out_frame);
    }
    let _ = flush_batch(&mut out_batch);
    host::body_drop(upstream_h);
    host::body_finish(writer, None);
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn wasm_translate_request(_: Value) -> Option<Value> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn wasm_translate_response(_: Value) -> Option<Value> {
    None
}

#[cfg(test)]
mod tests;
