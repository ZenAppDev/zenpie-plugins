//! 同协议原生请求就地预处理（模型名改写、推理注入/钳制、WebSearch 剥离/Quirks/替身工具注入）。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{header, without_headers};

use crate::ir::{
    GEMINI_SKIP_THOUGHT_SIGNATURE, ProtocolKind, RequestMeta, ResponsesToolShape,
    is_foreign_signature_envelope,
};
use crate::reasoning::{clamp_request_token_limits, inject_reasoning_effort_detailed};
use crate::web_search::{
    CanonicalWebSearch, STANDIN_SEARCH_TOOL_FALLBACK_NAME, STANDIN_SEARCH_TOOL_NAME,
    is_anthropic_web_search_type, is_deepseek_flash_model, is_responses_web_search_type,
    parse_string_list, sanitize_synthetic_search_history, standin_search_tool_description,
    standin_search_tool_schema,
};
use crate::{PureRequestOut, ir};

/// 四协议入站原生 `web_search` 声明摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboundWebSearchInfo {
    pub max_uses: Option<u64>,
    pub allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub has_function_tools: bool,
}

impl InboundWebSearchInfo {
    pub fn to_json(&self) -> Value {
        json!({
            "max_uses": self.max_uses,
            "allowed_domains": self.allowed_domains,
            "blocked_domains": self.blocked_domains,
            "has_function_tools": self.has_function_tools,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        Some(Self {
            max_uses: obj.get("max_uses").and_then(Value::as_u64),
            allowed_domains: parse_string_list(obj.get("allowed_domains")),
            blocked_domains: parse_string_list(obj.get("blocked_domains")),
            has_function_tools: obj
                .get("has_function_tools")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }

    pub fn to_canonical(&self) -> CanonicalWebSearch {
        CanonicalWebSearch {
            raw_version: None,
            max_uses: self.max_uses,
            allowed_domains: self.allowed_domains.clone(),
            blocked_domains: self.blocked_domains.clone(),
            search_context_size: None,
            external_web_access: None,
            user_location: None,
        }
    }
}

/// 从已解析的四协议请求体中提取入站 `web_search` 声明。
#[inline(never)]
pub fn extract_inbound_web_search(
    protocol: ProtocolKind,
    req: &Value,
) -> Option<InboundWebSearchInfo> {
    let obj = req.as_object()?;
    match protocol {
        ProtocolKind::Anthropic => {
            let tools = obj.get("tools").and_then(Value::as_array)?;
            let mut found: Option<InboundWebSearchInfo> = None;
            let mut has_fn = false;
            for t in tools {
                let ty = t.get("type").and_then(Value::as_str).unwrap_or("");
                if is_anthropic_web_search_type(ty) {
                    found = Some(InboundWebSearchInfo {
                        max_uses: t.get("max_uses").and_then(Value::as_u64),
                        allowed_domains: parse_string_list(t.get("allowed_domains")),
                        blocked_domains: parse_string_list(t.get("blocked_domains")),
                        has_function_tools: false,
                    });
                } else if t.get("input_schema").is_some() || ty.is_empty() || ty == "custom" {
                    has_fn = true;
                }
            }
            let tc_none = req.pointer("/tool_choice/type").and_then(Value::as_str) == Some("none");
            found.map(|mut info| {
                info.has_function_tools = has_fn && !tc_none;
                info
            })
        }
        ProtocolKind::OpenAiResponses => {
            let tools = obj.get("tools").and_then(Value::as_array)?;
            let mut found: Option<InboundWebSearchInfo> = None;
            let mut has_fn = false;
            for t in tools {
                let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
                if is_responses_web_search_type(ty) {
                    found = Some(InboundWebSearchInfo {
                        max_uses: None,
                        allowed_domains: parse_string_list(t.pointer("/filters/allowed_domains")),
                        blocked_domains: Vec::new(),
                        has_function_tools: false,
                    });
                } else if matches!(ty, "function" | "custom" | "namespace") {
                    has_fn = true;
                }
            }
            let tc_none = obj.get("tool_choice").and_then(Value::as_str) == Some("none");
            found.map(|mut info| {
                info.has_function_tools = has_fn && !tc_none;
                info
            })
        }
        ProtocolKind::OpenAiChat => {
            let mut found = obj.get("web_search_options").is_some_and(Value::is_object);
            if !found
                && let Some(plugins) = obj.get("plugins").and_then(Value::as_array)
                && plugins
                    .iter()
                    .any(|p| p.get("id").and_then(Value::as_str) == Some("web"))
            {
                found = true;
            }
            let mut has_fn = false;
            if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
                for t in tools {
                    let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
                    if (ty == "web_search" || ty.starts_with("web_search_"))
                        && t.get("function").is_none()
                    {
                        found = true;
                    } else {
                        has_fn = true;
                    }
                }
            }
            if !found {
                return None;
            }
            let tc_none = obj.get("tool_choice").and_then(Value::as_str) == Some("none");
            Some(InboundWebSearchInfo {
                max_uses: None,
                allowed_domains: Vec::new(),
                blocked_domains: Vec::new(),
                has_function_tools: has_fn && !tc_none,
            })
        }
        ProtocolKind::Gemini => {
            let tools = obj.get("tools").and_then(Value::as_array)?;
            let mut found = false;
            let mut has_fn = false;
            for group in tools {
                if let Some(g) = group.as_object() {
                    if g.contains_key("googleSearch") || g.contains_key("google_search") {
                        found = true;
                    }
                    if g.get("functionDeclarations")
                        .or_else(|| g.get("function_declarations"))
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty())
                    {
                        has_fn = true;
                    }
                }
            }
            if !found {
                return None;
            }
            let tc_none = req
                .pointer("/toolConfig/functionCallingConfig/mode")
                .or_else(|| req.pointer("/tool_config/function_calling_config/mode"))
                .and_then(Value::as_str)
                .is_some_and(|m| m.eq_ignore_ascii_case("none"));
            Some(InboundWebSearchInfo {
                max_uses: None,
                allowed_domains: Vec::new(),
                blocked_domains: Vec::new(),
                has_function_tools: has_fn && !tc_none,
            })
        }
    }
}

/// 同协议原生 WebSearch 上游兼容性微调。
#[inline(never)]
pub fn apply_same_protocol_native_quirks(
    proto: ProtocolKind,
    model_id: &str,
    quirks: &[String],
    req: &mut Value,
) {
    let Some(obj) = req.as_object_mut() else {
        return;
    };
    let has_quirk = |tag: &str| quirks.iter().any(|q| q.eq_ignore_ascii_case(tag));
    match proto {
        ProtocolKind::OpenAiResponses => {
            let ark = has_quirk("ark_minimal_tool");
            let omit_sources = ark || has_quirk("omit_include_sources");
            if omit_sources && let Some(inc) = obj.get_mut("include").and_then(Value::as_array_mut)
            {
                inc.retain(|v| v.as_str() != Some("web_search_call.action.sources"));
                if inc.is_empty() {
                    obj.remove("include");
                }
            }
            if ark && let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                for t in tools.iter_mut() {
                    let Some(tobj) = t.as_object_mut() else {
                        continue;
                    };
                    let ty = tobj.get("type").and_then(Value::as_str).unwrap_or("");
                    if is_responses_web_search_type(ty) {
                        tobj.insert("type".into(), json!("web_search"));
                        tobj.remove("filters");
                        tobj.remove("search_context_size");
                        tobj.remove("external_web_access");
                        if let Some(loc) =
                            tobj.get_mut("user_location").and_then(Value::as_object_mut)
                        {
                            loc.remove("timezone");
                        }
                    }
                }
            }
        }
        ProtocolKind::OpenAiChat => {
            if has_quirk("openrouter_web_plugin") {
                obj.remove("web_search_options");
                let plugins = obj
                    .entry("plugins".to_string())
                    .or_insert_with(|| json!([]));
                if let Some(arr) = plugins.as_array_mut()
                    && !arr
                        .iter()
                        .any(|p| p.get("id").and_then(Value::as_str) == Some("web"))
                {
                    arr.push(json!({"id": "web"}));
                }
            }
        }
        ProtocolKind::Anthropic
            if has_quirk("deepseek_native_web_tools") && is_deepseek_flash_model(model_id) =>
        {
            let tc_auto = obj
                .get("tool_choice")
                .and_then(|tc| tc.get("type"))
                .and_then(Value::as_str)
                .is_none_or(|t| t == "auto");
            let has_domains = obj
                .get("tools")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|t| {
                        t.get("type")
                            .and_then(Value::as_str)
                            .is_some_and(is_anthropic_web_search_type)
                            && (t
                                .get("allowed_domains")
                                .and_then(Value::as_array)
                                .is_some_and(|a| !a.is_empty())
                                || t.get("blocked_domains")
                                    .and_then(Value::as_array)
                                    .is_some_and(|a| !a.is_empty()))
                    })
                });
            if tc_auto
                && !has_domains
                && let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut)
            {
                let had_ws = tools.iter().any(|t| {
                    t.get("type")
                        .and_then(Value::as_str)
                        .is_some_and(is_anthropic_web_search_type)
                });
                if had_ws {
                    tools.retain(|t| {
                        !t.get("type")
                            .and_then(Value::as_str)
                            .is_some_and(is_anthropic_web_search_type)
                    });
                    tools.push(json!({"type": "deepseek_web_search", "name": "web_search"}));
                    tools.push(json!({"type": "deepseek_read_url", "name": "read_url"}));
                    if let Some(oc) = obj.get_mut("output_config").and_then(Value::as_object_mut) {
                        oc.remove("effort");
                        if oc.is_empty() {
                            obj.remove("output_config");
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

/// 就地剥离四协议请求体中的原生 WebSearch 工具声明。
#[inline(never)]
pub fn strip_native_web_search_in_place(protocol: ProtocolKind, req: &mut Value) {
    let Some(obj) = req.as_object_mut() else {
        return;
    };
    match protocol {
        ProtocolKind::Anthropic => {
            if let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                tools.retain(|t| {
                    !t.get("type")
                        .and_then(Value::as_str)
                        .is_some_and(is_anthropic_web_search_type)
                });
                if tools.is_empty() {
                    obj.remove("tools");
                    obj.remove("tool_choice");
                }
            }
        }
        ProtocolKind::OpenAiResponses => {
            if let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                tools.retain(|t| {
                    !t.get("type")
                        .and_then(Value::as_str)
                        .is_some_and(is_responses_web_search_type)
                });
                if tools.is_empty() {
                    obj.remove("tools");
                }
            }
            if let Some(inc) = obj.get_mut("include").and_then(Value::as_array_mut) {
                inc.retain(|v| v.as_str() != Some("web_search_call.action.sources"));
                if inc.is_empty() {
                    obj.remove("include");
                }
            }
        }
        ProtocolKind::OpenAiChat => {
            obj.remove("web_search_options");
            if let Some(plugins) = obj.get_mut("plugins").and_then(Value::as_array_mut) {
                plugins.retain(|p| p.get("id").and_then(Value::as_str) != Some("web"));
                if plugins.is_empty() {
                    obj.remove("plugins");
                }
            }
            if let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                tools.retain(|t| {
                    let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
                    !((ty == "web_search" || ty.starts_with("web_search_"))
                        && t.get("function").is_none())
                });
                if tools.is_empty() {
                    obj.remove("tools");
                }
            }
        }
        ProtocolKind::Gemini => {
            if let Some(tools) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                for g in tools.iter_mut() {
                    if let Some(gobj) = g.as_object_mut() {
                        gobj.remove("googleSearch");
                        gobj.remove("google_search");
                    }
                }
                tools.retain(|g| g.as_object().is_some_and(|m| !m.is_empty()));
                if tools.is_empty() {
                    obj.remove("tools");
                }
            }
        }
    }
}

