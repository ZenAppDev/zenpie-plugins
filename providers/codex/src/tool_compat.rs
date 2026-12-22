//! ChatGPT Codex 工具名称清洗、Function Tool `strict` 降级、Responses Lite 识别与历史 `web_search_call` 重放补丁。
//!
//! 按 ChatGPT Codex 后端与 `codex-rs` 校验规则提供纯函数兼容规整。

use serde_json::{Map, Value, json};
use zenpie_plugins_kit::{hex_lower, sha256_digest};

/// 允许出现在 strict schema 中的关键字白名单（对齐 ChatGPT 后端语法编译器实测结果）。
const STRICT_SCHEMA_KEYS: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "anyOf",
    "$ref",
    "$defs",
    "definitions",
    "enum",
    "const",
    "description",
    "title",
    "default",
    "pattern",
    "format",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minItems",
    "maxItems",
    "$schema",
    "$id",
    "$comment",
    "examples",
];

const SCHEMA_MAP_KEYS: &[&str] = &[
    "properties",
    "$defs",
    "definitions",
    "patternProperties",
    "dependentSchemas",
];

const SCHEMA_ONE_KEYS: &[&str] = &[
    "items",
    "additionalProperties",
    "not",
    "if",
    "then",
    "else",
    "contains",
    "propertyNames",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentSchema",
];

const SCHEMA_LIST_KEYS: &[&str] = &["anyOf", "oneOf", "allOf", "prefixItems"];

fn is_codex_tool_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')
}

/// 判断工具名是否符合 ChatGPT 后端 `^[a-zA-Z0-9_.-]+$` 要求。
pub fn is_valid_codex_tool_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(is_codex_tool_name_char)
}

/// 将不合法的工具名规整为 ChatGPT 后端接受的形式：合法原样返回，
/// 否则非法字节替换为 `_`、截断至 55 字节并追加 `_<sha256前4字节hex>`，确保稳定且防碰撞。
pub fn codex_tool_name(name: &str) -> String {
    if is_valid_codex_tool_name(name) {
        return name.to_string();
    }
    let bytes = name.as_bytes();
    let mut prefix = Vec::with_capacity(bytes.len().min(55));
    for &b in bytes.iter().take(55) {
        if is_codex_tool_name_char(b) {
            prefix.push(b);
        } else {
            prefix.push(b'_');
        }
    }
    let digest = sha256_digest(bytes);
    let suffix = hex_lower(&digest[..4]);
    let prefix_str = String::from_utf8(prefix).unwrap_or_default();
    format!("{prefix_str}_{suffix}")
}

fn record_renamed(out: &mut Vec<(String, String)>, clean: &str, original: &str) {
    if !out.iter().any(|(c, _)| c == clean) {
        out.push((clean.to_string(), original.to_string()));
    }
}

fn fix_tool_name_field(
    obj: &mut Map<String, Value>,
    renamed: Option<&mut Vec<(String, String)>>,
) -> bool {
    let Some(name) = obj.get("name").and_then(Value::as_str) else {
        return false;
    };
    let clean = codex_tool_name(name);
    if clean != name {
        if let Some(list) = renamed {
            record_renamed(list, &clean, name);
        }
        obj.insert("name".into(), Value::String(clean));
        return true;
    }
    false
}

fn sanitize_tools_array_names(
    tools: &mut [Value],
    mut renamed: Option<&mut Vec<(String, String)>>,
) -> bool {
    let mut changed = false;
    for tool in tools.iter_mut() {
        let Some(obj) = tool.as_object_mut() else {
            continue;
        };
        let ty = obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match ty.as_str() {
            "function" | "custom" => {
                if fix_tool_name_field(obj, renamed.as_deref_mut()) {
                    changed = true;
                }
            }
            "namespace" => {
                if let Some(Value::Array(nested)) = obj.get_mut("tools")
                    && sanitize_tools_array_names(nested, renamed.as_deref_mut())
                {
                    changed = true;
                }
            }
            _ => {}
        }
    }
    changed
}

