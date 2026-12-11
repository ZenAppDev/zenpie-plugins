use super::models::bound_chat_call_id;
use super::request_decode::{
    decode_content_parts, extract_google_thought_signature, extract_message_reasoning,
};
use crate::ir::{
    CanonicalCitation, CanonicalError, CanonicalPart, CanonicalResponse, CanonicalSearchHit,
    CanonicalUsage, FinishReason, ImageSource, RequestMeta, WarningSink, arguments_to_string,
    ensure_id_prefix, get_non_empty_str_val, get_u64_any, get_u64_any_prefer_nonzero,
    parse_arguments_object, pick_u64_prefer_nonzero, sum_cache_creation_object,
};
use crate::web_search::match_text_citations;
use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

/// 逐块跟踪 Markdown 行内代码（单行内成对反引号）与围栏代码块（行首 `>=3` 反引号），
/// 防止模型在思考过程中讨论 `` `</think>` `` 代码字面量时提前截断思考块。
#[derive(Debug, Default, Clone)]
pub(super) struct MdCodeTracker {
    span: usize,
    fence: usize,
    mid: bool,
}

impl MdCodeTracker {
    /// 在非代码上下文中查找首个 `close` 标签位置；若 `last == false`，返回尾部需保留待下一块拼合的字节数。
    pub(super) fn find_outside_code(
        &mut self,
        s: &str,
        close: &str,
        last: bool,
    ) -> (Option<usize>, usize) {
        let bytes = s.as_bytes();
        let mut j = 0usize;
        while j < bytes.len() {
            match bytes[j] {
                b'`' => {
                    let mut k = j;
                    while k < bytes.len() && bytes[k] == b'`' {
                        k += 1;
                    }
                    if k == bytes.len() && !last {
                        return (None, bytes.len() - j);
                    }
                    let n = k - j;
                    if self.fence > 0 {
                        if !self.mid && n >= self.fence {
                            self.fence = 0;
                        }
                    } else if self.span > 0 {
                        if n == self.span {
                            self.span = 0;
                        }
                    } else if !self.mid && n >= 3 {
                        self.fence = n;
                    } else {
                        self.span = n;
                    }
                    self.mid = true;
                    j = k;
                }
                b'\n' => {
                    self.span = 0;
                    self.mid = false;
                    j += 1;
                }
                b' ' | b'\t' | b'\r' => {
                    j += 1;
                }
                b'<' if self.span == 0 && self.fence == 0 => {
                    let tail = &s[j..];
                    if tail.starts_with(close) {
                        return (Some(j), 0);
                    }
                    if !last && close.starts_with(tail) {
                        return (None, bytes.len() - j);
                    }
                    self.mid = true;
                    j += 1;
                }
                _ => {
                    self.mid = true;
                    j += 1;
                }
            }
        }
        (None, 0)
    }
}