fn standin_schema_and_desc(inb: &InboundWebSearchInfo) -> (String, Value) {
    (
        standin_search_tool_description(&inb.allowed_domains, &inb.blocked_domains),
        standin_search_tool_schema().clone(),
    )
}

fn pick_standin_name(existing: &BTreeSet<String>) -> String {
    if !existing.contains(STANDIN_SEARCH_TOOL_NAME) {
        return STANDIN_SEARCH_TOOL_NAME.to_string();
    }
    if !existing.contains(STANDIN_SEARCH_TOOL_FALLBACK_NAME) {
        return STANDIN_SEARCH_TOOL_FALLBACK_NAME.to_string();
    }
    for n in 2..=64 {
        let cand = format!("{STANDIN_SEARCH_TOOL_FALLBACK_NAME}_{n}");
        if !existing.contains(&cand) {
            return cand;
        }
    }
    STANDIN_SEARCH_TOOL_FALLBACK_NAME.to_string()
}

/// 剥离原生搜索工具并在同协议请求中注入碰撞安全的替身函数工具，返回注入的工具名。
#[inline(never)]
pub fn inject_target_standin_tool(
    proto: ProtocolKind,
    req: &mut Value,
    inb: &InboundWebSearchInfo,
) -> String {
    strip_native_web_search_in_place(proto, req);
    let Some(obj) = req.as_object_mut() else {
        return STANDIN_SEARCH_TOOL_NAME.to_string();
    };
    let mut existing = BTreeSet::new();
    if let Some(tools) = obj.get("tools").and_then(Value::as_array) {
        for t in tools {
            if let Some(n) = t
                .get("name")
                .or_else(|| t.pointer("/function/name"))
                .and_then(Value::as_str)
            {
                existing.insert(n.to_string());
            }
            if let Some(decls) = t
                .get("functionDeclarations")
                .or_else(|| t.get("function_declarations"))
                .and_then(Value::as_array)
            {
                for d in decls {
                    if let Some(n) = d.get("name").and_then(Value::as_str) {
                        existing.insert(n.to_string());
                    }
                }
            }
        }
    }
    let standin = pick_standin_name(&existing);
    let (desc, schema) = standin_schema_and_desc(inb);
    match proto {
        ProtocolKind::Anthropic => {
            let tools = obj.entry("tools".to_string()).or_insert_with(|| json!([]));
            if let Some(arr) = tools.as_array_mut() {
                arr.push(json!({
                    "name": standin,
                    "description": desc,
                    "input_schema": schema,
                }));
            }
        }
        ProtocolKind::OpenAiResponses => {
            let tools = obj.entry("tools".to_string()).or_insert_with(|| json!([]));
            if let Some(arr) = tools.as_array_mut() {
                arr.push(json!({
                    "type": "function",
                    "name": standin,
                    "description": desc,
                    "parameters": schema,
                    "strict": false,
                }));
            }
        }
        ProtocolKind::OpenAiChat => {
            let tools = obj.entry("tools".to_string()).or_insert_with(|| json!([]));
            if let Some(arr) = tools.as_array_mut() {
                arr.push(json!({
                    "type": "function",
                    "function": {
                        "name": standin,
                        "description": desc,
                        "parameters": schema,
                    }
                }));
            }
        }
        ProtocolKind::Gemini => {
            let decl = json!({
                "name": standin,
                "description": desc,
                "parameters": schema,
            });
            let tools = obj.entry("tools".to_string()).or_insert_with(|| json!([]));
            if let Some(arr) = tools.as_array_mut() {
                if let Some(first_decls) = arr.iter_mut().find_map(|g| {
                    g.get_mut("functionDeclarations")
                        .and_then(Value::as_array_mut)
                }) {
                    first_decls.push(decl);
                } else {
                    arr.push(json!({"functionDeclarations": [decl]}));
                }
            }
        }
    }
    standin
}

