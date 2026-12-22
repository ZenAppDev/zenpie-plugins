use super::decode_gemini_func_name;
use super::schema::normalize_gemini_schema;
use crate::ir::{
    CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponseFormat, CanonicalThinking,
    CanonicalTool, CanonicalToolChoice, CanonicalWebSearch, FileSource, ImageSource, ProtocolKind,
    Role, WarningSink, WebSearchQuirks, get_non_empty_str_val, is_foreign_signature_envelope,
    parse_arguments_object, unwrap_foreign_signature,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use zenpie_plugin::PluginError;

pub fn decode_request(
    body: &Value,
    fallback_model: &str,
    fallback_stream: bool,
    warnings: &mut WarningSink,
) -> Result<CanonicalRequest, PluginError> {
    let obj = body
        .as_object()
        .ok_or_else(|| PluginError::invalid_input("gemini request must be a JSON object"))?;

    for key in ["safetySettings", "cachedContent"] {
        if obj.get(key).is_some() {
            warnings.warn_or_reject(
                &format!("dropped:{key}"),
                &format!("gemini `{key}` cannot be mapped losslessly"),
            )?;
        }
    }

    let mut system = Vec::new();
    if let Some(si) = obj
        .get("systemInstruction")
        .or_else(|| obj.get("system_instruction"))
    {
        if let Some(s) = si.as_str()
            && !s.is_empty()
        {
            system.push(s.to_string());
        } else if let Some(parts) = si.get("parts").and_then(Value::as_array) {
            let joined: Vec<&str> = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .collect();
            if !joined.is_empty() {
                system.push(joined.join("\n"));
            }
        }
    }

    let mut messages = Vec::new();
    let mut call_seq = 0usize;
    // FIFO 队列按函数名匹配无 id 的并行 functionResponse（防止同名并行调用 ID 碰撞）
    let mut open_calls_by_name: BTreeMap<String, VecDeque<String>> = BTreeMap::new();

    if let Some(contents) = obj.get("contents").and_then(Value::as_array) {
        for c in contents {
            let role_str = c.get("role").and_then(Value::as_str).unwrap_or("user");
            let base_role = if role_str == "model" || role_str == "assistant" {
                Role::Assistant
            } else {
                Role::User
            };
            let mut cur_role = base_role;
            let mut cur_parts: Vec<CanonicalPart> = Vec::new();
            let mut in_response_turn = false;

            let flush_turn = |messages: &mut Vec<CanonicalMessage>,
                              cur_role: &mut Role,
                              cur_parts: &mut Vec<CanonicalPart>,
                              target_role: Role| {
                if *cur_role != target_role {
                    if !cur_parts.is_empty() {
                        messages.push(CanonicalMessage {
                            role: *cur_role,
                            parts: std::mem::take(cur_parts),
                        });
                    }
                    *cur_role = target_role;
                }
            };

            if let Some(arr) = c.get("parts").and_then(Value::as_array) {
                for p in arr {
                    let is_thought = p.get("thought").and_then(Value::as_bool).unwrap_or(false);
                    let raw_sig = p
                        .get("thoughtSignature")
                        .or_else(|| p.get("thought_signature"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    let (sig_proto, decoded_sig) = match raw_sig {
                        Some(sig) => {
                            if let Some((proto, decoded)) = unwrap_foreign_signature(sig) {
                                (Some(proto), Some(decoded))
                            } else if is_foreign_signature_envelope(sig) {
                                (None, None)
                            } else {
                                (Some(ProtocolKind::Gemini), Some(sig.to_string()))
                            }
                        }
                        None => (None, None),
                    };

                    if let Some(fr) = p
                        .get("functionResponse")
                        .or_else(|| p.get("function_response"))
                    {
                        in_response_turn = true;
                        flush_turn(&mut messages, &mut cur_role, &mut cur_parts, Role::User);
                        let raw_name = fr.get("name").and_then(Value::as_str).unwrap_or_default();
                        let name = decode_gemini_func_name(raw_name);
                        let call_id = if let Some(explicit_id) = fr
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            if let Some(q) = open_calls_by_name.get_mut(&name) {
                                q.retain(|x| x != explicit_id);
                            }
                            explicit_id.to_string()
                        } else if let Some(q) = open_calls_by_name.get_mut(&name)
                            && let Some(fifo_id) = q.pop_front()
                        {
                            fifo_id
                        } else {
                            call_seq += 1;
                            format!("call_gemini_{call_seq}")
                        };
                        let (mut content, is_error) =
                            decode_function_response_body(fr.get("response"));
                        let (images, extra_files) =
                            decode_function_response_parts(fr.get("parts"), &mut content);
                        cur_parts.push(CanonicalPart::ToolResult {
                            call_id,
                            name: (!name.is_empty()).then_some(name),
                            content,
                            images,
                            is_error,
                        });
                        for f in extra_files {
                            cur_parts.push(CanonicalPart::File(f));
                        }
                    } else if let Some(fc) =
                        p.get("functionCall").or_else(|| p.get("function_call"))
                    {
                        in_response_turn = false;
                        flush_turn(
                            &mut messages,
                            &mut cur_role,
                            &mut cur_parts,
                            Role::Assistant,
                        );
                        let raw_name = fc.get("name").and_then(Value::as_str).unwrap_or_default();
                        let name = decode_gemini_func_name(raw_name);
                        let id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| {
                                call_seq += 1;
                                format!("call_gemini_{call_seq}")
                            });
                        open_calls_by_name
                            .entry(name.clone())
                            .or_default()
                            .push_back(id.clone());
                        let arguments =
                            parse_arguments_object(fc.get("args").unwrap_or(&Value::Null));
                        let fc_thought_sig = if sig_proto == Some(ProtocolKind::Gemini) {
                            decoded_sig
                        } else {
                            if let (Some(proto), Some(sig)) = (sig_proto, decoded_sig) {
                                cur_parts.push(CanonicalPart::Thinking {
                                    text: String::new(),
                                    signature_protocol: Some(proto),
                                    signature: Some(sig),
                                    sealed: None,
                                });
                            }
                            None
                        };
                        cur_parts.push(CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            thought_signature: fc_thought_sig,
                        });
                    } else {
                        let target_role = if in_response_turn {
                            Role::User
                        } else {
                            base_role
                        };
                        flush_turn(&mut messages, &mut cur_role, &mut cur_parts, target_role);

                        if let Some(text) = p.get("text").and_then(Value::as_str) {
                            if is_thought {
                                cur_parts.push(CanonicalPart::Thinking {
                                    text: text.to_string(),
                                    signature_protocol: sig_proto,
                                    signature: decoded_sig,
                                    sealed: None,
                                });
                            } else {
                                if !text.is_empty() {
                                    cur_parts.push(CanonicalPart::Text(text.to_string()));
                                }
                                if let (Some(proto), Some(sig)) = (sig_proto, decoded_sig) {
                                    cur_parts.push(CanonicalPart::Thinking {
                                        text: String::new(),
                                        signature: Some(sig),
                                        signature_protocol: Some(proto),
                                        sealed: None,
                                    });
                                }
                            }
                        } else if is_thought
                            && let (Some(proto), Some(sig)) = (sig_proto, decoded_sig)
                        {
                            cur_parts.push(CanonicalPart::Thinking {
                                text: String::new(),
                                signature: Some(sig),
                                signature_protocol: Some(proto),
                                sealed: None,
                            });
                        } else if let Some(inline) =
                            p.get("inlineData").or_else(|| p.get("inline_data"))
                        {
                            let media_type = inline
                                .get("mimeType")
                                .or_else(|| inline.get("mime_type"))
                                .and_then(Value::as_str)
                                .unwrap_or("application/octet-stream")
                                .to_string();
                            let data = inline
                                .get("data")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            if !data.is_empty() {
                                if media_type.to_ascii_lowercase().starts_with("image/") {
                                    cur_parts.push(CanonicalPart::Image(ImageSource::Base64 {
                                        media_type,
                                        data,
                                    }));
                                } else {
                                    cur_parts.push(CanonicalPart::File(FileSource::Base64 {
                                        media_type,
                                        data,
                                        filename: None,
                                    }));
                                }
                            }
                        } else if let Some(fd) = p.get("fileData").or_else(|| p.get("file_data"))
                            && let Some(uri) = fd
                                .get("fileUri")
                                .or_else(|| fd.get("file_uri"))
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                        {
                            let media_type = fd
                                .get("mimeType")
                                .or_else(|| fd.get("mime_type"))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            if media_type
                                .as_deref()
                                .is_some_and(|mt| mt.to_ascii_lowercase().starts_with("image/"))
                            {
                                cur_parts
                                    .push(CanonicalPart::Image(ImageSource::Url(uri.to_string())));
                            } else {
                                cur_parts.push(CanonicalPart::File(FileSource::Url {
                                    media_type,
                                    url: uri.to_string(),
                                    filename: None,
                                }));
                            }
                        }
                    }
                }
            }
            if !cur_parts.is_empty() {
                messages.push(CanonicalMessage {
                    role: cur_role,
                    parts: cur_parts,
                });
            }
        }
    }

    // 读取 toolConfig.functionCallingConfig.allowedFunctionNames（支持 ANY 与 VALIDATED）
    let mut allowed_names: Option<BTreeSet<String>> = None;
    let fcc = obj
        .get("toolConfig")
        .or_else(|| obj.get("tool_config"))
        .and_then(|tc| {
            tc.get("functionCallingConfig")
                .or_else(|| tc.get("function_calling_config"))
        });
    if let Some(fc) = fcc {
        let mode = fc
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("AUTO")
            .to_ascii_uppercase();
        if matches!(mode.as_str(), "ANY" | "VALIDATED")
            && let Some(arr) = fc
                .get("allowedFunctionNames")
                .or_else(|| fc.get("allowed_function_names"))
                .and_then(Value::as_array)
            && !arr.is_empty()
        {
            allowed_names = Some(
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(decode_gemini_func_name)
                    .collect(),
            );
        }
    }

    let mut tools = Vec::new();
    let mut web_search: Option<CanonicalWebSearch> = None;
    if let Some(arr) = obj.get("tools").and_then(Value::as_array) {
        for group in arr {
            if let Some(g_obj) = group.as_object() {
                for key in g_obj.keys() {
                    if key == "googleSearch" || key == "google_search" {
                        web_search = Some(CanonicalWebSearch {
                            raw_version: Some("google_search".into()),
                            ..CanonicalWebSearch::default()
                        });
                    } else if key != "functionDeclarations" && key != "function_declarations" {
                        warnings.warn_or_reject(
                            &format!("dropped:hosted_tool:{key}"),
                            &format!("gemini built-in tool `{key}` is not portable"),
                        )?;
                    }
                }
            }
            if let Some(decls) = group
                .get("functionDeclarations")
                .or_else(|| group.get("function_declarations"))
                .and_then(Value::as_array)
            {
                for d in decls {
                    let Some(raw_name) = d.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let name = decode_gemini_func_name(raw_name);
                    if let Some(ref allowed) = allowed_names
                        && !allowed.contains(&name)
                    {
                        continue;
                    }
                    let description = d
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let parameters = d
                        .get("parametersJsonSchema")
                        .or_else(|| d.get("parameters_json_schema"))
                        .cloned()
                        .or_else(|| d.get("parameters").map(normalize_gemini_schema))
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                    tools.push(CanonicalTool {
                        name,
                        description,
                        parameters,
                        strict: None,
                        responses_shape: None,
                    });
                }
            }
        }
    }

    let tool_choice = fcc.map(|fc| {
        let mode = fc
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("AUTO")
            .to_ascii_uppercase();
        match mode.as_str() {
            "NONE" => CanonicalToolChoice::None,
            "ANY" => {
                if let Some(ref allowed) = allowed_names
                    && allowed.len() == 1
                    && tools.len() == 1
                    && let Some(only) = allowed.iter().next()
                    && tools[0].name == *only
                {
                    CanonicalToolChoice::Named(only.clone())
                } else {
                    CanonicalToolChoice::Required
                }
            }
            _ => CanonicalToolChoice::Auto,
        }
    });

    let gen_cfg = obj
        .get("generationConfig")
        .or_else(|| obj.get("generation_config"));
    let max_tokens = gen_cfg
        .and_then(|g| {
            g.get("maxOutputTokens")
                .or_else(|| g.get("max_output_tokens"))
        })
        .and_then(Value::as_u64);
    let temperature = gen_cfg
        .and_then(|g| g.get("temperature"))
        .and_then(Value::as_f64);
    let top_p = gen_cfg
        .and_then(|g| g.get("topP").or_else(|| g.get("top_p")))
        .and_then(Value::as_f64);
    let top_k = gen_cfg
        .and_then(|g| g.get("topK").or_else(|| g.get("top_k")))
        .and_then(Value::as_u64);
    let stop = gen_cfg
        .and_then(|g| g.get("stopSequences").or_else(|| g.get("stop_sequences")))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let thinking = gen_cfg
        .and_then(|g| g.get("thinkingConfig").or_else(|| g.get("thinking_config")))
        .map(|tc| {
            let raw_level = get_non_empty_str_val(tc, &["thinkingLevel", "thinking_level"]);
            let level_is_off = raw_level.is_some_and(|l| l.trim().eq_ignore_ascii_case("none"));
            let level = raw_level.and_then(CanonicalThinking::normalize_effort);
            let raw_budget = tc
                .get("thinkingBudget")
                .or_else(|| tc.get("thinking_budget"))
                .and_then(Value::as_i64);
            let include = tc
                .get("includeThoughts")
                .or_else(|| tc.get("include_thoughts"))
                .and_then(Value::as_bool);
            if include == Some(false) || level_is_off {
                return CanonicalThinking {
                    enabled: false,
                    budget_tokens: raw_budget.filter(|&b| b >= 0).map(|b| b as u64).or(Some(0)),
                    effort: None,
                };
            }
            match (level, raw_budget) {
                (Some(lv), _) => CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some(lv),
                },
                (None, Some(0)) => CanonicalThinking {
                    enabled: false,
                    budget_tokens: Some(0),
                    effort: None,
                },
                (None, Some(b)) if b < 0 => CanonicalThinking {
                    enabled: true,
                    budget_tokens: None,
                    effort: Some("medium".into()),
                },
                (None, Some(b)) => {
                    let bu = b as u64;
                    CanonicalThinking {
                        enabled: true,
                        budget_tokens: Some(bu),
                        effort: Some(CanonicalThinking::effort_for_budget(bu).into()),
                    }
                }
                (None, None) => CanonicalThinking {
                    enabled: include.unwrap_or(true),
                    budget_tokens: None,
                    effort: None,
                },
            }
        });

    let response_format = gen_cfg.and_then(|g| {
        let mime = g
            .get("responseMimeType")
            .or_else(|| g.get("response_mime_type"))
            .and_then(Value::as_str);
        let schema = g
            .get("responseJsonSchema")
            .or_else(|| g.get("response_json_schema"))
            .cloned()
            .or_else(|| {
                g.get("responseSchema")
                    .or_else(|| g.get("response_schema"))
                    .map(normalize_gemini_schema)
            });
        match (mime, schema) {
            (_, Some(s)) => Some(CanonicalResponseFormat::JsonSchema {
                name: "output".into(),
                schema: s,
                strict: None,
            }),
            (Some(m), None) if m.starts_with("application/json") => {
                Some(CanonicalResponseFormat::JsonObject)
            }
            _ => None,
        }
    });

    Ok(CanonicalRequest {
        model: fallback_model.to_string(),
        system,
        messages,
        tools,
        tool_choice,
        parallel_tool_calls: None,
        stream: fallback_stream,
        max_tokens,
        temperature,
        top_p,
        top_k,
        stop,
        thinking,
        response_format,
        web_search,
        web_search_quirks: WebSearchQuirks::default(),
    })
}