/// 清洗请求体 `tools`、`input`（含 `function_call`/`custom_tool_call`/`additional_tools`/`tool_search_output`）
/// 及 `tool_choice` 中的非法工具名，返回已改名的声明工具映射 `(cleaned_name, original_name)` 供响应侧反向还原。
pub fn sanitize_tool_names_with_map(obj: &mut Map<String, Value>) -> Vec<(String, String)> {
    let mut renamed = Vec::new();
    if let Some(Value::Array(tools)) = obj.get_mut("tools") {
        sanitize_tools_array_names(tools, Some(&mut renamed));
    }
    if let Some(Value::Array(items)) = obj.get_mut("input") {
        for item in items.iter_mut() {
            let Some(m) = item.as_object_mut() else {
                continue;
            };
            let ty = m
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            match ty.as_str() {
                "function_call" | "custom_tool_call" => {
                    fix_tool_name_field(m, None);
                }
                "additional_tools" => {
                    if let Some(Value::Array(nested)) = m.get_mut("tools") {
                        sanitize_tools_array_names(nested, Some(&mut renamed));
                    }
                }
                "tool_search_output" => {
                    if let Some(Value::Array(nested)) = m.get_mut("tools") {
                        sanitize_tools_array_names(nested, Some(&mut renamed));
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(Value::Object(tc)) = obj.get_mut("tool_choice") {
        let ty = tc
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match ty.as_str() {
            "function" | "custom" => {
                fix_tool_name_field(tc, None);
            }
            "allowed_tools" => {
                if let Some(Value::Array(nested)) = tc.get_mut("tools") {
                    sanitize_tools_array_names(nested, None);
                }
            }
            _ => {}
        }
    }
    renamed
}

fn lookup_original_tool_name<'a>(
    renamed: &'a [(String, String)],
    cleaned: &str,
) -> Option<&'a str> {
    renamed
        .iter()
        .find(|(c, _)| c == cleaned)
        .map(|(_, orig)| orig.as_str())
}

fn restore_item_tool_name(item: &mut Value, renamed: &[(String, String)]) -> bool {
    let Some(obj) = item.as_object_mut() else {
        return false;
    };
    let ty = obj.get("type").and_then(Value::as_str).unwrap_or_default();
    if !matches!(ty, "function_call" | "custom_tool_call") {
        return false;
    }
    let Some(cur) = obj.get("name").and_then(Value::as_str) else {
        return false;
    };
    let Some(orig) = lookup_original_tool_name(renamed, cur) else {
        return false;
    };
    obj.insert("name".into(), Value::String(orig.to_string()));
    true
}

/// 将 Responses JSON（单个终态对象或单个 SSE 事件载荷）中被清洗的工具名还原回客户端声明的原名。
pub fn restore_tool_names_in_value(val: &mut Value, renamed: &[(String, String)]) -> bool {
    if renamed.is_empty() {
        return false;
    }
    let Some(obj) = val.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(item) = obj.get_mut("item")
        && restore_item_tool_name(item, renamed)
    {
        changed = true;
    }
    if let Some(Value::Array(output)) = obj.get_mut("output") {
        for item in output.iter_mut() {
            if restore_item_tool_name(item, renamed) {
                changed = true;
            }
        }
    }
    if let Some(resp) = obj.get_mut("response")
        && restore_tool_names_in_value(resp, renamed)
    {
        changed = true;
    }
    changed
}

fn restore_sse_line(chunk: &str, renamed: &[(String, String)], out: &mut String) {
    let (line, nl) = match chunk.strip_suffix('\n') {
        Some(l) => match l.strip_suffix('\r') {
            Some(cr) => (cr, "\r\n"),
            None => (l, "\n"),
        },
        None => (chunk, ""),
    };
    if let Some(rest) = line.strip_prefix("data:") {
        let trimmed = rest.trim();
        if trimmed.starts_with('{')
            && renamed.iter().any(|(c, _)| trimmed.contains(c.as_str()))
            && let Ok(mut parsed) = serde_json::from_str::<Value>(trimmed)
            && restore_tool_names_in_value(&mut parsed, renamed)
            && let Ok(serialized) = serde_json::to_string(&parsed)
        {
            out.push_str("data: ");
            out.push_str(&serialized);
            out.push_str(nl);
            return;
        }
    }
    out.push_str(chunk);
}

pub struct SseToolNameRestorer<'a> {
    renamed: &'a [(String, String)],
    pending: Vec<u8>,
}

impl<'a> SseToolNameRestorer<'a> {
    pub fn new(renamed: &'a [(String, String)]) -> Self {
        Self {
            renamed,
            pending: Vec::new(),
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.renamed.is_empty() {
            return chunk.to_vec();
        }
        self.pending.extend_from_slice(chunk);
        let Some(last_nl) = self.pending.iter().rposition(|&b| b == b'\n') else {
            return Vec::new();
        };
        let complete = self.pending[..=last_nl].to_vec();
        self.pending.drain(..=last_nl);
        let text = String::from_utf8_lossy(&complete);
        let mut out = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            restore_sse_line(line, self.renamed, &mut out);
        }
        out.into_bytes()
    }

    pub fn finish(&mut self) -> Vec<u8> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        let rem = std::mem::take(&mut self.pending);
        let text = String::from_utf8_lossy(&rem);
        let mut out = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            restore_sse_line(line, self.renamed, &mut out);
        }
        out.into_bytes()
    }
}