/// 从目标协议请求体中移除注入的替身搜索函数工具。
#[inline(never)]
pub fn remove_standin_tool_from_target(proto: ProtocolKind, req: &mut Value, standin: &str) {
    let Some(obj) = req.as_object_mut() else {
        return;
    };
    match proto {
        ProtocolKind::Anthropic | ProtocolKind::OpenAiResponses => {
            if let Some(arr) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                arr.retain(|t| t.get("name").and_then(Value::as_str) != Some(standin));
                if arr.is_empty() {
                    obj.remove("tools");
                    obj.remove("tool_choice");
                }
            }
        }
        ProtocolKind::OpenAiChat => {
            if let Some(arr) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                arr.retain(|t| {
                    t.pointer("/function/name").and_then(Value::as_str) != Some(standin)
                });
                if arr.is_empty() {
                    obj.remove("tools");
                    obj.remove("tool_choice");
                }
            }
        }
        ProtocolKind::Gemini => {
            if let Some(arr) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                for g in arr.iter_mut() {
                    if let Some(decls) = g
                        .get_mut("functionDeclarations")
                        .and_then(Value::as_array_mut)
                    {
                        decls.retain(|d| d.get("name").and_then(Value::as_str) != Some(standin));
                    }
                }
                arr.retain(|g| {
                    g.as_object().is_some_and(|m| {
                        m.iter().any(|(k, v)| {
                            k != "functionDeclarations"
                                || v.as_array().is_some_and(|a| !a.is_empty())
                        })
                    })
                });
                if arr.is_empty() {
                    obj.remove("tools");
                    obj.remove("toolConfig");
                }
            }
        }
    }
}

