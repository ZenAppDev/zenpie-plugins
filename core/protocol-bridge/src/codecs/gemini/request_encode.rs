use super::request_decode::decode_function_response_body;
use super::schema::{clean_response_schema_for_gemini, clean_tool_schema_for_gemini};
use super::{gemini_func_name, gemini_generation, is_gemini_2_5_pro, normalize_gemini_image_mime};
use crate::ir::{
    CanonicalPart, CanonicalRequest, CanonicalResponseFormat, CanonicalToolChoice, FileSource,
    GEMINI_SKIP_THOUGHT_SIGNATURE, INTERRUPTED_TOOL_NOTE, ImageSource, ProtocolKind, Role,
    WarningSink, is_foreign_signature_envelope,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use zenpie_plugin::PluginError;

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
        let mut pending_gemini_sig: Option<String> = None;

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
                        && let Some(sig) = signature
                            .as_deref()
                            .filter(|s| !s.is_empty() && !is_foreign_signature_envelope(s))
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
                        } else {
                            pending_gemini_sig = Some(sig.to_string());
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
                    if let Some(sig) = thought_signature
                        .as_deref()
                        .filter(|s| !s.is_empty() && !is_foreign_signature_envelope(s))
                        .map(str::to_string)
                        .or_else(|| pending_gemini_sig.take())
                    {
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