pub(super) fn decode_function_response_body(val: Option<&Value>) -> (String, bool) {
    let Some(v) = val else {
        return (String::new(), false);
    };
    match v {
        Value::String(s) => (s.clone(), false),
        Value::Object(m) if m.len() == 1 => {
            if let Some(err) = m.get("error") {
                let s = err
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| err.to_string());
                return (s, true);
            }
            if let Some(out) = m.get("output").or_else(|| m.get("result")) {
                let s = out
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| out.to_string());
                return (s, false);
            }
            (v.to_string(), false)
        }
        Value::Null => (String::new(), false),
        other => (other.to_string(), false),
    }
}

fn decode_function_response_parts(
    val: Option<&Value>,
    content: &mut String,
) -> (Vec<ImageSource>, Vec<FileSource>) {
    let mut images = Vec::new();
    let mut files = Vec::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return (images, files);
    };
    for p in arr {
        if let Some(t) = p.get("text").and_then(Value::as_str)
            && !t.is_empty()
        {
            if !content.trim().is_empty() {
                content.push_str("\n\n");
            }
            content.push_str(t);
        } else if let Some(inline) = p.get("inlineData").or_else(|| p.get("inline_data")) {
            let media_type = inline
                .get("mimeType")
                .or_else(|| inline.get("mime_type"))
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream")
                .to_string();
            let data = inline
                .get("data")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !data.is_empty() {
                if media_type.to_ascii_lowercase().starts_with("image/") {
                    images.push(ImageSource::Base64 { media_type, data });
                } else {
                    files.push(FileSource::Base64 {
                        media_type,
                        data,
                        filename: None,
                    });
                }
            }
        } else if let Some(fd) = p.get("fileData").or_else(|| p.get("file_data"))
            && let Some(uri) = fd
                .get("fileUri")
                .or_else(|| fd.get("file_uri"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            let media_type = fd
                .get("mimeType")
                .or_else(|| fd.get("mime_type"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if media_type
                .as_deref()
                .is_some_and(|mt| mt.to_ascii_lowercase().starts_with("image/"))
            {
                images.push(ImageSource::Url(uri.to_string()));
            } else {
                files.push(FileSource::Url {
                    media_type,
                    url: uri.to_string(),
                    filename: None,
                });
            }
        }
    }
    (images, files)
}