/// 同协议请求预处理时剥离历史中残留的跨协议 `zp_sig:*` 思维签名信封，防止切回原生上游时触发 400。
/// 返回 `(是否修改了请求体, 是否因剥离签名导致工具轮缺少合法签名而需抑制重新注入 thinking)`。
fn strip_foreign_signatures_in_place(
    proto: ProtocolKind,
    target_model: &str,
    body: &mut Value,
) -> (bool, bool) {
    let mut changed = false;
    let mut suppress_thinking = false;
    match proto {
        ProtocolKind::Anthropic => {
            let mut stripped_any = false;
            let mut has_unsigned_tool_turn = false;
            if let Some(msgs) = body.get_mut("messages").and_then(Value::as_array_mut) {
                for msg in msgs {
                    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
                        continue;
                    }
                    let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                        continue;
                    };
                    let before = blocks.len();
                    blocks.retain(|b| {
                        !(b.get("type").and_then(Value::as_str) == Some("thinking")
                            && b.get("signature")
                                .and_then(Value::as_str)
                                .is_some_and(is_foreign_signature_envelope))
                    });
                    if blocks.len() != before {
                        changed = true;
                        stripped_any = true;
                        if blocks.is_empty() {
                            blocks.push(json!({"type": "text", "text": "."}));
                        }
                    }
                    let has_tool = blocks
                        .iter()
                        .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"));
                    let has_valid_sig = blocks.iter().any(|b| {
                        let ty = b.get("type").and_then(Value::as_str);
                        ty == Some("redacted_thinking")
                            || (ty == Some("thinking")
                                && b.get("signature").and_then(Value::as_str).is_some_and(|s| {
                                    !s.is_empty() && !is_foreign_signature_envelope(s)
                                }))
                    });
                    if has_tool && !has_valid_sig {
                        has_unsigned_tool_turn = true;
                    }
                }
            }
            if stripped_any && has_unsigned_tool_turn {
                suppress_thinking = true;
                if body
                    .get("thinking")
                    .and_then(|t| t.get("type"))
                    .and_then(Value::as_str)
                    .is_some_and(|ty| matches!(ty, "enabled" | "adaptive"))
                    && let Some(obj) = body.as_object_mut()
                {
                    obj.remove("thinking");
                    changed = true;
                }
            }
        }
        ProtocolKind::OpenAiResponses => {
            if let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) {
                let before = items.len();
                items.retain(|item| {
                    !(item.get("type").and_then(Value::as_str) == Some("reasoning")
                        && item
                            .get("encrypted_content")
                            .and_then(Value::as_str)
                            .is_some_and(is_foreign_signature_envelope))
                });
                if items.len() != before {
                    changed = true;
                }
            }
        }
        ProtocolKind::Gemini => {
            if let Some(contents) = body.get_mut("contents").and_then(Value::as_array_mut) {
                for c in contents {
                    let Some(parts) = c.get_mut("parts").and_then(Value::as_array_mut) else {
                        continue;
                    };
                    let mut out = Vec::with_capacity(parts.len());
                    let mut turn_changed = false;
                    for mut part in std::mem::take(parts) {
                        let foreign = part
                            .get("thoughtSignature")
                            .or_else(|| part.get("thought_signature"))
                            .and_then(Value::as_str)
                            .is_some_and(is_foreign_signature_envelope);
                        if !foreign {
                            out.push(part);
                            continue;
                        }
                        changed = true;
                        turn_changed = true;
                        let is_fc = part.get("functionCall").is_some()
                            || part.get("function_call").is_some();
                        let is_thought = part.get("thought").and_then(Value::as_bool) == Some(true);
                        if is_fc {
                            if let Some(m) = part.as_object_mut() {
                                m.remove("thought_signature");
                                m.insert(
                                    "thoughtSignature".into(),
                                    json!(GEMINI_SKIP_THOUGHT_SIGNATURE),
                                );
                            }
                            out.push(part);
                        } else if !is_thought {
                            if let Some(m) = part.as_object_mut() {
                                m.remove("thoughtSignature");
                                m.remove("thought_signature");
                            }
                            out.push(part);
                        }
                    }
                    if turn_changed && out.is_empty() {
                        out.push(json!({"text": "."}));
                    }
                    *parts = out;
                }
            }
        }
        ProtocolKind::OpenAiChat => {
            let lower_target = target_model.trim().to_ascii_lowercase();
            let bare_target = lower_target.rsplit('/').next().unwrap_or(&lower_target);
            let is_gemini_target =
                bare_target.starts_with("gemini") || lower_target.starts_with("google/");
            if let Some(msgs) = body.get_mut("messages").and_then(Value::as_array_mut) {
                for msg in msgs {
                    let Some(tcs) = msg.get_mut("tool_calls").and_then(Value::as_array_mut) else {
                        continue;
                    };
                    for (idx, tc) in tcs.iter_mut().enumerate() {
                        let is_foreign = tc
                            .pointer("/extra_content/google/thought_signature")
                            .and_then(Value::as_str)
                            .is_some_and(is_foreign_signature_envelope);
                        if !is_foreign {
                            continue;
                        }
                        changed = true;
                        if is_gemini_target && idx == 0 {
                            tc["extra_content"]["google"]["thought_signature"] =
                                json!(GEMINI_SKIP_THOUGHT_SIGNATURE);
                        } else if let Some(tc_obj) = tc.as_object_mut() {
                            let remove_ec = if let Some(ec) = tc_obj
                                .get_mut("extra_content")
                                .and_then(Value::as_object_mut)
                            {
                                let remove_g = if let Some(g) =
                                    ec.get_mut("google").and_then(Value::as_object_mut)
                                {
                                    g.remove("thought_signature");
                                    g.is_empty()
                                } else {
                                    false
                                };
                                if remove_g {
                                    ec.remove("google");
                                }
                                ec.is_empty()
                            } else {
                                false
                            };
                            if remove_ec {
                                tc_obj.remove("extra_content");
                            }
                        }
                    }
                }
            }
        }
    }
    (changed, suppress_thinking)
}

