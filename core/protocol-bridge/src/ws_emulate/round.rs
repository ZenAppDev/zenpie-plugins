//! 模拟联网搜索单轮上游响应解析与多协议对话历史追加。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::codecs::{self, SseParser, StreamDecoder};
use crate::ir::{
    CanonicalPart, CanonicalStreamEvent, CanonicalUsage, FinishReason, LossyMode, ProtocolKind,
    RequestMeta, WarningSink,
};
use crate::web_search::CanonicalSearchHit;
use crate::ws_emulate::emitter::{EmulatedClientEmitter, RoundParsed, RoundToolCall, RoundUsage};

const MAX_HIT_SNIPPET_BYTES: usize = 512;

fn clip_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    out.push('…');
    out
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = serde_json::Map::with_capacity(pairs.len());
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

/// 格式化单轮搜索结果为返回给替身工具的文本摘要。
#[inline(never)]
pub fn format_hits_for_model(hits: &[CanonicalSearchHit], error: Option<&str>) -> String {
    if let Some(err) = error {
        return obj(vec![("error", Value::String(err.into()))]).to_string();
    }
    let formatted: Vec<Value> = hits
        .iter()
        .map(|h| {
            obj(vec![
                ("title", Value::String(h.title.clone())),
                ("url", Value::String(h.url.clone())),
                (
                    "snippet",
                    Value::String(clip_bytes(&h.snippet, MAX_HIT_SNIPPET_BYTES)),
                ),
            ])
        })
        .collect();
    serde_json::to_string(&formatted).unwrap_or_else(|_| "[]".into())
}

