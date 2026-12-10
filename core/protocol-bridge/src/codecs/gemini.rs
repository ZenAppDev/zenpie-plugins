//! Google Gemini (`POST /v1beta/models/{model}:generateContent` / `:streamGenerateContent`) 编解码器与增量 SSE 状态机。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

use crate::codecs::{SseFrame, format_sse};
use crate::ir::{
    CanonicalError, CanonicalMessage, CanonicalPart, CanonicalRequest, CanonicalResponse,
    CanonicalResponseFormat, CanonicalSearchHit, CanonicalStreamEvent, CanonicalThinking,
    CanonicalTool, CanonicalToolChoice, CanonicalUsage, CanonicalWebSearch, FileSource,
    FinishReason, GEMINI_SKIP_THOUGHT_SIGNATURE, INTERRUPTED_TOOL_NOTE, ImageSource,
    PromptUsageTracker, ProtocolKind, RequestMeta, Role, WarningSink, WebSearchQuirks,
    arguments_to_string, ensure_object_root_schema, get_non_empty_str_val, get_u64_any,
    parse_arguments_object,
};

const GEMINI_NAME_LEAD: &str = "_x_";

/// 解析 Gemini 主版本号（如 `gemini-3.5-flash` -> 3、`gemini-4-pro` -> 4、`gemini-2.5-pro` -> 2）。
fn gemini_generation(model: &str) -> u32 {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.strip_prefix("models/").unwrap_or(&lower);
    let Some(pos) = bare.find("gemini-") else {
        return 0;
    };
    let rest = &bare[pos + "gemini-".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(0)
}

fn is_gemini_2_5_pro(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let bare = lower.strip_prefix("models/").unwrap_or(&lower);
    bare.contains("gemini-2.5-pro")
}

/// 规范化并校验 Gemini `inlineData` 官方支持的图片 MIME（`image/jpg` 归一化为 `image/jpeg`）。
fn normalize_gemini_image_mime(media_type: &str) -> Option<&'static str> {
    let base = media_type
        .split(';')
        .next()
        .unwrap_or(media_type)
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/jpg" | "image/jpeg" => Some("image/jpeg"),
        "image/png" => Some("image/png"),
        "image/webp" => Some("image/webp"),
        "image/heic" => Some("image/heic"),
        "image/heif" => Some("image/heif"),
        _ => None,
    }
}

/// Gemini 函数名必须以字母或下划线开头；以数字/符号开头或自身以 `_x_` 开头时加 `_x_` 前缀，确保单射可逆。
fn gemini_func_name(name: &str) -> String {
    if name.starts_with(GEMINI_NAME_LEAD) {
        return format!("{GEMINI_NAME_LEAD}{name}");
    }
    if let Some(first) = name.bytes().next()
        && !(first.is_ascii_alphabetic() || first == b'_')
    {
        return format!("{GEMINI_NAME_LEAD}{name}");
    }
    name.to_string()
}

fn decode_gemini_func_name(name: &str) -> String {
    let stripped = name
        .strip_prefix("default_api:")
        .or_else(|| name.strip_prefix("default_api."))
        .unwrap_or(name);
    stripped
        .strip_prefix(GEMINI_NAME_LEAD)
        .unwrap_or(stripped)
        .to_string()
}