pub fn restore_tool_names_in_sse(raw_sse: &[u8], renamed: &[(String, String)]) -> Vec<u8> {
    if renamed.is_empty() {
        return raw_sse.to_vec();
    }
    let mut restorer = SseToolNameRestorer::new(renamed);
    let mut out = restorer.push(raw_sse);
    out.extend_from_slice(&restorer.finish());
    out
}

fn audio_mime_for_format(format: &str) -> &'static str {
    match format.trim().to_ascii_lowercase().as_str() {
        "mp3" | "mpeg" | "audio/mpeg" | "audio/mp3" => "audio/mpeg",
        "m4a" | "mp4" | "audio/mp4" | "audio/m4a" => "audio/mp4",
        "webm" | "audio/webm" => "audio/webm",
        "ogg" | "oga" | "opus" | "audio/ogg" | "audio/opus" => "audio/ogg",
        "flac" | "audio/flac" => "audio/flac",
        _ => "audio/wav",
    }
}

/// 将 Chat Completions 形态的 `input_audio`（`{"type":"input_audio","input_audio":{"data","format"}}`）
/// 规整为 Codex 后端原生形态（`{"type":"input_audio","audio_url":"data:audio/...;base64,..."}`，对齐 `codex-rs`）。
pub fn normalize_input_audio(obj: &mut Map<String, Value>) -> bool {
    let Some(Value::Array(items)) = obj.get_mut("input") else {
        return false;
    };
    let mut changed = false;
    for item in items.iter_mut() {
        let Some(m) = item.as_object_mut() else {
            continue;
        };
        for field in ["content", "output"] {
            let Some(Value::Array(parts)) = m.get_mut(field) else {
                continue;
            };
            for part in parts.iter_mut() {
                let Some(po) = part.as_object_mut() else {
                    continue;
                };
                if po.get("type").and_then(Value::as_str) != Some("input_audio")
                    || po.contains_key("audio_url")
                    || po.contains_key("file_id")
                {
                    continue;
                }
                let audio_url = po
                    .get("input_audio")
                    .and_then(Value::as_object)
                    .and_then(|ia| {
                        let data = ia.get("data").and_then(Value::as_str)?.trim();
                        if data.is_empty() {
                            return None;
                        }
                        if data.starts_with("data:") {
                            return Some(data.to_string());
                        }
                        let fmt = ia.get("format").and_then(Value::as_str).unwrap_or("wav");
                        Some(format!("data:{};base64,{data}", audio_mime_for_format(fmt)))
                    });
                if let Some(url) = audio_url {
                    po.remove("input_audio");
                    po.insert("audio_url".into(), Value::String(url));
                    changed = true;
                }
            }
        }
    }
    changed
}

fn has_json_key(v: &Value, key: &str) -> bool {
    match v {
        Value::Object(map) => map
            .iter()
            .any(|(k, child)| k == key || has_json_key(child, key)),
        Value::Array(arr) => arr.iter().any(|child| has_json_key(child, key)),
        _ => false,
    }
}

