use super::thinking_cache::lookup_tool_turn_thinking;
use super::{
    ClaudeThinkingOffRule, DEFAULT_ANTHROPIC_MAX_TOKENS, STUB_TOOL_DESCRIPTION,
    claude_refuses_sampling, claude_thinking_off_rule, decode_utf8_base64,
    enforce_anthropic_json_schema, is_adaptive_claude_model, is_adaptive_minimax_model,
    is_always_thinking_non_claude, is_claude_4_6, is_claude_family_model,
    is_glm_effort_messages_model, is_kimi_locked_sampling_model, is_minimax_m3_base_model,
    schema_has_map_additional_properties,
};
use crate::ir::{
    CanonicalPart, CanonicalRequest, CanonicalResponseFormat, CanonicalTool, CanonicalToolChoice,
    FileSource, INTERRUPTED_TOOL_NOTE, ImageSource, ProtocolKind, Role, WarningSink,
    encode_safe_anthropic_id, ensure_object_root_schema, is_foreign_signature_envelope,
};
use crate::web_search::is_deepseek_flash_model;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::BTreeSet;
use zenpie_plugin::PluginError;

fn resolve_assistant_parts_with_cache<'a>(
    parts: &'a [CanonicalPart],
    is_claude_model: bool,
    is_deepseek: bool,
    prev_adj_assistant_had_thinking: bool,
) -> Cow<'a, [CanonicalPart]> {
    if prev_adj_assistant_had_thinking {
        return Cow::Borrowed(parts);
    }
    let call_ids: Vec<&str> = parts
        .iter()
        .filter_map(|p| match p {
            CanonicalPart::ToolCall { id, .. } if !id.is_empty() => Some(id.as_str()),
            _ => None,
        })
        .collect();
    if call_ids.is_empty() {
        return Cow::Borrowed(parts);
    }

    // 显式携带异构协议签名或原生 sealed 块的消息不走缓存覆盖，保持跨协议隔离行为
    let has_foreign_or_sealed = parts.iter().any(|p| match p {
        CanonicalPart::Thinking {
            signature_protocol,
            sealed,
            ..
        } => {
            sealed.is_some()
                || signature_protocol.is_some_and(|proto| proto != ProtocolKind::Anthropic)
        }
        _ => false,
    });
    if has_foreign_or_sealed {
        return Cow::Borrowed(parts);
    }

    if !is_claude_model {
        let already_has_thinking = parts.iter().any(|p| match p {
            CanonicalPart::Thinking {
                text,
                signature,
                signature_protocol,
                ..
            } => {
                !text.is_empty()
                    || (*signature_protocol == Some(ProtocolKind::Anthropic)
                        && signature
                            .as_deref()
                            .is_some_and(|s| !s.is_empty() && !is_foreign_signature_envelope(s)))
            }
            _ => false,
        });
        if already_has_thinking {
            return Cow::Borrowed(parts);
        }
        let Some(mut cached) = lookup_tool_turn_thinking(&call_ids, false, is_deepseek) else {
            return Cow::Borrowed(parts);
        };
        cached.extend(
            parts
                .iter()
                .filter(|p| !matches!(p, CanonicalPart::Thinking { .. }))
                .cloned(),
        );
        return Cow::Owned(cached);
    }

    let Some(mut cached) = lookup_tool_turn_thinking(&call_ids, true, is_deepseek) else {
        return Cow::Borrowed(parts);
    };
    let existing_signed: Vec<(&str, &str)> = parts
        .iter()
        .filter_map(|p| match p {
            CanonicalPart::Thinking {
                text,
                signature: Some(sig),
                signature_protocol: Some(ProtocolKind::Anthropic),
                ..
            } if !sig.is_empty() && !is_foreign_signature_envelope(sig) => {
                Some((text.as_str(), sig.as_str()))
            }
            _ => None,
        })
        .collect();
    if !existing_signed.is_empty() {
        let sig_overlaps_with_altered_text = existing_signed.iter().any(|(cur_t, cur_s)| {
            cached.iter().any(|cp| match cp {
                CanonicalPart::Thinking {
                    text: cached_t,
                    signature: Some(cached_s),
                    ..
                } => cached_s == cur_s && cached_t != cur_t,
                _ => false,
            })
        });
        if !sig_overlaps_with_altered_text {
            return Cow::Borrowed(parts);
        }
    }
    cached.extend(
        parts
            .iter()
            .filter(|p| !matches!(p, CanonicalPart::Thinking { .. }))
            .cloned(),
    );
    Cow::Owned(cached)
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

