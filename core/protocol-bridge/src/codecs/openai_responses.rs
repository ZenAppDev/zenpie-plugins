//! OpenAI Responses API (`POST /v1/responses`) 编解码器与增量 SSE 状态机。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalCitation, CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse,
    CanonicalResponseFormat, CanonicalSearchHit, CanonicalStreamEvent, CanonicalThinking,
    CanonicalTool, CanonicalToolChoice, CanonicalUsage, CanonicalUserLocation, CanonicalWebSearch,
    FileSource, FinishReason, INTERRUPTED_TOOL_NOTE, ImageSource, LineCiter, ProtocolKind,
    RequestMeta, ResponsesToolShape, Role, SealedThinking, WarningSink, WebSearchQuirks,
    arguments_to_string, bound_call_id, ensure_id_prefix, ensure_object_root_schema,
    get_non_empty_str_val, merge_consecutive_turns, parse_arguments_object, parse_data_url,
};
use crate::web_search::{is_responses_web_search_type, match_text_citations, parse_string_list};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponsesReasoningTier {
    /// 非推理模型（gpt-4o / gpt-4.1 / gpt-4 / gpt-3.5 / gpt-5*-chat*）：不支持 `reasoning` 参数。
    None,
    /// 固定推理模型（o1 / o3 / o4 / codex-mini / 初代 gpt-5 / gpt-5*-codex* / gpt-5*-pro*）：
    /// 不支持 `effort: "none"` / `temperature` / `top_p`。
    Fixed,
    /// OpenAI 自适应推理模型（gpt-5.1 / gpt-5.2 / gpt-5.3 / gpt-6+）：
    /// 支持 `effort: "none"`，开启推理时不支持 `temperature` / `top_p`。
    Adaptive,
    /// 其他第三方 Responses 兼容模型（DeepSeek / Grok / Qwen / Mistral 等）：
    /// 开启推理时仅发送标准 `low | medium | high`，关闭推理时省略 `reasoning`（避免不支持 `"none"` 报 400）。
    Compatible,
}

/// 解析 `gpt-<major>[.<minor>]` 版本号（兼容 `provider/gpt-6.2-codex` 前缀）。
fn parse_gpt_version(model: &str) -> Option<(u32, u32)> {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    let rest = bare.strip_prefix("gpt-")?;
    let end_major = rest.bytes().take_while(u8::is_ascii_digit).count();
    if end_major == 0 {
        return None;
    }
    let major: u32 = rest[..end_major].parse().ok()?;
    let after_major = &rest[end_major..];
    if after_major.is_empty() || after_major.starts_with('-') {
        return Some((major, 0));
    }
    if let Some(after_dot) = after_major.strip_prefix('.') {
        let end_minor = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if end_minor == 0 {
            return None;
        }
        let minor: u32 = after_dot[..end_minor].parse().ok()?;
        let tail = &after_dot[end_minor..];
        if tail.is_empty() || tail.starts_with('-') || tail.starts_with('.') {
            return Some((major, minor));
        }
    }
    None
}

/// 自 GPT-6.2 起，OpenAI 将顶层 `instructions` 拼接在 `input` 之后并按未缓存输入计费；
/// 需改将系统指令作为首条 `role: "developer"` 消息放入 `input[0]` 以保护前缀 Prompt Cache。
fn instructions_after_input(model: &str) -> bool {
    parse_gpt_version(model).is_some_and(|(major, minor)| major > 6 || (major == 6 && minor >= 2))
}

fn responses_reasoning_tier(model: &str) -> ResponsesReasoningTier {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    if bare.starts_with("gpt-4")
        || bare.starts_with("gpt-3.5")
        || bare.starts_with("chatgpt-4o")
        || (bare.starts_with("gpt-5") && (bare.contains("-chat-latest") || bare.ends_with("-chat")))
    {
        return ResponsesReasoningTier::None;
    }
    if bare.starts_with("o1")
        || bare.starts_with("o3")
        || bare.starts_with("o4")
        || bare.starts_with("codex-mini")
        || bare == "gpt-5"
        || bare.starts_with("gpt-5-mini")
        || bare.starts_with("gpt-5-nano")
        || bare.starts_with("gpt-5-2025")
        || (bare.starts_with("gpt-5") && (bare.contains("-codex") || bare.contains("-pro")))
    {
        return ResponsesReasoningTier::Fixed;
    }
    if bare.starts_with("gpt-5")
        || bare.starts_with("gpt-6")
        || parse_gpt_version(bare).is_some_and(|(major, _)| major >= 5)
    {
        return ResponsesReasoningTier::Adaptive;
    }
    ResponsesReasoningTier::Compatible
}

fn clamp_responses_effort(model: &str, effort: &str) -> &'static str {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.rsplit('/').next().unwrap_or(&lower);
    let stripped_glm = bare.strip_prefix("zai-").unwrap_or(bare);
    let norm = effort.trim().to_ascii_lowercase();
    // gpt-5-pro（初代）仅支持 high；gpt-5.2-pro 等后续 pro 支持 medium / high / xhigh
    if bare == "gpt-5-pro" || bare.starts_with("gpt-5-pro-") {
        return "high";
    }
    if bare.starts_with("gpt-5.") && bare.contains("-pro") {
        return match norm.as_str() {
            "minimal" | "low" | "medium" => "medium",
            "high" => "high",
            "xhigh" | "max" | "ultra" => "xhigh",
            _ => "medium",
        };
    }
    if stripped_glm.starts_with("glm-5.2") || stripped_glm.starts_with("glm-5-2") {
        return match norm.as_str() {
            "max" | "ultra" => "max",
            _ => "high",
        };
    }
    if stripped_glm.starts_with("glm-5.3")
        || stripped_glm.starts_with("glm-5-3")
        || stripped_glm.starts_with("glm-5.4")
        || stripped_glm.starts_with("glm-5-4")
        || stripped_glm.starts_with("glm-6")
        || bare.starts_with("deepseek-v4")
        || bare.starts_with("deepseek-flash")
        || bare == "kimi-k3"
        || (bare.starts_with("kimi-k3-") && !bare.starts_with("kimi-k3-1"))
    {
        return match norm.as_str() {
            "minimal" | "low" => "low",
            "max" | "ultra" => "max",
            _ => "high",
        };
    }
    if bare.starts_with("kimi-k3.1") || bare.starts_with("kimi-k3-1") {
        return match norm.as_str() {
            "minimal" | "low" => "low",
            "medium" => "medium",
            "max" | "ultra" => "max",
            _ => "high",
        };
    }
    let tier = responses_reasoning_tier(model);
    let supports_max = bare.starts_with("gpt-5.6")
        || bare.starts_with("gpt-6")
        || bare.starts_with("gpt-daybreak")
        || bare.starts_with("minimax-m3.1")
        || bare.starts_with("minimax-m3-1")
        || bare.starts_with("minimax-m4");
    let supports_xhigh = supports_max
        || bare.contains("codex-max")
        || bare.starts_with("gpt-5.2")
        || bare.starts_with("gpt-5.3")
        || bare.starts_with("gpt-5.4")
        || bare.starts_with("gpt-5.5")
        || bare.starts_with("grok-4.3")
        || bare.starts_with("grok-4.5")
        || bare.starts_with("grok-4.6")
        || bare.starts_with("grok-4.7")
        || bare.starts_with("grok-5")
        || bare.starts_with("qwen3.8")
        || bare.starts_with("qwen4")
        || (tier == ResponsesReasoningTier::Adaptive && !bare.starts_with("gpt-5.1"));
    let rejects_minimal = tier == ResponsesReasoningTier::Fixed
        || tier == ResponsesReasoningTier::Compatible
        || bare.starts_with("gpt-5.1")
        || bare.starts_with("gpt-5.2")
        || bare.starts_with("gpt-5.3")
        || bare.starts_with("gpt-5.4")
        || bare.starts_with("gpt-5.5")
        || bare.starts_with("gpt-5.6")
        || bare.starts_with("gpt-6");
    match norm.as_str() {
        "minimal" => {
            if rejects_minimal {
                "low"
            } else {
                "minimal"
            }
        }
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" => {
            if supports_xhigh {
                "xhigh"
            } else {
                "high"
            }
        }
        "max" | "ultra" => {
            if supports_max {
                "max"
            } else if supports_xhigh {
                "xhigh"
            } else {
                "high"
            }
        }
        _ => "medium",
    }
}