fn one_of_as_any_of(v: &Value) -> Value {
    match v {
        Value::Array(arr) => Value::Array(arr.iter().map(one_of_as_any_of).collect()),
        Value::Object(map) => {
            let mut out = map.clone();
            for &key in SCHEMA_MAP_KEYS {
                if let Some(Value::Object(inner)) = map.get(key) {
                    let mut converted = Map::with_capacity(inner.len());
                    for (name, sub) in inner {
                        converted.insert(name.clone(), one_of_as_any_of(sub));
                    }
                    out.insert(key.into(), Value::Object(converted));
                }
            }
            for &key in SCHEMA_ONE_KEYS.iter().chain(SCHEMA_LIST_KEYS.iter()) {
                if let Some(sub) = map.get(key) {
                    out.insert(key.into(), one_of_as_any_of(sub));
                }
            }
            if !out.contains_key("anyOf")
                && let Some(one) = out.remove("oneOf")
            {
                out.insert("anyOf".into(), one);
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn schema_is_type(ty: Option<&Value>, target: &str) -> bool {
    match ty {
        Some(Value::String(s)) => s == target,
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(target)),
        _ => false,
    }
}

fn is_strict_schema(schema: &Map<String, Value>, root: bool) -> bool {
    if !schema
        .keys()
        .all(|k| STRICT_SCHEMA_KEYS.contains(&k.as_str()))
    {
        return false;
    }
    if root && schema.get("type").and_then(Value::as_str) != Some("object") {
        return false;
    }
    if let Some(pat) = schema.get("pattern").and_then(Value::as_str)
        && (pat.contains("(?=")
            || pat.contains("(?!")
            || pat.contains("(?<=")
            || pat.contains("(?<!"))
    {
        return false;
    }
    let has_shape = schema.contains_key("type")
        || schema.contains_key("anyOf")
        || schema.contains_key("$ref")
        || schema.contains_key("enum");
    if !has_shape {
        return false;
    }

    if schema_is_type(schema.get("type"), "object") {
        let Some(Value::Object(props)) = schema.get("properties") else {
            return false;
        };
        if schema.get("additionalProperties") != Some(&Value::Bool(false)) {
            return false;
        }
        let req: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        for (prop_name, sub) in props {
            let Some(sub_map) = sub.as_object() else {
                return false;
            };
            if !req.contains(&prop_name.as_str()) || !is_strict_schema(sub_map, false) {
                return false;
            }
        }
    } else if schema.contains_key("additionalProperties") {
        return false;
    }

    if schema_is_type(schema.get("type"), "array") {
        let Some(items_map) = schema.get("items").and_then(Value::as_object) else {
            return false;
        };
        if !is_strict_schema(items_map, false) {
            return false;
        }
    }

    if let Some(any_of) = schema.get("anyOf") {
        let Some(branches) = any_of.as_array() else {
            return false;
        };
        if branches.is_empty() {
            return false;
        }
        for b in branches {
            let Some(b_map) = b.as_object() else {
                return false;
            };
            if !is_strict_schema(b_map, false) {
                return false;
            }
        }
    }

    for key in ["$defs", "definitions"] {
        if let Some(val) = schema.get(key) {
            let Some(defs) = val.as_object() else {
                return false;
            };
            for sub in defs.values() {
                let Some(sub_map) = sub.as_object() else {
                    return false;
                };
                if !is_strict_schema(sub_map, false) {
                    return false;
                }
            }
        }
    }
    true
}

fn normalize_single_function_strict(tool: &mut Map<String, Value>) -> bool {
    match tool.get("strict").and_then(Value::as_bool) {
        None => {
            tool.insert("strict".into(), Value::Bool(false));
            return true;
        }
        Some(false) => return false,
        Some(true) => {}
    }
    let Some(params_val) = tool.get("parameters") else {
        tool.insert("strict".into(), Value::Bool(false));
        return true;
    };
    let Some(params_map) = params_val.as_object() else {
        tool.insert("strict".into(), Value::Bool(false));
        return true;
    };
    if !has_json_key(params_val, "oneOf") {
        if is_strict_schema(params_map, true) {
            return false;
        }
        tool.insert("strict".into(), Value::Bool(false));
        return true;
    }
    let converted = one_of_as_any_of(params_val);
    if let Some(conv_map) = converted.as_object()
        && is_strict_schema(conv_map, true)
    {
        tool.insert("parameters".into(), converted);
    } else {
        tool.insert("strict".into(), Value::Bool(false));
    }
    true
}

fn normalize_tools_array_strict(tools: &mut [Value]) -> bool {
    let mut changed = false;
    for tool in tools.iter_mut() {
        let Some(obj) = tool.as_object_mut() else {
            continue;
        };
        let ty = obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match ty.as_str() {
            "function" => {
                if normalize_single_function_strict(obj) {
                    changed = true;
                }
            }
            "namespace" => {
                if let Some(Value::Array(nested)) = obj.get_mut("tools")
                    && normalize_tools_array_strict(nested)
                {
                    changed = true;
                }
            }
            _ => {}
        }
    }
    changed
}

/// 为每个 `function` 工具规整 `strict` 字段：
/// - 缺省（或非布尔）补 `"strict": false`（对齐 Codex CLI，避免后端启用严格语法编译导致 400）；
/// - 显式 `strict: true` 时检验 schema 兼容性，含 `oneOf` 时尝试安全转为 `anyOf`，不兼容则降级为 `strict: false`。
pub fn normalize_tool_strict(obj: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    if let Some(Value::Array(tools)) = obj.get_mut("tools")
        && normalize_tools_array_strict(tools)
    {
        changed = true;
    }
    if let Some(Value::Array(items)) = obj.get_mut("input") {
        for item in items.iter_mut() {
            let Some(m) = item.as_object_mut() else {
                continue;
            };
            let ty = m.get("type").and_then(Value::as_str).unwrap_or_default();
            if matches!(ty, "additional_tools" | "tool_search_output")
                && let Some(Value::Array(nested)) = m.get_mut("tools")
                && normalize_tools_array_strict(nested)
            {
                changed = true;
            }
        }
    }
    changed
}

/// 判断请求是否属于 Codex Responses Lite 模式（携带 `reasoning.context == "all_turns"` 或 `additional_tools` 项）。
pub fn is_responses_lite(obj: &Map<String, Value>) -> bool {
    if obj
        .get("reasoning")
        .and_then(|r| r.get("context"))
        .and_then(Value::as_str)
        == Some("all_turns")
    {
        return true;
    }
    obj.get("input")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|it| it.get("type").and_then(Value::as_str) == Some("additional_tools"))
        })
}