/// 将一轮 `standin_calls` + 搜索结果追加回目标协议下一轮请求体的历史字段中。
#[inline(never)]
pub fn append_target_round_exchange(
    target_protocol: ProtocolKind,
    req: &mut Value,
    parsed: &RoundParsed,
    results: &[(String, String, bool)],
) {
    let Some(map) = req.as_object_mut() else {
        return;
    };
    fn non_empty_args(raw: &str) -> &str {
        if raw.trim().is_empty() { "{}" } else { raw }
    }
    let parse_args_obj = |raw: &str| -> Value {
        serde_json::from_str(raw)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Default::default()))
    };
    match target_protocol {
        ProtocolKind::Anthropic => {
            let Some(msgs) = map.get_mut("messages").and_then(Value::as_array_mut) else {
                return;
            };
            let mut asst_blocks = Vec::new();
            if let Some(sig) = parsed
                .thinking_signature
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                asst_blocks.push(obj(vec![
                    ("type", Value::String("thinking".into())),
                    ("thinking", Value::String(parsed.thinking.clone())),
                    ("signature", Value::String(sig.into())),
                ]));
            }
            if !parsed.text.is_empty() {
                asst_blocks.push(obj(vec![
                    ("type", Value::String("text".into())),
                    ("text", Value::String(parsed.text.clone())),
                ]));
            }
            for tc in &parsed.standin_calls {
                asst_blocks.push(obj(vec![
                    ("type", Value::String("tool_use".into())),
                    ("id", Value::String(tc.id.clone())),
                    ("name", Value::String(tc.name.clone())),
                    ("input", parse_args_obj(&tc.args_raw)),
                ]));
            }
            msgs.push(obj(vec![
                ("role", Value::String("assistant".into())),
                ("content", Value::Array(asst_blocks)),
            ]));
            let res_blocks: Vec<Value> = results
                .iter()
                .map(|(cid, content, is_err)| {
                    let mut pairs = vec![
                        ("type", Value::String("tool_result".into())),
                        ("tool_use_id", Value::String(cid.clone())),
                        ("content", Value::String(content.clone())),
                    ];
                    if *is_err {
                        pairs.push(("is_error", Value::Bool(true)));
                    }
                    obj(pairs)
                })
                .collect();
            msgs.push(obj(vec![
                ("role", Value::String("user".into())),
                ("content", Value::Array(res_blocks)),
            ]));
        }
        ProtocolKind::OpenAiResponses => {
            if let Some(Value::String(s)) = map.get("input").cloned() {
                map.insert(
                    "input".into(),
                    Value::Array(vec![obj(vec![
                        ("type", Value::String("message".into())),
                        ("role", Value::String("user".into())),
                        (
                            "content",
                            Value::Array(vec![obj(vec![
                                ("type", Value::String("input_text".into())),
                                ("text", Value::String(s)),
                            ])]),
                        ),
                    ])]),
                );
            }
            let Some(items) = map.get_mut("input").and_then(Value::as_array_mut) else {
                return;
            };
            if !parsed.text.is_empty() {
                items.push(obj(vec![
                    ("type", Value::String("message".into())),
                    ("role", Value::String("assistant".into())),
                    (
                        "content",
                        Value::Array(vec![obj(vec![
                            ("type", Value::String("output_text".into())),
                            ("text", Value::String(parsed.text.clone())),
                        ])]),
                    ),
                ]));
            }
            for tc in &parsed.standin_calls {
                items.push(obj(vec![
                    ("type", Value::String("function_call".into())),
                    ("call_id", Value::String(tc.id.clone())),
                    ("name", Value::String(tc.name.clone())),
                    (
                        "arguments",
                        Value::String(non_empty_args(&tc.args_raw).into()),
                    ),
                ]));
            }
            for (cid, content, _) in results {
                items.push(obj(vec![
                    ("type", Value::String("function_call_output".into())),
                    ("call_id", Value::String(cid.clone())),
                    ("output", Value::String(content.clone())),
                ]));
            }
        }
        ProtocolKind::OpenAiChat => {
            let Some(msgs) = map.get_mut("messages").and_then(Value::as_array_mut) else {
                return;
            };
            let tcs: Vec<Value> = parsed
                .standin_calls
                .iter()
                .map(|tc| {
                    obj(vec![
                        ("id", Value::String(tc.id.clone())),
                        ("type", Value::String("function".into())),
                        (
                            "function",
                            obj(vec![
                                ("name", Value::String(tc.name.clone())),
                                (
                                    "arguments",
                                    Value::String(non_empty_args(&tc.args_raw).into()),
                                ),
                            ]),
                        ),
                    ])
                })
                .collect();
            let mut pairs = vec![
                ("role", Value::String("assistant".into())),
                (
                    "content",
                    if parsed.text.is_empty() {
                        Value::Null
                    } else {
                        Value::String(parsed.text.clone())
                    },
                ),
                ("tool_calls", Value::Array(tcs)),
            ];
            if !parsed.thinking.is_empty() {
                pairs.push(("reasoning_content", Value::String(parsed.thinking.clone())));
            }
            msgs.push(obj(pairs));
            for (cid, content, _) in results {
                msgs.push(obj(vec![
                    ("role", Value::String("tool".into())),
                    ("tool_call_id", Value::String(cid.clone())),
                    ("content", Value::String(content.clone())),
                ]));
            }
        }
        ProtocolKind::Gemini => {
            let Some(contents) = map.get_mut("contents").and_then(Value::as_array_mut) else {
                return;
            };
            let mut mparts = Vec::new();
            if !parsed.text.is_empty() {
                mparts.push(obj(vec![("text", Value::String(parsed.text.clone()))]));
            }
            for tc in &parsed.standin_calls {
                let mut fc_pairs = vec![
                    ("name", Value::String(tc.name.clone())),
                    ("args", parse_args_obj(&tc.args_raw)),
                ];
                if !tc.id.is_empty() {
                    fc_pairs.push(("id", Value::String(tc.id.clone())));
                }
                let mut part_pairs = vec![("functionCall", obj(fc_pairs))];
                if let Some(sig) = tc.thought_signature.as_deref().filter(|s| !s.is_empty()) {
                    part_pairs.push(("thoughtSignature", Value::String(sig.into())));
                }
                mparts.push(obj(part_pairs));
            }
            contents.push(obj(vec![
                ("role", Value::String("model".into())),
                ("parts", Value::Array(mparts)),
            ]));
            let mut uparts = Vec::new();
            for (idx, (cid, content, is_err)) in results.iter().enumerate() {
                let matched_name = parsed
                    .standin_calls
                    .iter()
                    .find(|tc| !cid.is_empty() && tc.id == *cid)
                    .or_else(|| parsed.standin_calls.get(idx))
                    .map(|tc| tc.name.as_str())
                    .unwrap_or("web_search");
                let resp = if *is_err {
                    obj(vec![("error", Value::String(content.clone()))])
                } else {
                    obj(vec![("output", Value::String(content.clone()))])
                };
                let mut fr_pairs = vec![
                    ("name", Value::String(matched_name.into())),
                    ("response", resp),
                ];
                if !cid.is_empty() {
                    fr_pairs.push(("id", Value::String(cid.clone())));
                }
                uparts.push(obj(vec![("functionResponse", obj(fr_pairs))]));
            }
            contents.push(obj(vec![
                ("role", Value::String("user".into())),
                ("parts", Value::Array(uparts)),
            ]));
        }
    }
}