fn qualify_tool_name(item: &Value) -> String {
    let raw_name = item.get("name").and_then(Value::as_str).unwrap_or_default();
    match item
        .get("namespace")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(ns) => format!("{ns}__{raw_name}"),
        None => raw_name.to_string(),
    }
}

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body.as_object().ok_or_else(|| {
        PluginError::invalid_input("openai_responses request must be a JSON object")
    })?;

    for key in ["previous_response_id", "store", "background", "include"] {
        if let Some(v) = obj.get(key)
            && !v.is_null()
            && v != &json!(false)
        {
            if key == "include"
                && let Some(arr) = v.as_array()
                && arr
                    .iter()
                    .all(|x| x.as_str() == Some("reasoning.encrypted_content"))
            {
                continue;
            }
            warnings.warn_or_reject(
                &format!("dropped:{key}"),
                &format!("openai_responses `{key}` cannot be mapped losslessly"),
            )?;
        }
    }

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_model)
        .to_string();
    let stream = obj
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(fallback_stream);

    let mut system = Vec::new();
    if let Some(instr) = obj
        .get("instructions")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        system.push(instr.to_string());
    }

    let mut messages = Vec::new();
    let mut replied = false;
    match obj.get("input") {
        Some(Value::String(s)) => {
            if !s.is_empty() {
                messages.push(CanonicalMessage {
                    role: Role::User,
                    parts: vec![CanonicalPart::Text(s.clone())],
                });
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                let ty = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("message");
                let role_str = item.get("role").and_then(Value::as_str).unwrap_or("user");
                if matches!(role_str, "assistant" | "user") && !matches!(ty, "system" | "developer")
                    || ty.starts_with("function_call")
                    || ty.starts_with("custom_tool_call")
                    || ty == "reasoning"
                {
                    replied = true;
                }
                match ty {
                    "function_call" => {
                        let id = get_non_empty_str_val(item, &["call_id", "id"])
                            .unwrap_or("call_0")
                            .to_string();
                        let name = qualify_tool_name(item);
                        let arguments =
                            parse_arguments_object(item.get("arguments").unwrap_or(&Value::Null));
                        messages.push(CanonicalMessage {
                            role: Role::Assistant,
                            parts: vec![CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature: None,
                            }],
                        });
                    }
                    "custom_tool_call" => {
                        let id = get_non_empty_str_val(item, &["call_id", "id"])
                            .unwrap_or("call_0")
                            .to_string();
                        let name = qualify_tool_name(item);
                        let arguments = match item.get("input") {
                            Some(Value::String(s)) => json!({"input": s}),
                            Some(v) => parse_arguments_object(v),
                            None => json!({}),
                        };
                        messages.push(CanonicalMessage {
                            role: Role::Assistant,
                            parts: vec![CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments,
                                thought_signature: None,
                            }],
                        });
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let (content, images) = decode_tool_output(item.get("output"));
                        if call_id.is_empty() {
                            // 独立通知项（无 call_id）保留文本/图片为用户消息，避免下游因空 call_id 拒收
                            let mut parts = Vec::new();
                            if !content.is_empty() {
                                parts.push(CanonicalPart::Text(content));
                            }
                            for im in images {
                                parts.push(CanonicalPart::Image(im));
                            }
                            if !parts.is_empty() {
                                messages.push(CanonicalMessage {
                                    role: Role::User,
                                    parts,
                                });
                            }
                        } else {
                            messages.push(CanonicalMessage {
                                role: Role::Tool,
                                parts: vec![CanonicalPart::ToolResult {
                                    call_id,
                                    name: None,
                                    content,
                                    images,
                                    is_error: false,
                                }],
                            });
                        }
                    }
                    "reasoning" => {
                        let text = extract_reasoning_text(item);
                        let has_plain_content = item
                            .get("content")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty());
                        // OpenAI 官方 `/v1/responses` 仅接受 `content` 为空的原生加密 reasoning 项；
                        // 若第三方 Responses 端点写入了非空 `content` (`reasoning_text`)，不将其作为原样 Sealed 回放，防 OpenAI 400
                        let sealed = (!has_plain_content)
                            .then(|| {
                                item.get("encrypted_content")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(|_| SealedThinking {
                                        protocol: ProtocolKind::OpenAiResponses,
                                        raw: item.clone(),
                                    })
                            })
                            .flatten();
                        if !text.is_empty() || sealed.is_some() {
                            messages.push(CanonicalMessage {
                                role: Role::Assistant,
                                parts: vec![CanonicalPart::Thinking {
                                    text,
                                    signature: None,
                                    signature_protocol: None,
                                    sealed,
                                }],
                            });
                        }
                    }
                    "input_file" => {
                        if let Some(file) = decode_input_file(item) {
                            messages.push(CanonicalMessage {
                                role: Role::User,
                                parts: vec![CanonicalPart::File(file)],
                            });
                        }
                    }
                    "web_search_call" => {
                        // Responses 服务端搜索调用不转成客户端 function_call，防止跨协议桥接产生未配对 tool_calls
                    }
                    _ => {
                        let role_str = item.get("role").and_then(Value::as_str).unwrap_or("user");
                        match role_str {
                            "system" | "developer" => {
                                let t = extract_item_text(item.get("content"));
                                if !t.is_empty() {
                                    if replied {
                                        // 对话中段插入的 developer/system 留在原位，避免改写顶层 system 击穿 Prompt Cache
                                        messages.push(CanonicalMessage {
                                            role: Role::User,
                                            parts: vec![CanonicalPart::Text(format!(
                                                "<system-reminder>\n{t}\n</system-reminder>"
                                            ))],
                                        });
                                    } else {
                                        system.push(t);
                                    }
                                }
                            }
                            "assistant" => {
                                let mut parts = Vec::new();
                                decode_item_content(item.get("content"), &mut parts);
                                if !parts.is_empty() {
                                    messages.push(CanonicalMessage {
                                        role: Role::Assistant,
                                        parts,
                                    });
                                }
                            }
                            _ => {
                                let mut parts = Vec::new();
                                decode_item_content(item.get("content"), &mut parts);
                                if !parts.is_empty() {
                                    messages.push(CanonicalMessage {
                                        role: Role::User,
                                        parts,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    // 合并 Responses 拆碎的连续同角色（尤其是 assistant: reasoning + message + function_call*）
    let messages = merge_consecutive_turns(messages);

    let mut tools = Vec::new();
    let mut web_search: Option<CanonicalWebSearch> = None;
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
            match ty {
                "function" => {
                    if let Some(tool) = decode_function_tool(t, None) {
                        tools.push(tool);
                    }
                }
                "custom" => {
                    if let Some(tool) = decode_custom_tool(t, None) {
                        tools.push(tool);
                    }
                }
                "namespace" => {
                    let ns = t.get("name").and_then(Value::as_str).unwrap_or_default();
                    let ns_opt = (!ns.is_empty()).then_some(ns);
                    if let Some(nested) = t.get("tools").and_then(Value::as_array) {
                        for nt in nested {
                            match nt.get("type").and_then(Value::as_str).unwrap_or("function") {
                                "function" => {
                                    if let Some(tool) = decode_function_tool(nt, ns_opt) {
                                        tools.push(tool);
                                    }
                                }
                                "custom" => {
                                    if let Some(tool) = decode_custom_tool(nt, ns_opt) {
                                        tools.push(tool);
                                    }
                                }
                                other if is_responses_web_search_type(other) => {
                                    web_search = Some(decode_responses_web_search(nt, other));
                                }
                                other => {
                                    warnings.warn_or_reject(
                                        &format!("dropped:hosted_tool:{other}"),
                                        &format!(
                                            "openai_responses built-in tool `{other}` is not portable"
                                        ),
                                    )?;
                                }
                            }
                        }
                    }
                }
                other if is_responses_web_search_type(other) => {
                    web_search = Some(decode_responses_web_search(t, other));
                }
                _ => {
                    warnings.warn_or_reject(
                        &format!("dropped:hosted_tool:{ty}"),
                        &format!("openai_responses built-in tool `{ty}` is not portable"),
                    )?;
                }
            }
        }
    }

    let mut tool_choice = None;
    if let Some(tc) = obj.get("tool_choice") {
        match tc {
            Value::String(s) => {
                tool_choice = match s.as_str() {
                    "auto" => Some(CanonicalToolChoice::Auto),
                    "none" => Some(CanonicalToolChoice::None),
                    "required" => Some(CanonicalToolChoice::Required),
                    _ => None,
                };
            }
            Value::Object(m) => {
                let ty = m.get("type").and_then(Value::as_str).unwrap_or("");
                if ty == "allowed_tools" {
                    let mode = m.get("mode").and_then(Value::as_str).unwrap_or("auto");
                    tool_choice = match mode {
                        "required" => Some(CanonicalToolChoice::Required),
                        _ => Some(CanonicalToolChoice::Auto),
                    };
                    if let Some(allowed_arr) = m.get("tools").and_then(Value::as_array) {
                        let mut allowed = BTreeSet::new();
                        for at in allowed_arr {
                            if let Some(name) = at.get("name").and_then(Value::as_str) {
                                let full = match at
                                    .get("namespace")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    Some(ns) => format!("{ns}__{name}"),
                                    None => name.to_string(),
                                };
                                allowed.insert(full);
                            }
                        }
                        if !allowed_arr.is_empty() {
                            tools.retain(|t| allowed.contains(&t.name));
                        }
                    }
                } else if (ty.is_empty() || ty == "function")
                    && let Some(n) = m.get("name").and_then(Value::as_str)
                    && !n.is_empty()
                {
                    let full = match m
                        .get("namespace")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        Some(ns) => format!("{ns}__{n}"),
                        None => n.to_string(),
                    };
                    tool_choice = Some(CanonicalToolChoice::Named(full));
                }
            }
            _ => {}
        }
    }

    let parallel_tool_calls = obj.get("parallel_tool_calls").and_then(Value::as_bool);
    let max_tokens = obj.get("max_output_tokens").and_then(Value::as_u64);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);

    let thinking = obj.get("reasoning").and_then(|r| {
        let rm = r.as_object()?;
        let raw_effort = rm
            .get("effort")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        let has_summary = rm
            .get("summary")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if raw_effort.is_none() && !has_summary {
            return None;
        }
        let is_off = raw_effort.is_some_and(|e| {
            let trimmed = e.trim();
            trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("off")
        });
        let effort = raw_effort.and_then(CanonicalThinking::normalize_effort);
        Some(CanonicalThinking {
            enabled: !is_off,
            budget_tokens: None,
            effort,
        })
    });

    let response_format = obj.get("text").and_then(|t| t.get("format")).and_then(|f| {
        let ty = f.get("type").and_then(Value::as_str)?;
        match ty {
            "text" => Some(CanonicalResponseFormat::Text),
            "json_object" => Some(CanonicalResponseFormat::JsonObject),
            "json_schema" => Some(CanonicalResponseFormat::JsonSchema {
                name: f
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("output")
                    .to_string(),
                schema: f.get("schema").cloned().unwrap_or_else(|| json!({})),
                strict: f.get("strict").and_then(Value::as_bool),
            }),
            _ => None,
        }
    });

    Ok(CanonicalRequest {
        model,
        system,
        messages,
        tools,
        tool_choice,
        parallel_tool_calls,
        stream,
        max_tokens,
        temperature,
        top_p,
        top_k: None,
        stop: Vec::new(),
        thinking,
        response_format,
        web_search,
        web_search_quirks: WebSearchQuirks::default(),
    })
}

fn decode_responses_web_search(t: &Value, ty: &str) -> CanonicalWebSearch {
    let allowed_domains = t
        .get("filters")
        .and_then(|f| f.get("allowed_domains"))
        .map(|v| parse_string_list(Some(v)))
        .unwrap_or_default();
    let search_context_size = t
        .get("search_context_size")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let external_web_access = t.get("external_web_access").and_then(Value::as_bool);
    let user_location = t
        .get("user_location")
        .and_then(CanonicalUserLocation::from_json);
    CanonicalWebSearch {
        raw_version: Some(ty.to_string()),
        max_uses: None,
        allowed_domains,
        blocked_domains: Vec::new(),
        search_context_size,
        external_web_access,
        user_location,
    }
}

fn strip_encrypted_schema_marks(val: &mut Value) {
    match val {
        Value::Object(m) => {
            if m.get("encrypted").is_some_and(Value::is_boolean) {
                m.remove("encrypted");
            }
            for v in m.values_mut() {
                strip_encrypted_schema_marks(v);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                strip_encrypted_schema_marks(v);
            }
        }
        _ => {}
    }
}

fn decode_function_tool(t: &Value, namespace: Option<&str>) -> Option<CanonicalTool> {
    let raw_name = t.get("name").and_then(Value::as_str)?;
    let name = match namespace {
        Some(ns) => format!("{ns}__{raw_name}"),
        None => raw_name.to_string(),
    };
    let description = t
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut parameters = t
        .get("parameters")
        .cloned()
        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
    strip_encrypted_schema_marks(&mut parameters);
    let strict = t.get("strict").and_then(Value::as_bool);
    let responses_shape = namespace.map(|ns| ResponsesToolShape {
        is_custom: false,
        namespace: Some(ns.to_string()),
        raw_name: raw_name.to_string(),
    });
    Some(CanonicalTool {
        name,
        description,
        parameters,
        strict,
        responses_shape,
    })
}

/// 将 Responses `"type": "custom"` 客户端自由文本/语法工具（如 Codex `apply_patch`）映射为标准单字符串参数工具。
fn decode_custom_tool(t: &Value, namespace: Option<&str>) -> Option<CanonicalTool> {
    let raw_name = t.get("name").and_then(Value::as_str)?;
    let name = match namespace {
        Some(ns) => format!("{ns}__{raw_name}"),
        None => raw_name.to_string(),
    };
    let mut desc = t
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if let Some(fmt) = t.get("format") {
        let syntax = fmt
            .get("syntax")
            .and_then(Value::as_str)
            .unwrap_or("grammar");
        if let Some(def) = fmt
            .get("definition")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let grammar_note = format!(
                "Pass the raw tool payload in `input` following this {syntax} specification:\n{def}"
            );
            if desc.is_empty() {
                desc = grammar_note;
            } else {
                desc = format!("{desc}\n\n{grammar_note}");
            }
        }
    }
    Some(CanonicalTool {
        name,
        description: (!desc.is_empty()).then_some(desc),
        parameters: json!({
            "type": "object",
            "properties": {
                "input": {
                    "type": "string",
                    "description": "Raw input text passed directly to the custom tool."
                }
            },
            "required": ["input"],
            "additionalProperties": false
        }),
        strict: None,
        responses_shape: Some(ResponsesToolShape {
            is_custom: true,
            namespace: namespace.map(str::to_string),
            raw_name: raw_name.to_string(),
        }),
    })
}

fn extract_custom_tool_input_from_value(arguments: &Value) -> String {
    match arguments {
        Value::String(s) => {
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(s.trim())
                && let Some(inp) = m.get("input").and_then(Value::as_str)
            {
                return inp.to_string();
            }
            s.clone()
        }
        Value::Object(m) => {
            if let Some(inp) = m.get("input").and_then(Value::as_str) {
                return inp.to_string();
            }
            if let Some(raw) = m.get("_raw").and_then(Value::as_str) {
                return raw.to_string();
            }
            arguments_to_string(arguments)
        }
        _ => arguments_to_string(arguments),
    }
}

fn extract_custom_tool_input_from_str(raw_args: &str) -> String {
    let trimmed = raw_args.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return extract_custom_tool_input_from_value(&v);
    }
    raw_args.to_string()
}

fn decode_tool_output(val: Option<&Value>) -> (String, Vec<ImageSource>) {
    match val {
        Some(Value::String(s)) => (s.clone(), Vec::new()),
        Some(Value::Array(arr)) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for item in arr {
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                match ty {
                    "input_text" | "output_text" | "text" => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            texts.push(t.to_string());
                        }
                    }
                    "input_image" | "image_url" => {
                        if let Some(src) = extract_image_source(item) {
                            images.push(src);
                        }
                    }
                    _ => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            texts.push(t.to_string());
                        }
                    }
                }
            }
            (texts.join("\n"), images)
        }
        Some(Value::Null) | None => (String::new(), Vec::new()),
        Some(other) => (other.to_string(), Vec::new()),
    }
}

