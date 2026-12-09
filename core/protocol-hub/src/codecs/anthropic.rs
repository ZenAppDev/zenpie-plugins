//! Anthropic Messages (`POST /v1/messages`) 编解码器与增量 SSE 状态机。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalError, CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse,
    CanonicalResponseFormat, CanonicalStreamEvent, CanonicalThinking, CanonicalTool,
    CanonicalToolChoice, CanonicalUsage, FileSource, FinishReason, INTERRUPTED_TOOL_NOTE,
    ImageSource, ProtocolKind, RequestMeta, Role, SealedThinking, WarningSink, arguments_to_string,
    decode_safe_anthropic_id, encode_safe_anthropic_id, ensure_id_prefix,
    ensure_object_root_schema, parse_arguments_object,
};

/// Anthropic 规范要求 `max_tokens` 为必填正整数；源请求缺省时使用的安全默认值。
const DEFAULT_ANTHROPIC_MAX_TOKENS: u64 = 4096;

/// 历史调用补齐占位工具的说明文本。
const STUB_TOOL_DESCRIPTION: &str = "Called earlier in this conversation; not available now.";

/// 识别要求 adaptive thinking 的 Claude 4.6+ 模型（如 claude-opus-4-6 / claude-sonnet-4.6 / claude-*-5*）。
fn is_adaptive_claude_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    if !lower.contains("claude")
        && !lower.contains("opus-")
        && !lower.contains("sonnet-")
        && !lower.contains("haiku-")
    {
        return false;
    }
    let Some((major, minor)) = parse_claude_version(&lower) else {
        return false;
    };
    major > 4 || (major == 4 && minor >= 6)
}

fn is_claude_4_6(model: &str) -> bool {
    parse_claude_version(&model.to_ascii_lowercase()) == Some((4, 6))
}

fn parse_claude_version(lower: &str) -> Option<(u32, u32)> {
    for family in ["opus-", "sonnet-", "haiku-", "fable-", "mythos-"] {
        if let Some(pos) = lower.find(family) {
            let rest = &lower[pos + family.len()..];
            if let Some(v) = parse_leading_ver(rest) {
                return Some(v);
            }
        }
    }
    None
}

