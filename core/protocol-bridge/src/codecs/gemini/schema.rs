use crate::ir::ensure_object_root_schema;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// 将 Gemini OpenAPI 风格 Schema 规范化为标准 JSON Schema（小写 `type`、`nullable` 转 `["T","null"]`、转 ProtoJSON 整数、剔除 `propertyOrdering`）。
pub(super) fn normalize_gemini_schema(val: &Value) -> Value {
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
pub(super) fn clean_tool_schema_for_gemini(schema: &Value) -> Value {
    let cleaned = clean_schema_for_gemini_inner(schema);
    ensure_object_root_schema(&cleaned)
}

/// 将标准 JSON Schema 清洗为 Gemini `responseSchema`（允许根为 `array` 等非对象类型）。
pub(super) fn clean_response_schema_for_gemini(schema: &Value) -> Value {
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
