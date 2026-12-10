use crate::ir::resolve_local_ref;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// 将正则 `pattern` 中未转义的 `\0`（奇数个反斜杠后紧跟非八进制数字的 `0`）归一化为 `\u0000`，
/// 避免 DeepSeek 语法编译器拒绝 ECMAScript `\0` 转义（对齐 magpie `unicodeNullEscape`）。
fn escape_deepseek_null_in_pattern(pattern: &str) -> String {
    if !pattern.contains("\\0") {
        return pattern.to_string();
    }
    let bytes = pattern.as_bytes();
    let mut out = String::with_capacity(pattern.len() + 4);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'0' && (i + 2 >= bytes.len() || !bytes[i + 2].is_ascii_digit()) {
                out.push_str("\\u0000");
                i += 2;
                continue;
            }
            out.push('\\');
            if let Some(ch) = pattern[i + 1..].chars().next() {
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
        }
        if let Some(ch) = pattern[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

const SCHEMA_MAP_KEYWORDS: &[&str] = &[
    "properties",
    "$defs",
    "definitions",
    "dependentSchemas",
    "patternProperties",
];

const SCHEMA_CHILD_KEYWORDS: &[&str] = &[
    "items",
    "additionalProperties",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "allOf",
    "anyOf",
    "oneOf",
    "prefixItems",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contentSchema",
];

pub(super) fn sanitize_deepseek_schema(schema: &Value) -> Value {
    let mut cloned = schema.clone();
    sanitize_deepseek_schema_in_place(&mut cloned);
    cloned
}

fn sanitize_deepseek_schema_in_place(node: &mut Value) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                sanitize_deepseek_schema_in_place(item);
            }
        }
        Value::Object(obj) => {
            if let Some(Value::String(pat)) = obj.get_mut("pattern") {
                let fixed = escape_deepseek_null_in_pattern(pat);
                if fixed != *pat {
                    *pat = fixed;
                }
            }
            for &k in SCHEMA_MAP_KEYWORDS {
                if let Some(Value::Object(map)) = obj.get_mut(k) {
                    for sub in map.values_mut() {
                        sanitize_deepseek_schema_in_place(sub);
                    }
                }
            }
            for &k in SCHEMA_CHILD_KEYWORDS {
                if let Some(sub) = obj.get_mut(k) {
                    sanitize_deepseek_schema_in_place(sub);
                }
            }
        }
        _ => {}
    }
}

fn infer_kimi_literal_type(vals: &[Value]) -> Option<&'static str> {
    if vals.is_empty() {
        return None;
    }
    let mut inferred: Option<&'static str> = None;
    let mut saw_null = false;
    for v in vals {
        let vt = match v {
            Value::Null => {
                saw_null = true;
                continue;
            }
            Value::String(_) => "string",
            Value::Bool(_) => "boolean",
            Value::Number(n) => {
                if n.is_i64() || n.is_u64() {
                    "integer"
                } else {
                    "number"
                }
            }
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        match inferred {
            None => inferred = Some(vt),
            Some(prev) if prev == vt => {}
            Some("integer") if vt == "number" => inferred = Some("number"),
            Some("number") if vt == "integer" => inferred = Some("number"),
            Some(_) => return None,
        }
    }
    if inferred.is_none() && saw_null {
        return Some("null");
    }
    inferred
}

/// 清洗 Kimi / Moonshot 自研 JSON Schema 校验器的三大拒绝形态（参考 magpie `kimi_schema.go`）：
/// 1. `enum` / `const` 缺少 `"type"` 时按字面量自动推断（忽略与单一非空类型混排的 `null`）；
/// 2. 本地 `$ref` 指向缺少直接 `"type"` 的定义（如 `anyOf` 联合）时安全内联展开（带环检测与深度上限）；
/// 3. 同级并存 `"type"` 与 `"anyOf"`（或 `"type"` 与 `"$ref"`）时移除并列 `"type"`。
pub(super) fn sanitize_kimi_schema(schema: &Value) -> Value {
    let mut normalized = schema.clone();
    normalize_kimi_types_in_place(&mut normalized);
    let snapshot = normalized.clone();
    let mut visited = BTreeSet::new();
    inline_kimi_untyped_refs(&mut normalized, &snapshot, &mut visited, 0);
    normalized
}