fn extract_image_source(item: &Value) -> Option<ImageSource> {
    let url = item
        .get("image_url")
        .and_then(|u| u.as_str().or_else(|| u.get("url").and_then(Value::as_str)))?;
    if url.is_empty() {
        return None;
    }
    if let Some((media_type, data)) = parse_data_url(url) {
        Some(ImageSource::Base64 { media_type, data })
    } else {
        Some(ImageSource::Url(url.to_string()))
    }
}

fn decode_input_file(item: &Value) -> Option<FileSource> {
    let nested = item.get("file");
    let filename = get_non_empty_str_val(item, &["filename"])
        .or_else(|| nested.and_then(|f| get_non_empty_str_val(f, &["filename"])))
        .map(str::to_string);
    let file_data = get_non_empty_str_val(item, &["file_data"])
        .or_else(|| nested.and_then(|f| get_non_empty_str_val(f, &["file_data"])));
    if let Some(fd) = file_data {
        if let Some((media_type, data)) = parse_data_url(fd) {
            return Some(FileSource::Base64 {
                media_type,
                data,
                filename,
            });
        }
        let media_type = infer_media_type(filename.as_deref());
        return Some(FileSource::Base64 {
            media_type,
            data: fd.to_string(),
            filename,
        });
    }
    let file_id = get_non_empty_str_val(item, &["file_id"])
        .or_else(|| nested.and_then(|f| get_non_empty_str_val(f, &["file_id"])));
    if let Some(fid) = file_id {
        return Some(FileSource::Url {
            media_type: filename.as_deref().map(|n| infer_media_type(Some(n))),
            url: fid.to_string(),
            filename,
        });
    }
    let file_url = get_non_empty_str_val(item, &["file_url"])
        .or_else(|| nested.and_then(|f| get_non_empty_str_val(f, &["file_url"])));
    file_url.map(|u| FileSource::Url {
        media_type: filename.as_deref().map(|n| infer_media_type(Some(n))),
        url: u.to_string(),
        filename,
    })
}

fn infer_media_type(filename: Option<&str>) -> String {
    let lower = filename.unwrap_or_default().to_ascii_lowercase();
    if lower.ends_with(".pdf") {
        "application/pdf".into()
    } else if lower.ends_with(".txt") {
        "text/plain".into()
    } else if lower.ends_with(".json") {
        "application/json".into()
    } else if lower.ends_with(".mp3") {
        "audio/mp3".into()
    } else if lower.ends_with(".wav") {
        "audio/wav".into()
    } else if lower.ends_with(".mp4") {
        "video/mp4".into()
    } else {
        "application/octet-stream".into()
    }
}

fn extract_item_text(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn extract_reasoning_text(item: &Value) -> String {
    // 优先读取 content[].reasoning_text，缺失时回退 summary[].text
    if let Some(arr) = item.get("content").and_then(Value::as_array) {
        let joined: Vec<&str> = arr
            .iter()
            .filter(|c| c.get("type").and_then(Value::as_str) == Some("reasoning_text"))
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .collect();
        if !joined.is_empty() {
            return joined.join("\n");
        }
    }
    if let Some(arr) = item.get("summary").and_then(Value::as_array) {
        let joined: Vec<&str> = arr
            .iter()
            .filter_map(|s| s.get("text").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .collect();
        if !joined.is_empty() {
            return joined.join("\n\n");
        }
    }
    item.get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn decode_item_content(val: Option<&Value>, out: &mut Vec<CanonicalPart>) {
    match val {
        Some(Value::String(s)) if !s.is_empty() => out.push(CanonicalPart::Text(s.clone())),
        Some(Value::Array(arr)) => {
            for item in arr {
                let ty = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("input_text");
                match ty {
                    "input_text" | "output_text" | "text" => {
                        if let Some(t) = item.get("text").and_then(Value::as_str) {
                            out.push(CanonicalPart::Text(t.to_string()));
                        }
                    }
                    "refusal" => {
                        if let Some(t) = get_non_empty_str_val(item, &["refusal", "text"]) {
                            out.push(CanonicalPart::Text(t.to_string()));
                        }
                    }
                    "input_image" | "image_url" => {
                        if let Some(src) = extract_image_source(item) {
                            out.push(CanonicalPart::Image(src));
                        }
                    }
                    "input_file" => {
                        if let Some(file) = decode_input_file(item) {
                            out.push(CanonicalPart::File(file));
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn encode_tool_output_value(content: &str, images: &[ImageSource]) -> Value {
    if images.is_empty() {
        return Value::String(content.to_string());
    }
    let mut parts = Vec::new();
    if !content.trim().is_empty() {
        parts.push(json!({"type": "input_text", "text": content}));
    }
    for im in images {
        let url = match im {
            ImageSource::Url(u) => u.clone(),
            ImageSource::Base64 { media_type, data } => {
                format!("data:{media_type};base64,{data}")
            }
        };
        parts.push(json!({"type": "input_image", "image_url": url}));
    }
    Value::Array(parts)
}

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let mut input_items = Vec::new();
    let mut has_sealed_reasoning = false;
    for msg in &req.messages {
        match msg.role {
            Role::Tool => {
                for p in &msg.parts {
                    if let CanonicalPart::ToolResult {
                        call_id,
                        content,
                        images,
                        ..
                    } = p
                    {
                        let effective_id = if call_id.is_empty() {
                            "call_0"
                        } else {
                            call_id.as_str()
                        };
                        input_items.push(json!({
                            "type": "function_call_output",
                            "call_id": bound_call_id(effective_id),
                            "output": encode_tool_output_value(content, images),
                        }));
                    }
                }
            }
            Role::Assistant => {
                let mut sealed_reasoning = Vec::new();
                let mut content_parts = Vec::new();
                let mut function_calls = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            if !t.is_empty() {
                                content_parts.push(json!({"type": "output_text", "text": t}));
                            }
                        }
                        CanonicalPart::Thinking {
                            signature,
                            signature_protocol,
                            sealed,
                            ..
                        } => {
                            // 仅回传 OpenAI Responses 原生（且清除 content / status）的 sealed reasoning 项；
                            // 绝不把跨厂商思考文本伪造成无 id / 无 encrypted_content 的 reasoning 项（OpenAI 400）。
                            if let Some(s) = sealed
                                && s.protocol == ProtocolKind::OpenAiResponses
                            {
                                let mut clean = s.raw.clone();
                                if let Some(m) = clean.as_object_mut() {
                                    m.remove("content");
                                    m.remove("status");
                                }
                                sealed_reasoning.push(clean);
                                has_sealed_reasoning = true;
                                continue;
                            }
                            if *signature_protocol == Some(ProtocolKind::OpenAiResponses)
                                && let Some(sig) = signature.as_deref()
                                && let Ok(mut clean) = serde_json::from_str::<Value>(sig)
                                && clean
                                    .get("encrypted_content")
                                    .and_then(Value::as_str)
                                    .is_some_and(|e| !e.is_empty())
                            {
                                if let Some(m) = clean.as_object_mut() {
                                    m.remove("content");
                                    m.remove("status");
                                }
                                sealed_reasoning.push(clean);
                                has_sealed_reasoning = true;
                                continue;
                            }
                            if signature.is_some() {
                                warnings.note("dropped:thinking.signature");
                            }
                        }
                        CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            let effective_id = if id.is_empty() { "call_0" } else { id.as_str() };
                            function_calls.push(json!({
                                "type": "function_call",
                                "call_id": bound_call_id(effective_id),
                                "name": name,
                                "arguments": arguments_to_string(arguments),
                            }));
                        }
                        _ => {}
                    }
                }
                // 同一助手回合固定顺序：sealed reasoning -> assistant message -> function_call*
                // 保证 function_call 紧邻下一轮的 function_call_output。
                input_items.extend(sealed_reasoning);
                if !content_parts.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": content_parts,
                    }));
                }
                input_items.extend(function_calls);
            }
            Role::User => {
                let mut content_parts = Vec::new();
                let mut tool_outputs = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => {
                            content_parts.push(json!({"type": "input_text", "text": t}));
                        }
                        CanonicalPart::Image(src) => {
                            let url = match src {
                                ImageSource::Url(u) => u.clone(),
                                ImageSource::Base64 { media_type, data } => {
                                    format!("data:{media_type};base64,{data}")
                                }
                            };
                            content_parts.push(json!({"type": "input_image", "image_url": url}));
                        }
                        CanonicalPart::File(src) => match src {
                            FileSource::Base64 {
                                media_type,
                                data,
                                filename,
                            } if media_type.eq_ignore_ascii_case("application/pdf")
                                && !data.is_empty() =>
                            {
                                content_parts.push(json!({
                                    "type": "input_file",
                                    "filename": filename.as_deref().unwrap_or("document.pdf"),
                                    "file_data": format!("data:{media_type};base64,{data}"),
                                }));
                            }
                            FileSource::Url { url, filename, .. } if url.starts_with("file-") => {
                                let mut part = json!({
                                    "type": "input_file",
                                    "file_id": url,
                                });
                                if let Some(f) = filename {
                                    part["filename"] = json!(f);
                                }
                                content_parts.push(part);
                            }
                            FileSource::Url { url, .. }
                                if url.starts_with("https://") || url.starts_with("http://") =>
                            {
                                content_parts.push(json!({
                                    "type": "input_file",
                                    "file_url": url,
                                }));
                            }
                            _ => {
                                warnings.warn_or_reject(
                                    "degraded:file_attachment",
                                    "openai_responses natively supports base64 PDF, file_id, and http(s) file_url attachments only",
                                )?;
                                content_parts.push(json!({
                                    "type": "input_text",
                                    "text": src.attachment_text(),
                                }));
                            }
                        },
                        CanonicalPart::ToolResult {
                            call_id,
                            content,
                            images,
                            ..
                        } => {
                            let effective_id = if call_id.is_empty() {
                                "call_0"
                            } else {
                                call_id.as_str()
                            };
                            tool_outputs.push(json!({
                                "type": "function_call_output",
                                "call_id": bound_call_id(effective_id),
                                "output": encode_tool_output_value(content, images),
                            }));
                        }
                        _ => {}
                    }
                }
                // 工具输出紧随上一轮 function_call，用户文本/图片排在后面
                input_items.extend(tool_outputs);
                if !content_parts.is_empty() {
                    input_items.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content_parts,
                    }));
                }
            }
        }
    }

    // 修复未配对的工具调用与孤立工具输出，防止 Responses 上游 400
    let mut input_items = pair_tool_items(input_items);

    let merged_sys = req.merged_system(warnings);
    let inline_dev_sys = instructions_after_input(&req.model);
    if inline_dev_sys && let Some(ref sys) = merged_sys {
        input_items.insert(
            0,
            json!({
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": sys}],
            }),
        );
    }
    if matches!(
        req.response_format,
        Some(CanonicalResponseFormat::JsonObject)
    ) {
        // OpenAI `/v1/responses` 强制校验 `input` 消息数组（而非顶层 `instructions`）必须包含 "json" 字样
        let input_has_json = input_items.iter().any(item_contains_json_word);
        if !input_has_json {
            let note = "Respond with a valid JSON object.";
            if let Some(last_user) = input_items.iter_mut().rev().find(|it| {
                it.get("type").and_then(Value::as_str) == Some("message")
                    && it.get("role").and_then(Value::as_str) == Some("user")
            }) && let Some(arr) = last_user.get_mut("content").and_then(Value::as_array_mut)
            {
                arr.push(json!({"type": "input_text", "text": note}));
            } else {
                input_items.insert(
                    usize::from(inline_dev_sys && merged_sys.is_some()),
                    json!({
                        "type": "message",
                        "role": "developer",
                        "content": [{"type": "input_text", "text": note}],
                    }),
                );
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("input".into(), Value::Array(input_items));
    body.insert("stream".into(), json!(req.stream));
    body.insert("store".into(), json!(false));
    if !inline_dev_sys && let Some(sys) = merged_sys {
        body.insert("instructions".into(), json!(sys));
    }
    if let Some(m) = req.max_tokens {
        // OpenAI Responses API 强校验 max_output_tokens >= 16（如 Claude Code 探活发 max_tokens=1）
        body.insert("max_output_tokens".into(), json!(m.max(16)));
    }
    let reasoning_tier = responses_reasoning_tier(&req.model);
    let reasoning_active = reasoning_tier == ResponsesReasoningTier::Fixed
        || (reasoning_tier == ResponsesReasoningTier::Adaptive
            && req.thinking.as_ref().is_some_and(|th| th.enabled));
    let mut include_fields: Vec<Value> = Vec::new();
    if reasoning_active || has_sealed_reasoning {
        include_fields.push(json!("reasoning.encrypted_content"));
    }
    if req.web_search.is_some()
        && !req.web_search_quirks.omit_include_sources
        && !req.web_search_quirks.ark_minimal_tool
    {
        include_fields.push(json!("web_search_call.action.sources"));
    }
    if !include_fields.is_empty() {
        body.insert("include".into(), Value::Array(include_fields));
    }
    if !reasoning_active {
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = req.top_p {
            body.insert("top_p".into(), json!(p));
        }
    }
    if req.top_k.is_some() {
        warnings.warn_or_reject("dropped:top_k", "openai_responses does not support top_k")?;
    }
    if !req.stop.is_empty() {
        warnings.warn_or_reject(
            "dropped:stop",
            "openai_responses does not support custom stop sequences",
        )?;
    }
    let mut out_tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            let mut o = json!({
                "type": "function",
                "name": t.name,
                "parameters": ensure_object_root_schema(&t.parameters),
                "strict": t.strict.unwrap_or(false),
            });
            if let Some(d) = &t.description {
                o["description"] = json!(d);
            }
            o
        })
        .collect();
    if let Some(ws) = &req.web_search {
        let mut ws_obj = json!({"type": "web_search"});
        if req.web_search_quirks.ark_minimal_tool {
            if let Some(loc) = &ws.user_location {
                let flat = loc.to_flat_json(false);
                if flat.as_object().is_some_and(|m| m.len() > 1) {
                    ws_obj["user_location"] = flat;
                }
            }
        } else {
            if !ws.allowed_domains.is_empty() {
                ws_obj["filters"] = json!({"allowed_domains": ws.allowed_domains});
            }
            if let Some(sz) = &ws.search_context_size {
                ws_obj["search_context_size"] = json!(sz);
            }
            if let Some(ext) = ws.external_web_access {
                ws_obj["external_web_access"] = json!(ext);
            }
            if let Some(loc) = &ws.user_location
                && !loc.is_empty()
            {
                ws_obj["user_location"] = loc.to_flat_json(true);
            }
        }
        out_tools.push(ws_obj);
    }
    if !out_tools.is_empty() {
        body.insert("tools".into(), Value::Array(out_tools));
    }
    if let Some(tc) = &req.tool_choice
        && (!req.tools.is_empty()
            || req.web_search.is_some()
            || matches!(tc, CanonicalToolChoice::None))
    {
        body.insert(
            "tool_choice".into(),
            match tc {
                CanonicalToolChoice::Auto => json!("auto"),
                CanonicalToolChoice::None => json!("none"),
                CanonicalToolChoice::Required => json!("required"),
                CanonicalToolChoice::Named(n) => json!({"type": "function", "name": n}),
            },
        );
    }
    if let Some(parallel) = req.parallel_tool_calls {
        body.insert("parallel_tool_calls".into(), json!(parallel));
    }
    if let Some(th) = &req.thinking {
        match reasoning_tier {
            ResponsesReasoningTier::None => {}
            ResponsesReasoningTier::Fixed => {
                if th.enabled {
                    let eff = clamp_responses_effort(&req.model, th.effective_effort());
                    body.insert(
                        "reasoning".into(),
                        json!({
                            "effort": eff,
                            "summary": "auto",
                        }),
                    );
                }
            }
            ResponsesReasoningTier::Adaptive => {
                if th.enabled {
                    let eff = clamp_responses_effort(&req.model, th.effective_effort());
                    body.insert(
                        "reasoning".into(),
                        json!({
                            "effort": eff,
                            "summary": "auto",
                        }),
                    );
                } else {
                    body.insert("reasoning".into(), json!({"effort": "none"}));
                }
            }
            ResponsesReasoningTier::Compatible => {
                if th.enabled {
                    let eff = clamp_responses_effort(&req.model, th.effective_effort());
                    body.insert(
                        "reasoning".into(),
                        json!({
                            "effort": eff,
                            "summary": "auto",
                        }),
                    );
                }
            }
        }
    }
    if let Some(rf) = &req.response_format {
        let format = match rf {
            CanonicalResponseFormat::Text => json!({"type": "text"}),
            CanonicalResponseFormat::JsonObject => json!({"type": "json_object"}),
            CanonicalResponseFormat::JsonSchema {
                name,
                schema,
                strict,
            } => {
                // OpenAI `/v1/responses` 省略 `strict` 时默认按 `strict: true` 强校验全部可选字段与 additionalProperties；
                // 跨协议来源未显式声明 `strict` 时统一默认 `false`，与第 944 行 `tools[].strict` 保持一致。
                json!({
                    "type": "json_schema",
                    "name": name,
                    "schema": schema,
                    "strict": strict.unwrap_or(false),
                })
            }
        };
        body.insert("text".into(), json!({"format": format}));
    }

    Ok(Value::Object(body))
}