fn choice_index_is_zero(c: &Value) -> bool {
    match c.get("index") {
        None | Some(Value::Null) => true,
        Some(Value::Number(n)) => n.as_u64() == Some(0) || n.as_f64() == Some(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok() == Some(0.0),
        _ => false,
    }
}

pub(super) fn select_primary_choice(v: &Value) -> Option<&Value> {
    v.get("choices")?
        .as_array()?
        .iter()
        .find(|c| choice_index_is_zero(c))
}

/// 拆分文本前导的 `<think>...</think>` / `<thought>...</thought>` / `<thinking>...</thinking>` 标签
/// （感知 Markdown 代码块，兼容因 `max_tokens` 截断而未闭合的思考块）。
fn split_leading_thought_tag(raw: &str) -> (Option<String>, String) {
    let trimmed = raw.trim_start_matches([' ', '\t', '\r', '\n']);
    for (open, close) in [
        ("<think>", "</think>"),
        ("<thought>", "</thought>"),
        ("<thinking>", "</thinking>"),
    ] {
        if let Some(rest) = trimmed.strip_prefix(open) {
            let mut tracker = MdCodeTracker::default();
            if let (Some(end), _) = tracker.find_outside_code(rest, close, true) {
                let thought = rest[..end].to_string();
                let after = rest[end + close.len()..]
                    .trim_start_matches(['\r', '\n'])
                    .to_string();
                return (Some(thought), after);
            }
            return (Some(rest.to_string()), String::new());
        }
    }
    (None, raw.to_string())
}

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    if let Some(err) = body.get("error").filter(|e| !e.is_null()) {
        let msg = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
            .unwrap_or("openai_chat returned error payload");
        return Err(PluginError::internal(format!("upstream error: {msg}")));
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
    let choice = select_primary_choice(body).cloned().unwrap_or(Value::Null);
    let msg = choice.get("message").unwrap_or(&Value::Null);
    let mut parts = Vec::new();
    let has_explicit_reasoning = if let Some(r) = extract_message_reasoning(msg) {
        parts.push(CanonicalPart::Thinking {
            text: r,
            signature: None,
            signature_protocol: None,
            sealed: None,
        });
        true
    } else {
        false
    };

    match msg.get("content") {
        Some(Value::String(c)) if !c.is_empty() => {
            if !has_explicit_reasoning {
                let (thought, rest) = split_leading_thought_tag(c);
                if let Some(th) = thought
                    && !th.is_empty()
                {
                    parts.push(CanonicalPart::Thinking {
                        text: th,
                        signature: None,
                        signature_protocol: None,
                        sealed: None,
                    });
                }
                if !rest.is_empty() {
                    parts.push(CanonicalPart::Text(rest));
                }
            } else {
                parts.push(CanonicalPart::Text(c.clone()));
            }
        }
        Some(Value::Array(_)) => {
            decode_content_parts(msg.get("content"), &mut parts);
        }
        _ => {}
    }

    if let Some(refusal) = msg
        .get("refusal")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(CanonicalPart::Text(refusal.to_string()));
    }

    if let Some(anns) = msg.get("annotations").and_then(Value::as_array) {
        for ann in anns {
            if let Some(cit) = parse_chat_annotation(ann) {
                parts.push(CanonicalPart::Citation(cit));
            }
        }
    }

    let mut has_tool = false;
    if let Some(tcs) = msg.get("tool_calls").and_then(Value::as_array) {
        for (idx, tc) in tcs.iter().enumerate() {
            has_tool = true;
            let call_id = tc
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{idx}"));
            let func = tc.get("function").unwrap_or(&Value::Null);
            let name = func
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = parse_arguments_object(func.get("arguments").unwrap_or(&Value::Null));
            let thought_signature = extract_google_thought_signature(tc);
            parts.push(CanonicalPart::ToolCall {
                id: call_id,
                name,
                arguments,
                thought_signature,
            });
        }
    }
    let mut finish_reason =
        parse_finish_reason(choice.get("finish_reason").and_then(Value::as_str));
    if has_tool && finish_reason == FinishReason::Stop {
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
    warnings: &mut WarningSink,
) -> Value {
    let mut texts = Vec::new();
    let mut thinking = Vec::new();
    let mut tool_calls = Vec::new();
    let mut all_hits: Vec<CanonicalSearchHit> = Vec::new();
    let mut explicit_citations: Vec<CanonicalCitation> = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Text(t) => texts.push(t.clone()),
            CanonicalPart::Thinking {
                text, signature, ..
            } => {
                if signature.is_some() {
                    warnings.note("dropped:thinking.signature");
                }
                if !text.is_empty() {
                    thinking.push(text.clone());
                }
            }
            CanonicalPart::WebSearch { hits, .. } => {
                all_hits.extend(hits.iter().cloned());
            }
            CanonicalPart::Citation(c) => {
                explicit_citations.push(c.clone());
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                thought_signature,
            } => {
                let mut tc = json!({
                    "id": bound_chat_call_id(id),
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": arguments_to_string(arguments),
                    }
                });
                if let Some(sig) = thought_signature.as_deref().filter(|s| !s.is_empty()) {
                    tc["extra_content"] = json!({"google": {"thought_signature": sig}});
                }
                tool_calls.push(tc);
            }
            CanonicalPart::Image(src) => match src {
                ImageSource::Base64 { media_type, data } => {
                    texts.push(format!("![image](data:{media_type};base64,{data})"));
                }
                ImageSource::Url(u) => {
                    texts.push(format!("![image]({u})"));
                }
            },
            _ => {}
        }
    }
    let joined_text = texts.join("");
    let final_cits = if !explicit_citations.is_empty() {
        explicit_citations
    } else if !all_hits.is_empty() && !joined_text.is_empty() {
        match_text_citations(&joined_text, &all_hits)
    } else {
        Vec::new()
    };
    let mut msg = Map::new();
    msg.insert("role".into(), json!("assistant"));
    if !texts.is_empty() {
        msg.insert("content".into(), json!(joined_text));
    } else if tool_calls.is_empty() {
        msg.insert("content".into(), json!(""));
    } else {
        msg.insert("content".into(), Value::Null);
    }
    if !thinking.is_empty() {
        msg.insert("reasoning_content".into(), json!(thinking.join("")));
    }
    if !final_cits.is_empty() {
        msg.insert(
            "annotations".into(),
            Value::Array(final_cits.iter().map(encode_chat_annotation).collect()),
        );
    }
    let has_tool_calls = !tool_calls.is_empty();
    if has_tool_calls {
        msg.insert("tool_calls".into(), Value::Array(tool_calls));
    }

    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    let final_reason = if has_tool_calls && resp.finish_reason == FinishReason::Stop {
        FinishReason::ToolCalls
    } else {
        resp.finish_reason
    };
    let mut out = json!({
        "id": ensure_id_prefix(&resp.id, "chatcmpl-", &meta.response_id),
        "object": "chat.completion",
        "created": 0,
        "model": model,
        "choices": [{
            "index": 0,
            "message": Value::Object(msg),
            "finish_reason": encode_finish_reason(final_reason),
        }],
    });
    if !resp.usage.is_empty() {
        out["usage"] = encode_usage(resp.usage);
    }
    out
}