/// 为缺失 `id` 的 Gemini `functionCall` 生成跨回合不碰撞的确定性 ID。
fn synth_gemini_call_id(resp_id: &str, idx: usize) -> String {
    let tag: String = resp_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .rev()
        .take(12)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tag.is_empty() {
        format!("call_gemini_{idx}")
    } else {
        format!("call_g_{tag}_{idx}")
    }
}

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
                    let part_sig = p
                        .get("thoughtSignature")
                        .or_else(|| p.get("thought_signature"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);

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
                        cur_parts.push(CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                            thought_signature: part_sig,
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
                                    signature_protocol: part_sig
                                        .as_ref()
                                        .map(|_| ProtocolKind::Gemini),
                                    signature: part_sig,
                                    sealed: None,
                                });
                            } else {
                                if !text.is_empty() {
                                    cur_parts.push(CanonicalPart::Text(text.to_string()));
                                }
                                if let Some(sig) = part_sig {
                                    cur_parts.push(CanonicalPart::Thinking {
                                        text: String::new(),
                                        signature: Some(sig),
                                        signature_protocol: Some(ProtocolKind::Gemini),
                                        sealed: None,
                                    });
                                }
                            }
                        } else if is_thought && part_sig.is_some() {
                            cur_parts.push(CanonicalPart::Thinking {
                                text: String::new(),
                                signature: part_sig,
                                signature_protocol: Some(ProtocolKind::Gemini),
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
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if level_is_off {
                return CanonicalThinking {
                    enabled: false,
                    budget_tokens: Some(0),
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
                    // -1 表示由模型动态决定预算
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
                    enabled: include,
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

fn decode_function_response_body(val: Option<&Value>) -> (String, bool) {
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

/// 将 Gemini OpenAPI 风格 Schema 规范化为标准 JSON Schema（小写 `type`、`nullable` 转 `["T","null"]`、转 ProtoJSON 整数、剔除 `propertyOrdering`）。
fn normalize_gemini_schema(val: &Value) -> Value {
    match val {
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_gemini_schema).collect()),
        Value::Object(map) => {
            let mut out = Map::new();
            let is_nullable = map.get("nullable").and_then(Value::as_bool) == Some(true);
            for (k, v) in map {
                match k.as_str() {
                    "type" => match v {
                        Value::String(s) => {
                            let lower = s.to_ascii_lowercase();
                            if lower != "type_unspecified" {
                                out.insert(k.clone(), Value::String(lower));
                            }
                        }
                        Value::Array(ts) => {
                            let lower: Vec<Value> = ts
                                .iter()
                                .filter_map(|e| match e {
                                    Value::String(s) => {
                                        let l = s.to_ascii_lowercase();
                                        (l != "type_unspecified").then_some(Value::String(l))
                                    }
                                    other => Some(other.clone()),
                                })
                                .collect();
                            if !lower.is_empty() {
                                out.insert(k.clone(), Value::Array(lower));
                            }
                        }
                        other => {
                            out.insert(k.clone(), other.clone());
                        }
                    },
                    "nullable" | "propertyOrdering" | "example" => {}
                    "minItems" | "maxItems" | "minLength" | "maxLength" | "minProperties"
                    | "maxProperties" => {
                        if let Some(s) = v.as_str()
                            && let Ok(n) = s.parse::<u64>()
                        {
                            out.insert(k.clone(), json!(n));
                        } else {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                    "default" | "const" | "enum" | "examples" => {
                        out.insert(k.clone(), v.clone());
                    }
                    "properties" | "patternProperties" | "$defs" | "definitions" => {
                        if let Some(named) = v.as_object() {
                            let mut sub = Map::new();
                            for (prop_name, prop_schema) in named {
                                sub.insert(prop_name.clone(), normalize_gemini_schema(prop_schema));
                            }
                            out.insert(k.clone(), Value::Object(sub));
                        } else {
                            out.insert(k.clone(), v.clone());
                        }
                    }
                    _ => {
                        out.insert(k.clone(), normalize_gemini_schema(v));
                    }
                }
            }
            if is_nullable {
                match out.get("type").cloned() {
                    Some(Value::String(t)) if t != "null" => {
                        out.insert("type".into(), json!([t, "null"]));
                    }
                    Some(Value::Array(mut ts)) => {
                        if !ts.iter().any(|x| x.as_str() == Some("null")) {
                            ts.push(json!("null"));
                        }
                        out.insert("type".into(), Value::Array(ts));
                    }
                    None => {
                        for key in ["anyOf", "oneOf"] {
                            if let Some(Value::Array(alts)) = out.get_mut(key) {
                                if !alts
                                    .iter()
                                    .any(|a| a.get("type").and_then(Value::as_str) == Some("null"))
                                {
                                    alts.push(json!({"type": "null"}));
                                }
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// 将标准 JSON Schema 清洗为 Gemini 工具 `parameters` 兼容的 OpenAPI 子集（先展开 `$ref`、折叠 union、确保根 `object`）。
fn clean_tool_schema_for_gemini(schema: &Value) -> Value {
    let cleaned = clean_schema_for_gemini_inner(schema);
    ensure_object_root_schema(&cleaned)
}

/// 将标准 JSON Schema 清洗为 Gemini `responseSchema`（允许根为 `array` 等非对象类型）。
fn clean_response_schema_for_gemini(schema: &Value) -> Value {
    clean_schema_for_gemini_inner(schema)
}

fn clean_schema_for_gemini_inner(schema: &Value) -> Value {
    let mut defs = Map::new();
    for key in ["$defs", "definitions"] {
        if let Some(m) = schema.get(key).and_then(Value::as_object) {
            for (k, v) in m {
                defs.insert(k.clone(), v.clone());
            }
        }
    }
    let mut expanding = BTreeSet::new();
    clean_schema_node(schema, schema, &defs, &mut expanding, 0)
}

fn resolve_local_ref<'a>(
    ref_str: &str,
    root: &'a Value,
    defs: &'a Map<String, Value>,
) -> Option<&'a Value> {
    if ref_str == "#" {
        return Some(root);
    }
    if let Some(rest) = ref_str.strip_prefix("#/") {
        let mut cur = root;
        let mut ok = true;
        for seg in rest.split('/') {
            let unescaped = seg.replace("~1", "/").replace("~0", "~");
            match cur {
                Value::Object(m) => {
                    if let Some(next) = m.get(&unescaped) {
                        cur = next;
                    } else {
                        ok = false;
                        break;
                    }
                }
                Value::Array(arr) => {
                    if let Ok(idx) = unescaped.parse::<usize>()
                        && let Some(next) = arr.get(idx)
                    {
                        cur = next;
                    } else {
                        ok = false;
                        break;
                    }
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Some(cur);
        }
    }
    let tail = ref_str.rsplit('/').next().unwrap_or(ref_str);
    defs.get(tail)
}

fn merge_gemini_union_property(props: &mut Map<String, Value>, pk: &str, pv: &Value) {
    let Some(existing) = props.get_mut(pk) else {
        props.insert(pk.to_string(), pv.clone());
        return;
    };
    let existing_has_enum = existing.get("enum").and_then(Value::as_array).is_some();
    if !existing_has_enum {
        return;
    }
    if let Some(e2) = pv.get("enum").and_then(Value::as_array) {
        if let Some(e1) = existing.get_mut("enum").and_then(Value::as_array_mut) {
            for item in e2 {
                if !e1.contains(item) {
                    e1.push(item.clone());
                }
            }
        }
    } else if pv.get("type").and_then(Value::as_str) == Some("string")
        && let Some(obj) = existing.as_object_mut()
    {
        // 另一分支为无约束 string，展宽去掉 enum
        obj.remove("enum");
    }
}

fn clean_schema_node(
    node: &Value,
    root: &Value,
    defs: &Map<String, Value>,
    expanding: &mut BTreeSet<String>,
    depth: usize,
) -> Value {
    if depth > 24 {
        return json!({"type": "object"});
    }
    match node {
        Value::Bool(_) => json!({}),
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|e| clean_schema_node(e, root, defs, expanding, depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            if let Some(ref_str) = map.get("$ref").and_then(Value::as_str) {
                let mut res = if let Some(target) = resolve_local_ref(ref_str, root, defs) {
                    if !expanding.insert(ref_str.to_string()) {
                        let ty = target
                            .get("type")
                            .and_then(Value::as_str)
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "object".into());
                        // 打破无终止递归 $ref 环：标记为 nullable（或提供合法子项类型），
                        // 并带内部标记供父对象将其移出 required，满足 Gemini / Vertex AI 递归环校验。
                        if ty == "array" {
                            json!({"type": "array", "items": {"type": "object"}, "nullable": true, "__zenpie_cycle_broken": true})
                        } else {
                            json!({"type": ty, "nullable": true, "__zenpie_cycle_broken": true})
                        }
                    } else {
                        let v = clean_schema_node(target, root, defs, expanding, depth + 1);
                        expanding.remove(ref_str);
                        v
                    }
                } else {
                    json!({"type": "object"})
                };
                if let Some(rm) = res.as_object_mut() {
                    if let Some(desc) = map.get("description").and_then(Value::as_str)
                        && !rm.contains_key("description")
                    {
                        rm.insert("description".into(), json!(desc));
                    }
                    if map.get("nullable").and_then(Value::as_bool) == Some(true) {
                        rm.insert("nullable".into(), json!(true));
                    }
                }
                return res;
            }

            // allOf：先展开分支并汇总 properties + required，最后统一清洗（避免按单分支误删 required）
            if let Some(all) = map.get("allOf").and_then(Value::as_array) {
                let mut merged = Map::new();
                for (k, v) in map {
                    if k != "allOf" {
                        merged.insert(k.clone(), v.clone());
                    }
                }
                let mut props = merged
                    .get("properties")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let mut required: Vec<String> = merged
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                for branch in all {
                    // 先把分支的原始 required 收集起来，防止子分支本身无 properties 时被提前剪掉
                    if let Some(raw_req) = branch.get("required").and_then(Value::as_array) {
                        for r in raw_req.iter().filter_map(Value::as_str) {
                            if !required.iter().any(|x| x == r) {
                                required.push(r.to_string());
                            }
                        }
                    }
                    let cleaned = clean_schema_node(branch, root, defs, expanding, depth + 1);
                    if let Some(bm) = cleaned.as_object() {
                        if let Some(bp) = bm.get("properties").and_then(Value::as_object) {
                            for (pk, pv) in bp {
                                props.insert(pk.clone(), pv.clone());
                            }
                        }
                        if let Some(br) = bm.get("required").and_then(Value::as_array) {
                            for r in br.iter().filter_map(Value::as_str) {
                                if !required.iter().any(|x| x == r) {
                                    required.push(r.to_string());
                                }
                            }
                        }
                        for (bk, bv) in bm {
                            if bk != "properties" && bk != "required" {
                                merged.entry(bk.clone()).or_insert_with(|| bv.clone());
                            }
                        }
                    }
                }
                if !props.is_empty() {
                    merged.insert("properties".into(), Value::Object(props));
                }
                if !required.is_empty() {
                    merged.insert("required".into(), json!(required));
                }
                return clean_schema_node(&Value::Object(merged), root, defs, expanding, depth + 1);
            }

            // anyOf / oneOf 处理：
            // 1) 父节点自身已声明 properties（如互斥必填约束）时保留父节点属性并合并分支属性；
            // 2) 全为字符串 const/enum 时合并完整枚举；
            // 3) 多对象联合（如 discriminatedUnion）合并所有分支属性与公共 required；
            // 4) 其他标量/可空联合取首个非 null 分支 + nullable。
            for union_key in ["anyOf", "oneOf"] {
                if let Some(alts) = map.get(union_key).and_then(Value::as_array) {
                    let parent_has_props = map
                        .get("properties")
                        .and_then(Value::as_object)
                        .is_some_and(|p| !p.is_empty());
                    if parent_has_props {
                        let mut merged = Map::new();
                        for (k, v) in map {
                            if k != union_key {
                                merged.insert(k.clone(), v.clone());
                            }
                        }
                        let mut props = Map::new();
                        if let Some(pp) = merged.get("properties").and_then(Value::as_object) {
                            for (pk, pv) in pp {
                                props.insert(
                                    pk.clone(),
                                    clean_schema_node(pv, root, defs, expanding, depth + 1),
                                );
                            }
                        }
                        for a in alts {
                            if a.get("type").and_then(Value::as_str) == Some("null") {
                                merged.insert("nullable".into(), json!(true));
                                continue;
                            }
                            let cleaned = clean_schema_node(a, root, defs, expanding, depth + 1);
                            if let Some(bp) = cleaned.get("properties").and_then(Value::as_object) {
                                for (pk, pv) in bp {
                                    merge_gemini_union_property(&mut props, pk, pv);
                                }
                            }
                        }
                        merged.insert("properties".into(), Value::Object(props));
                        return clean_schema_node(
                            &Value::Object(merged),
                            root,
                            defs,
                            expanding,
                            depth + 1,
                        );
                    }

                    let mut nullable = false;
                    let mut non_null: Vec<&Value> = Vec::new();
                    for a in alts {
                        if a.get("type").and_then(Value::as_str) == Some("null") {
                            nullable = true;
                        } else if a.is_object() {
                            non_null.push(a);
                        }
                    }
                    let cleaned_branches: Vec<Value> = non_null
                        .iter()
                        .map(|b| clean_schema_node(b, root, defs, expanding, depth + 1))
                        .collect();
                    // 先展开 $ref 再检查纯字符串字面量联合（如 `{"anyOf":[{"$ref":"#/$defs/Status"},{"const":"custom"}]}`）
                    let mut literal_vals: Vec<Value> = Vec::new();
                    let all_str_literals = cleaned_branches.len() > 1
                        && cleaned_branches.iter().all(|cb| {
                            if cb.get("type").and_then(Value::as_str) != Some("string")
                                || cb.get("properties").is_some()
                            {
                                return false;
                            }
                            if let Some(es) = cb.get("enum").and_then(Value::as_array)
                                && !es.is_empty()
                                && es
                                    .iter()
                                    .all(|e| e.as_str().is_some_and(|s| !s.trim().is_empty()))
                            {
                                for e in es {
                                    if !literal_vals.contains(e) {
                                        literal_vals.push(e.clone());
                                    }
                                }
                                true
                            } else {
                                false
                            }
                        });
                    let mut out = if all_str_literals {
                        if cleaned_branches
                            .iter()
                            .any(|cb| cb.get("nullable") == Some(&json!(true)))
                        {
                            nullable = true;
                        }
                        let mut m = Map::new();
                        m.insert("type".into(), json!("string"));
                        m.insert("enum".into(), Value::Array(literal_vals));
                        m
                    } else if cleaned_branches.len() > 1 {
                        let all_objects = cleaned_branches.iter().all(|b| {
                            b.get("type").and_then(Value::as_str) == Some("object")
                                || b.get("properties").is_some_and(Value::is_object)
                        });
                        if all_objects {
                            let mut props = Map::new();
                            let mut common_req: Option<Vec<String>> = None;
                            for cb in &cleaned_branches {
                                if let Some(bp) = cb.get("properties").and_then(Value::as_object) {
                                    for (pk, pv) in bp {
                                        merge_gemini_union_property(&mut props, pk, pv);
                                    }
                                }
                                let br: Vec<String> = cb
                                    .get("required")
                                    .and_then(Value::as_array)
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(Value::as_str)
                                            .map(str::to_string)
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                common_req = Some(match common_req {
                                    None => br,
                                    Some(prev) => {
                                        prev.into_iter().filter(|x| br.contains(x)).collect()
                                    }
                                });
                            }
                            let mut m = Map::new();
                            m.insert("type".into(), json!("object"));
                            m.insert("properties".into(), Value::Object(props));
                            if let Some(cr) = common_req
                                && !cr.is_empty()
                            {
                                m.insert("required".into(), json!(cr));
                            }
                            m
                        } else {
                            cleaned_branches
                                .into_iter()
                                .next()
                                .and_then(|v| v.as_object().cloned())
                                .unwrap_or_default()
                        }
                    } else if let Some(first) = cleaned_branches.into_iter().next() {
                        first.as_object().cloned().unwrap_or_default()
                    } else {
                        Map::new()
                    };
                    if let Some(desc) = map.get("description").and_then(Value::as_str)
                        && !out.contains_key("description")
                    {
                        out.insert("description".into(), json!(desc));
                    }
                    if nullable {
                        out.insert("nullable".into(), json!(true));
                    }
                    if !out.contains_key("type") {
                        out.insert("type".into(), json!("string"));
                    }
                    return Value::Object(out);
                }
            }

            let mut cycle_broken_props: BTreeSet<String> = BTreeSet::new();
            let mut cycle_broken_items = false;
            let mut out = Map::new();
            for (k, v) in map {
                match k.as_str() {
                    "description" | "nullable" | "required" | "pattern" | "minimum" | "maximum"
                    | "minLength" | "maxLength" | "minItems" | "maxItems" | "minProperties"
                    | "maxProperties" | "propertyOrdering" => {
                        out.insert(k.clone(), v.clone());
                    }
                    "type" => match v {
                        Value::Array(ts) => {
                            let mut chosen: Option<String> = None;
                            for t in ts.iter().filter_map(Value::as_str) {
                                let lower = t.to_ascii_lowercase();
                                if lower == "null" {
                                    out.insert("nullable".into(), json!(true));
                                } else if chosen.is_none() && lower != "type_unspecified" {
                                    chosen = Some(lower);
                                }
                            }
                            if let Some(t) = chosen {
                                out.insert("type".into(), json!(t));
                            } else if out.get("nullable") == Some(&json!(true)) {
                                out.insert("type".into(), json!("string"));
                            }
                        }
                        Value::String(s) => {
                            let lower = s.to_ascii_lowercase();
                            if lower != "type_unspecified" {
                                out.insert("type".into(), json!(lower));
                            }
                        }
                        _ => {}
                    },
                    "properties" => {
                        if let Some(props) = v.as_object() {
                            let mut cleaned_props = Map::new();
                            for (pk, pv) in props {
                                if pk.is_empty() || pv == &Value::Bool(false) {
                                    continue;
                                }
                                let mut cp =
                                    clean_schema_node(pv, root, defs, expanding, depth + 1);
                                if let Some(cm) = cp.as_object_mut()
                                    && cm.remove("__zenpie_cycle_broken").is_some()
                                {
                                    cycle_broken_props.insert(pk.clone());
                                }
                                cleaned_props.insert(pk.clone(), cp);
                            }
                            out.insert("properties".into(), Value::Object(cleaned_props));
                        }
                    }
                    "items" => {
                        if v == &Value::Bool(false) {
                            out.insert("items".into(), json!({"type": "string"}));
                            out.entry("maxItems".to_string())
                                .or_insert_with(|| json!(0));
                        } else if let Some(arr) = v.as_array() {
                            let mut item = arr
                                .first()
                                .map(|f| clean_schema_node(f, root, defs, expanding, depth + 1))
                                .unwrap_or_else(|| json!({"type": "string"}));
                            if let Some(im) = item.as_object_mut()
                                && im.remove("__zenpie_cycle_broken").is_some()
                            {
                                cycle_broken_items = true;
                            }
                            out.insert("items".into(), item);
                        } else {
                            let mut item = clean_schema_node(v, root, defs, expanding, depth + 1);
                            if let Some(im) = item.as_object_mut()
                                && im.remove("__zenpie_cycle_broken").is_some()
                            {
                                cycle_broken_items = true;
                            }
                            out.insert("items".into(), item);
                        }
                    }
                    "enum" => {
                        // Gemini 仅支持非空字符串枚举；兼容 nullable enum `["a","b",null]`
                        if let Some(es) = v.as_array() {
                            let mut strs = Vec::new();
                            let mut all_valid = true;
                            for e in es {
                                if e.is_null() {
                                    out.insert("nullable".into(), json!(true));
                                } else if let Some(s) = e.as_str()
                                    && !s.trim().is_empty()
                                {
                                    strs.push(json!(s));
                                } else {
                                    all_valid = false;
                                    break;
                                }
                            }
                            if all_valid && !strs.is_empty() {
                                out.insert("enum".into(), Value::Array(strs));
                            }
                        }
                    }
                    "const" => {
                        if let Some(s) = v.as_str()
                            && !s.trim().is_empty()
                        {
                            out.insert("enum".into(), json!([s]));
                        }
                    }
                    _ => {}
                }
            }

            if !out.contains_key("type") {
                if out.contains_key("properties") {
                    out.insert("type".into(), json!("object"));
                } else if out.contains_key("items") {
                    out.insert("type".into(), json!("array"));
                } else if out.contains_key("enum") {
                    out.insert("type".into(), json!("string"));
                }
            }
            if out.get("type").and_then(Value::as_str) != Some("string") {
                out.remove("enum");
            }
            if out.get("type").and_then(Value::as_str) == Some("array")
                && !out.contains_key("items")
            {
                out.insert("items".into(), json!({"type": "string"}));
            }
            if cycle_broken_items {
                out.remove("minItems");
            }
            if let Some(ty) = out.get("type").and_then(Value::as_str).map(str::to_string) {
                if ty != "array" {
                    out.remove("items");
                    out.remove("minItems");
                    out.remove("maxItems");
                }
                if ty != "object" {
                    out.remove("properties");
                    out.remove("required");
                    out.remove("minProperties");
                    out.remove("maxProperties");
                    out.remove("propertyOrdering");
                }
            }
            if let Some(req_arr) = out.get("required").and_then(Value::as_array) {
                let props = out.get("properties").and_then(Value::as_object);
                let kept: Vec<Value> = req_arr
                    .iter()
                    .filter(|r| {
                        r.as_str().is_some_and(|name| {
                            !cycle_broken_props.contains(name)
                                && props.is_some_and(|p| p.contains_key(name))
                        })
                    })
                    .cloned()
                    .collect();
                if kept.is_empty() {
                    out.remove("required");
                } else {
                    out.insert("required".into(), Value::Array(kept));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn has_function_response(parts: &[Value]) -> bool {
    parts.iter().any(|p| p.get("functionResponse").is_some())
}

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    // 顺序扫描维护 call_id -> tool_name，避免后轮复用 ID 覆盖前轮工具名
    let mut id_to_name: BTreeMap<String, String> = BTreeMap::new();
    let mut contents: Vec<Value> = Vec::new();
    let mut answered_calls: BTreeSet<String> = BTreeSet::new();
    // 并行 ToolResult 中降级出的图片 URL 文本延后到整批 functionResponse 之后输出，避免拆裂同批回合
    let mut deferred_tool_notes: Vec<Value> = Vec::new();

    let push_content = |contents: &mut Vec<Value>, role_str: &str, parts: Vec<Value>| {
        if parts.is_empty() {
            return;
        }
        // 合并连续同角色回合；user 回合仅在「同为 functionResponse」或「同为普通消息」时合并，
        // 避免把 functionResponse 和用户文本混在同一个 user content 中触发 Gemini 400
        if let Some(last) = contents.last_mut()
            && last.get("role").and_then(Value::as_str) == Some(role_str)
            && let Some(prev_parts) = last.get_mut("parts").and_then(Value::as_array_mut)
            && (role_str != "user"
                || has_function_response(prev_parts) == has_function_response(&parts))
        {
            prev_parts.extend(parts);
            return;
        }
        contents.push(json!({"role": role_str, "parts": parts}));
    };

    for msg in &req.messages {
        let role_str = match msg.role {
            Role::Assistant => "model",
            Role::User | Role::Tool => "user",
        };
        if msg.role == Role::Assistant && !deferred_tool_notes.is_empty() {
            let notes = std::mem::take(&mut deferred_tool_notes);
            push_content(&mut contents, "user", notes);
        }
        let mut response_parts = Vec::new();
        let mut normal_parts = Vec::new();

        for p in &msg.parts {
            match p {
                CanonicalPart::Text(t) => {
                    if !t.is_empty() {
                        normal_parts.push(json!({"text": t}));
                    }
                }
                CanonicalPart::Image(src) => match src {
                    ImageSource::Base64 { media_type, data } => {
                        if let Some(norm_mime) = normalize_gemini_image_mime(media_type) {
                            normal_parts.push(json!({
                                "inlineData": {
                                    "mimeType": norm_mime,
                                    "data": data,
                                }
                            }));
                        } else {
                            warnings.warn_or_reject(
                                "dropped:unsupported_image_mime",
                                &format!(
                                    "gemini inlineData supports PNG, JPEG, WEBP, HEIC, and HEIF images only (got `{media_type}`)"
                                ),
                            )?;
                            normal_parts.push(
                                json!({"text": format!("[unsupported image: {media_type}]")}),
                            );
                        }
                    }
                    ImageSource::Url(u) => {
                        warnings.warn_or_reject(
                            "dropped:image_url",
                            "gemini inlineData cannot fetch arbitrary external HTTP image URLs",
                        )?;
                        normal_parts.push(json!({"text": format!("[image: {u}]")}));
                    }
                },
                CanonicalPart::File(src) => match src {
                    FileSource::Base64 {
                        media_type, data, ..
                    } => {
                        normal_parts.push(json!({
                            "inlineData": {
                                "mimeType": media_type,
                                "data": data,
                            }
                        }));
                    }
                    FileSource::Url {
                        media_type, url, ..
                    } => {
                        let is_gemini_file_uri = url.starts_with("gs://")
                            || url.contains("generativelanguage.googleapis.com");
                        if is_gemini_file_uri {
                            let mut fd = json!({
                                "fileUri": url,
                                "mimeType": media_type.as_deref().unwrap_or("application/pdf"),
                            });
                            if let Some(mt) = media_type {
                                fd["mimeType"] = json!(mt);
                            }
                            normal_parts.push(json!({"fileData": fd}));
                        } else {
                            warnings.warn_or_reject(
                                "degraded:file_attachment",
                                "gemini fileData requires a Gemini Files API or gs:// URI rather than cross-vendor file_id or external URL",
                            )?;
                            normal_parts.push(json!({"text": src.attachment_text()}));
                        }
                    }
                },
                CanonicalPart::Thinking {
                    text,
                    signature,
                    signature_protocol,
                    ..
                } => {
                    // Gemini 3 普通文本附带的 thoughtSignature 还原回前一个非 thought 文本块；
                    // 绝不将跨厂商历史 thinking 作为 thought:true 回传给 Gemini，防止 Google 校验签名拒收。
                    if *signature_protocol == Some(ProtocolKind::Gemini)
                        && let Some(sig) = signature.as_deref().filter(|s| !s.is_empty())
                    {
                        if text.is_empty()
                            && let Some(prev) = normal_parts.last_mut()
                            && prev.get("text").is_some()
                            && prev.get("thought").is_none()
                            && prev.get("thoughtSignature").is_none()
                        {
                            prev["thoughtSignature"] = json!(sig);
                        } else if !text.is_empty() {
                            normal_parts.push(json!({
                                "text": text,
                                "thought": true,
                                "thoughtSignature": sig,
                            }));
                        }
                    } else if signature.is_some() {
                        warnings.note("dropped:thinking.signature");
                    }
                }
                CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments,
                    thought_signature,
                } => {
                    if !id.is_empty() {
                        id_to_name.insert(id.clone(), name.clone());
                        answered_calls.remove(id);
                    }
                    let mut fc = json!({
                        "name": gemini_func_name(name),
                        "args": arguments,
                    });
                    if !id.is_empty() {
                        fc["id"] = json!(id);
                    }
                    let mut part = json!({ "functionCall": fc });
                    if let Some(sig) = thought_signature.as_deref().filter(|s| !s.is_empty()) {
                        part["thoughtSignature"] = json!(sig);
                    }
                    normal_parts.push(part);
                }
                CanonicalPart::ToolResult {
                    call_id,
                    name,
                    content,
                    images,
                    is_error,
                } => {
                    // 去重同一 call_id 的重复回答，防止 Gemini 400 (functionResponse count mismatch)
                    if !call_id.is_empty() && !answered_calls.insert(call_id.clone()) {
                        continue;
                    }
                    let fn_name = name
                        .clone()
                        .or_else(|| id_to_name.get(call_id).cloned())
                        .unwrap_or_else(|| "tool".into());
                    let resp_obj = if *is_error {
                        json!({"error": content})
                    } else {
                        serde_json::from_str::<Value>(content)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({"output": content}))
                    };
                    let mut fr = json!({
                        "name": gemini_func_name(&fn_name),
                        "response": resp_obj,
                    });
                    if !call_id.is_empty() {
                        fr["id"] = json!(call_id);
                    }
                    let mut fr_parts = Vec::new();
                    for im in images {
                        match im {
                            ImageSource::Base64 { media_type, data } => {
                                if let Some(norm_mime) = normalize_gemini_image_mime(media_type) {
                                    fr_parts.push(json!({
                                        "inlineData": {
                                            "mimeType": norm_mime,
                                            "data": data,
                                        }
                                    }));
                                } else {
                                    warnings.warn_or_reject(
                                        "dropped:unsupported_image_mime",
                                        &format!(
                                            "gemini inlineData supports PNG, JPEG, WEBP, HEIC, and HEIF images only (got `{media_type}`)"
                                        ),
                                    )?;
                                    deferred_tool_notes.push(json!({
                                        "text": format!("[unsupported image: {media_type}]")
                                    }));
                                }
                            }
                            ImageSource::Url(u) => {
                                warnings.warn_or_reject(
                                    "dropped:image_url",
                                    "gemini inlineData cannot fetch arbitrary external HTTP image URLs",
                                )?;
                                deferred_tool_notes.push(json!({"text": format!("[image: {u}]")}));
                            }
                        }
                    }
                    if !fr_parts.is_empty() {
                        fr["parts"] = Value::Array(fr_parts);
                    }
                    response_parts.push(json!({ "functionResponse": fr }));
                }
                CanonicalPart::WebSearch { .. } | CanonicalPart::Citation(_) => {}
            }
        }

        if role_str == "user" {
            push_content(&mut contents, "user", response_parts);
            if !normal_parts.is_empty() {
                if !deferred_tool_notes.is_empty() {
                    let mut combined = std::mem::take(&mut deferred_tool_notes);
                    combined.extend(normal_parts);
                    push_content(&mut contents, "user", combined);
                } else {
                    push_content(&mut contents, "user", normal_parts);
                }
            }
        } else {
            push_content(&mut contents, "model", normal_parts);
        }
    }
    if !deferred_tool_notes.is_empty() {
        push_content(&mut contents, "user", deferred_tool_notes);
    }

    // 合并后的每个 model 回合统一校验首个 functionCall 是否带 thoughtSignature；缺失时注入官方跳过标记
    for c in &mut contents {
        if c.get("role").and_then(Value::as_str) != Some("model") {
            continue;
        }
        if let Some(parts) = c.get_mut("parts").and_then(Value::as_array_mut)
            && let Some(first_fc) = parts.iter_mut().find(|p| p.get("functionCall").is_some())
        {
            let has_sig = first_fc
                .get("thoughtSignature")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if !has_sig {
                first_fc["thoughtSignature"] = json!(GEMINI_SKIP_THOUGHT_SIGNATURE);
            }
        }
    }

    // 修复未配对的 functionCall，并确保 contents 非空且不以 model 开头或结尾
    let mut contents = pair_function_turns(contents);
    if contents.is_empty() {
        contents.push(json!({"role": "user", "parts": [{"text": "."}]}));
    }
    if let Some(first) = contents.first()
        && first.get("role").and_then(Value::as_str) == Some("model")
    {
        contents.insert(
            0,
            json!({"role": "user", "parts": [{"text": "[Continuing from previous context...]"}]}),
        );
    }
    if let Some(last) = contents.last()
        && last.get("role").and_then(Value::as_str) == Some("model")
    {
        contents.push(json!({"role": "user", "parts": [{"text": "Continue."}]}));
    }

    let mut body = Map::new();
    body.insert("contents".into(), Value::Array(contents));
    if let Some(sys) = req.merged_system(warnings) {
        body.insert(
            "systemInstruction".into(),
            json!({"parts": [{"text": sys}]}),
        );
    }

    let mut gen_cfg = Map::new();
    if let Some(m) = req.max_tokens {
        gen_cfg.insert("maxOutputTokens".into(), json!(m));
    }
    if let Some(t) = req.temperature {
        gen_cfg.insert("temperature".into(), json!(t));
    }
    if let Some(p) = req.top_p {
        gen_cfg.insert("topP".into(), json!(p));
    }
    if let Some(k) = req.top_k {
        gen_cfg.insert("topK".into(), json!(k));
    }
    if !req.stop.is_empty() {
        gen_cfg.insert("stopSequences".into(), json!(req.stop));
    }
    if let Some(th) = &req.thinking {
        let generation = gemini_generation(&req.model);
        let lower_model = req.model.to_ascii_lowercase();
        let bare = lower_model
            .rsplit('/')
            .next()
            .unwrap_or(&lower_model)
            .strip_prefix("models/")
            .unwrap_or(lower_model.rsplit('/').next().unwrap_or(&lower_model));
        let is_flash = lower_model.contains("flash");
        // Gemini 3.0 Pro 仅支持 low / high；Flash、Gemini 3.1+ 及 4+ 支持 medium；
        // Gemini 4 Neon / Hydrogen 原生支持 xhigh（models.dev v2 + Magpie chat.go）
        let supports_medium = is_flash || lower_model.contains("gemini-3.1") || generation >= 4;
        let supports_xhigh =
            bare.starts_with("gemini-4-neon") || bare.starts_with("gemini-4-hydrogen");
        if th.enabled {
            let mut tc = json!({"includeThoughts": true});
            if generation >= 3 {
                let eff = th.effective_effort();
                let level = match eff {
                    "minimal" => {
                        if is_flash {
                            "minimal"
                        } else {
                            "low"
                        }
                    }
                    "low" => "low",
                    "medium" if supports_medium => "medium",
                    "xhigh" | "max" | "ultra" if supports_xhigh => "xhigh",
                    _ => "high",
                };
                tc["thinkingLevel"] = json!(level);
            } else {
                let raw_budget = th.effective_budget();
                let clamped = if is_gemini_2_5_pro(&req.model) {
                    raw_budget.clamp(128, 32_768)
                } else if lower_model.contains("flash-lite") {
                    raw_budget.clamp(512, 24_576)
                } else {
                    raw_budget.clamp(1, 24_576)
                };
                tc["thinkingBudget"] = json!(clamped);
            }
            gen_cfg.insert("thinkingConfig".into(), tc);
        } else if generation >= 3 {
            let level = if is_flash { "minimal" } else { "low" };
            gen_cfg.insert(
                "thinkingConfig".into(),
                json!({
                    "includeThoughts": false,
                    "thinkingLevel": level,
                }),
            );
        } else if is_gemini_2_5_pro(&req.model) {
            // Gemini 2.5 Pro 强制思考模式，budget=0 会报 400，最低合法值为 128
            gen_cfg.insert("thinkingConfig".into(), json!({"thinkingBudget": 128}));
        } else {
            gen_cfg.insert("thinkingConfig".into(), json!({"thinkingBudget": 0}));
        }
    }
    if let Some(rf) = &req.response_format {
        match rf {
            CanonicalResponseFormat::Text => {}
            CanonicalResponseFormat::JsonObject => {
                gen_cfg.insert("responseMimeType".into(), json!("application/json"));
            }
            CanonicalResponseFormat::JsonSchema { schema, .. } => {
                gen_cfg.insert("responseMimeType".into(), json!("application/json"));
                gen_cfg.insert(
                    "responseSchema".into(),
                    clean_response_schema_for_gemini(schema),
                );
            }
        }
    }
    if !gen_cfg.is_empty() {
        body.insert("generationConfig".into(), Value::Object(gen_cfg));
    }

    let suppress_functions_for_search =
        req.web_search.is_some() && matches!(req.tool_choice, Some(CanonicalToolChoice::None));
    if !req.tools.is_empty() && !suppress_functions_for_search {
        if req.web_search.is_some() {
            warnings.warn_or_reject(
                "dropped:hosted_tool:google_search_with_functions",
                "gemini rejects combining googleSearch with functionDeclarations",
            )?;
        }
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let params = clean_tool_schema_for_gemini(&t.parameters);
                // Gemini v1beta 拒绝 `parameters: {"type": "object", "properties": {}}`（零参工具须省略 parameters）
                let is_empty_object = params.get("type").and_then(Value::as_str) == Some("object")
                    && params
                        .get("properties")
                        .and_then(Value::as_object)
                        .is_some_and(Map::is_empty);
                let mut o = json!({
                    "name": gemini_func_name(&t.name),
                });
                if !is_empty_object {
                    o["parameters"] = params;
                }
                if let Some(d) = &t.description {
                    o["description"] = json!(d);
                }
                o
            })
            .collect();
        body.insert("tools".into(), json!([{"functionDeclarations": decls}]));
        if let Some(tc) = &req.tool_choice {
            let fcc = match tc {
                CanonicalToolChoice::Auto => json!({"mode": "AUTO"}),
                CanonicalToolChoice::None => json!({"mode": "NONE"}),
                CanonicalToolChoice::Required => json!({"mode": "ANY"}),
                CanonicalToolChoice::Named(n) => {
                    json!({"mode": "ANY", "allowedFunctionNames": [gemini_func_name(n)]})
                }
            };
            body.insert("toolConfig".into(), json!({"functionCallingConfig": fcc}));
        }
    } else if req.web_search.is_some() {
        // Google Gemini 仅允许在无 functionDeclarations 时附加 googleSearch
        body.insert("tools".into(), json!([{"googleSearch": {}}]));
    }

    Ok(Value::Object(body))
}

fn degrade_fr_part_to_text(fr: &Value) -> Value {
    let name = fr
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("tool");
    let (txt, _) = decode_function_response_body(fr.get("response"));
    let body = if txt.trim().is_empty() {
        format!("[Tool result from {name}]")
    } else {
        format!("[Tool result from {name}]: {txt}")
    };
    json!({"text": body})
}

fn push_turn_merged(out: &mut Vec<Value>, turn: Value) {
    let role = turn.get("role").and_then(Value::as_str).unwrap_or("user");
    let new_parts = turn
        .get("parts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if new_parts.is_empty() {
        return;
    }
    // 仅合并连续两个都不含 functionResponse 的普通 user 回合（绝不将 functionResponse 与普通文本混放）
    if role == "user"
        && !has_function_response(&new_parts)
        && let Some(prev) = out.last_mut()
        && prev.get("role").and_then(Value::as_str) == Some("user")
        && let Some(prev_parts) = prev.get_mut("parts").and_then(Value::as_array_mut)
        && !has_function_response(prev_parts)
    {
        prev_parts.extend(new_parts);
        return;
    }
    out.push(turn);
}

/// 逐回合修复 Gemini `contents` 中紧邻的 `functionCall` / `functionResponse` 严格配对：
/// - 保证每个带 `functionCall` 的 `model` 回合紧随一个数量与 ID/名称一一对应的 `user` `functionResponse` 回合；
/// - 将夹在调用与结果之间的普通 `user` 提示（如 `<system-reminder>`）延后到 `functionResponse` 回合之后；
/// - 清理并降级任何多余、陈旧或孤立的 `functionResponse` 为普通文本，避免 Gemini 400。
fn pair_function_turns(contents: Vec<Value>) -> Vec<Value> {
    if contents.is_empty() {
        return contents;
    }

    let mut out: Vec<Value> = Vec::with_capacity(contents.len());
    let len = contents.len();
    let mut idx = 0usize;
    while idx < len {
        let c = &contents[idx];
        let role = c.get("role").and_then(Value::as_str).unwrap_or("user");
        let parts = c
            .get("parts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        if role == "model" {
            let calls: Vec<(String, String)> = parts
                .iter()
                .filter_map(|p| {
                    let fc = p.get("functionCall")?;
                    let id = fc
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let name = fc
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    Some((id, name))
                })
                .collect();
            out.push(c.clone());
            idx += 1;

            if calls.is_empty() {
                continue;
            }

            // 向前扫描至下一个 model 回合之前的所有 user 回合：
            // 收集全部 functionResponse（兼容多 tool 响应被 <system-reminder> 拆断的场景），
            // 并将夹在中间的普通 user 文本回合暂存到 functionResponse 回合之后。
            let mut look = idx;
            let mut held_plain_users: Vec<Value> = Vec::new();
            let mut matched_fr_parts: Vec<Value> = Vec::new();
            while look < len {
                let next_c = &contents[look];
                let next_role = next_c.get("role").and_then(Value::as_str).unwrap_or("user");
                if next_role != "user" {
                    break;
                }
                let next_parts = next_c
                    .get("parts")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if has_function_response(&next_parts) {
                    matched_fr_parts.extend(next_parts);
                } else {
                    held_plain_users.push(next_c.clone());
                }
                look += 1;
            }
            if !matched_fr_parts.is_empty() {
                idx = look;
            } else {
                held_plain_users.clear();
            }

            // 按 calls 精确匹配 functionResponse，多余/陈旧的降级为普通 user 文本
            let mut remaining_ids: BTreeSet<String> = BTreeSet::new();
            let mut remaining_names: BTreeMap<String, usize> = BTreeMap::new();
            for (cid, cname) in &calls {
                if !cid.is_empty() {
                    remaining_ids.insert(cid.clone());
                } else {
                    *remaining_names.entry(cname.clone()).or_insert(0) += 1;
                }
            }

            let mut kept_frs: Vec<Value> = Vec::new();
            let mut orphan_texts: Vec<Value> = Vec::new();
            for p in matched_fr_parts {
                if let Some(fr) = p.get("functionResponse") {
                    let fid = fr.get("id").and_then(Value::as_str).unwrap_or_default();
                    let fname = fr.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let is_match = if !fid.is_empty() {
                        remaining_ids.remove(fid)
                    } else if let Some(cnt) = remaining_names.get_mut(fname)
                        && *cnt > 0
                    {
                        *cnt -= 1;
                        true
                    } else {
                        false
                    };
                    if is_match {
                        kept_frs.push(p);
                    } else {
                        orphan_texts.push(degrade_fr_part_to_text(fr));
                    }
                } else {
                    orphan_texts.push(p);
                }
            }

            // 为本回合仍未获答的 functionCall 补发合成中断响应，确保数量严格一致
            let mut answered_id_check: BTreeSet<String> = BTreeSet::new();
            let mut answered_name_check: BTreeMap<String, usize> = BTreeMap::new();
            for p in &kept_frs {
                if let Some(fr) = p.get("functionResponse") {
                    let fid = fr.get("id").and_then(Value::as_str).unwrap_or_default();
                    let fname = fr.get("name").and_then(Value::as_str).unwrap_or("tool");
                    if !fid.is_empty() {
                        answered_id_check.insert(fid.to_string());
                    } else {
                        *answered_name_check.entry(fname.to_string()).or_insert(0) += 1;
                    }
                }
            }
            for (cid, cname) in &calls {
                let matched = if !cid.is_empty() {
                    answered_id_check.remove(cid)
                } else if let Some(cnt) = answered_name_check.get_mut(cname)
                    && *cnt > 0
                {
                    *cnt -= 1;
                    true
                } else {
                    false
                };
                if !matched {
                    let mut fr = json!({
                        "name": cname,
                        "response": {"error": INTERRUPTED_TOOL_NOTE},
                    });
                    if !cid.is_empty() {
                        fr["id"] = json!(cid);
                    }
                    kept_frs.push(json!({"functionResponse": fr}));
                }
            }

            if !kept_frs.is_empty() {
                push_turn_merged(&mut out, json!({"role": "user", "parts": kept_frs}));
            }
            for u in held_plain_users {
                push_turn_merged(&mut out, u);
            }
            if !orphan_texts.is_empty() {
                push_turn_merged(&mut out, json!({"role": "user", "parts": orphan_texts}));
            }
            continue;
        }

        // 未被前序 model functionCall 回合消费的孤立 functionResponse 回合：降级为普通 user 文本
        if has_function_response(&parts) {
            let degraded: Vec<Value> = parts
                .into_iter()
                .map(|p| {
                    if let Some(fr) = p.get("functionResponse") {
                        degrade_fr_part_to_text(fr)
                    } else {
                        p
                    }
                })
                .collect();
            if !degraded.is_empty() {
                push_turn_merged(&mut out, json!({"role": "user", "parts": degraded}));
            }
        } else {
            push_turn_merged(&mut out, c.clone());
        }
        idx += 1;
    }
    out
}

pub fn decode_response(
    body: &Value,
    meta: &RequestMeta,
    _warnings: &mut WarningSink,
) -> Result<CanonicalResponse, PluginError> {
    let unwrapped = match body {
        Value::Array(arr) if !arr.is_empty() => &arr[0],
        other => other,
    };
    let root = unwrapped
        .get("response")
        .filter(|v| v.is_object())
        .unwrap_or(unwrapped);
    if let Some(err) = root.get("error").filter(|e| !e.is_null()) {
        let msg = get_non_empty_str_val(err, &["message"])
            .or_else(|| err.as_str())
            .unwrap_or("gemini returned error payload");
        return Err(PluginError::internal(format!("upstream error: {msg}")));
    }
    let model = get_non_empty_str_val(root, &["modelVersion", "model_version"])
        .unwrap_or(&meta.inbound_model)
        .to_string();
    let id = get_non_empty_str_val(root, &["responseId", "response_id"])
        .unwrap_or(&meta.response_id)
        .to_string();
    let cand = root
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or(Value::Null);
    let mut parts = Vec::new();
    let mut has_tool = false;
    if let Some(arr) = cand
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for (idx, p) in arr.iter().enumerate() {
            let is_thought = p.get("thought").and_then(Value::as_bool).unwrap_or(false);
            let part_sig = get_non_empty_str_val(p, &["thoughtSignature", "thought_signature"])
                .map(str::to_string);
            if let Some(t) = p.get("text").and_then(Value::as_str) {
                if is_thought {
                    if !t.is_empty() || part_sig.is_some() {
                        parts.push(CanonicalPart::Thinking {
                            text: t.to_string(),
                            signature_protocol: part_sig.as_ref().map(|_| ProtocolKind::Gemini),
                            signature: part_sig,
                            sealed: None,
                        });
                    }
                } else {
                    if !t.is_empty() {
                        parts.push(CanonicalPart::Text(t.to_string()));
                    }
                    if let Some(sig) = part_sig {
                        parts.push(CanonicalPart::Thinking {
                            text: String::new(),
                            signature: Some(sig),
                            signature_protocol: Some(ProtocolKind::Gemini),
                            sealed: None,
                        });
                    }
                }
            } else if is_thought && part_sig.is_some() {
                parts.push(CanonicalPart::Thinking {
                    text: String::new(),
                    signature: part_sig,
                    signature_protocol: Some(ProtocolKind::Gemini),
                    sealed: None,
                });
            } else if let Some(inline) = p.get("inlineData").or_else(|| p.get("inline_data")) {
                let media_type = inline
                    .get("mimeType")
                    .or_else(|| inline.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_string();
                let data = inline
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if !data.is_empty() {
                    if media_type.to_ascii_lowercase().starts_with("image/") {
                        parts.push(CanonicalPart::Image(ImageSource::Base64 {
                            media_type,
                            data,
                        }));
                    } else {
                        parts.push(CanonicalPart::File(FileSource::Base64 {
                            media_type,
                            data,
                            filename: None,
                        }));
                    }
                }
            } else if let Some(fc) = p.get("functionCall").or_else(|| p.get("function_call")) {
                has_tool = true;
                let call_id = fc
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| synth_gemini_call_id(&id, idx));
                let name = decode_gemini_func_name(
                    fc.get("name").and_then(Value::as_str).unwrap_or_default(),
                );
                let arguments = parse_arguments_object(fc.get("args").unwrap_or(&Value::Null));
                parts.push(CanonicalPart::ToolCall {
                    id: call_id,
                    name,
                    arguments,
                    thought_signature: part_sig,
                });
            }
        }
    }
    let mut search_count = 0u64;
    if let Some(gm) = cand
        .get("groundingMetadata")
        .or_else(|| cand.get("grounding_metadata"))
        && let Some((queries, hits)) = parse_gemini_grounding(gm)
    {
        search_count = queries.len().max(usize::from(!hits.is_empty())) as u64;
        let query = queries.first().cloned().unwrap_or_default();
        parts.insert(
            0,
            CanonicalPart::WebSearch {
                id: format!("srvtoolu_gm_{id}"),
                query,
                hits,
                error_code: None,
            },
        );
    }
    let prompt_blocked = root
        .get("promptFeedback")
        .or_else(|| root.get("prompt_feedback"))
        .and_then(|pf| get_non_empty_str_val(pf, &["blockReason", "block_reason"]))
        .is_some_and(|r| r != "BLOCK_REASON_UNSPECIFIED");
    let raw_fr = get_non_empty_str_val(&cand, &["finishReason", "finish_reason"]);
    let mut finish_reason = if prompt_blocked && raw_fr.is_none() {
        FinishReason::ContentFilter
    } else {
        parse_finish_reason(raw_fr)
    };
    if has_tool && finish_reason == FinishReason::Stop {
        finish_reason = FinishReason::ToolCalls;
    }
    let mut usage = parse_usage(
        root.get("usageMetadata")
            .or_else(|| root.get("usage_metadata")),
    );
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

fn parse_gemini_grounding(gm: &Value) -> Option<(Vec<String>, Vec<CanonicalSearchHit>)> {
    let queries: Vec<String> = gm
        .get("webSearchQueries")
        .or_else(|| gm.get("web_search_queries"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut hits = Vec::new();
    if let Some(chunks) = gm
        .get("groundingChunks")
        .or_else(|| gm.get("grounding_chunks"))
        .and_then(Value::as_array)
    {
        for ch in chunks {
            if let Some(web) = ch.get("web")
                && let Some(uri) = web
                    .get("uri")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                let title = web
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                hits.push(CanonicalSearchHit {
                    title,
                    url: uri.to_string(),
                    snippet: String::new(),
                    page_age: None,
                });
            }
        }
    }
    if queries.is_empty() && hits.is_empty() {
        None
    } else {
        Some((queries, hits))
    }
}

fn encode_gemini_grounding(queries: &[String], hits: &[CanonicalSearchHit]) -> Option<Value> {
    if queries.is_empty() && hits.is_empty() {
        return None;
    }
    let mut gm = Map::new();
    if !queries.is_empty() {
        gm.insert("webSearchQueries".into(), json!(queries));
    }
    if !hits.is_empty() {
        let chunks: Vec<Value> = hits
            .iter()
            .filter(|h| !h.url.is_empty())
            .map(|h| json!({"web": {"uri": h.url, "title": h.title}}))
            .collect();
        if !chunks.is_empty() {
            gm.insert("groundingChunks".into(), Value::Array(chunks));
        }
    }
    (!gm.is_empty()).then_some(Value::Object(gm))
}

pub fn encode_response(
    resp: &CanonicalResponse,
    meta: &RequestMeta,
    warnings: &mut WarningSink,
) -> Value {
    let mut parts: Vec<Value> = Vec::new();
    let mut grounding_queries: Vec<String> = Vec::new();
    let mut grounding_hits: Vec<CanonicalSearchHit> = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::WebSearch { query, hits, .. } => {
                if !query.is_empty() && !grounding_queries.contains(query) {
                    grounding_queries.push(query.clone());
                }
                grounding_hits.extend(hits.iter().cloned());
            }
            CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                ..
            } => {
                if *signature_protocol == Some(ProtocolKind::Gemini)
                    && let Some(sig) = signature.as_deref().filter(|s| !s.is_empty())
                {
                    if text.is_empty()
                        && let Some(prev) = parts.last_mut()
                        && prev.get("text").is_some()
                        && prev.get("thought").is_none()
                        && prev.get("thoughtSignature").is_none()
                    {
                        prev["thoughtSignature"] = json!(sig);
                    } else {
                        parts.push(json!({
                            "text": text,
                            "thought": true,
                            "thoughtSignature": sig,
                        }));
                    }
                } else {
                    if signature.is_some() {
                        warnings.note("dropped:thinking.signature");
                    }
                    if !text.is_empty() {
                        parts.push(json!({"text": text, "thought": true}));
                    }
                }
            }
            CanonicalPart::Text(t) => {
                if !t.is_empty() {
                    parts.push(json!({"text": t}));
                }
            }
            CanonicalPart::Image(src) => match src {
                ImageSource::Base64 { media_type, data } => {
                    parts.push(json!({
                        "inlineData": {
                            "mimeType": media_type,
                            "data": data,
                        }
                    }));
                }
                ImageSource::Url(u) => {
                    parts.push(json!({"text": format!("![image]({u})")}));
                }
            },
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
                thought_signature,
            } => {
                let mut fc = json!({
                    "name": gemini_func_name(name),
                    "args": arguments,
                });
                if !id.is_empty() {
                    fc["id"] = json!(id);
                }
                let mut part = json!({ "functionCall": fc });
                if let Some(sig) = thought_signature.as_deref().filter(|s| !s.is_empty()) {
                    part["thoughtSignature"] = json!(sig);
                }
                parts.push(part);
            }
            _ => {}
        }
    }
    let model = if meta.inbound_model.is_empty() {
        resp.model.as_str()
    } else {
        meta.inbound_model.as_str()
    };
    let response_id = if resp.id.is_empty() {
        meta.response_id.as_str()
    } else {
        resp.id.as_str()
    };
    let mut cand_obj = json!({
        "index": 0,
        "content": {
            "role": "model",
            "parts": parts,
        },
        "finishReason": encode_finish_reason(resp.finish_reason),
    });
    if let Some(gm) = encode_gemini_grounding(&grounding_queries, &grounding_hits) {
        cand_obj["groundingMetadata"] = gm;
    }
    let mut out = json!({
        "candidates": [cand_obj],
        "modelVersion": model,
        "responseId": response_id,
    });
    if !resp.usage.is_empty() {
        out["usageMetadata"] = encode_usage(resp.usage);
    }
    out
}

pub fn decode_error(status: u16, parsed: Option<&Value>, raw: &[u8]) -> CanonicalError {
    let candidate = parsed.and_then(|v| match v {
        Value::Array(arr) => arr.first(),
        other => Some(other),
    });
    if let Some(v) = candidate
        && let Some(err) = v.get("error").filter(|e| !e.is_null())
    {
        let code = get_non_empty_str_val(err, &["status", "type"])
            .unwrap_or("INTERNAL")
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
        code: default_google_status(status).into(),
        message: String::from_utf8_lossy(raw).trim().to_string(),
    }
}

pub fn encode_error(err: &CanonicalError) -> Value {
    json!({
        "error": {
            "code": err.status,
            "message": err.message,
            "status": default_google_status(err.status),
        }
    })
}

fn default_google_status(status: u16) -> &'static str {
    match status {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        429 => "RESOURCE_EXHAUSTED",
        503 => "UNAVAILABLE",
        _ => "INTERNAL",
    }
}

fn parse_finish_reason(raw: Option<&str>) -> FinishReason {
    match raw {
        Some("MAX_TOKENS") => FinishReason::Length,
        Some("SAFETY")
        | Some("RECITATION")
        | Some("BLOCKLIST")
        | Some("PROHIBITED_CONTENT")
        | Some("SPII")
        | Some("IMAGE_SAFETY") => FinishReason::ContentFilter,
        Some("STOP") | Some("FINISH_REASON_UNSPECIFIED") | None => FinishReason::Stop,
        Some(_) => FinishReason::Other,
    }
}

fn encode_finish_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Length => "MAX_TOKENS",
        FinishReason::ContentFilter => "SAFETY",
        FinishReason::Stop | FinishReason::ToolCalls | FinishReason::Other => "STOP",
    }
}

struct RawGeminiUsage {
    prompt: u64,
    candidates: u64,
    total_tokens: Option<u64>,
    cached: Option<u64>,
    thoughts: Option<u64>,
}

fn parse_usage_raw(v: Option<&Value>) -> Option<RawGeminiUsage> {
    let u = v?;
    let prompt = get_u64_any(u, &["promptTokenCount", "prompt_token_count"]).unwrap_or(0);
    let candidates =
        get_u64_any(u, &["candidatesTokenCount", "candidates_token_count"]).unwrap_or(0);
    let total_tokens = get_u64_any(u, &["totalTokenCount", "total_token_count"]);
    let cached = get_u64_any(
        u,
        &["cachedContentTokenCount", "cached_content_token_count"],
    );
    let thoughts = get_u64_any(u, &["thoughtsTokenCount", "thoughts_token_count"]);
    if prompt == 0
        && candidates == 0
        && total_tokens.is_none()
        && cached.is_none()
        && thoughts.is_none()
    {
        return None;
    }
    Some(RawGeminiUsage {
        prompt,
        candidates,
        total_tokens,
        cached,
        thoughts,
    })
}

fn parse_usage(v: Option<&Value>) -> CanonicalUsage {
    let Some(raw) = parse_usage_raw(v) else {
        return CanonicalUsage::default();
    };
    let total_output = raw.candidates.saturating_add(raw.thoughts.unwrap_or(0));
    CanonicalUsage::from_total_prompt(
        raw.prompt,
        total_output,
        raw.total_tokens,
        raw.cached,
        None,
        raw.thoughts,
    )
}

fn encode_usage(u: CanonicalUsage) -> Value {
    let candidates = u
        .output_tokens
        .saturating_sub(u.reasoning_tokens.unwrap_or(0));
    let mut obj = json!({
        "promptTokenCount": u.prompt_tokens(),
        "candidatesTokenCount": candidates,
        "totalTokenCount": u.total(),
    });
    if let Some(c) = u.cached_tokens {
        obj["cachedContentTokenCount"] = json!(c);
    }
    if let Some(r) = u.reasoning_tokens {
        obj["thoughtsTokenCount"] = json!(r);
    }
    obj
}

/// Google Gemini 增量 SSE 解码器。
#[derive(Debug, Default)]
pub struct StreamDecoder {
    started: bool,
    finished: bool,
    had_tool: bool,
    emitted_grounding: bool,
    resp_id: String,
    next_tool_index: usize,
    pending_finish: Option<FinishReason>,
    usage_tracker: PromptUsageTracker,
    last_usage: Option<CanonicalUsage>,
}

impl StreamDecoder {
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
        let mut events = Vec::new();

        // 解包数组包裹 `[{"error":...}]` 与 Code Assist `{response: {...}}` 信封
        let unwrapped = match &v {
            Value::Array(arr) if !arr.is_empty() => &arr[0],
            other => other,
        };
        let root = unwrapped
            .get("response")
            .filter(|x| x.is_object())
            .unwrap_or(unwrapped);

        // 识别流内 JSON 错误（含数组包裹与 Code Assist 嵌套错误）
        if let Some(err) = unwrapped
            .get("error")
            .filter(|e| !e.is_null())
            .or_else(|| root.get("error").filter(|e| !e.is_null()))
        {
            self.finished = true;
            let error_type = get_non_empty_str_val(err, &["status", "type", "code"])
                .unwrap_or("api_error")
                .to_string();
            let message = get_non_empty_str_val(err, &["message"])
                .or_else(|| err.as_str())
                .unwrap_or("upstream error")
                .to_string();
            events.push(CanonicalStreamEvent::Error {
                error_type,
                message,
            });
            return events;
        }

        if let Some(rid) = get_non_empty_str_val(root, &["responseId", "response_id"])
            && self.resp_id.is_empty()
        {
            self.resp_id = rid.to_string();
        }

        if !self.started {
            self.started = true;
            events.push(CanonicalStreamEvent::Start {
                id: (!self.resp_id.is_empty()).then(|| self.resp_id.clone()),
                model: get_non_empty_str_val(root, &["modelVersion", "model_version"])
                    .map(str::to_string),
            });
        }
        if let Some(raw) = parse_usage_raw(
            root.get("usageMetadata")
                .or_else(|| root.get("usage_metadata")),
        ) {
            let u = self.usage_tracker.fit_split_output(
                raw.prompt,
                raw.candidates,
                raw.thoughts,
                raw.total_tokens,
                raw.cached,
            );
            if !u.is_empty() {
                self.last_usage = Some(u);
                events.push(CanonicalStreamEvent::Usage(u));
            }
        }
        if root
            .get("promptFeedback")
            .or_else(|| root.get("prompt_feedback"))
            .and_then(|pf| get_non_empty_str_val(pf, &["blockReason", "block_reason"]))
            .is_some_and(|r| r != "BLOCK_REASON_UNSPECIFIED")
        {
            self.pending_finish = Some(FinishReason::ContentFilter);
        }
        if let Some(cand) = root
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            if let Some(parts) = cand
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(Value::as_array)
            {
                for p in parts {
                    let is_thought = p.get("thought").and_then(Value::as_bool).unwrap_or(false);
                    let part_sig =
                        get_non_empty_str_val(p, &["thoughtSignature", "thought_signature"])
                            .map(str::to_string);
                    if let Some(t) = p.get("text").and_then(Value::as_str) {
                        if is_thought {
                            if !t.is_empty() {
                                events.push(CanonicalStreamEvent::ThinkingDelta(t.to_string()));
                            }
                            if let Some(sig) = part_sig {
                                events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                    protocol: ProtocolKind::Gemini,
                                    signature: sig,
                                });
                            }
                        } else {
                            if !t.is_empty() {
                                events.push(CanonicalStreamEvent::TextDelta(t.to_string()));
                            }
                            if let Some(sig) = part_sig {
                                events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                                    protocol: ProtocolKind::Gemini,
                                    signature: sig,
                                });
                            }
                        }
                    } else if is_thought && let Some(sig) = part_sig {
                        events.push(CanonicalStreamEvent::ThinkingSignatureDelta {
                            protocol: ProtocolKind::Gemini,
                            signature: sig,
                        });
                    } else if let Some(inline) =
                        p.get("inlineData").or_else(|| p.get("inline_data"))
                    {
                        let media_type = inline
                            .get("mimeType")
                            .or_else(|| inline.get("mime_type"))
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        let data = inline
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !data.is_empty() && media_type.to_ascii_lowercase().starts_with("image/")
                        {
                            events.push(CanonicalStreamEvent::TextDelta(format!(
                                "![image](data:{media_type};base64,{data})"
                            )));
                        }
                    } else if let Some(fc) =
                        p.get("functionCall").or_else(|| p.get("function_call"))
                    {
                        self.had_tool = true;
                        let idx = self.next_tool_index;
                        self.next_tool_index += 1;
                        let id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| synth_gemini_call_id(&self.resp_id, idx));
                        let name = decode_gemini_func_name(
                            fc.get("name").and_then(Value::as_str).unwrap_or_default(),
                        );
                        let args = arguments_to_string(fc.get("args").unwrap_or(&json!({})));
                        events.push(CanonicalStreamEvent::ToolCallStart {
                            index: idx,
                            id,
                            name,
                            thought_signature: part_sig,
                        });
                        if !args.is_empty() {
                            events.push(CanonicalStreamEvent::ToolCallArgsDelta {
                                index: idx,
                                arguments_delta: args,
                            });
                        }
                        events.push(CanonicalStreamEvent::ToolCallEnd { index: idx });
                    }
                }
            }
            if !self.emitted_grounding
                && let Some(gm) = cand
                    .get("groundingMetadata")
                    .or_else(|| cand.get("grounding_metadata"))
                && let Some((queries, hits)) = parse_gemini_grounding(gm)
            {
                self.emitted_grounding = true;
                let query = queries.first().cloned().unwrap_or_default();
                let count = queries.len().max(usize::from(!hits.is_empty())) as u64;
                if count > 0 {
                    let mut u = self.last_usage.unwrap_or_default();
                    u.web_search_requests =
                        Some(u.web_search_requests.map_or(count, |p| p.max(count)));
                    self.last_usage = Some(u);
                }
                events.push(CanonicalStreamEvent::WebSearch {
                    id: format!("srvtoolu_gm_{}", self.resp_id),
                    query,
                    hits,
                    error_code: None,
                });
            }
            if let Some(fr) = get_non_empty_str_val(cand, &["finishReason", "finish_reason"]) {
                // ProtoJSON 尾部 usage 帧常带默认 FINISH_REASON_UNSPECIFIED，不得覆写已捕获的真实结束原因
                if fr != "FINISH_REASON_UNSPECIFIED" || self.pending_finish.is_none() {
                    let mut reason = parse_finish_reason(Some(fr));
                    if self.had_tool && reason == FinishReason::Stop {
                        reason = FinishReason::ToolCalls;
                    }
                    self.pending_finish = Some(reason);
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
        let mut reason = self.pending_finish.take().unwrap_or(FinishReason::Stop);
        if self.had_tool && reason == FinishReason::Stop {
            reason = FinishReason::ToolCalls;
        }
        vec![CanonicalStreamEvent::Finish {
            reason,
            usage: self.last_usage,
        }]
    }
}

struct PendingGeminiTool {
    id: String,
    name: String,
    thought_signature: Option<String>,
    args_buf: String,
}

/// Google Gemini 增量 SSE 编码器。
pub struct StreamEncoder {
    id: String,
    model: String,
    finished: bool,
    pending_tools: BTreeMap<usize, PendingGeminiTool>,
    grounding_queries: Vec<String>,
    grounding_hits: Vec<CanonicalSearchHit>,
    usage: CanonicalUsage,
}

impl StreamEncoder {
    pub fn new(meta: RequestMeta) -> Self {
        Self {
            id: if meta.response_id.is_empty() {
                "resp_zenpie".into()
            } else {
                meta.response_id
            },
            model: meta.inbound_model,
            finished: false,
            pending_tools: BTreeMap::new(),
            grounding_queries: Vec::new(),
            grounding_hits: Vec::new(),
            usage: CanonicalUsage::default(),
        }
    }

    fn flush_tool(&mut self, index: usize, out: &mut Vec<Vec<u8>>) {
        if let Some(tool) = self.pending_tools.remove(&index) {
            let args = parse_arguments_object(&Value::String(tool.args_buf));
            let mut fc = json!({
                "name": gemini_func_name(&tool.name),
                "args": args,
            });
            if !tool.id.is_empty() {
                fc["id"] = json!(tool.id);
            }
            let mut part = json!({ "functionCall": fc });
            if let Some(sig) = tool.thought_signature.filter(|s| !s.is_empty()) {
                part["thoughtSignature"] = json!(sig);
            }
            let chunk = json!({
                "candidates": [{
                    "index": 0,
                    "content": {
                        "role": "model",
                        "parts": [part],
                    }
                }],
                "modelVersion": self.model,
                "responseId": self.id,
            });
            out.push(format_sse(None, &chunk.to_string()));
        }
    }

    pub fn encode_event(&mut self, ev: CanonicalStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match ev {
            CanonicalStreamEvent::Start { id, model } => {
                if let Some(i) = id.filter(|s| !s.is_empty()) {
                    self.id = i;
                }
                if self.model.is_empty()
                    && let Some(m) = model
                {
                    self.model = m;
                }
            }
            CanonicalStreamEvent::TextDelta(t) => {
                if !t.is_empty() {
                    let chunk = json!({
                        "candidates": [{
                            "index": 0,
                            "content": {"role": "model", "parts": [{"text": t}]},
                        }],
                        "modelVersion": self.model,
                        "responseId": self.id,
                    });
                    out.push(format_sse(None, &chunk.to_string()));
                }
            }
            CanonicalStreamEvent::ThinkingDelta(t) => {
                if !t.is_empty() {
                    let chunk = json!({
                        "candidates": [{
                            "index": 0,
                            "content": {"role": "model", "parts": [{"text": t, "thought": true}]},
                        }],
                        "modelVersion": self.model,
                        "responseId": self.id,
                    });
                    out.push(format_sse(None, &chunk.to_string()));
                }
            }
            CanonicalStreamEvent::ThinkingSignatureDelta {
                protocol,
                signature,
            } => {
                if protocol == ProtocolKind::Gemini && !signature.is_empty() {
                    let chunk = json!({
                        "candidates": [{
                            "index": 0,
                            "content": {
                                "role": "model",
                                "parts": [{"text": "", "thought": true, "thoughtSignature": signature}]
                            },
                        }],
                        "modelVersion": self.model,
                        "responseId": self.id,
                    });
                    out.push(format_sse(None, &chunk.to_string()));
                }
            }
            CanonicalStreamEvent::ToolCallStart {
                index,
                id,
                name,
                thought_signature,
            } => {
                if self.pending_tools.contains_key(&index) {
                    self.flush_tool(index, &mut out);
                }
                self.pending_tools.insert(
                    index,
                    PendingGeminiTool {
                        id,
                        name,
                        thought_signature,
                        args_buf: String::new(),
                    },
                );
            }
            CanonicalStreamEvent::ToolCallArgsDelta {
                index,
                arguments_delta,
            } => {
                if let Some(entry) = self.pending_tools.get_mut(&index) {
                    entry.args_buf.push_str(&arguments_delta);
                }
            }
            CanonicalStreamEvent::ToolCallEnd { index } => {
                self.flush_tool(index, &mut out);
            }
            CanonicalStreamEvent::WebSearch { query, hits, .. } => {
                if !query.is_empty() && !self.grounding_queries.contains(&query) {
                    self.grounding_queries.push(query);
                }
                for h in hits {
                    if !h.url.is_empty()
                        && !self
                            .grounding_hits
                            .iter()
                            .any(|existing| existing.url == h.url)
                    {
                        self.grounding_hits.push(h);
                    }
                }
            }
            CanonicalStreamEvent::Citation(_) => {}
            CanonicalStreamEvent::Usage(u) => {
                self.usage.merge_from(u);
            }
            CanonicalStreamEvent::Finish { reason, usage } => {
                if let Some(u) = usage {
                    self.usage.merge_from(u);
                }
                let remaining: Vec<usize> = self.pending_tools.keys().copied().collect();
                for idx in remaining {
                    self.flush_tool(idx, &mut out);
                }
                self.finished = true;
                let mut cand = json!({
                    "index": 0,
                    "content": {"role": "model", "parts": []},
                    "finishReason": encode_finish_reason(reason),
                });
                if let Some(gm) =
                    encode_gemini_grounding(&self.grounding_queries, &self.grounding_hits)
                {
                    cand["groundingMetadata"] = gm;
                }
                let mut chunk = json!({
                    "candidates": [cand],
                    "modelVersion": self.model,
                    "responseId": self.id,
                });
                if !self.usage.is_empty() {
                    chunk["usageMetadata"] = encode_usage(self.usage);
                }
                out.push(format_sse(None, &chunk.to_string()));
            }
            CanonicalStreamEvent::Error {
                error_type,
                message,
            } => {
                self.finished = true;
                self.pending_tools.clear();
                let (code, status) = match error_type.to_ascii_lowercase().as_str() {
                    "invalid_request_error" | "invalid_argument" => (400, "INVALID_ARGUMENT"),
                    "authentication_error" | "unauthenticated" => (401, "UNAUTHENTICATED"),
                    "permission_error" | "permission_denied" => (403, "PERMISSION_DENIED"),
                    "not_found_error" | "not_found" => (404, "NOT_FOUND"),
                    "rate_limit_error" | "rate_limit_exceeded" | "resource_exhausted" => {
                        (429, "RESOURCE_EXHAUSTED")
                    }
                    "overloaded_error" | "unavailable" => (503, "UNAVAILABLE"),
                    _ => (500, "INTERNAL"),
                };
                let chunk = json!({
                    "error": {"code": code, "message": message, "status": status}
                });
                out.push(format_sse(None, &chunk.to_string()));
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