fn item_contains_json_word(item: &Value) -> bool {
    if item.get("type").and_then(Value::as_str) != Some("message") {
        return false;
    }
    match item.get("content") {
        Some(Value::String(s)) => s.to_ascii_lowercase().contains("json"),
        Some(Value::Array(arr)) => arr.iter().any(|p| {
            p.get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.to_ascii_lowercase().contains("json"))
        }),
        _ => false,
    }
}

/// 修复 Responses input 列表中不配对的 `function_call` / `function_call_output`：
/// - 去除对同一 `call_id` 的重复输出（保留第一条）；
/// - 孤立 `function_call_output`（之前无对应 call）降级为 `user` 消息；
/// - 夹在调用与同批剩余输出之间的 `<system-reminder>` / 通知消息自动暂存至该批输出之后；
/// - 未获得回答的 `function_call` 在当前调用段结束处补合成中断输出。
fn pair_tool_items(items: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::with_capacity(items.len());
    let mut pending: Vec<String> = Vec::new();
    let mut answered: BTreeSet<String> = BTreeSet::new();
    let mut held_between: Vec<Value> = Vec::new();

    let flush_pending = |out: &mut Vec<Value>,
                         pending: &mut Vec<String>,
                         answered: &mut BTreeSet<String>,
                         held_between: &mut Vec<Value>| {
        for id in pending.drain(..) {
            if !answered.contains(&id) {
                out.push(json!({
                    "type": "function_call_output",
                    "call_id": id,
                    "output": INTERRUPTED_TOOL_NOTE,
                }));
            }
        }
        answered.clear();
        out.append(held_between);
    };

    let len = items.len();
    for i in 0..len {
        let item = items[i].clone();
        let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "function_call" | "custom_tool_call" => {
                if !answered.is_empty() || !held_between.is_empty() {
                    flush_pending(&mut out, &mut pending, &mut answered, &mut held_between);
                }
                if let Some(cid) = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    pending.push(cid.to_string());
                }
                out.push(item);
            }
            "function_call_output" | "custom_tool_call_output" => {
                let cid = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if pending.iter().any(|p| p == cid) {
                    if answered.insert(cid.to_string()) {
                        out.push(item);
                    }
                } else {
                    let degraded = {
                        let (txt, imgs) = decode_tool_output(item.get("output"));
                        let mut parts = Vec::new();
                        if !txt.trim().is_empty() {
                            parts.push(json!({"type": "input_text", "text": txt}));
                        }
                        for im in imgs {
                            let url = match im {
                                ImageSource::Url(u) => u,
                                ImageSource::Base64 { media_type, data } => {
                                    format!("data:{media_type};base64,{data}")
                                }
                            };
                            parts.push(json!({"type": "input_image", "image_url": url}));
                        }
                        if parts.is_empty() {
                            parts.push(
                                json!({"type": "input_text", "text": "Tool result received."}),
                            );
                        }
                        json!({
                            "type": "message",
                            "role": "user",
                            "content": parts,
                        })
                    };
                    let has_later_match = !pending.is_empty()
                        && items[i + 1..]
                            .iter()
                            .take_while(|ni| {
                                let nty = ni.get("type").and_then(Value::as_str).unwrap_or("");
                                !matches!(nty, "function_call" | "custom_tool_call" | "reasoning")
                                    && !(nty == "message"
                                        && ni.get("role").and_then(Value::as_str)
                                            == Some("assistant"))
                            })
                            .any(|ni| {
                                matches!(
                                    ni.get("type").and_then(Value::as_str),
                                    Some("function_call_output" | "custom_tool_call_output")
                                ) && ni.get("call_id").and_then(Value::as_str).is_some_and(|nc| {
                                    pending.iter().any(|p| p == nc) && !answered.contains(nc)
                                })
                            });
                    if has_later_match {
                        held_between.push(degraded);
                    } else {
                        flush_pending(&mut out, &mut pending, &mut answered, &mut held_between);
                        out.push(degraded);
                    }
                }
            }
            _ => {
                let is_same_turn_assistant = ty == "reasoning"
                    || (ty == "message"
                        && item.get("role").and_then(Value::as_str) == Some("assistant"));
                if !pending.is_empty() {
                    if is_same_turn_assistant && answered.is_empty() && held_between.is_empty() {
                        out.push(item);
                        continue;
                    }
                    let has_later_match = !is_same_turn_assistant
                        && items[i + 1..]
                            .iter()
                            .take_while(|ni| {
                                let nty = ni.get("type").and_then(Value::as_str).unwrap_or("");
                                !matches!(nty, "function_call" | "custom_tool_call" | "reasoning")
                                    && !(nty == "message"
                                        && ni.get("role").and_then(Value::as_str)
                                            == Some("assistant"))
                            })
                            .any(|ni| {
                                matches!(
                                    ni.get("type").and_then(Value::as_str),
                                    Some("function_call_output" | "custom_tool_call_output")
                                ) && ni.get("call_id").and_then(Value::as_str).is_some_and(|nc| {
                                    pending.iter().any(|p| p == nc) && !answered.contains(nc)
                                })
                            });
                    if has_later_match {
                        held_between.push(item);
                        continue;
                    }
                    flush_pending(&mut out, &mut pending, &mut answered, &mut held_between);
                }
                out.push(item);
            }
        }
    }
    flush_pending(&mut out, &mut pending, &mut answered, &mut held_between);
    out
}

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    if body.get("status").and_then(Value::as_str) == Some("failed")
        || body.get("error").is_some_and(|e| !e.is_null())
    {
        let err = body.get("error").unwrap_or(&Value::Null);
        let msg = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
            .unwrap_or("openai_responses returned failed status");
        return Err(PluginError::internal(format!("upstream failed: {msg}")));
    }
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&meta.response_id)
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let mut parts = Vec::new();
    let mut has_tool_call = false;
    let mut search_count = 0u64;

    if let Some(items) = body.get("output").and_then(Value::as_array) {
        for item in items {
            let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
            match ty {
                "message" => {
                    if let Some(content) = item.get("content").and_then(Value::as_array) {
                        for c in content {
                            let cty = c.get("type").and_then(Value::as_str).unwrap_or("");
                            if cty == "refusal" {
                                if let Some(t) = get_non_empty_str_val(c, &["refusal", "text"]) {
                                    parts.push(CanonicalPart::Text(t.to_string()));
                                }
                            } else if let Some(t) = c.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                parts.push(CanonicalPart::Text(t.to_string()));
                            }
                            if let Some(anns) = c.get("annotations").and_then(Value::as_array) {
                                for ann in anns {
                                    if let Some(cit) = parse_responses_annotation(ann) {
                                        parts.push(CanonicalPart::Citation(cit));
                                    }
                                }
                            }
                        }
                    }
                }
                "web_search_call" => {
                    search_count += 1;
                    let (id, query, hits, error_code) = parse_responses_web_search_item(item);
                    parts.push(CanonicalPart::WebSearch {
                        id,
                        query,
                        hits,
                        error_code,
                    });
                }
                "reasoning" => {
                    let text = extract_reasoning_text(item);
                    let sealed = item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(|_| SealedThinking {
                            protocol: ProtocolKind::OpenAiResponses,
                            raw: item.clone(),
                        });
                    if !text.is_empty() || sealed.is_some() {
                        parts.push(CanonicalPart::Thinking {
                            text,
                            signature: None,
                            signature_protocol: None,
                            sealed,
                        });
                    }
                }
                "function_call" => {
                    has_tool_call = true;
                    let call_id = get_non_empty_str_val(item, &["call_id", "id"])
                        .unwrap_or("call_0")
                        .to_string();
                    let name = qualify_tool_name(item);
                    let arguments =
                        parse_arguments_object(item.get("arguments").unwrap_or(&Value::Null));
                    parts.push(CanonicalPart::ToolCall {
                        id: call_id,
                        name,
                        arguments,
                        thought_signature: None,
                    });
                }
                "custom_tool_call" => {
                    has_tool_call = true;
                    let call_id = get_non_empty_str_val(item, &["call_id", "id"])
                        .unwrap_or("call_0")
                        .to_string();
                    let name = qualify_tool_name(item);
                    let arguments = match item.get("input") {
                        Some(Value::String(s)) => json!({"input": s}),
                        Some(v) => parse_arguments_object(v),
                        None => json!({}),
                    };
                    parts.push(CanonicalPart::ToolCall {
                        id: call_id,
                        name,
                        arguments,
                        thought_signature: None,
                    });
                }
                _ => {}
            }
        }
    }
    if parts.is_empty()
        && let Some(t) = body.get("output_text").and_then(Value::as_str)
        && !t.is_empty()
    {
        parts.push(CanonicalPart::Text(t.to_string()));
    }

    let status = body
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let finish_reason = if status == "incomplete" {
        let reason = body
            .get("incomplete_details")
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);
        match reason {
            Some("content_filter") => FinishReason::ContentFilter,
            _ => FinishReason::Length,
        }
    } else if has_tool_call {
        FinishReason::ToolCalls
    } else {
        FinishReason::Stop
    };
    let mut usage = parse_usage(body.get("usage"));
    if search_count > 0 {
        usage.web_search_requests = Some(
            usage
                .web_search_requests
                .map_or(search_count, |prev| prev.max(search_count)),
        );
    }

    Ok(CanonicalResponse {
        id,
        model,
        parts,
        finish_reason,
        usage,
    })
}