pub(super) fn parse_chat_annotation(ann: &Value) -> Option<CanonicalCitation> {
    if ann.get("type").and_then(Value::as_str) != Some("url_citation") {
        return None;
    }
    let inner = ann.get("url_citation").unwrap_or(ann);
    let url = inner
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let title = inner
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let start_index = inner
        .get("start_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let end_index = inner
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

pub(super) fn encode_chat_annotation(c: &CanonicalCitation) -> Value {
    json!({
        "type": "url_citation",
        "url_citation": {
            "url": c.url,
            "title": c.title.as_deref().unwrap_or(""),
            "start_index": c.start_index.unwrap_or(0),
            "end_index": c.end_index.unwrap_or(0),
        }
    })
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    if let Some(v) = parsed
        && let Some(err) = v.get("error").filter(|e| !e.is_null())
    {
        let code = get_non_empty_str_val(err, &["code", "type"])
            .unwrap_or("upstream_error")
            .to_string();
        let message = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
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
        "error": {
            "type": default_error_type(err.status),
            "code": err.code,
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
        _ => "api_error",
    }
}

pub(super) fn parse_finish_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("length") => FinishReason::Length,
        Some("tool_calls") | Some("function_call") => FinishReason::ToolCalls,
        Some("content_filter") | Some("content-filter") | Some("sensitive") => {
            FinishReason::ContentFilter
        }
        Some("stop") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

pub(super) fn encode_finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop | FinishReason::Other => "stop",
        FinishReason::Length => "length",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::ContentFilter => "content_filter",
    }
}

pub(super) struct RawChatUsage {
    pub(super) prompt_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) total_tokens: Option<u64>,
    pub(super) cached_tokens: Option<u64>,
    pub(super) cache_write_tokens: Option<u64>,
    pub(super) reasoning_tokens: Option<u64>,
    pub(super) total_prompt_includes_cache: bool,
}