pub fn encode_request(
    req: &CanonicalRequest,
    warnings: &mut WarningSink,
) -> Result<Value, PluginError> {
    let lower_model = req.model.trim().to_ascii_lowercase();
    let is_claude_model = is_claude_family_model(&lower_model);
    let is_deepseek = lower_model.contains("deepseek");
    let is_minimax = lower_model.contains("minimax");
    let mut out_msgs: Vec<Value> = Vec::new();
    let mut prev_adj_assistant_had_thinking = false;
    for msg in &req.messages {
        let role_str = match msg.role {
            Role::Assistant => "assistant",
            Role::User | Role::Tool => {
                prev_adj_assistant_had_thinking = false;
                "user"
            }
        };
        let effective_parts = if msg.role == Role::Assistant {
            resolve_assistant_parts_with_cache(
                &msg.parts,
                is_claude_model,
                is_deepseek,
                prev_adj_assistant_had_thinking,
            )
        } else {
            Cow::Borrowed(msg.parts.as_slice())
        };
        let mut results = Vec::new();
        let mut rest = Vec::new();
        for p in effective_parts.iter() {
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
                    } if media_type.eq_ignore_ascii_case("application/pdf") && !data.is_empty() => {
                        rest.push(json!({
                            "type": "document",
                            "source": {
                                "type": "base64",
                                "media_type": "application/pdf",
                                "data": data,
                            }
                        }));
                    }
                    FileSource::Base64 {
                        media_type, data, ..
                    } if media_type
                        .split(';')
                        .next()
                        .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/plain"))
                        && !data.is_empty() =>
                    {
                        if let Some(text) = decode_utf8_base64(data) {
                            rest.push(json!({
                                "type": "document",
                                "source": {
                                    "type": "text",
                                    "media_type": "text/plain",
                                    "data": text,
                                }
                            }));
                        } else {
                            warnings.warn_or_reject(
                                "degraded:file_attachment",
                                "anthropic natively supports PDF and plain-text document attachments only",
                            )?;
                            rest.push(json!({"type": "text", "text": src.attachment_text()}));
                        }
                    }
                    FileSource::Url {
                        media_type, url, ..
                    } if (url.starts_with("https://") || url.starts_with("http://"))
                        && (media_type
                            .as_deref()
                            .is_some_and(|m| m.eq_ignore_ascii_case("application/pdf"))
                            || url.to_ascii_lowercase().ends_with(".pdf")) =>
                    {
                        rest.push(json!({
                            "type": "document",
                            "source": {
                                "type": "url",
                                "url": url,
                            }
                        }));
                    }
                    _ => {
                        warnings.warn_or_reject(
                            "degraded:file_attachment",
                            "anthropic natively supports PDF and plain-text document attachments only",
                        )?;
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
                        // DeepSeek `/anthropic` 拒收 `redacted_thinking`（HTTP 422）
                        if is_deepseek {
                            warnings.note("dropped:redacted_thinking");
                        } else {
                            prev_adj_assistant_had_thinking = true;
                            rest.push(s.raw.clone());
                        }
                        continue;
                    }
                    let valid_anth_sig = (*signature_protocol == Some(ProtocolKind::Anthropic))
                        .then(|| {
                            signature
                                .as_deref()
                                .filter(|s| !s.is_empty() && !is_foreign_signature_envelope(s))
                        })
                        .flatten();
                    if let Some(sig) = valid_anth_sig {
                        prev_adj_assistant_had_thinking = true;
                        rest.push(json!({
                            "type": "thinking",
                            "thinking": text,
                            "signature": sig,
                        }));
                    } else if !is_claude_model && !text.is_empty() {
                        // 非官方 Claude 的 Anthropic 兼容端点（DeepSeek / GLM / MiniMax / Kimi / Qwen 等）不校验加密签名，
                        // 且 DeepSeek `/anthropic` 强制要求多轮 tool_use 回合保留 `content[].thinking`。
                        prev_adj_assistant_had_thinking = true;
                        rest.push(json!({
                            "type": "thinking",
                            "thinking": text,
                            "signature": "",
                        }));
                    } else {
                        warnings.note("dropped:thinking.unsigned_block");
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
                CanonicalPart::WebSearch { .. } | CanonicalPart::Citation(_) => {}
            }
        }
        // tool_result 必须置于该 user 回合的 content 最前面
        results.extend(rest);
        if results.is_empty() {
            continue;
        }
        // user 连续消息先合并（聚合多条 tool_result），assistant 留给 pair_tool_blocks 处理后再合并
        if role_str == "user"
            && let Some(last) = out_msgs.last_mut()
            && last.get("role").and_then(Value::as_str) == Some("user")
            && let Some(prev_blocks) = last.get_mut("content").and_then(Value::as_array_mut)
        {
            prev_blocks.extend(results);
            continue;
        }
        out_msgs.push(json!({"role": role_str, "content": results}));
    }

    // 修复未配对的 tool_use / tool_result（防 Anthropic 400 拒收），再合并残余同角色连续消息
    let mut out_msgs = merge_adjacent_anthropic_msgs(pair_tool_blocks(out_msgs));
    if out_msgs.is_empty() {
        out_msgs.push(json!({"role": "user", "content": [{"type": "text", "text": "."}]}));
    } else if out_msgs[0].get("role").and_then(Value::as_str) != Some("user") {
        out_msgs.insert(
            0,
            json!({"role": "user", "content": [{"type": "text", "text": "[Continuing from previous context...]"}]}),
        );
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
                responses_shape: None,
            });
            stubbed = true;
        }
    }

    let history_missing_thinking_sig = history_has_unsigned_tool_turn(&out_msgs);

    let mut body = Map::new();
    body.insert("model".into(), json!(req.model));
    body.insert("messages".into(), Value::Array(out_msgs));
    body.insert("stream".into(), json!(req.stream));

    let mut merged_sys = req.merged_system(warnings);
    let mut output_config = Map::new();

    if let Some(rf) = &req.response_format {
        match rf {
            CanonicalResponseFormat::Text => {}
            CanonicalResponseFormat::JsonSchema { schema, .. } => {
                if schema_has_map_additional_properties(schema) {
                    warnings.warn_or_reject(
                        "degraded:response_format_map_schema",
                        "anthropic output_config.format requires additionalProperties: false and cannot natively enforce dynamic map/dictionary schemas",
                    )?;
                    let note = format!(
                        "Respond with a single JSON value and nothing else, matching this JSON schema:\n{schema}"
                    );
                    merged_sys = Some(match merged_sys {
                        Some(s) => format!("{s}\n\n{note}"),
                        None => note,
                    });
                } else {
                    output_config.insert(
                        "format".into(),
                        json!({
                            "type": "json_schema",
                            "schema": enforce_anthropic_json_schema(schema),
                        }),
                    );
                }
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

    let mut max_tokens = req
        .max_tokens
        .unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS)
        .max(1);
    let forces_tool_use = !effective_tools.is_empty()
        && !stubbed
        && matches!(
            req.tool_choice,
            Some(CanonicalToolChoice::Required | CanonicalToolChoice::Named(_))
        );
    let adaptive_claude = is_adaptive_claude_model(&req.model);
    let glm_effort_messages = is_glm_effort_messages_model(&lower_model);
    let adaptive_minimax = is_adaptive_minimax_model(&lower_model);
    let minimax_m3_base = is_minimax_m3_base_model(&lower_model);
    let uses_effort_mode =
        adaptive_claude || glm_effort_messages || adaptive_minimax || minimax_m3_base;
    let want_thinking = req.thinking.as_ref().is_some_and(|th| th.enabled);
    let explicit_cap_too_small_for_budget =
        !uses_effort_mode && req.max_tokens.is_some_and(|m| m <= 1024);
    let thinking_enabled = if want_thinking && forces_tool_use {
        warnings.note("disabled:thinking_with_forced_tool_choice");
        false
    } else if want_thinking && history_missing_thinking_sig {
        warnings.note("disabled:thinking_missing_history_signature");
        false
    } else if want_thinking && explicit_cap_too_small_for_budget {
        // 调用方显式指定小 max_tokens（如探活 max_tokens=1 或短分类 <=1024）容不下最低 budget_tokens(1024) 时，
        // 关闭当次 budget thinking，严禁擅自把调用方的 max_tokens 放大至 2048
        warnings.note("disabled:thinking_max_tokens_too_small");
        false
    } else {
        want_thinking
    };

    if let Some(th) = &req.thinking {
        if thinking_enabled {
            if req.temperature.is_some() || req.top_p.is_some() || req.top_k.is_some() {
                warnings.note("omitted:sampling_with_thinking");
            }
            if adaptive_claude || adaptive_minimax {
                if req.max_tokens.is_none() {
                    let min_adaptive_cap = th.effective_budget().saturating_add(8192).max(16_384);
                    if max_tokens < min_adaptive_cap {
                        max_tokens = min_adaptive_cap;
                    }
                }
                body.insert(
                    "thinking".into(),
                    json!({"type": "adaptive", "display": "summarized"}),
                );
                // 未指定强度（如 adaptive 无 effort）时不发 effort，交由厂商默认；
                // Claude 4.6 支持 max 但不支持 xhigh，xhigh 上调为 max（对齐 magpie）
                if let Some(eff) = th.explicit_effort() {
                    let effort = match eff {
                        "minimal" => "low",
                        "xhigh" if is_claude_4_6(&req.model) => "max",
                        other => other,
                    };
                    output_config.insert("effort".into(), json!(effort));
                }
            } else if minimax_m3_base {
                // MiniMax-M3 基础版仅可开关思考、无档位：只发送 adaptive，不带 effort / budget
                body.insert("thinking".into(), json!({"type": "adaptive"}));
            } else if glm_effort_messages {
                body.insert("thinking".into(), json!({"type": "enabled"}));
                let is_glm_5_2 = lower_model.contains("glm-5.2") || lower_model.contains("glm-5-2");
                let effort = match th.effective_effort() {
                    "minimal" | "low" => {
                        if is_glm_5_2 {
                            "high"
                        } else {
                            "low"
                        }
                    }
                    "max" | "ultra" => "max",
                    _ => "high",
                };
                output_config.insert("effort".into(), json!(effort));
            } else {
                let mut budget = th.effective_budget().max(1024);
                if req.max_tokens.is_some() {
                    if max_tokens >= 2048 {
                        if budget >= max_tokens {
                            budget = (max_tokens - 1024).max(1024);
                        }
                    } else {
                        // 1025..=2047：钳制到最低合法 budget=1024，严格满足 budget < max_tokens 且不篡改 max_tokens
                        budget = 1024;
                    }
                } else if max_tokens < budget + 4096 {
                    max_tokens = budget + 4096;
                }
                body.insert(
                    "thinking".into(),
                    json!({"type": "enabled", "budget_tokens": budget}),
                );
            }
        } else if !th.enabled && !is_always_thinking_non_claude(&lower_model) {
            match claude_thinking_off_rule(&lower_model) {
                ClaudeThinkingOffRule::BetweenTools => {
                    body.insert("thinking".into(), json!({"type": "between_tools"}));
                }
                ClaudeThinkingOffRule::CannotDisable => {
                    let eff = match th.effort.as_deref() {
                        Some("minimal") | Some("") | None => "low",
                        Some(other) => other,
                    };
                    output_config.entry("effort").or_insert_with(|| json!(eff));
                }
                ClaudeThinkingOffRule::Disabled => {
                    body.insert("thinking".into(), json!({"type": "disabled"}));
                }
            }
        }
    }
    // DeepSeek `/anthropic` 在未传 `thinking` 时默认开启思考，若目标请求未开启思考（含被安全熔断关闭）必须显式传 `disabled`
    if is_deepseek && !thinking_enabled {
        body.insert("thinking".into(), json!({"type": "disabled"}));
    }

    body.insert("max_tokens".into(), json!(max_tokens));

    // Anthropic 启用 thinking 时禁止传 temperature / top_p / top_k；
    // Opus 4.7+ 与 Claude 5+ 已彻底废弃采样参数，Kimi K2.5+/Coding 锁死采样参数，传任意值均返回 400；
    // MiniMax 要求 temperature 落在左开右闭 `(0.0, 1.0]`，传入 0.0 会返回 400；
    // 其余未开 thinking 的 Claude 4.1+ 禁止同时传 temperature 和 top_p，且 temperature 上限为 1.0。
    if !thinking_enabled {
        if claude_refuses_sampling(&req.model) {
            if req.temperature.is_some() || req.top_p.is_some() || req.top_k.is_some() {
                warnings.note("omitted:sampling_deprecated_for_model");
            }
        } else if is_kimi_locked_sampling_model(&lower_model) {
            if req.temperature.is_some() || req.top_p.is_some() {
                warnings.note("omitted:sampling_locked_for_model");
            }
            if let Some(k) = req.top_k {
                body.insert("top_k".into(), json!(k));
            }
        } else {
            if let Some(t) = req.temperature {
                let clamped = if is_minimax {
                    if t <= 0.0 { 0.01 } else { t.min(1.0) }
                } else {
                    t.clamp(0.0, 1.0)
                };
                body.insert("temperature".into(), json!(clamped));
                if req.top_p.is_some() {
                    warnings.note("omitted:top_p_with_temperature");
                }
            } else if let Some(p) = req.top_p {
                body.insert("top_p".into(), json!(p));
            }
            if let Some(k) = req.top_k {
                body.insert("top_k".into(), json!(k));
            }
        }
    }

    let use_deepseek_flash_web_tools = req.web_search.as_ref().is_some_and(|ws| {
        req.web_search_quirks.deepseek_native_web_tools
            && is_deepseek_flash_model(&req.model)
            && ws.allowed_domains.is_empty()
            && ws.blocked_domains.is_empty()
            && matches!(req.tool_choice, None | Some(CanonicalToolChoice::Auto))
    });
    if use_deepseek_flash_web_tools {
        // DeepSeek flash 切换原生 deepseek_web_search 时需剥离 output_config.effort，避免搜索触发率骤降
        output_config.remove("effort");
    }

    if !output_config.is_empty() {
        body.insert("output_config".into(), Value::Object(output_config));
    }

    if !req.stop.is_empty() {
        body.insert("stop_sequences".into(), json!(req.stop));
    }

    let mut out_tools: Vec<Value> = effective_tools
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
    if let Some(ws) = &req.web_search {
        if use_deepseek_flash_web_tools {
            out_tools.push(json!({
                "type": "deepseek_web_search",
                "name": "web_search",
            }));
            out_tools.push(json!({
                "type": "deepseek_read_url",
                "name": "read_url",
            }));
        } else {
            let ws_type = ws
                .raw_version
                .as_deref()
                .filter(|v| {
                    matches!(
                        *v,
                        "web_search_20250305" | "web_search_20260209" | "web_search_20260318"
                    )
                })
                .unwrap_or("web_search_20250305");
            let mut ws_obj = json!({
                "type": ws_type,
                "name": "web_search",
            });
            if let Some(m) = ws.max_uses {
                ws_obj["max_uses"] = json!(m);
            }
            if !ws.allowed_domains.is_empty() {
                ws_obj["allowed_domains"] = json!(ws.allowed_domains);
            } else if !ws.blocked_domains.is_empty() {
                ws_obj["blocked_domains"] = json!(ws.blocked_domains);
            }
            if let Some(loc) = &ws.user_location
                && !loc.is_empty()
            {
                ws_obj["user_location"] = loc.to_flat_json(true);
            }
            out_tools.push(ws_obj);
        }
    }

    if !out_tools.is_empty() {
        body.insert("tools".into(), Value::Array(out_tools));

        let mut tc_obj = if stubbed && req.web_search.is_none() {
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

/// 检查当前工具循环中的 assistant `tool_use` 回合是否缺少前置签名思考块。
/// Anthropic 启用 thinking 时要求最新工具循环中的 assistant 回合以 `thinking`/`redacted_thinking` 开头。
fn history_has_unsigned_tool_turn(msgs: &[Value]) -> bool {
    // 从后往前检查最近一段尚未被纯用户消息截断的工具循环
    for m in msgs.iter().rev() {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("");
        let Some(blocks) = m.get("content").and_then(Value::as_array) else {
            continue;
        };
        if role == "user" {
            let has_tool_result = blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"));
            if !has_tool_result {
                // 已经越过当前工具循环，更早轮次不阻断新一轮 thinking
                break;
            }
            continue;
        }
        if role == "assistant" {
            // 工具循环内的 assistant 回合以及末尾 assistant 续写（prefill）均要求以 thinking/redacted_thinking 开头
            let starts_with_thinking = blocks
                .first()
                .and_then(|b| b.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|t| matches!(t, "thinking" | "redacted_thinking"));
            if !starts_with_thinking {
                return true;
            }
        }
    }
    false
}

fn merge_adjacent_anthropic_msgs(msgs: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(msgs.len());
    for m in msgs {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
        let blocks = m
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if blocks.is_empty() {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.get("role").and_then(Value::as_str) == Some(role)
            && let Some(prev) = last.get_mut("content").and_then(Value::as_array_mut)
        {
            if role == "assistant" {
                let mut combined = std::mem::take(prev);
                combined.extend(blocks);
                *prev = order_assistant_blocks_calls_last(combined);
            } else {
                prev.extend(blocks);
            }
            continue;
        }
        out.push(json!({"role": role, "content": blocks}));
    }
    out
}

/// 严格按 Anthropic 顺序整理 assistant 内容块：`[thinking/redacted_thinking*, text/other*, tool_use*]`。
fn order_assistant_blocks_calls_last(blocks: Vec<Value>) -> Vec<Value> {
    let mut thoughts = Vec::new();
    let mut middle = Vec::new();
    let mut calls = Vec::new();
    for b in blocks {
        let ty = b.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "thinking" | "redacted_thinking" => thoughts.push(b),
            "tool_use" => calls.push(b),
            _ => middle.push(b),
        }
    }
    thoughts.extend(middle);
    thoughts.extend(calls);
    thoughts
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