fn parse_leading_ver(s: &str) -> Option<(u32, u32)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 2 {
        return None;
    }
    let major: u32 = s[..i].parse().ok()?;
    let mut minor = 0u32;
    if i < bytes.len() && matches!(bytes[i], b'-' | b'.') {
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > start && j - start <= 2 {
            minor = s[start..j].parse().ok()?;
        }
    }
    Some((major, minor))
}

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body
        .as_object()
        .ok_or_else(|| PluginError::invalid_input("anthropic request must be a JSON object"))?;

    if obj.get("cache_control").is_some() {
        warnings.warn_or_reject(
            "dropped:cache_control",
            "anthropic cache_control cannot be mapped losslessly",
        )?;
    }
    if obj.get("service_tier").is_some() {
        warnings.warn_or_reject(
            "dropped:service_tier",
            "anthropic service_tier is provider-specific",
        )?;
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
    match obj.get("system") {
        Some(Value::String(s)) if !s.is_empty() => system.push(s.clone()),
        Some(Value::Array(blocks)) => {
            for b in blocks {
                if b.get("cache_control").is_some() {
                    warnings.warn_or_reject(
                        "dropped:cache_control",
                        "anthropic system block cache_control cannot be mapped losslessly",
                    )?;
                }
                if let Some(t) = b.get("text").and_then(Value::as_str)
                    && !t.is_empty()
                {
                    system.push(t.to_string());
                }
            }
        }
        _ => {}
    }

    let mut messages = Vec::new();
    if let Some(arr) = obj.get("messages").and_then(Value::as_array) {
        for msg in arr {
            let role_str = msg.get("role").and_then(Value::as_str).unwrap_or("user");
            let role = if role_str == "assistant" {
                Role::Assistant
            } else {
                Role::User
            };
            let mut parts = Vec::new();
            match msg.get("content") {
                Some(Value::String(s)) if !s.is_empty() => {
                    parts.push(CanonicalPart::Text(s.clone()));
                }
                Some(Value::Array(blocks)) => {
                    for b in blocks {
                        if b.get("cache_control").is_some() {
                            warnings.warn_or_reject(
                                "dropped:cache_control",
                                "anthropic message block cache_control cannot be mapped losslessly",
                            )?;
                        }
                        let ty = b.get("type").and_then(Value::as_str).unwrap_or("text");
                        match ty {
                            "text" => {
                                if let Some(t) = b.get("text").and_then(Value::as_str)
                                    && !t.is_empty()
                                {
                                    parts.push(CanonicalPart::Text(t.to_string()));
                                }
                            }
                            "image" => {
                                if let Some(src) = decode_image_source(b.get("source")) {
                                    parts.push(CanonicalPart::Image(src));
                                }
                            }
                            "document" => {
                                if let Some(src) = b.get("source") {
                                    let sty = src.get("type").and_then(Value::as_str).unwrap_or("");
                                    match sty {
                                        "text" => {
                                            if let Some(t) = src.get("data").and_then(Value::as_str)
                                                && !t.is_empty()
                                            {
                                                parts.push(CanonicalPart::Text(t.to_string()));
                                            }
                                        }
                                        "base64" => {
                                            let data = src
                                                .get("data")
                                                .and_then(Value::as_str)
                                                .unwrap_or_default();
                                            if !data.is_empty() {
                                                let media_type = src
                                                    .get("media_type")
                                                    .and_then(Value::as_str)
                                                    .unwrap_or("application/pdf")
                                                    .to_string();
                                                parts.push(CanonicalPart::File(
                                                    FileSource::Base64 {
                                                        media_type,
                                                        data: data.to_string(),
                                                        filename: None,
                                                    },
                                                ));
                                            }
                                        }
                                        "url" => {
                                            if let Some(u) = src.get("url").and_then(Value::as_str)
                                                && !u.is_empty()
                                            {
                                                let media_type = src
                                                    .get("media_type")
                                                    .and_then(Value::as_str)
                                                    .map(str::to_string);
                                                parts.push(CanonicalPart::File(FileSource::Url {
                                                    media_type,
                                                    url: u.to_string(),
                                                    filename: None,
                                                }));
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            "thinking" => {
                                let text = b
                                    .get("thinking")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let signature = b
                                    .get("signature")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string);
                                parts.push(CanonicalPart::Thinking {
                                    text,
                                    signature_protocol: signature
                                        .as_ref()
                                        .map(|_| ProtocolKind::Anthropic),
                                    signature,
                                    sealed: None,
                                });
                            }
                            "redacted_thinking" => {
                                warnings.warn_or_reject(
                                    "dropped:redacted_thinking",
                                    "anthropic redacted_thinking cannot be decoded across vendors",
                                )?;
                                parts.push(CanonicalPart::Thinking {
                                    text: String::new(),
                                    signature: None,
                                    signature_protocol: Some(ProtocolKind::Anthropic),
                                    sealed: Some(SealedThinking {
                                        protocol: ProtocolKind::Anthropic,
                                        raw: b.clone(),
                                    }),
                                });
                            }
                            "tool_use" => {
                                let raw_id =
                                    b.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
                                let id = decode_safe_anthropic_id(raw_id);
                                let name = b
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let arguments =
                                    parse_arguments_object(b.get("input").unwrap_or(&Value::Null));
                                parts.push(CanonicalPart::ToolCall {
                                    id,
                                    name,
                                    arguments,
                                    thought_signature: None,
                                });
                            }
                            "tool_result" => {
                                let raw_id = b
                                    .get("tool_use_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("toolu_0");
                                let call_id = decode_safe_anthropic_id(raw_id);
                                let (content, images) =
                                    extract_tool_result_content_and_images(b.get("content"));
                                let is_error =
                                    b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                                parts.push(CanonicalPart::ToolResult {
                                    call_id,
                                    name: None,
                                    content,
                                    images,
                                    is_error,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            if !parts.is_empty() {
                messages.push(CanonicalMessage { role, parts });
            }
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for t in arr {
            if t.get("cache_control").is_some() {
                warnings.warn_or_reject(
                    "dropped:cache_control",
                    "anthropic tool cache_control cannot be mapped losslessly",
                )?;
            }
            // Anthropic 内置工具（如 web_search_20250305、computer_*、bash_*）无 input_schema，不应伪装成函数工具
            if let Some(ty) = t.get("type").and_then(Value::as_str)
                && !ty.is_empty()
                && ty != "custom"
                && t.get("input_schema").is_none()
            {
                warnings.warn_or_reject(
                    &format!("dropped:hosted_tool:{ty}"),
                    &format!("anthropic server tool `{ty}` is not portable"),
                )?;
                continue;
            }
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = t
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let parameters = t
                .get("input_schema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            tools.push(CanonicalTool {
                name: name.to_string(),
                description,
                parameters,
                strict: None,
            });
        }
    }

    let mut parallel_tool_calls = None;
    let tool_choice = obj.get("tool_choice").and_then(|tc| {
        if tc.get("disable_parallel_tool_use").and_then(Value::as_bool) == Some(true) {
            parallel_tool_calls = Some(false);
        }
        let ty = tc.get("type").and_then(Value::as_str)?;
        match ty {
            "auto" => Some(CanonicalToolChoice::Auto),
            "none" => Some(CanonicalToolChoice::None),
            "any" => Some(CanonicalToolChoice::Required),
            "tool" => tc
                .get("name")
                .and_then(Value::as_str)
                .map(|n| CanonicalToolChoice::Named(n.to_string())),
            _ => None,
        }
    });

    let max_tokens = obj.get("max_tokens").and_then(Value::as_u64);
    let temperature = obj.get("temperature").and_then(Value::as_f64);
    let top_p = obj.get("top_p").and_then(Value::as_f64);
    let top_k = obj.get("top_k").and_then(Value::as_u64);
    let stop = obj
        .get("stop_sequences")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let output_effort = obj
        .get("output_config")
        .and_then(|oc| oc.get("effort"))
        .and_then(Value::as_str)
        .and_then(CanonicalThinking::normalize_effort);

    let thinking = obj.get("thinking").map(|t| {
        let ty = t.get("type").and_then(Value::as_str).unwrap_or("disabled");
        let enabled = matches!(ty, "enabled" | "adaptive");
        let budget_tokens = t.get("budget_tokens").and_then(Value::as_u64);
        let effort = output_effort.clone().or_else(|| {
            budget_tokens
                .filter(|&b| b > 0)
                .map(|b| CanonicalThinking::effort_for_budget(b).to_string())
        });
        CanonicalThinking {
            enabled,
            budget_tokens,
            effort,
        }
    });

    let response_format = obj
        .get("output_config")
        .and_then(|oc| oc.get("format"))
        .and_then(|f| {
            if f.get("type").and_then(Value::as_str) == Some("json_schema")
                && let Some(schema) = f.get("schema").filter(|s| !s.is_null())
            {
                return Some(CanonicalResponseFormat::JsonSchema {
                    name: "output".into(),
                    schema: schema.clone(),
                    strict: None,
                });
            }
            None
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
        top_k,
        stop,
        thinking,
        response_format,
    })
}

fn decode_image_source(val: Option<&Value>) -> Option<ImageSource> {
    let src = val?;
    let sty = src.get("type").and_then(Value::as_str).unwrap_or("");
    if sty == "base64" {
        let media_type = src
            .get("media_type")
            .and_then(Value::as_str)
            .unwrap_or("image/png")
            .to_string();
        let data = src
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !data.is_empty() {
            return Some(ImageSource::Base64 { media_type, data });
        }
    } else if sty == "url"
        && let Some(u) = src.get("url").and_then(Value::as_str)
        && !u.is_empty()
    {
        return Some(ImageSource::Url(u.to_string()));
    }
    None
}

fn encode_image_block(src: &ImageSource) -> Value {
    match src {
        ImageSource::Base64 { media_type, data } => json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": media_type,
                "data": data,
            }
        }),
        ImageSource::Url(u) => json!({
            "type": "image",
            "source": {"type": "url", "url": u},
        }),
    }
}

fn extract_tool_result_content_and_images(val: Option<&Value>) -> (String, Vec<ImageSource>) {
    match val {
        Some(Value::String(s)) => (s.clone(), Vec::new()),
        Some(Value::Array(arr)) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for p in arr {
                let ty = p.get("type").and_then(Value::as_str).unwrap_or("");
                match ty {
                    "text" => {
                        if let Some(t) = p.get("text").and_then(Value::as_str) {
                            texts.push(t.to_string());
                        }
                    }
                    "image" => {
                        if let Some(src) = decode_image_source(p.get("source")) {
                            images.push(src);
                        }
                    }
                    _ => {
                        if let Some(t) = p.get("text").and_then(Value::as_str) {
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

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let mut out_msgs: Vec<Value> = Vec::new();
    for msg in &req.messages {
        let role_str = match msg.role {
            Role::Assistant => "assistant",
            Role::User | Role::Tool => "user",
        };
        let mut results = Vec::new();
        let mut rest = Vec::new();
        for p in &msg.parts {
            match p {
                CanonicalPart::Text(t) => {
                    // Anthropic 拒绝空 text content block
                    if !t.is_empty() {
                        rest.push(json!({"type": "text", "text": t}));
                    }
                }
                CanonicalPart::Image(src) => {
                    rest.push(encode_image_block(src));
                }
                CanonicalPart::File(src) => match src {
                    FileSource::Base64 {
                        media_type, data, ..
                    } if media_type == "application/pdf" && !data.is_empty() => {
                        rest.push(json!({
                            "type": "document",
                            "source": {
                                "type": "base64",
                                "media_type": media_type,
                                "data": data,
                            }
                        }));
                    }
                    _ => {
                        warnings.note("degraded:file_attachment");
                        rest.push(json!({"type": "text", "text": src.attachment_text()}));
                    }
                },
                CanonicalPart::Thinking {
                    text,
                    signature,
                    signature_protocol,
                    sealed,
                } => {
                    if let Some(s) = sealed
                        && s.protocol == ProtocolKind::Anthropic
                    {
                        rest.push(s.raw.clone());
                        continue;
                    }
                    if *signature_protocol == Some(ProtocolKind::Anthropic)
                        && let Some(sig) = signature.as_deref().filter(|s| !s.is_empty())
                    {
                        rest.push(json!({
                            "type": "thinking",
                            "thinking": text,
                            "signature": sig,
                        }));
                    } else {
                        warnings.warn_or_reject(
                            "dropped:thinking.unsigned_block",
                            "anthropic requires cryptographic signature on historical thinking blocks",
                        )?;
                    }
                }
                CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } => {
                    rest.push(json!({
                        "type": "tool_use",
                        "id": encode_safe_anthropic_id(id),
                        "name": name,
                        "input": arguments,
                    }));
                }
                CanonicalPart::ToolResult {
                    call_id,
                    content,
                    images,
                    is_error,
                    ..
                } => {
                    let content_val = if images.is_empty() {
                        json!(content)
                    } else {
                        let mut sub = Vec::new();
                        if !content.trim().is_empty() {
                            sub.push(json!({"type": "text", "text": content}));
                        }
                        for im in images {
                            sub.push(encode_image_block(im));
                        }
                        Value::Array(sub)
                    };
                    let mut b = json!({
                        "type": "tool_result",
                        "tool_use_id": encode_safe_anthropic_id(call_id),
                        "content": content_val,
                    });
                    if *is_error {
                        b["is_error"] = json!(true);
                    }
                    results.push(b);
                }
            }
        }
        // tool_result 必须置于该 user 回合的 content 最前面
        results.extend(rest);
        if results.is_empty() {
            continue;
        }
        // Anthropic 要求同角色连续消息合并（尤其是多条 tool_result）
        if let Some(last) = out_msgs.last_mut()
            && last.get("role").and_then(Value::as_str) == Some(role_str)
            && let Some(prev_blocks) = last.get_mut("content").and_then(Value::as_array_mut)
        {
            prev_blocks.extend(results);
            continue;
        }
        out_msgs.push(json!({"role": role_str, "content": results}));
    }

    // 修复未配对的 tool_use / tool_result（防 Anthropic 400 拒收）
    let out_msgs = pair_tool_blocks(out_msgs);

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("messages".into(), Value::Array(out_msgs.clone()));
    body.insert("stream".into(), json!(req.stream));

    let mut merged_sys = req.merged_system(warnings);
    let mut output_config = Map::new();

    if let Some(rf) = &req.response_format {
        match rf {
            CanonicalResponseFormat::Text => {}
            CanonicalResponseFormat::JsonSchema { schema, .. } => {
                output_config.insert(
                    "format".into(),
                    json!({"type": "json_schema", "schema": schema}),
                );
            }
            CanonicalResponseFormat::JsonObject => {
                warnings.warn_or_reject(
                    "dropped:response_format",
                    "anthropic output_config.format requires a json_schema and cannot enforce schema-less json_object natively",
                )?;
                let note = "Respond with a single JSON object and nothing else.";
                merged_sys = Some(match merged_sys {
                    Some(s) => format!("{s}\n\n{note}"),
                    None => note.into(),
                });
            }
        }
    }

    if let Some(sys) = merged_sys {
        body.insert("system".into(), json!(sys));
    }

    let mut max_tokens = req.max_tokens.unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS);
    let thinking_enabled = req.thinking.as_ref().is_some_and(|th| th.enabled);

    if let Some(th) = &req.thinking {
        if th.enabled {
            if req.temperature.is_some() || req.top_p.is_some() || req.top_k.is_some() {
                warnings.note("omitted:sampling_with_thinking");
            }
            if is_adaptive_claude_model(&req.model) {
                body.insert(
                    "thinking".into(),
                    json!({"type": "adaptive", "display": "summarized"}),
                );
                let mut effort = th.effective_effort();
                if effort == "xhigh" && is_claude_4_6(&req.model) {
                    effort = "max";
                }
                output_config.insert("effort".into(), json!(effort));
            } else {
                let mut budget = th.effective_budget().max(1024);
                if req.max_tokens.is_some() {
                    if max_tokens >= 2048 {
                        if budget >= max_tokens {
                            budget = max_tokens - 1024;
                        }
                    } else {
                        budget = 1024;
                        max_tokens = budget + 1024;
                    }
                } else if max_tokens < budget + 4096 {
                    max_tokens = budget + 4096;
                }
                body.insert(
                    "thinking".into(),
                    json!({"type": "enabled", "budget_tokens": budget}),
                );
            }
        } else {
            body.insert("thinking".into(), json!({"type": "disabled"}));
        }
    }

    body.insert("max_tokens".into(), json!(max_tokens));

    // Anthropic 启用 thinking 时禁止传 temperature / top_p / top_k
    if !thinking_enabled {
        if let Some(t) = req.temperature {
            body.insert("temperature".into(), json!(t));
        }
        if let Some(p) = req.top_p {
            body.insert("top_p".into(), json!(p));
        }
        if let Some(k) = req.top_k {
            body.insert("top_k".into(), json!(k));
        }
    }

    if !output_config.is_empty() {
        body.insert("output_config".into(), Value::Object(output_config));
    }

    if !req.stop.is_empty() {
        body.insert("stop_sequences".into(), json!(req.stop));
    }

    // 若历史中含 tool_use 但请求未声明任何 tools，Anthropic 会报 400 "must define tools"；
    // 自动补齐 stub 工具声明并设 tool_choice=none
    let mut effective_tools = req.tools.clone();
    let mut stubbed = false;
    if effective_tools.is_empty() {
        for name in collect_history_tool_names(&out_msgs) {
            effective_tools.push(CanonicalTool {
                name,
                description: Some(STUB_TOOL_DESCRIPTION.into()),
                parameters: json!({"type": "object", "properties": {}}),
                strict: None,
            });
            stubbed = true;
        }
    }

    if !effective_tools.is_empty() {
        let tools: Vec<Value> = effective_tools
            .iter()
            .map(|t| {
                let mut o = json!({
                    "name": t.name,
                    "input_schema": ensure_object_root_schema(&t.parameters),
                });
                if let Some(d) = &t.description {
                    o["description"] = json!(d);
                }
                o
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));

        let mut tc_obj = if stubbed {
            Some(json!({"type": "none"}))
        } else {
            req.tool_choice.as_ref().map(|tc| match tc {
                CanonicalToolChoice::Auto => json!({"type": "auto"}),
                CanonicalToolChoice::None => json!({"type": "none"}),
                CanonicalToolChoice::Required => json!({"type": "any"}),
                CanonicalToolChoice::Named(n) => json!({"type": "tool", "name": n}),
            })
        };
        if req.parallel_tool_calls == Some(false) {
            let tc = tc_obj.get_or_insert_with(|| json!({"type": "auto"}));
            if tc.get("type").and_then(Value::as_str) != Some("none") {
                tc["disable_parallel_tool_use"] = json!(true);
            }
        }
        if let Some(tc) = tc_obj {
            body.insert("tool_choice".into(), tc);
        }
    }

    Ok(Value::Object(body))
}

fn collect_history_tool_names(msgs: &[Value]) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = BTreeSet::new();
    for m in msgs {
        if let Some(blocks) = m.get("content").and_then(Value::as_array) {
            for b in blocks {
                if b.get("type").and_then(Value::as_str) == Some("tool_use")
                    && let Some(n) = b.get("name").and_then(Value::as_str)
                    && !n.is_empty()
                    && seen.insert(n.to_string())
                {
                    names.push(n.to_string());
                }
            }
        }
    }
    names
}

/// 修复 Anthropic messages 中的 `tool_use` / `tool_result` 配对，防止中断/孤立块引发 400。
fn pair_tool_blocks(msgs: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(msgs.len());
    let mut pending: Vec<String> = Vec::new();
    let mut open: BTreeSet<String> = BTreeSet::new();
    let mut answered: BTreeSet<String> = BTreeSet::new();

    let synthetic = |id: &str| {
        json!({
            "type": "tool_result",
            "tool_use_id": id,
            "content": INTERRUPTED_TOOL_NOTE,
            "is_error": true,
        })
    };

    let close_exchange = |out: &mut Vec<Value>,
                          pending: &mut Vec<String>,
                          open: &mut BTreeSet<String>,
                          answered: &mut BTreeSet<String>| {
        let mut synth = Vec::new();
        for id in pending.drain(..) {
            if !answered.contains(&id) {
                synth.push(synthetic(&id));
            }
        }
        if !synth.is_empty() {
            out.push(json!({"role": "user", "content": synth}));
        }
        open.clear();
        answered.clear();
    };

    for m in msgs {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
        let blocks = m
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if role == "assistant" {
            close_exchange(&mut out, &mut pending, &mut open, &mut answered);
            let ordered = order_assistant_blocks_calls_last(blocks);
            for b in &ordered {
                if b.get("type").and_then(Value::as_str) == Some("tool_use")
                    && let Some(id) = b.get("id").and_then(Value::as_str)
                {
                    pending.push(id.to_string());
                    open.insert(id.to_string());
                }
            }
            out.push(json!({"role": "assistant", "content": ordered}));
            continue;
        }

        let mut kept_results = Vec::new();
        let mut rest = Vec::new();
        for b in blocks {
            if b.get("type").and_then(Value::as_str) != Some("tool_result") {
                rest.push(b);
                continue;
            }
            let tid = b
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !open.contains(tid) {
                // 孤立 tool_result 降级为普通内容块，保留信息不丢
                rest.extend(tool_result_as_blocks(&b));
                continue;
            }
            if answered.insert(tid.to_string()) {
                kept_results.push(b);
            }
        }
        for id in pending.drain(..) {
            if !answered.contains(&id) {
                kept_results.push(synthetic(&id));
            }
        }
        open.clear();
        answered.clear();
        kept_results.extend(rest);
        if !kept_results.is_empty() {
            out.push(json!({"role": "user", "content": kept_results}));
        }
    }
    close_exchange(&mut out, &mut pending, &mut open, &mut answered);
    out
}

/// 将 assistant 回合里夹在 `tool_use` 之后的非思考文本块提前到首个 `tool_use` 之前。
fn order_assistant_blocks_calls_last(blocks: Vec<Value>) -> Vec<Value> {
    let mut head = Vec::new();
    let mut calls = Vec::new();
    let mut seen_call = false;
    for b in blocks {
        let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "tool_use" => {
                seen_call = true;
                calls.push(b);
            }
            _ if !seen_call => head.push(b),
            "thinking" | "redacted_thinking" => calls.push(b),
            _ => head.push(b),
        }
    }
    head.extend(calls);
    head
}

fn tool_result_as_blocks(b: &Value) -> Vec<Value> {
    match b.get("content") {
        Some(Value::String(s)) => {
            let txt = if s.trim().is_empty() {
                "Tool result received."
            } else {
                s.as_str()
            };
            vec![json!({"type": "text", "text": txt})]
        }
        Some(Value::Array(arr)) if !arr.is_empty() => arr.clone(),
        _ => vec![json!({"type": "text", "text": "Tool result received."})],
    }
}

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(&meta.response_id)
        .to_string();
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let mut parts = Vec::new();
    let mut has_tool_use = false;
    if let Some(blocks) = body.get("content").and_then(Value::as_array) {
        for b in blocks {
            let ty = b.get("type").and_then(Value::as_str).unwrap_or("text");
            match ty {
                "text" => {
                    if let Some(t) = b.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        parts.push(CanonicalPart::Text(t.to_string()));
                    }
                }
                "thinking" => {
                    let text = b
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let signature = b
                        .get("signature")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if !text.is_empty() || signature.is_some() {
                        parts.push(CanonicalPart::Thinking {
                            text,
                            signature_protocol: signature.as_ref().map(|_| ProtocolKind::Anthropic),
                            signature,
                            sealed: None,
                        });
                    }
                }
                "redacted_thinking" => {
                    parts.push(CanonicalPart::Thinking {
                        text: String::new(),
                        signature: None,
                        signature_protocol: Some(ProtocolKind::Anthropic),
                        sealed: Some(SealedThinking {
                            protocol: ProtocolKind::Anthropic,
                            raw: b.clone(),
                        }),
                    });
                }
                "tool_use" => {
                    has_tool_use = true;
                    let raw_id = b.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
                    let call_id = decode_safe_anthropic_id(raw_id);
                    let name = b
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let arguments = parse_arguments_object(b.get("input").unwrap_or(&Value::Null));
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
    let mut finish_reason = parse_stop_reason(body.get("stop_reason").and_then(Value::as_str));
    if has_tool_use && finish_reason == FinishReason::Stop {
        finish_reason = FinishReason::ToolCalls;
    }
    let usage = parse_usage(body.get("usage"));

    Ok(CanonicalResponse {
        id,
        model,
        parts,
        finish_reason,
        usage,
    })
}

pub fn encode_response(
    resp: &CanonicalResponse,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Value {
    let mut content = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                sealed,
            } => {
                if let Some(s) = sealed
                    && s.protocol == ProtocolKind::Anthropic
                {
                    content.push(s.raw.clone());
                    continue;
                }
                let sig = if *signature_protocol == Some(ProtocolKind::Anthropic) {
                    signature.as_deref().unwrap_or("")
                } else {
                    ""
                };
                if text.is_empty() && sig.is_empty() {
                    continue;
                }
                // Anthropic 强类型客户端要求 thinking 块始终带 signature 字段（无签名时写 ""）
                content.push(json!({
                    "type": "thinking",
                    "thinking": text,
                    "signature": sig,
                }));
            }
            CanonicalPart::Text(t) => {
                if !t.is_empty() {
                    content.push(json!({"type": "text", "text": t}));
                }
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                content.push(json!({
                    "type": "tool_use",
                    "id": encode_safe_anthropic_id(id),
                    "name": name,
                    "input": arguments,
                }));
            }
            _ => {}
        }
    }
    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    json!({
        "id": ensure_id_prefix(&resp.id, "msg_", &meta.response_id),
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": content,
        "stop_reason": encode_stop_reason(resp.finish_reason),
        "stop_sequence": Value::Null,
        "usage": encode_usage(resp.usage),
    })
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    if let Some(v) = parsed
        && let Some(err) = v.get("error")
    {
        let code = err
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("api_error")
            .to_string();
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("upstream error")
            .to_string();
        return CanonicalError {
            status,
            code,
            message,
        };
    }
    CanonicalError {
        status,
        code: default_error_type(status).into(),
        message: String::from_utf8_lossy(raw).trim().to_string(),
    }
}

pub fn encode_error(err: &CanonicalError) -> Value {
    json!({
        "type": "error",
        "error": {
            "type": default_error_type(err.status),
            "message": err.message,
        }
    })
}

fn default_error_type(status: u16) -> &'static str {
    match status {
        400 => "invalid_request_error",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        _ => "api_error",
    }
}

fn parse_stop_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("max_tokens") | Some("model_context_window_exceeded") | Some("length") => {
            FinishReason::Length
        }
        Some("tool_use") | Some("tool_calls") | Some("function_call") => FinishReason::ToolCalls,
        Some("refusal") | Some("content_filter") | Some("content-filter") => {
            FinishReason::ContentFilter
        }
        Some("end_turn") | Some("stop_sequence") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

fn encode_stop_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop | FinishReason::Other => "end_turn",
        FinishReason::Length => "max_tokens",
        FinishReason::ToolCalls => "tool_use",
        FinishReason::ContentFilter => "refusal",
    }
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(u) = v else {
        return CanonicalUsage::default();
    };
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cached_tokens = u.get("cache_read_input_tokens").and_then(Value::as_u64);
    let cache_write_tokens = u.get("cache_creation_input_tokens").and_then(Value::as_u64);
    let reasoning_tokens = u
        .get("output_tokens_details")
        .and_then(|d| d.get("thinking_tokens"))
        .and_then(Value::as_u64);
    CanonicalUsage {
        input_tokens,
        output_tokens,
        total_tokens: None,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
    }
}

fn encode_usage(u: CanonicalUsage) -> Value {
    let mut obj = json!({
        "input_tokens": u.input_tokens,
        "output_tokens": u.output_tokens,
    });
    if let Some(c) = u.cached_tokens {
        obj["cache_read_input_tokens"] = json!(c);
    }
    if let Some(w) = u.cache_write_tokens {
        obj["cache_creation_input_tokens"] = json!(w);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["output_tokens_details"] = json!({"thinking_tokens": r});
    }
    obj
}

/// Anthropic Messages 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    finished: bool,
    had_tool: bool,
    usage: CanonicalUsage,
    block_to_tool_index: BTreeMap<usize, usize>,
    block_had_full_input: BTreeSet<usize>,
    server_blocks: BTreeSet<usize>,
    next_tool_index: usize,
    stop_reason: FinishReason,
}

impl StreamDecoder {
    pub fn decode_frame(&mut self, frame: &SseFrame) -> Vec<CanonicalStreamEvent> {
        let data = frame.data.trim();
        if data.is_empty() {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return Vec::new();
        };
        let ev_type = frame
            .event
            .as_deref()
            .or_else(|| v.get("type").and_then(Value::as_str))
            .unwrap_or("");
        let mut events = Vec::new();
        match ev_type {
            "message_start" => {
                let m = v.get("message").unwrap_or(&Value::Null);
                let u = parse_usage(m.get("usage"));
                self.usage.merge_from(u);
                events.push(CanonicalStreamEvent::Start {
                    id: m.get("id").and_then(Value::as_str).map(str::to_string),
                    model: m.get("model").and_then(Value::as_str).map(str::to_string),
                });
                if !u.is_empty() {
                    events.push(CanonicalStreamEvent::Usage(u));
                }
            }
            "content_block_start" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let block = v.get("content_block").unwrap_or(&Value::Null);
                let bty = block.get("type").and_then(Value::as_str).unwrap_or("");
                match bty {
                    "server_tool_use" | "web_search_tool_result" => {
                        self.server_blocks.insert(block_idx);
                    }
                    "text" => {
                        if let Some(t) = block.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    "thinking" => {
                        if let Some(t) = block.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                        }
                        if let Some(sig) = block.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                protocol: ProtocolKind::Anthropic,
                                signature: sig.to_string(),
                            });
                        }
                    }
                    "tool_use" => {
                        self.had_tool = true;
                        let tool_idx = self.next_tool_index;
                        self.next_tool_index += 1;
                        self.block_to_tool_index.insert(block_idx, tool_idx);
                        let raw_id = block.get("id").and_then(Value::as_str).unwrap_or("toolu_0");
                        let id = decode_safe_anthropic_id(raw_id);
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: tool_idx,
                            id,
                            name,
                            thought_signature: None,
                        });
                        if let Some(inp) = block.get("input").and_then(Value::as_object)
                            && !inp.is_empty()
                        {
                            self.block_had_full_input.insert(block_idx);
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: tool_idx,
                                arguments_delta: arguments_to_string(&Value::Object(inp.clone())),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if self.server_blocks.contains(&block_idx) {
                    return events;
                }
                let delta = v.get("delta").unwrap_or(&Value::Null);
                let dty = delta.get("type").and_then(Value::as_str).unwrap_or("");
                match dty {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = delta.get("signature").and_then(Value::as_str)
                            && !sig.is_empty()
                        {
                            events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                protocol: ProtocolKind::Anthropic,
                                signature: sig.to_string(),
                            });
                        }
                    }
                    "input_json_delta" => {
                        if !self.block_had_full_input.contains(&block_idx)
                            && let Some(pj) = delta.get("partial_json").and_then(Value::as_str)
                            && !pj.is_empty()
                        {
                            let tool_idx = self
                                .block_to_tool_index
                                .get(&block_idx)
                                .copied()
                                .unwrap_or(0);
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: tool_idx,
                                arguments_delta: pj.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let block_idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                self.server_blocks.remove(&block_idx);
                self.block_had_full_input.remove(&block_idx);
                if let Some(tool_idx) = self.block_to_tool_index.remove(&block_idx) {
                    events.push(CanonicalStreamEvent::ToolCallEnd { index: tool_idx });
                }
            }
            "message_delta" => {
                if let Some(sr) = v
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.stop_reason = parse_stop_reason(Some(sr));
                }
                let u = parse_usage(v.get("usage"));
                self.usage.merge_from(u);
                if !u.is_empty() {
                    events.push(CanonicalStreamEvent::Usage(self.usage));
                }
            }
            "message_stop" => {
                self.finished = true;
                let reason = if self.had_tool && self.stop_reason == FinishReason::Stop {
                    FinishReason::ToolCalls
                } else {
                    self.stop_reason
                };
                events.push(CanonicalStreamEvent::Finish {
                    reason,
                    usage: (!self.usage.is_empty()).then_some(self.usage),
                });
            }
            "error" => {
                let err = v.get("error").unwrap_or(&Value::Null);
                self.finished = true;
                events.push(CanonicalStreamEvent::Error {
                    error_type: err
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("api_error")
                        .to_string(),
                    message: err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("upstream error")
                        .to_string(),
                });
            }
            _ => {
                if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                    self.finished = true;
                    events.push(CanonicalStreamEvent::Error {
                        error_type: err
                            .get("type")
                            .or_else(|| err.get("status"))
                            .and_then(Value::as_str)
                            .unwrap_or("api_error")
                            .to_string(),
                        message: err
                            .get("message")
                            .and_then(Value::as_str)
                            .or_else(|| err.as_str())
                            .unwrap_or("upstream error")
                            .to_string(),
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
        let reason = if self.had_tool && self.stop_reason == FinishReason::Stop {
            FinishReason::ToolCalls
        } else {
            self.stop_reason
        };
        vec![CanonicalStreamEvent::Finish {
            reason,
            usage: (!self.usage.is_empty()).then_some(self.usage),
        }]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveBlock {
    Text(usize),
    Thinking(usize),
    Tool {
        block_idx: usize,
        tool_idx: usize,
        sent_args: bool,
    },
}

struct QueuedTool {
    id: String,
    name: String,
    args: String,
}

/// Anthropic Messages 增量 SSE 编码器。
pub struct StreamEncoder {
    id: String,
    model: String,
    started: bool,
    finished: bool,
    next_block_idx: usize,
    active_block: Option<ActiveBlock>,
    /// 交错并行工具调用等待队列（防止向已关闭的 block 发送 delta）
    queued_tools: BTreeMap<usize, QueuedTool>,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: ensure_id_prefix(&meta.response_id, "msg_", "msg_zenpie"),
            model: meta.inbound_model,
            started: false,
            finished: false,
            next_block_idx: 0,
            active_block: None,
            queued_tools: BTreeMap::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn ensure_started(&mut self, out: &mut Vec<Vec<u8>>) {
        if !self.started {
            self.started = true;
            let mut u = json!({
                "input_tokens": self.usage.input_tokens,
                "output_tokens": 0,
            });
            if let Some(c) = self.usage.cached_tokens {
                u["cache_read_input_tokens"] = json!(c);
            }
            if let Some(w) = self.usage.cache_write_tokens {
                u["cache_creation_input_tokens"] = json!(w);
            }
            let payload = json!({
                "type": "message_start",
                "message": {
                    "id": self.id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": u,
                }
            });
            out.push(format_sse(Some("message_start"), &payload.to_string()));
        }
    }

    fn close_active_block(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some(active) = self.active_block.take() {
            let idx = match active {
                ActiveBlock::Text(i) | ActiveBlock::Thinking(i) => i,
                ActiveBlock::Tool {
                    block_idx,
                    sent_args,
                    ..
                } => {
                    if !sent_args {
                        let empty_args = json!({
                            "type": "content_block_delta",
                            "index": block_idx,
                            "delta": {"type": "input_json_delta", "partial_json": "{}"},
                        });
                        out.push(format_sse(
                            Some("content_block_delta"),
                            &empty_args.to_string(),
                        ));
                    }
                    block_idx
                }
            };
            let payload = json!({"type": "content_block_stop", "index": idx});
            out.push(format_sse(Some("content_block_stop"), &payload.to_string()));
        }
    }

    fn open_tool_block(
        &mut self,
        tool_idx: usize,
        id: &str,
        name: &str,
        out: &mut Vec<Vec<u8>>,
    ) -> usize {
        self.close_active_block(out);
        let b_idx = self.next_block_idx;
        self.next_block_idx += 1;
        self.active_block = Some(ActiveBlock::Tool {
            block_idx: b_idx,
            tool_idx,
            sent_args: false,
        });
        let start = json!({
            "type": "content_block_start",
            "index": b_idx,
            "content_block": {
                "type": "tool_use",
                "id": encode_safe_anthropic_id(id),
                "name": name,
                "input": {},
            },
        });
        out.push(format_sse(Some("content_block_start"), &start.to_string()));
        b_idx
    }

    fn flush_queued_tools(&mut self, out: &mut Vec<Vec<u8>>) {
        let keys: Vec<usize> = self.queued_tools.keys().copied().collect();
        for tool_idx in keys {
            if let Some(qt) = self.queued_tools.remove(&tool_idx) {
                let b_idx = self.open_tool_block(tool_idx, &qt.id, &qt.name, out);
                if !qt.args.is_empty() {
                    if let Some(ActiveBlock::Tool { sent_args, .. }) = self.active_block.as_mut() {
                        *sent_args = true;
                    }
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": b_idx,
                        "delta": {"type": "input_json_delta", "partial_json": qt.args},
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                }
                self.close_active_block(out);
            }
        }
    }

    fn ensure_thinking_block(&mut self, out: &mut Vec<Vec<u8>>) -> usize {
        match self.active_block {
            Some(ActiveBlock::Thinking(i)) => i,
            _ => {
                self.close_active_block(out);
                let i = self.next_block_idx;
                self.next_block_idx += 1;
                self.active_block = Some(ActiveBlock::Thinking(i));
                // Anthropic 规范：thinking content_block_start 始终包含 "signature": ""
                let start = json!({
                    "type": "content_block_start",
                    "index": i,
                    "content_block": {"type": "thinking", "thinking": "", "signature": ""},
                });
                out.push(format_sse(Some("content_block_start"), &start.to_string()));
                i
            }
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                if let Some(i) = id.filter(|s| !s.is_empty()) {
                    self.id = ensure_id_prefix(&i, "msg_", &self.id);
                }
                if self.model.is_empty()
                    && let Some(m) = model
                {
                    self.model = m;
                }
                self.ensure_started(&mut out);
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                self.ensure_started(&mut out);
                let idx = self.ensure_thinking_block(&mut out);
                let delta = json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {"type": "thinking_delta", "thinking": t},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
            }
            CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if protocol != ProtocolKind::Anthropic || signature.is_empty() {
                    return out;
                }
                self.ensure_started(&mut out);
                let idx = self.ensure_thinking_block(&mut out);
                let delta = json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {"type": "signature_delta", "signature": signature},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
            }
            CanonicalStreamEvent::TextDelta(t) => {
                if t.is_empty() {
                    return out;
                }
                self.ensure_started(&mut out);
                let idx = match self.active_block {
                    Some(ActiveBlock::Text(i)) => i,
                    _ => {
                        self.close_active_block(&mut out);
                        let i = self.next_block_idx;
                        self.next_block_idx += 1;
                        self.active_block = Some(ActiveBlock::Text(i));
                        let start = json!({
                            "type": "content_block_start",
                            "index": i,
                            "content_block": {"type": "text", "text": ""},
                        });
                        out.push(format_sse(Some("content_block_start"), &start.to_string()));
                        i
                    }
                };
                let delta = json!({
                    "type": "content_block_delta",
                    "index": idx,
                    "delta": {"type": "text_delta", "text": t},
                });
                out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
            }
            CanonicalStreamEvent::ToolCallStart {
                index, id, name, ..
            } => {
                self.ensure_started(&mut out);
                if matches!(self.active_block, Some(ActiveBlock::Tool { .. })) {
                    self.queued_tools.insert(
                        index,
                        QueuedTool {
                            id,
                            name,
                            args: String::new(),
                        },
                    );
                } else {
                    self.open_tool_block(index, &id, &name, &mut out);
                }
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if arguments_delta.is_empty() {
                    return out;
                }
                self.ensure_started(&mut out);
                if let Some(ActiveBlock::Tool {
                    block_idx,
                    tool_idx,
                    sent_args,
                }) = self.active_block.as_mut()
                    && *tool_idx == index
                {
                    *sent_args = true;
                    let b_idx = *block_idx;
                    let delta = json!({
                        "type": "content_block_delta",
                        "index": b_idx,
                        "delta": {"type": "input_json_delta", "partial_json": arguments_delta},
                    });
                    out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                } else if let Some(qt) = self.queued_tools.get_mut(&index) {
                    qt.args.push_str(&arguments_delta);
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                if let Some(ActiveBlock::Tool { tool_idx, .. }) = self.active_block
                    && tool_idx == index
                {
                    self.close_active_block(&mut out);
                    if let Some((&next_idx, _)) = self.queued_tools.iter().next()
                        && let Some(qt) = self.queued_tools.remove(&next_idx)
                    {
                        let b_idx = self.open_tool_block(next_idx, &qt.id, &qt.name, &mut out);
                        if !qt.args.is_empty() {
                            if let Some(ActiveBlock::Tool { sent_args, .. }) =
                                self.active_block.as_mut()
                            {
                                *sent_args = true;
                            }
                            let delta = json!({
                                "type": "content_block_delta",
                                "index": b_idx,
                                "delta": {"type": "input_json_delta", "partial_json": qt.args},
                            });
                            out.push(format_sse(Some("content_block_delta"), &delta.to_string()));
                        }
                    }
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
                    self.finished = true;
                    self.ensure_started(&mut out);
                    self.close_active_block(&mut out);
                    self.flush_queued_tools(&mut out);
                    let md = json!({
                        "type": "message_delta",
                        "delta": {
                            "stop_reason": encode_stop_reason(reason),
                            "stop_sequence": Value::Null,
                        },
                        "usage": encode_usage(self.usage),
                    });
                    out.push(format_sse(Some("message_delta"), &md.to_string()));
                    let ms = json!({"type": "message_stop"});
                    out.push(format_sse(Some("message_stop"), &ms.to_string()));
                }
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                self.close_active_block(&mut out);
                let payload = json!({
                    "type": "error",
                    "error": {"type": error_type, "message": message},
                });
                out.push(format_sse(Some("error"), &payload.to_string()));
            }
        }
        out
    }

    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        self.encode_event(CanonicalStreamEvent::Finish {
            reason: FinishReason::Stop,
            usage: None,
        })
    }
}