fn parse_responses_web_search_item(
    item: &Value,
) -> (String, String, Vec<CanonicalSearchHit>, Option<String>) {
    let id = get_non_empty_str_val(item, &["id"])
        .unwrap_or("ws_0")
        .to_string();
    let action = item.get("action").unwrap_or(&Value::Null);
    let query = action
        .get("query")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            action
                .get("queries")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .to_string();
    let mut hits = Vec::new();
    if let Some(sources) = action.get("sources").and_then(Value::as_array) {
        for src in sources {
            if let Some(url) = src
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let title = src
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                hits.push(CanonicalSearchHit {
                    title,
                    url: url.to_string(),
                    snippet: String::new(),
                    page_age: None,
                });
            }
        }
    }
    let error_code = (item.get("status").and_then(Value::as_str) == Some("failed"))
        .then(|| "unavailable".to_string());
    (id, query, hits, error_code)
}

fn parse_responses_annotation(ann: &Value) -> Option<CanonicalCitation> {
    if ann.get("type").and_then(Value::as_str) != Some("url_citation") {
        return None;
    }
    let url = ann
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let title = ann
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let start_index = ann
        .get("start_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let end_index = ann
        .get("end_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    Some(CanonicalCitation {
        url,
        title,
        cited_text: String::new(),
        start_index,
        end_index,
    })
}

fn encode_responses_annotation(c: &CanonicalCitation) -> Value {
    json!({
        "type": "url_citation",
        "url": c.url,
        "title": c.title.as_deref().unwrap_or(""),
        "start_index": c.start_index.unwrap_or(0),
        "end_index": c.end_index.unwrap_or(0),
    })
}

fn encode_responses_web_search_item(
    id: &str,
    query: &str,
    hits: &[CanonicalSearchHit],
    error_code: Option<&str>,
) -> Value {
    let ws_id = ensure_id_prefix(id, "ws_", "ws_zp_0");
    let status = if error_code.is_some() {
        "failed"
    } else {
        "completed"
    };
    let sources: Vec<Value> = hits
        .iter()
        .filter(|h| !h.url.is_empty())
        .map(|h| json!({"type": "url", "url": h.url}))
        .collect();
    let mut action = json!({
        "type": "search",
        "query": query,
        "queries": if query.is_empty() { json!([]) } else { json!([query]) },
    });
    if !sources.is_empty() {
        action["sources"] = Value::Array(sources);
    }
    json!({
        "id": ws_id,
        "type": "web_search_call",
        "status": status,
        "action": action,
    })
}

pub fn encode_response(
    resp: &CanonicalResponse,
    meta: &RequestMeta,
    warnings: &mut WarningSink,
) -> Value {
    let mut output = Vec::new();
    let mut text_parts = Vec::new();
    let mut full_text = String::new();
    let mut msg_seq = 0usize;
    let mut all_hits: Vec<CanonicalSearchHit> = Vec::new();
    let mut explicit_citations: Vec<CanonicalCitation> = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::WebSearch { hits, .. } => all_hits.extend(hits.iter().cloned()),
            CanonicalPart::Citation(c) => explicit_citations.push(c.clone()),
            _ => {}
        }
    }
    let mut citations_attached = false;

    let flush_text = |output: &mut Vec<Value>, text_parts: &mut Vec<Value>, msg_seq: &mut usize| {
        if !text_parts.is_empty() {
            let id = format!("msg_{}", *msg_seq);
            *msg_seq += 1;
            output.push(json!({
                "id": id,
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": std::mem::take(text_parts),
            }));
        }
    };

    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                sealed,
            } => {
                flush_text(&mut output, &mut text_parts, &mut msg_seq);
                let sealed_val = sealed
                    .as_ref()
                    .filter(|s| s.protocol == ProtocolKind::OpenAiResponses)
                    .map(|s| s.raw.clone())
                    .or_else(|| {
                        (*signature_protocol == Some(ProtocolKind::OpenAiResponses))
                            .then(|| {
                                signature
                                    .as_deref()
                                    .and_then(|sig| serde_json::from_str::<Value>(sig).ok())
                            })
                            .flatten()
                            .filter(|v| {
                                v.get("encrypted_content")
                                    .and_then(Value::as_str)
                                    .is_some_and(|e| !e.is_empty())
                            })
                    });
                if let Some(mut raw_out) = sealed_val {
                    if let Some(m) = raw_out.as_object_mut() {
                        m.remove("content");
                        let default_id = format!("rs_{}", output.len());
                        if !m
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                        {
                            m.insert("id".into(), json!(default_id));
                        }
                        m.insert("type".into(), json!("reasoning"));
                        m.insert("status".into(), json!("completed"));
                        let has_summary = m
                            .get("summary")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty());
                        if !has_summary {
                            if text.is_empty() {
                                m.insert("summary".into(), json!([]));
                            } else {
                                m.insert(
                                    "summary".into(),
                                    json!([{"type": "summary_text", "text": text}]),
                                );
                            }
                        }
                    }
                    output.push(raw_out);
                    continue;
                }
                if signature.is_some() {
                    warnings.note("dropped:thinking.signature");
                }
                if text.is_empty() {
                    continue;
                }
                output.push(json!({
                    "id": format!("rs_{}", output.len()),
                    "type": "reasoning",
                    "status": "completed",
                    "summary": [{"type": "summary_text", "text": text}],
                }));
            }
            CanonicalPart::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                flush_text(&mut output, &mut text_parts, &mut msg_seq);
                output.push(encode_responses_web_search_item(
                    id,
                    query,
                    hits,
                    error_code.as_deref(),
                ));
            }
            CanonicalPart::Text(t) => {
                full_text.push_str(t);
                let cits = if !explicit_citations.is_empty() && !citations_attached {
                    citations_attached = true;
                    explicit_citations.clone()
                } else if explicit_citations.is_empty() && !all_hits.is_empty() {
                    match_text_citations(t, &all_hits)
                } else {
                    Vec::new()
                };
                let annotations: Vec<Value> =
                    cits.iter().map(encode_responses_annotation).collect();
                text_parts
                    .push(json!({"type": "output_text", "text": t, "annotations": annotations}));
            }
            CanonicalPart::Image(src) => {
                let md = match src {
                    ImageSource::Base64 { media_type, data } => {
                        format!("![image](data:{media_type};base64,{data})")
                    }
                    ImageSource::Url(u) => format!("![image]({u})"),
                };
                full_text.push_str(&md);
                text_parts.push(json!({"type": "output_text", "text": md, "annotations": []}));
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                flush_text(&mut output, &mut text_parts, &mut msg_seq);
                let bounded_id = bound_call_id(id);
                if let Some(shape) = meta.responses_tools.get(name) {
                    if shape.is_custom {
                        let mut item = json!({
                            "id": format!("ct_{}", output.len()),
                            "type": "custom_tool_call",
                            "status": "completed",
                            "call_id": bounded_id,
                            "name": shape.raw_name,
                            "input": extract_custom_tool_input_from_value(arguments),
                        });
                        if let Some(ns) = &shape.namespace {
                            item["namespace"] = json!(ns);
                        }
                        output.push(item);
                    } else {
                        let mut item = json!({
                            "id": format!("fc_{}", output.len()),
                            "type": "function_call",
                            "status": "completed",
                            "call_id": bounded_id,
                            "name": shape.raw_name,
                            "arguments": arguments_to_string(arguments),
                        });
                        if let Some(ns) = &shape.namespace {
                            item["namespace"] = json!(ns);
                            item["encrypted_function_args"] = json!([]);
                        }
                        output.push(item);
                    }
                } else {
                    output.push(json!({
                        "id": format!("fc_{}", output.len()),
                        "type": "function_call",
                        "status": "completed",
                        "call_id": bounded_id,
                        "name": name,
                        "arguments": arguments_to_string(arguments),
                    }));
                }
            }
            _ => {}
        }
    }
    flush_text(&mut output, &mut text_parts, &mut msg_seq);

    let status = match resp.finish_reason {
        FinishReason::Length | FinishReason::ContentFilter => "incomplete",
        _ => "completed",
    };
    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    let resp_id = ensure_id_prefix(&resp.id, "resp_", &meta.response_id);
    let incomplete_details = if status == "incomplete" {
        json!({
            "reason": if resp.finish_reason == FinishReason::ContentFilter {
                "content_filter"
            } else {
                "max_output_tokens"
            }
        })
    } else {
        Value::Null
    };
    let mut obj = json!({
        "id": resp_id,
        "object": "response",
        "created_at": 0,
        "status": status,
        "model": model,
        "output": output,
        "output_text": full_text,
        "incomplete_details": incomplete_details,
        "parallel_tool_calls": true,
        "tool_choice": "auto",
        "tools": [],
        "error": Value::Null,
    });
    if !resp.usage.is_empty() {
        obj["usage"] = encode_usage(resp.usage);
    }
    obj
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let total_tokens = u.get("total_tokens").and_then(Value::as_u64);
    let cached_tokens = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64);
    let cache_write_tokens = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(Value::as_u64);
    let reasoning_tokens = u
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64);
    CanonicalUsage::from_total_prompt(
        input_tokens,
        output_tokens,
        total_tokens,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
    )
}

fn encode_usage(u: CanonicalUsage) -> Value {
    let mut input_details = json!({
        "cached_tokens": u.cached_tokens.unwrap_or(0),
    });
    if let Some(w) = u.cache_write_tokens {
        input_details["cache_write_tokens"] = json!(w);
    }
    json!({
        "input_tokens": u.prompt_tokens(),
        "input_tokens_details": input_details,
        "output_tokens": u.output_tokens,
        "output_tokens_details": {
            "reasoning_tokens": u.reasoning_tokens.unwrap_or(0),
        },
        "total_tokens": u.total(),
    })
}