/// 同协议（非转译）请求体预处理与 400 重试推理/上限改写入口。
#[inline(never)]
pub fn prepare_same_protocol_pure(
    ctx: &Value,
    req_headers: &Value,
    raw_body: &[u8],
) -> Result<PureRequestOut, PluginError> {
    prepare_same_protocol_pure_with_url(ctx, req_headers, raw_body, "/")
}

/// 同协议（非转译）请求体预处理（支持缺省模型名时保留原始 `default_url`）。
#[inline(never)]
pub fn prepare_same_protocol_pure_with_url(
    ctx: &Value,
    req_headers: &Value,
    raw_body: &[u8],
    default_url: &str,
) -> Result<PureRequestOut, PluginError> {
    let proto_raw = ir::get_non_empty_str_val(ctx, &["protocol", "to_protocol", "from_protocol"])
        .unwrap_or_default();
    let proto = ProtocolKind::parse(proto_raw)?;
    let inbound_model = ctx
        .get("inbound_model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let target_model = ir::get_non_empty_str_val(ctx, &["upstream_model", "target_model"])
        .unwrap_or(inbound_model);
    let stream = ctx.get("stream").and_then(Value::as_bool).unwrap_or(false);

    let mut body_json: Value = serde_json::from_slice(raw_body)
        .map_err(|e| PluginError::invalid_input(format!("invalid JSON request body: {e}")))?;

    let (sig_stripped, suppress_thinking) =
        strip_foreign_signatures_in_place(proto, target_model, &mut body_json);
    let mut mutated = sig_stripped;
    if ctx
        .get("sanitize_synthetic_search")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && sanitize_synthetic_search_history(proto, &mut body_json)
    {
        mutated = true;
    }

    if ctx
        .get("rewrite_model_field")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && proto != ProtocolKind::Gemini
        && !target_model.is_empty()
        && body_json.get("model").and_then(Value::as_str) != Some(target_model)
    {
        body_json["model"] = json!(target_model);
        mutated = true;
    }

    let model_max_output = ctx.get("model_max_output").and_then(Value::as_u64);
    let effective_context_cap = ctx.get("effective_context_cap").and_then(Value::as_u64);
    let effective_output_cap = match (model_max_output, effective_context_cap) {
        (Some(o), Some(c)) if o > 0 && c > 0 => Some(o.min(c)),
        (Some(o), _) if o > 0 => Some(o),
        (_, Some(c)) if c > 0 => Some(c),
        _ => None,
    };
    if effective_output_cap.is_some()
        && clamp_request_token_limits(
            proto,
            &mut body_json,
            model_max_output,
            effective_context_cap,
        )
    {
        mutated = true;
    }

    let mut applied_effort = None;
    if !suppress_thinking && let Some(eff) = ir::get_non_empty_str_val(ctx, &["reasoning_effort"]) {
        let outcome = inject_reasoning_effort_detailed(
            &mut body_json,
            proto,
            target_model,
            effective_output_cap,
            eff,
            ctx.get("model_capabilities"),
            false,
        );
        if outcome.mutated {
            mutated = true;
        }
        if outcome.applied {
            applied_effort = Some(eff.to_string());
            if effective_output_cap.is_some() {
                clamp_request_token_limits(
                    proto,
                    &mut body_json,
                    model_max_output,
                    effective_context_cap,
                );
            }
        }
    }

    let mut emulated_search_tool = None;
    let mut emulated_search_config = None;
    if let Some(ws_cfg) = ctx.get("web_search").and_then(Value::as_object) {
        let action = ws_cfg
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match action.as_str() {
            "strip" | "drop" => {
                strip_native_web_search_in_place(proto, &mut body_json);
                mutated = true;
            }
            "native" => {
                let quirks = parse_string_list(ws_cfg.get("quirks"));
                if !quirks.is_empty() {
                    apply_same_protocol_native_quirks(proto, target_model, &quirks, &mut body_json);
                    mutated = true;
                }
            }
            "emulate" => {
                let inb = ws_cfg
                    .get("inbound")
                    .and_then(InboundWebSearchInfo::from_json)
                    .or_else(|| extract_inbound_web_search(proto, &body_json))
                    .unwrap_or_default();
                let standin = inject_target_standin_tool(proto, &mut body_json, &inb);
                emulated_search_tool = Some(standin);
                emulated_search_config = Some(inb.to_canonical());
                mutated = true;
            }
            _ => {}
        }
    }

    let out_bytes = if mutated {
        serde_json::to_vec(&body_json)
            .map_err(|e| PluginError::internal(format!("serialize prepared request: {e}")))?
    } else {
        raw_body.to_vec()
    };
    let out_url = if proto == ProtocolKind::Gemini && target_model.trim().is_empty() {
        default_url.to_string()
    } else {
        proto.endpoint_path(target_model, stream)
    };
    let mut out_headers = without_headers(req_headers, &["content-length"]);
    if out_headers.iter().all(|h| {
        !h.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case("content-type"))
    }) {
        out_headers.push(header("content-type", "application/json"));
    }

    let mut responses_tools = BTreeMap::new();
    if proto == ProtocolKind::OpenAiResponses
        && let Some(tools) = body_json.get("tools").and_then(Value::as_array)
    {
        for t in tools {
            let ty = t.get("type").and_then(Value::as_str).unwrap_or("function");
            match ty {
                "custom" => {
                    if let Some(name) = t.get("name").and_then(Value::as_str)
                        && !name.is_empty()
                    {
                        responses_tools.insert(
                            name.to_string(),
                            ResponsesToolShape {
                                is_custom: true,
                                namespace: None,
                                raw_name: name.to_string(),
                            },
                        );
                    }
                }
                "namespace" => {
                    if let Some(ns) = t
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        && let Some(inner) = t.get("tools").and_then(Value::as_array)
                    {
                        for it in inner {
                            let ity = it.get("type").and_then(Value::as_str).unwrap_or("function");
                            if let Some(raw_name) = it.get("name").and_then(Value::as_str)
                                && !raw_name.is_empty()
                            {
                                responses_tools.insert(
                                    format!("{ns}__{raw_name}"),
                                    ResponsesToolShape {
                                        is_custom: ity == "custom",
                                        namespace: Some(ns.to_string()),
                                        raw_name: raw_name.to_string(),
                                    },
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let meta_base = RequestMeta {
        inbound_model: inbound_model.to_string(),
        target_model: target_model.to_string(),
        stream,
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
    let mut meta = meta_base.to_json();
    if let Some(obj) = meta.as_object_mut() {
        obj.insert("mutated".into(), json!(mutated));
        if let Some(eff) = applied_effort {
            obj.insert("applied_reasoning_effort".into(), json!(eff));
        }
    }

    Ok(PureRequestOut {
        url: out_url,
        headers: out_headers,
        body: out_bytes,
        meta,
        warnings: Vec::new(),
    })
}