fn cached_web_search_tool() -> Value {
    let mut m = Map::new();
    m.insert("type".into(), Value::String("web_search".into()));
    m.insert("external_web_access".into(), Value::Bool(false));
    Value::Object(m)
}

fn declares_search_tool(tools: &[Value]) -> bool {
    for raw in tools {
        let Some(t) = raw.as_object() else {
            continue;
        };
        let ty = t.get("type").and_then(Value::as_str).unwrap_or_default();
        let name = t.get("name").and_then(Value::as_str).unwrap_or_default();
        if ty.starts_with("web_search") {
            return true;
        }
        if ty == "function" && name == "web.run" {
            return true;
        }
        if ty == "namespace"
            && name == "web"
            && let Some(inner) = t.get("tools").and_then(Value::as_array)
            && inner.iter().any(|f| {
                f.get("type").and_then(Value::as_str) == Some("function")
                    && f.get("name").and_then(Value::as_str) == Some("run")
            })
        {
            return true;
        }
    }
    false
}

/// 当 `input[]` 重放了历史 `web_search_call` 且请求未声明搜索工具时，
/// 自动注入缓存模式 `{"type":"web_search","external_web_access":false}`，防止 ChatGPT 后端返回
/// `"response protection is unavailable"`；若已有 `web_search*` 或 `web.run` 则不重复添加。
pub fn ensure_cached_web_search(obj: &mut Map<String, Value>, lite: bool) -> bool {
    let mut searched = false;
    let mut offered = false;
    let mut first_additional_idx: Option<usize> = None;

    {
        let Some(items) = obj.get("input").and_then(Value::as_array) else {
            return false;
        };
        for (idx, item) in items.iter().enumerate() {
            let Some(m) = item.as_object() else {
                continue;
            };
            match m.get("type").and_then(Value::as_str).unwrap_or_default() {
                "web_search_call" => searched = true,
                "additional_tools" => {
                    if let Some(tools) = m.get("tools").and_then(Value::as_array) {
                        if declares_search_tool(tools) {
                            return false;
                        }
                        if !tools.is_empty() {
                            offered = true;
                        }
                    }
                    if first_additional_idx.is_none() {
                        first_additional_idx = Some(idx);
                    }
                }
                _ => {}
            }
        }
    }

    if !searched {
        return false;
    }

    match obj.get("tools") {
        None | Some(Value::Null) => {}
        Some(Value::Array(tools)) => {
            if declares_search_tool(tools) {
                return false;
            }
            if !tools.is_empty() {
                offered = true;
            }
        }
        Some(_) => return false,
    }

    let effective_lite = lite || first_additional_idx.is_some() || is_responses_lite(obj);
    if let Some(idx) = first_additional_idx {
        if let Some(Value::Array(items)) = obj.get_mut("input")
            && let Some(Value::Object(add_item)) = items.get_mut(idx)
        {
            match add_item.get_mut("tools") {
                Some(Value::Array(tools)) => tools.push(cached_web_search_tool()),
                _ => {
                    add_item.insert("tools".into(), Value::Array(vec![cached_web_search_tool()]));
                }
            }
        }
    } else if effective_lite {
        if let Some(Value::Array(items)) = obj.get_mut("input") {
            items.insert(
                0,
                json!({
                    "type": "additional_tools",
                    "role": "developer",
                    "tools": [cached_web_search_tool()]
                }),
            );
        }
    } else {
        match obj.get_mut("tools") {
            Some(Value::Array(tools)) => tools.push(cached_web_search_tool()),
            _ => {
                obj.insert("tools".into(), Value::Array(vec![cached_web_search_tool()]));
            }
        }
    }

    if !offered {
        let should_set_none = match obj.get("tool_choice") {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => matches!(s.trim(), "" | "auto" | "none"),
            _ => false,
        };
        if should_set_none {
            obj.insert("tool_choice".into(), json!("none"));
        }
    }
    true
}