fn has_direct_kimi_type(obj: &Map<String, Value>) -> bool {
    match obj.get("type") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => !arr.is_empty(),
        _ => false,
    }
}

fn apply_kimi_local_type_rules(obj: &mut Map<String, Value>) {
    if obj.contains_key("anyOf") || obj.contains_key("$ref") {
        obj.remove("type");
        return;
    }
    if !has_direct_kimi_type(obj) {
        obj.remove("type");
        let inferred = if obj.contains_key("properties") {
            if obj.contains_key("enum") || obj.contains_key("const") {
                Some("object")
            } else {
                None
            }
        } else if obj.contains_key("items") {
            if obj.contains_key("enum") || obj.contains_key("const") {
                Some("array")
            } else {
                None
            }
        } else if let Some(arr) = obj.get("enum").and_then(Value::as_array) {
            infer_kimi_literal_type(arr)
        } else if let Some(c) = obj.get("const") {
            infer_kimi_literal_type(std::slice::from_ref(c))
        } else {
            None
        };
        if let Some(ty) = inferred {
            obj.insert("type".into(), json!(ty));
        }
    }
}

fn normalize_kimi_types_in_place(node: &mut Value) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                normalize_kimi_types_in_place(item);
            }
        }
        Value::Object(obj) => {
            apply_kimi_local_type_rules(obj);
            for &k in SCHEMA_MAP_KEYWORDS {
                if let Some(Value::Object(map)) = obj.get_mut(k) {
                    for sub in map.values_mut() {
                        normalize_kimi_types_in_place(sub);
                    }
                }
            }
            for &k in SCHEMA_CHILD_KEYWORDS {
                if let Some(sub) = obj.get_mut(k) {
                    normalize_kimi_types_in_place(sub);
                }
            }
        }
        _ => {}
    }
}

fn inline_kimi_untyped_refs(
    node: &mut Value,
    root: &Value,
    visited: &mut BTreeSet<String>,
    depth: usize,
) {
    match node {
        Value::Array(arr) => {
            for item in arr {
                inline_kimi_untyped_refs(item, root, visited, depth);
            }
        }
        Value::Object(obj) => {
            if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str).map(str::to_string)
                && (ref_str == "#" || ref_str.starts_with("#/"))
                && let Some(Value::Object(target_obj)) = resolve_local_ref(&ref_str, root, None)
                && !has_direct_kimi_type(target_obj)
            {
                if visited.contains(&ref_str) || depth > 12 {
                    obj.remove("$ref");
                    obj.insert(
                        "type".into(),
                        json!([
                            "string", "number", "integer", "boolean", "object", "array", "null"
                        ]),
                    );
                } else {
                    let mut merged = target_obj.clone();
                    for (k, v) in obj.iter() {
                        if k != "$ref" && k != "type" && !merged.contains_key(k) {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                    *obj = merged;
                    visited.insert(ref_str.clone());
                    inline_kimi_untyped_refs(node, root, visited, depth + 1);
                    visited.remove(&ref_str);
                    return;
                }
            }

            apply_kimi_local_type_rules(obj);
            for &k in SCHEMA_MAP_KEYWORDS {
                if let Some(Value::Object(map)) = obj.get_mut(k) {
                    for sub in map.values_mut() {
                        inline_kimi_untyped_refs(sub, root, visited, depth);
                    }
                }
            }
            for &k in SCHEMA_CHILD_KEYWORDS {
                if let Some(sub) = obj.get_mut(k) {
                    inline_kimi_untyped_refs(sub, root, visited, depth);
                }
            }
        }
        _ => {}
    }
}