/// OpenAI Responses API 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    started: bool,
    finished: bool,
    had_tool: bool,
    thought_has_text: bool,
    item_streamed_text: BTreeSet<String>,
    item_streamed_reasoning: BTreeSet<String>,
    item_to_tool_index: BTreeMap<String, usize>,
    output_index_to_tool: BTreeMap<usize, usize>,
    tool_streamed_args: BTreeSet<usize>,
    tool_ended: BTreeSet<usize>,
    next_tool_index: usize,
}

impl StreamDecoder {
    fn text_part_key(v: &Value) -> String {
        let content_idx = v.get("content_index").and_then(Value::as_u64).unwrap_or(0);
        if let Some(iid) = get_non_empty_str_val(v, &["item_id"]) {
            format!("id:{iid}:{content_idx}")
        } else {
            let oi = v.get("output_index").and_then(Value::as_u64).unwrap_or(0);
            format!("oi:{oi}:{content_idx}")
        }
    }

    fn mark_reasoning_streamed(&mut self, v: &Value, item: Option<&Value>) {
        if let Some(iid) = item
            .and_then(|it| get_non_empty_str_val(it, &["id"]))
            .or_else(|| get_non_empty_str_val(v, &["item_id"]))
        {
            self.item_streamed_reasoning.insert(format!("id:{iid}"));
        }
        if let Some(oi) = v.get("output_index").and_then(Value::as_u64) {
            self.item_streamed_reasoning.insert(format!("oi:{oi}"));
        }
    }

    fn has_reasoning_streamed(&self, v: &Value, item: &Value) -> bool {
        if let Some(iid) =
            get_non_empty_str_val(item, &["id"]).or_else(|| get_non_empty_str_val(v, &["item_id"]))
            && self.item_streamed_reasoning.contains(&format!("id:{iid}"))
        {
            return true;
        }
        if let Some(oi) = v.get("output_index").and_then(Value::as_u64)
            && self.item_streamed_reasoning.contains(&format!("oi:{oi}"))
        {
            return true;
        }
        false
    }

    fn resolve_tool_index(&self, v: &Value) -> Option<usize> {
        if let Some(id) = v.get("item_id").and_then(Value::as_str)
            && !id.is_empty()
            && let Some(&idx) = self.item_to_tool_index.get(id)
        {
            return Some(idx);
        }
        if let Some(oi) = v.get("output_index").and_then(Value::as_u64)
            && let Some(&idx) = self.output_index_to_tool.get(&(oi as usize))
        {
            return Some(idx);
        }
        None
    }

    fn close_open_tools(&mut self, events: &mut Vec<CanonicalStreamEvent>) {
        for idx in 0..self.next_tool_index {
            if self.tool_ended.insert(idx) {
                events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
            }
        }
    }

    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        let data = frame.data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        let ev_type = frame
            .event
            .as_deref()
            .filter(|e| !e.is_empty() && *e != "message")
            .or_else(|| v.get("type").and_then(Value::as_str))
            .unwrap_or("");
        let mut events = Vec::new();
        match ev_type {
            "response.created" | "response.in_progress" => {
                if !self.started {
                    self.started = true;
                    let r = v.get("response").unwrap_or(&Value::Null);
                    events.push(CanonicalStreamEvent::Start {
                        id: get_non_empty_str_val(r, &["id"]).map(str::to_string),
                        model: get_non_empty_str_val(r, &["model"]).map(str::to_string),
                    });
                }
            }
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    self.item_streamed_text.insert(Self::text_part_key(&v));
                    events.push(CanonicalStreamEvent::TextDelta(d.to_string()));
                }
            }
            "response.output_text.done" | "response.refusal.done" => {
                let key = Self::text_part_key(&v);
                if !self.item_streamed_text.contains(&key)
                    && let Some(t) = get_non_empty_str_val(&v, &["text", "refusal"])
                {
                    self.item_streamed_text.insert(key);
                    events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                }
            }
            "response.reasoning_summary_part.added" => {
                if self.thought_has_text {
                    self.thought_has_text = false;
                    events.push(CanonicalStreamEvent::ThinkingDelta("\n\n".into()));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                {
                    self.mark_reasoning_streamed(&v, None);
                    if ev_type == "response.reasoning_summary_text.delta" {
                        self.thought_has_text = true;
                    }
                    events.push(CanonicalStreamEvent::ThinkingDelta(d.to_string()));
                }
            }
            "response.output_item.added" => {
                let item = v.get("item").unwrap_or(&Value::Null);
                let item_ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                if item_ty == "reasoning" {
                    self.thought_has_text = false;
                } else if matches!(item_ty, "function_call" | "custom_tool_call") {
                    self.had_tool = true;
                    let item_id = get_non_empty_str_val(item, &["id"])
                        .unwrap_or("")
                        .to_string();
                    let call_id = get_non_empty_str_val(item, &["call_id", "id"])
                        .unwrap_or("")
                        .to_string();
                    let name = qualify_tool_name(item);
                    let idx = self.next_tool_index;
                    self.next_tool_index += 1;
                    if !item_id.is_empty() {
                        self.item_to_tool_index.insert(item_id, idx);
                    }
                    if let Some(oi) = v.get("output_index").and_then(Value::as_u64) {
                        self.output_index_to_tool.insert(oi as usize, idx);
                    }
                    events.push(CanonicalStreamEvent::ToolCallStart {
                        index: idx,
                        id: if call_id.is_empty() {
                            format!("call_{idx}")
                        } else {
                            call_id
                        },
                        name,
                        thought_signature: None,
                    });
                }
            }
            "response.custom_tool_call_input.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                    && let Some(idx) = self.resolve_tool_index(&v)
                {
                    let first = self.tool_streamed_args.insert(idx);
                    let encoded = serde_json::to_string(d).unwrap_or_else(|_| "\"\"".into());
                    let inner = &encoded[1..encoded.len() - 1];
                    let frag = if first {
                        format!("{{\"input\":\"{inner}")
                    } else {
                        inner.to_string()
                    };
                    events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                        index: idx,
                        arguments_delta: frag,
                    });
                }
            }
            "response.custom_tool_call_input.done" => {
                if let Some(idx) = self.resolve_tool_index(&v) {
                    if self.tool_streamed_args.contains(&idx) {
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: idx,
                            arguments_delta: "\"}".into(),
                        });
                    } else if let Some(inp) = v.get("input").and_then(Value::as_str) {
                        self.tool_streamed_args.insert(idx);
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: idx,
                            arguments_delta: json!({"input": inp}).to_string(),
                        });
                    }
                    if self.tool_ended.insert(idx) {
                        events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(d) = v.get("delta").and_then(Value::as_str)
                    && !d.is_empty()
                    && let Some(idx) = self.resolve_tool_index(&v)
                {
                    self.tool_streamed_args.insert(idx);
                    events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                        index: idx,
                        arguments_delta: d.to_string(),
                    });
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(idx) = self.resolve_tool_index(&v) {
                    if !self.tool_streamed_args.contains(&idx)
                        && let Some(args) = v.get("arguments").and_then(Value::as_str)
                        && !args.is_empty()
                    {
                        self.tool_streamed_args.insert(idx);
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: idx,
                            arguments_delta: args.to_string(),
                        });
                    }
                    if self.tool_ended.insert(idx) {
                        events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                    }
                }
            }
            "response.output_text.annotation.added" => {
                if let Some(cit) = v.get("annotation").and_then(parse_responses_annotation) {
                    events.push(CanonicalStreamEvent::Citation(cit));
                }
            }
            "response.output_item.done" => {
                let item = v.get("item").unwrap_or(&Value::Null);
                let ity = item.get("type").and_then(Value::as_str).unwrap_or("");
                if ity == "web_search_call" {
                    let (id, query, hits, error_code) = parse_responses_web_search_item(item);
                    events.push(CanonicalStreamEvent::WebSearch {
                        id,
                        query,
                        hits,
                        error_code,
                    });
                } else if ity == "reasoning" {
                    if !self.has_reasoning_streamed(&v, item) {
                        let text = extract_reasoning_text(item);
                        if !text.is_empty() {
                            self.mark_reasoning_streamed(&v, Some(item));
                            events.push(CanonicalStreamEvent::ThinkingDelta(text));
                        }
                    }
                    if item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                    {
                        let mut clean_item = item.clone();
                        if let Some(m) = clean_item.as_object_mut() {
                            m.remove("content");
                            m.remove("status");
                        }
                        events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                            protocol: ProtocolKind::OpenAiResponses,
                            signature: clean_item.to_string(),
                        });
                    }
                } else if matches!(ity, "function_call" | "custom_tool_call") {
                    let existing = get_non_empty_str_val(item, &["id"])
                        .and_then(|id| self.item_to_tool_index.get(id).copied())
                        .or_else(|| self.resolve_tool_index(&v));
                    let idx = if let Some(i) = existing {
                        i
                    } else {
                        // 上游跳过 output_item.added 直接发 output_item.done 时补发 ToolCallStart
                        self.had_tool = true;
                        let i = self.next_tool_index;
                        self.next_tool_index += 1;
                        if let Some(iid) = get_non_empty_str_val(item, &["id"]) {
                            self.item_to_tool_index.insert(iid.to_string(), i);
                        }
                        if let Some(oi) = v.get("output_index").and_then(Value::as_u64) {
                            self.output_index_to_tool.insert(oi as usize, i);
                        }
                        let call_id = get_non_empty_str_val(item, &["call_id", "id"])
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_{i}"));
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: i,
                            id: call_id,
                            name: qualify_tool_name(item),
                            thought_signature: None,
                        });
                        i
                    };
                    if !self.tool_streamed_args.contains(&idx) {
                        if ity == "custom_tool_call" {
                            if let Some(inp) = item.get("input").and_then(Value::as_str) {
                                self.tool_streamed_args.insert(idx);
                                events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                    index: idx,
                                    arguments_delta: json!({"input": inp}).to_string(),
                                });
                            }
                        } else if let Some(args) = item.get("arguments").and_then(Value::as_str)
                            && !args.is_empty()
                        {
                            self.tool_streamed_args.insert(idx);
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: idx,
                                arguments_delta: args.to_string(),
                            });
                        }
                    } else if ity == "custom_tool_call" && !self.tool_ended.contains(&idx) {
                        events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                            index: idx,
                            arguments_delta: "\"}".into(),
                        });
                    }
                    if self.tool_ended.insert(idx) {
                        events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                let r = v.get("response").unwrap_or(&Value::Null);
                if r.get("status").and_then(Value::as_str) == Some("failed")
                    || r.get("error").is_some_and(|e| !e.is_null())
                {
                    let err_obj = r.get("error").unwrap_or(&Value::Null);
                    let err_type = get_non_empty_str_val(err_obj, &["code", "type"])
                        .unwrap_or("api_error")
                        .to_string();
                    let msg = get_non_empty_str_val(err_obj, &["message"])
                        .or_else(|| err_obj.as_str())
                        .unwrap_or("upstream error")
                        .to_string();
                    self.finished = true;
                    events.push(CanonicalStreamEvent::Error {
                        error_type: err_type,
                        message: msg,
                    });
                    return events;
                }
                self.close_open_tools(&mut events);
                let usage = parse_usage(r.get("usage"));
                let output_has_tool =
                    r.get("output")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter().any(|it| {
                                matches!(
                                    it.get("type").and_then(Value::as_str),
                                    Some("function_call" | "custom_tool_call")
                                )
                            })
                        });
                let is_incomplete = ev_type == "response.incomplete"
                    || r.get("status").and_then(Value::as_str) == Some("incomplete");
                let reason = if is_incomplete {
                    match r
                        .get("incomplete_details")
                        .and_then(|d| d.get("reason"))
                        .and_then(Value::as_str)
                    {
                        Some("content_filter") => FinishReason::ContentFilter,
                        _ => FinishReason::Length,
                    }
                } else if self.had_tool || output_has_tool {
                    FinishReason::ToolCalls
                } else {
                    FinishReason::Stop
                };
                self.finished = true;
                events.push(CanonicalStreamEvent::Finish {
                    reason,
                    usage: (!usage.is_empty()).then_some(usage),
                });
            }
            "response.failed" | "error" => {
                let err_obj = v
                    .get("response")
                    .and_then(|r| r.get("error"))
                    .filter(|e| !e.is_null())
                    .or_else(|| v.get("error").filter(|e| !e.is_null()))
                    .unwrap_or(&Value::Null);
                let error_type = get_non_empty_str_val(err_obj, &["code", "type"])
                    .or_else(|| get_non_empty_str_val(&v, &["code"]))
                    .unwrap_or("api_error")
                    .to_string();
                let msg = get_non_empty_str_val(err_obj, &["message"])
                    .or_else(|| err_obj.as_str())
                    .or_else(|| get_non_empty_str_val(&v, &["message"]))
                    .unwrap_or("upstream error")
                    .to_string();
                self.finished = true;
                events.push(CanonicalStreamEvent::Error {
                    error_type,
                    message: msg,
                });
            }
            _ => {
                // 裸 JSON 错误帧兜底（ev_type 为空但含 error 字段）
                if let Some(err_obj) = v.get("error").filter(|e| !e.is_null()) {
                    let error_type = get_non_empty_str_val(err_obj, &["code", "type"])
                        .unwrap_or("api_error")
                        .to_string();
                    let msg = get_non_empty_str_val(err_obj, &["message"])
                        .or_else(|| err_obj.as_str())
                        .unwrap_or("upstream error")
                        .to_string();
                    self.finished = true;
                    events.push(CanonicalStreamEvent::Error {
                        error_type,
                        message: msg,
                    });
                }
            }
        }
        events
    }

    pub fn finish(&mut self) -> Vec<CanonicalStreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut events = Vec::new();
        self.close_open_tools(&mut events);
        events.push(CanonicalStreamEvent::Finish {
            reason: if self.had_tool {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            },
            usage: None,
        });
        events
    }
}