fn fold_canonical_usage(dst: &mut RoundUsage, src: &CanonicalUsage) {
    dst.input_tokens = dst.input_tokens.max(src.input_tokens);
    dst.output_tokens = dst.output_tokens.max(src.output_tokens);
    if let Some(c) = src.cached_tokens {
        dst.cache_read_tokens = dst.cache_read_tokens.max(c);
    }
    if let Some(w) = src.cache_write_tokens {
        dst.cache_write_tokens = dst.cache_write_tokens.max(w);
    }
    if let Some(r) = src.reasoning_tokens {
        dst.reasoning_tokens = dst.reasoning_tokens.max(r);
    }
}

fn finish_reason_label(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Length => "length",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::ContentFilter => "content_filter",
        FinishReason::Stop | FinishReason::Other => "stop",
    }
}

/// 复用 `StreamDecoder` 与 `codecs::decode_response` 解析单轮上游原始 SSE/JSON 负载，
/// 即时向 `emitter` 吐出客户端增量帧并分离替身与客户端工具调用。
#[inline(never)]
pub fn parse_round_payload(
    target_protocol: ProtocolKind,
    raw: &[u8],
    standin_name: &str,
    emitter: &mut EmulatedClientEmitter,
    out_frames: &mut Vec<String>,
) -> RoundParsed {
    let is_sse = crate::response_pipeline::raw_looks_like_sse(raw);
    let mut parsed = RoundParsed::default();
    let mut tools: BTreeMap<usize, RoundToolCall> = BTreeMap::new();

    if is_sse {
        let mut parser = SseParser::default();
        let mut decoder = StreamDecoder::new(target_protocol);
        let mut frames = parser.push(raw);
        frames.extend(parser.finish());
        let mut events = Vec::new();
        for frame in frames {
            events.extend(decoder.decode_frame(&frame));
        }
        events.extend(decoder.finish());
        for ev in events {
            match ev {
                CanonicalStreamEvent::ThinkingDelta(t) => {
                    parsed.thinking.push_str(&t);
                    emitter.push_thinking(&t, out_frames);
                }
                CanonicalStreamEvent::ThinkingSignatureDelta { signature, .. } => {
                    parsed
                        .thinking_signature
                        .get_or_insert_with(String::new)
                        .push_str(&signature);
                }
                CanonicalStreamEvent::TextDelta(t) => {
                    parsed.text.push_str(&t);
                    emitter.push_text(&t, out_frames);
                }
                CanonicalStreamEvent::ToolCallStart {
                    index,
                    id,
                    name,
                    thought_signature,
                } => {
                    tools.insert(
                        index,
                        RoundToolCall {
                            id,
                            name,
                            args_raw: String::new(),
                            thought_signature,
                        },
                    );
                }
                CanonicalStreamEvent::ToolCallArgsDelta {
                    index,
                    arguments_delta,
                } => {
                    if let Some(tc) = tools.get_mut(&index) {
                        tc.args_raw.push_str(&arguments_delta);
                    }
                }
                CanonicalStreamEvent::Usage(u) => fold_canonical_usage(&mut parsed.usage, &u),
                CanonicalStreamEvent::Finish { reason, usage } => {
                    parsed.finish_reason = finish_reason_label(reason).to_string();
                    if let Some(u) = usage {
                        fold_canonical_usage(&mut parsed.usage, &u);
                    }
                }
                _ => {}
            }
        }
    } else if let Ok(v) = serde_json::from_slice::<Value>(raw) {
        let items: Vec<Value> = match v {
            Value::Array(arr) => arr,
            other => vec![other],
        };
        let meta = RequestMeta::default();
        let mut warnings = WarningSink::new(LossyMode::BestEffort);
        let mut next_idx = 0usize;
        for item in &items {
            if let Ok(resp) = codecs::decode_response(target_protocol, item, &meta, &mut warnings) {
                fold_canonical_usage(&mut parsed.usage, &resp.usage);
                parsed.finish_reason = finish_reason_label(resp.finish_reason).to_string();
                for part in resp.parts {
                    match part {
                        CanonicalPart::Thinking {
                            text, signature, ..
                        } => {
                            parsed.thinking.push_str(&text);
                            emitter.push_thinking(&text, out_frames);
                            if let Some(sig) = signature
                                && !sig.is_empty()
                            {
                                parsed.thinking_signature = Some(sig);
                            }
                        }
                        CanonicalPart::Text(t) => {
                            parsed.text.push_str(&t);
                            emitter.push_text(&t, out_frames);
                        }
                        CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            thought_signature,
                        } => {
                            let idx = next_idx;
                            next_idx += 1;
                            tools.insert(
                                idx,
                                RoundToolCall {
                                    id,
                                    name,
                                    args_raw: arguments.to_string(),
                                    thought_signature,
                                },
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    for (_, tc) in tools {
        if tc.name == standin_name {
            parsed.standin_calls.push(tc);
        } else {
            parsed.client_calls.push(tc);
        }
    }
    parsed
}