pub(super) fn parse_usage_raw(v: Option<&Value>) -> Option<RawChatUsage> {
    let u = v?;
    let prompt_tokens = get_u64_any(u, &["prompt_tokens", "input_tokens"]).unwrap_or(0);
    let output_tokens = get_u64_any(u, &["completion_tokens", "output_tokens"]).unwrap_or(0);
    let total_tokens = u.get("total_tokens").and_then(Value::as_u64);
    let cached_tokens = pick_u64_prefer_nonzero([
        u.get("prompt_tokens_details").and_then(|d| {
            get_u64_any_prefer_nonzero(
                d,
                &[
                    "cached_tokens",
                    "cache_read_tokens",
                    "cache_read_input_tokens",
                ],
            )
        }),
        u.get("input_tokens_details").and_then(|d| {
            get_u64_any_prefer_nonzero(
                d,
                &[
                    "cached_tokens",
                    "cache_read_tokens",
                    "cache_read_input_tokens",
                ],
            )
        }),
        get_u64_any_prefer_nonzero(
            u,
            &[
                "prompt_cache_hit_tokens",
                "cache_read_input_tokens",
                "cache_read_tokens",
                "cached_tokens",
                "num_cached_tokens",
            ],
        ),
    ]);
    let cache_write_tokens = pick_u64_prefer_nonzero([
        u.get("prompt_tokens_details").and_then(|d| {
            get_u64_any_prefer_nonzero(
                d,
                &[
                    "cache_write_tokens",
                    "cache_creation_tokens",
                    "cache_creation_input_tokens",
                ],
            )
        }),
        u.get("input_tokens_details").and_then(|d| {
            get_u64_any_prefer_nonzero(
                d,
                &[
                    "cache_write_tokens",
                    "cache_creation_tokens",
                    "cache_creation_input_tokens",
                ],
            )
        }),
        get_u64_any_prefer_nonzero(
            u,
            &[
                "cache_creation_input_tokens",
                "cache_write_input_tokens",
                "cache_write_tokens",
                "cache_creation_tokens",
            ],
        ),
        sum_cache_creation_object(u),
    ]);

    // 兼容 Anthropic 风格“未含缓存的 prompt_tokens”：仅当 prompt_tokens >= cr + cw 时按总 Prompt 口径扣除缓存
    let total_prompt_includes_cache = if cached_tokens.is_some() || cache_write_tokens.is_some() {
        prompt_tokens
            >= cached_tokens
                .unwrap_or(0)
                .saturating_add(cache_write_tokens.unwrap_or(0))
    } else {
        true
    };

    let reasoning_tokens = u
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64)
        .or_else(|| u.get("reasoning_tokens").and_then(Value::as_u64));

    if prompt_tokens == 0
        && output_tokens == 0
        && total_tokens.is_none()
        && cached_tokens.is_none()
        && cache_write_tokens.is_none()
        && reasoning_tokens.is_none()
    {
        return None;
    }
    Some(RawChatUsage {
        prompt_tokens,
        output_tokens,
        total_tokens,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
        total_prompt_includes_cache,
    })
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(raw) = parse_usage_raw(v) else {
        return CanonicalUsage::default();
    };
    if raw.total_prompt_includes_cache {
        CanonicalUsage::from_total_prompt(
            raw.prompt_tokens,
            raw.output_tokens,
            raw.total_tokens,
            raw.cached_tokens,
            raw.cache_write_tokens,
            raw.reasoning_tokens,
        )
    } else {
        CanonicalUsage {
            input_tokens: raw.prompt_tokens,
            output_tokens: raw.output_tokens,
            total_tokens: raw.total_tokens,
            cached_tokens: raw.cached_tokens,
            cache_write_tokens: raw.cache_write_tokens,
            reasoning_tokens: raw.reasoning_tokens,
            web_search_requests: None,
        }
    }
}

pub(super) fn encode_usage(u: CanonicalUsage) -> Value {
    let mut obj = json!({
        "prompt_tokens": u.prompt_tokens(),
        "completion_tokens": u.output_tokens,
        "total_tokens": u.total(),
    });
    if u.cached_tokens.is_some() || u.cache_write_tokens.is_some() {
        let mut details = Map::new();
        if let Some(c) = u.cached_tokens {
            details.insert("cached_tokens".into(), json!(c));
        }
        if let Some(w) = u.cache_write_tokens {
            details.insert("cache_write_tokens".into(), json!(w));
        }
        obj["prompt_tokens_details"] = Value::Object(details);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["completion_tokens_details"] = json!({"reasoning_tokens": r});
    }
    obj
}