enum ActiveItem {
    Thinking {
        output_index: usize,
        item_id: String,
        text: String,
        encrypted_content: Option<String>,
    },
    Message {
        output_index: usize,
        item_id: String,
        text: String,
        annotations: Vec<Value>,
    },
    ToolCall {
        output_index: usize,
        item_id: String,
        tool_idx: usize,
        call_id: String,
        name: String,
        namespace: Option<String>,
        is_custom: bool,
        args: String,
    },
}

struct PendingTool {
    call_id: String,
    name: String,
    args: String,
    ended: bool,
}

/// OpenAI Responses API 增量 SSE 编码器（完整遵循 Responses 生命周期与 `sequence_number` 规范）。
pub struct StreamEncoder {
    id: String,
    model: String,
    responses_tools: BTreeMap<String, ResponsesToolShape>,
    seq: u64,
    created: bool,
    finished: bool,
    next_output_index: usize,
    active: Option<ActiveItem>,
    /// 交错到达但暂未激活的并行工具调用缓冲（按 tool_idx 索引）
    queued_tools: BTreeMap<usize, PendingTool>,
    completed_output: Vec<Value>,
    all_text: String,
    had_tool: bool,
    citer: LineCiter,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        let id = ensure_id_prefix(&meta.response_id, "resp_", "resp_zenpie");
        Self {
            id,
            model: meta.inbound_model,
            responses_tools: meta.responses_tools,
            seq: 0,
            created: false,
            finished: false,
            next_output_index: 0,
            active: None,
            queued_tools: BTreeMap::new(),
            completed_output: Vec::new(),
            all_text: String::new(),
            had_tool: false,
            citer: LineCiter::default(),
            usage: CanonicalUsage::default(),
        }
    }

    fn emit_message_text(
        &mut self,
        chunk: String,
        cits: Vec<CanonicalCitation>,
        out: &mut Vec<Vec<u8>>,
    ) {
        if chunk.is_empty() {
            return;
        }
        self.ensure_created(out);
        if !matches!(self.active, Some(ActiveItem::Message { .. })) {
            self.close_active(out);
            self.flush_queued_tools(out);
            let output_index = self.next_output_index;
            self.next_output_index += 1;
            let item_id = format!("msg_{output_index}");
            self.emit_event(
                out,
                "response.output_item.added",
                json!({
                    "output_index": output_index,
                    "item": {
                        "id": item_id,
                        "type": "message",
                        "status": "in_progress",
                        "role": "assistant",
                        "content": [],
                    }
                }),
            );
            self.emit_event(
                out,
                "response.content_part.added",
                json!({
                    "item_id": item_id,
                    "output_index": output_index,
                    "content_index": 0,
                    "part": {"type": "output_text", "text": "", "annotations": [], "logprobs": []},
                }),
            );
            self.active = Some(ActiveItem::Message {
                output_index,
                item_id,
                text: String::new(),
                annotations: Vec::new(),
            });
        }
        self.all_text.push_str(&chunk);
        let (oi, iid, added_anns) = if let Some(ActiveItem::Message {
            output_index,
            item_id,
            text,
            annotations,
        }) = self.active.as_mut()
        {
            text.push_str(&chunk);
            let mut added = Vec::new();
            for c in &cits {
                let idx = annotations.len();
                let ann = encode_responses_annotation(c);
                annotations.push(ann.clone());
                added.push((idx, ann));
            }
            (*output_index, item_id.clone(), added)
        } else {
            return;
        };
        self.emit_event(
            out,
            "response.output_text.delta",
            json!({
                "item_id": iid,
                "output_index": oi,
                "content_index": 0,
                "delta": chunk,
                "logprobs": [],
            }),
        );
        for (ann_idx, ann) in added_anns {
            self.emit_event(
                out,
                "response.output_text.annotation.added",
                json!({
                    "item_id": iid,
                    "output_index": oi,
                    "content_index": 0,
                    "annotation_index": ann_idx,
                    "annotation": ann,
                }),
            );
        }
    }

    fn flush_citer(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some((chunk, cits)) = self.citer.flush() {
            self.emit_message_text(chunk, cits, out);
        }
    }

    fn emit_event(&mut self, out: &mut Vec<Vec<u8>>, ev_name: &str, mut payload: Value) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("type".into(), json!(ev_name));
            obj.insert("sequence_number".into(), json!(self.seq));
        }
        self.seq += 1;
        out.push(format_sse(Some(ev_name), &payload.to_string()));
    }

    fn response_envelope(
        &self,
        status: &str,
        output: Vec<Value>,
        incomplete_details: Value,
        usage: Option<Value>,
        error: Value,
    ) -> Value {
        let mut resp = json!({
            "id": self.id,
            "object": "response",
            "created_at": 0,
            "status": status,
            "model": self.model,
            "output": output,
            "output_text": self.all_text,
            "incomplete_details": incomplete_details,
            "parallel_tool_calls": true,
            "tool_choice": "auto",
            "tools": [],
            "error": error,
        });
        if let Some(u) = usage {
            resp["usage"] = u;
        }
        resp
    }

    fn ensure_created(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.created {
            self.created = true;
            let env =
                self.response_envelope("in_progress", Vec::new(), Value::Null, None, Value::Null);
            self.emit_event(out, "response.created", json!({"response": env}));
            let env2 =
                self.response_envelope("in_progress", Vec::new(), Value::Null, None, Value::Null);
            self.emit_event(out, "response.in_progress", json!({"response": env2}));
        }
    }

    fn close_active(&mut self, out: &mut Vec<Vec<u8>>) {
        let Some(active) = self.active.take() else {
            return;
        };
        match active {
            ActiveItem::Thinking {
                output_index,
                item_id,
                text,
                encrypted_content,
            } => {
                self.emit_event(
                    out,
                    "response.reasoning_summary_text.done",
                    json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "summary_index": 0,
                        "text": text,
                    }),
                );
                let part = json!({"type": "summary_text", "text": text});
                self.emit_event(
                    out,
                    "response.reasoning_summary_part.done",
                    json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "summary_index": 0,
                        "part": part,
                    }),
                );
                let mut item = json!({
                    "id": item_id,
                    "type": "reasoning",
                    "status": "completed",
                    "summary": [part],
                });
                if let Some(enc) = encrypted_content {
                    item["encrypted_content"] = json!(enc);
                }
                self.emit_event(
                    out,
                    "response.output_item.done",
                    json!({"output_index": output_index, "item": item}),
                );
                self.completed_output.push(item);
            }
            ActiveItem::Message {
                output_index,
                item_id,
                text,
                annotations,
            } => {
                self.emit_event(
                    out,
                    "response.output_text.done",
                    json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": 0,
                        "text": text,
                        "logprobs": [],
                    }),
                );
                let part = json!({
                    "type": "output_text",
                    "text": text,
                    "annotations": annotations,
                    "logprobs": [],
                });
                self.emit_event(
                    out,
                    "response.content_part.done",
                    json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": 0,
                        "part": part,
                    }),
                );
                let item = json!({
                    "id": item_id,
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [part],
                });
                self.emit_event(
                    out,
                    "response.output_item.done",
                    json!({"output_index": output_index, "item": item}),
                );
                self.completed_output.push(item);
            }
            ActiveItem::ToolCall {
                output_index,
                item_id,
                call_id,
                name,
                namespace,
                is_custom,
                args,
                ..
            } => {
                if is_custom {
                    let input_str = extract_custom_tool_input_from_str(&args);
                    if !input_str.is_empty() {
                        self.emit_event(
                            out,
                            "response.custom_tool_call_input.delta",
                            json!({
                                "item_id": item_id,
                                "output_index": output_index,
                                "delta": input_str,
                            }),
                        );
                    }
                    let mut done_ev = json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "call_id": call_id,
                        "name": name,
                        "input": input_str,
                    });
                    if let Some(ns) = &namespace {
                        done_ev["namespace"] = json!(ns);
                    }
                    self.emit_event(out, "response.custom_tool_call_input.done", done_ev);
                    let mut item = json!({
                        "id": item_id,
                        "type": "custom_tool_call",
                        "status": "completed",
                        "call_id": call_id,
                        "name": name,
                        "input": input_str,
                    });
                    if let Some(ns) = &namespace {
                        item["namespace"] = json!(ns);
                    }
                    self.emit_event(
                        out,
                        "response.output_item.done",
                        json!({"output_index": output_index, "item": item}),
                    );
                    self.completed_output.push(item);
                } else {
                    let final_args = if args.trim().is_empty() {
                        if args.is_empty() {
                            self.emit_event(
                                out,
                                "response.function_call_arguments.delta",
                                json!({
                                    "item_id": item_id,
                                    "output_index": output_index,
                                    "delta": "{}",
                                }),
                            );
                        }
                        "{}".to_string()
                    } else {
                        args
                    };
                    let mut done_ev = json!({
                        "item_id": item_id,
                        "output_index": output_index,
                        "call_id": call_id,
                        "name": name,
                        "arguments": final_args,
                    });
                    if let Some(ns) = &namespace {
                        done_ev["namespace"] = json!(ns);
                        done_ev["encrypted_function_args"] = json!([]);
                    }
                    self.emit_event(out, "response.function_call_arguments.done", done_ev);
                    let mut item = json!({
                        "id": item_id,
                        "type": "function_call",
                        "status": "completed",
                        "call_id": call_id,
                        "name": name,
                        "arguments": final_args,
                    });
                    if let Some(ns) = &namespace {
                        item["namespace"] = json!(ns);
                        item["encrypted_function_args"] = json!([]);
                    }
                    self.emit_event(
                        out,
                        "response.output_item.done",
                        json!({"output_index": output_index, "item": item}),
                    );
                    self.completed_output.push(item);
                }
            }
        }
    }

    fn activate_pending_tool(
        &mut self,
        tool_idx: usize,
        pending: PendingTool,
        out: &mut Vec<Vec<u8>>,
    ) -> bool {
        self.open_tool_item(tool_idx, pending.call_id, pending.name, out);
        if !pending.args.is_empty()
            && let Some(ActiveItem::ToolCall {
                output_index,
                item_id,
                is_custom,
                args,
                ..
            }) = self.active.as_mut()
        {
            args.push_str(&pending.args);
            if !*is_custom {
                let oi = *output_index;
                let iid = item_id.clone();
                self.emit_event(
                    out,
                    "response.function_call_arguments.delta",
                    json!({
                        "item_id": iid,
                        "output_index": oi,
                        "delta": pending.args,
                    }),
                );
            }
        }
        pending.ended
    }

    fn flush_queued_tools(&mut self, out: &mut Vec<Vec<u8>>) {
        let keys: Vec<usize> = self.queued_tools.keys().copied().collect();
        for tool_idx in keys {
            if let Some(pending) = self.queued_tools.remove(&tool_idx) {
                self.activate_pending_tool(tool_idx, pending, out);
                self.close_active(out);
            }
        }
    }

    fn open_tool_item(
        &mut self,
        tool_idx: usize,
        call_id: String,
        ir_name: String,
        out: &mut Vec<Vec<u8>>,
    ) {
        self.close_active(out);
        let call_id = bound_call_id(&call_id);
        let output_index = self.next_output_index;
        self.next_output_index += 1;
        let shape = self.responses_tools.get(&ir_name).cloned();
        let is_custom = shape.as_ref().is_some_and(|s| s.is_custom);
        let namespace = shape.as_ref().and_then(|s| s.namespace.clone());
        let wire_name = shape.map(|s| s.raw_name).unwrap_or(ir_name);
        let item_id = if is_custom {
            format!("ct_{output_index}")
        } else {
            format!("fc_{output_index}")
        };
        let mut added_item = if is_custom {
            json!({
                "id": item_id,
                "type": "custom_tool_call",
                "status": "in_progress",
                "call_id": call_id,
                "name": wire_name,
                "input": "",
            })
        } else {
            json!({
                "id": item_id,
                "type": "function_call",
                "status": "in_progress",
                "call_id": call_id,
                "name": wire_name,
                "arguments": "",
            })
        };
        if let Some(ns) = &namespace {
            added_item["namespace"] = json!(ns);
            if !is_custom {
                added_item["encrypted_function_args"] = json!([]);
            }
        }
        self.emit_event(
            out,
            "response.output_item.added",
            json!({
                "output_index": output_index,
                "item": added_item,
            }),
        );
        self.active = Some(ActiveItem::ToolCall {
            output_index,
            item_id,
            tool_idx,
            call_id,
            name: wire_name,
            namespace,
            is_custom,
            args: String::new(),
        });
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                if !self.created {
                    if let Some(i) = id.filter(|s| !s.is_empty()) {
                        self.id = ensure_id_prefix(&i, "resp_", &self.id);
                    }
                    if self.model.is_empty()
                        && let Some(m) = model
                    {
                        self.model = m;
                    }
                }
                self.ensure_created(&mut out);
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                self.ensure_created(&mut out);
                if !matches!(self.active, Some(ActiveItem::Thinking { .. })) {
                    self.close_active(&mut out);
                    self.flush_queued_tools(&mut out);
                    let output_index = self.next_output_index;
                    self.next_output_index += 1;
                    let item_id = format!("rs_{output_index}");
                    self.emit_event(
                        &mut out,
                        "response.output_item.added",
                        json!({
                            "output_index": output_index,
                            "item": {
                                "id": item_id,
                                "type": "reasoning",
                                "status": "in_progress",
                                "summary": [],
                            }
                        }),
                    );
                    self.emit_event(
                        &mut out,
                        "response.reasoning_summary_part.added",
                        json!({
                            "item_id": item_id,
                            "output_index": output_index,
                            "summary_index": 0,
                            "part": {"type": "summary_text", "text": ""},
                        }),
                    );
                    self.active = Some(ActiveItem::Thinking {
                        output_index,
                        item_id,
                        text: String::new(),
                        encrypted_content: None,
                    });
                }
                if let Some(ActiveItem::Thinking {
                    output_index,
                    item_id,
                    text,
                    ..
                }) = self.active.as_mut()
                {
                    text.push_str(&t);
                    let oi = *output_index;
                    let iid = item_id.clone();
                    self.emit_event(
                        &mut out,
                        "response.reasoning_summary_text.delta",
                        json!({
                            "item_id": iid,
                            "output_index": oi,
                            "summary_index": 0,
                            "delta": t,
                        }),
                    );
                }
            }
            CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if protocol != ProtocolKind::OpenAiResponses || signature.trim().is_empty() {
                    return out;
                }
                let parsed = serde_json::from_str::<Value>(&signature).ok();
                let enc = if let Some(ref obj) = parsed {
                    obj.get("encrypted_content")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                } else if !signature.trim().starts_with('{') {
                    Some(signature.trim().to_string())
                } else {
                    None
                };
                let Some(enc) = enc else {
                    return out;
                };
                if let Some(ActiveItem::Thinking {
                    encrypted_content, ..
                }) = self.active.as_mut()
                {
                    *encrypted_content = Some(enc);
                    self.close_active(&mut out);
                } else {
                    self.ensure_created(&mut out);
                    self.close_active(&mut out);
                    self.flush_queued_tools(&mut out);
                    let output_index = self.next_output_index;
                    self.next_output_index += 1;
                    let item_id = parsed
                        .as_ref()
                        .and_then(|v| get_non_empty_str_val(v, &["id"]))
                        .filter(|id| id.starts_with("rs_"))
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("rs_{output_index}"));
                    let summary = parsed
                        .as_ref()
                        .and_then(|v| v.get("summary"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    self.emit_event(
                        &mut out,
                        "response.output_item.added",
                        json!({
                            "output_index": output_index,
                            "item": {
                                "id": item_id,
                                "type": "reasoning",
                                "status": "in_progress",
                                "summary": [],
                            }
                        }),
                    );
                    let done_item = json!({
                        "id": item_id,
                        "type": "reasoning",
                        "status": "completed",
                        "summary": summary,
                        "encrypted_content": enc,
                    });
                    self.emit_event(
                        &mut out,
                        "response.output_item.done",
                        json!({"output_index": output_index, "item": done_item}),
                    );
                    self.completed_output.push(done_item);
                }
            }
            CanonicalStreamEvent::TextDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                for (chunk, cits) in self.citer.feed(&t) {
                    self.emit_message_text(chunk, cits, &mut out);
                }
            }
            CanonicalStreamEvent::WebSearch {
                id,
                query,
                hits,
                error_code,
            } => {
                self.flush_citer(&mut out);
                self.ensure_created(&mut out);
                self.close_active(&mut out);
                self.flush_queued_tools(&mut out);
                self.citer.arm(&hits);
                let output_index = self.next_output_index;
                self.next_output_index += 1;
                let ws_id = ensure_id_prefix(&id, "ws_", &format!("ws_zp_{output_index}"));
                let in_prog = json!({
                    "id": ws_id,
                    "type": "web_search_call",
                    "status": "in_progress",
                });
                self.emit_event(
                    &mut out,
                    "response.output_item.added",
                    json!({"output_index": output_index, "item": in_prog}),
                );
                self.emit_event(
                    &mut out,
                    "response.web_search_call.in_progress",
                    json!({"output_index": output_index, "item_id": ws_id}),
                );
                self.emit_event(
                    &mut out,
                    "response.web_search_call.searching",
                    json!({"output_index": output_index, "item_id": ws_id}),
                );
                self.emit_event(
                    &mut out,
                    "response.web_search_call.completed",
                    json!({"output_index": output_index, "item_id": ws_id}),
                );
                let done_item =
                    encode_responses_web_search_item(&ws_id, &query, &hits, error_code.as_deref());
                self.emit_event(
                    &mut out,
                    "response.output_item.done",
                    json!({"output_index": output_index, "item": done_item}),
                );
                self.completed_output.push(done_item);
            }
            CanonicalStreamEvent::Citation(cit) => {
                if let Some(ActiveItem::Message {
                    output_index,
                    item_id,
                    annotations,
                    ..
                }) = self.active.as_mut()
                {
                    let ann_idx = annotations.len();
                    let ann = encode_responses_annotation(&cit);
                    annotations.push(ann.clone());
                    let oi = *output_index;
                    let iid = item_id.clone();
                    self.emit_event(
                        &mut out,
                        "response.output_text.annotation.added",
                        json!({
                            "item_id": iid,
                            "output_index": oi,
                            "content_index": 0,
                            "annotation_index": ann_idx,
                            "annotation": ann,
                        }),
                    );
                }
            }
            CanonicalStreamEvent::ToolCallStart {
                index, id, name, ..
            } => {
                self.ensure_created(&mut out);
                self.had_tool = true;
                let same_active_idx = matches!(
                    self.active,
                    Some(ActiveItem::ToolCall { tool_idx, .. }) if tool_idx == index
                );
                if same_active_idx {
                    // 同一 index 复用时先关闭旧工具调用，避免参数串台
                    self.close_active(&mut out);
                    self.open_tool_item(index, id, name, &mut out);
                } else if matches!(self.active, Some(ActiveItem::ToolCall { .. })) {
                    // 若已有进行中的工具调用，将并行到达的后续调用入队等待，避免过早关闭前一个调用
                    self.queued_tools.insert(
                        index,
                        PendingTool {
                            call_id: id,
                            name,
                            args: String::new(),
                            ended: false,
                        },
                    );
                } else {
                    self.open_tool_item(index, id, name, &mut out);
                }
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if arguments_delta.is_empty() {
                    return out;
                }
                self.ensure_created(&mut out);
                if let Some(ActiveItem::ToolCall {
                    output_index,
                    item_id,
                    tool_idx,
                    is_custom,
                    args,
                    ..
                }) = self.active.as_mut()
                    && *tool_idx == index
                {
                    args.push_str(&arguments_delta);
                    if !*is_custom {
                        let oi = *output_index;
                        let iid = item_id.clone();
                        self.emit_event(
                            &mut out,
                            "response.function_call_arguments.delta",
                            json!({
                                "item_id": iid,
                                "output_index": oi,
                                "delta": arguments_delta,
                            }),
                        );
                    }
                } else if let Some(pending) = self.queued_tools.get_mut(&index) {
                    pending.args.push_str(&arguments_delta);
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                let is_active = matches!(
                    self.active,
                    Some(ActiveItem::ToolCall { tool_idx, .. }) if tool_idx == index
                );
                if is_active {
                    self.close_active(&mut out);
                    // 若队列中有等待中的并行工具调用，依次激活；若队头已收到 ToolCallEnd 则立即冲刷并继续推进
                    while let Some((&next_idx, _)) = self.queued_tools.iter().next() {
                        let Some(pending) = self.queued_tools.remove(&next_idx) else {
                            break;
                        };
                        if self.activate_pending_tool(next_idx, pending, &mut out) {
                            self.close_active(&mut out);
                        } else {
                            break;
                        }
                    }
                } else if let Some(pending) = self.queued_tools.get_mut(&index) {
                    pending.ended = true;
                }
            }
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                if !self.finished {
                    self.flush_citer(&mut out);
                    self.finished = true;
                    self.ensure_created(&mut out);
                    self.close_active(&mut out);
                    self.flush_queued_tools(&mut out);
                    let (status, ev_name, incomplete_details) = match reason {
                        FinishReason::Length => (
                            "incomplete",
                            "response.incomplete",
                            json!({"reason": "max_output_tokens"}),
                        ),
                        FinishReason::ContentFilter => (
                            "incomplete",
                            "response.incomplete",
                            json!({"reason": "content_filter"}),
                        ),
                        _ => ("completed", "response.completed", Value::Null),
                    };
                    let usage_val = (!self.usage.is_empty()).then(|| encode_usage(self.usage));
                    let resp_obj = self.response_envelope(
                        status,
                        self.completed_output.clone(),
                        incomplete_details,
                        usage_val,
                        Value::Null,
                    );
                    self.emit_event(&mut out, ev_name, json!({"response": resp_obj}));
                }
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                self.ensure_created(&mut out);
                // 出错中断时直接废弃半成品 active/queued，避免发出伪造的 status: completed 尾帧
                self.active = None;
                self.queued_tools.clear();
                let err_val = json!({"code": error_type, "message": message});
                let resp_obj = self.response_envelope(
                    "failed",
                    self.completed_output.clone(),
                    Value::Null,
                    None,
                    err_val,
                );
                self.emit_event(&mut out, "response.failed", json!({"response": resp_obj}));
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        self.encode_event(CanonicalStreamEvent::Finish {
            reason: if self.had_tool {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            },
            usage: None,
        })
    }
}
