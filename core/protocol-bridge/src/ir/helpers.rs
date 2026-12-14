use serde_json::{Map, Value, json};

/// 辅助函数：把 `arguments` JSON 值或字符串统一编码为 JSON 字符串。
pub fn arguments_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "{}".into(),
        other => other.to_string(),
    }
}

/// 辅助函数：把 `arguments` 字符串或 JSON 对象解析为 JSON 对象。
pub fn parse_arguments_object(v: &Value) -> Value {
    match v {
        Value::Object(_) => v.clone(),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return json!({});
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(m)) => Value::Object(m),
                Ok(other) => json!({ "input": other }),
                Err(_) => json!({ "_raw": s }),
            }
        }
        Value::Null => json!({}),
        other => json!({ "value": other }),
    }
}

/// 辅助函数：将 `data:<media>;base64,<data>` URL 拆分为 `(media_type, base64_data)`（大小写不敏感，兼容附加参数如 `;charset=utf-8;BASE64`）。
pub fn parse_data_url(url: &str) -> Option<(String, String)> {
    let trimmed = url.trim();
    if trimmed.len() < 5 || !trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        return None;
    }
    let rest = &trimmed[5..];
    let (meta, data) = rest.split_once(',')?;
    let mut parts = meta.split(';');
    let first = parts.next().unwrap_or("").trim();
    let (media_type, first_is_b64) = if first.eq_ignore_ascii_case("base64") {
        ("image/png", true)
    } else {
        (if first.is_empty() { "image/png" } else { first }, false)
    };
    let is_base64 = first_is_b64 || parts.any(|p| p.trim().eq_ignore_ascii_case("base64"));
    if is_base64 {
        Some((media_type.to_string(), data.trim().to_string()))
    } else {
        None
    }
}

/// 按协议规范修正响应 ID 前缀（如 `msg_`、`chatcmpl-`、`resp_`）。
pub fn ensure_id_prefix(id: &str, prefix: &str, fallback: &str) -> String {
    let base = if id.is_empty() { fallback } else { id };
    if base.is_empty() {
        return format!("{prefix}zenpie");
    }
    if base.starts_with(prefix) {
        return base.to_string();
    }
    let stripped = base
        .strip_prefix("chatcmpl-")
        .or_else(|| base.strip_prefix("msg_"))
        .or_else(|| base.strip_prefix("resp_"))
        .or_else(|| base.strip_prefix("zp_"))
        .unwrap_or(base);
    format!("{prefix}{stripped}")
}

const ANTHROPIC_ID_MARK: &str = "zp_";
const FOREIGN_SIG_PREFIX: &str = "zp_sig:";

/// 将非目标原生协议的思维签名（如 OpenAI Responses 加密 `reasoning` JSON、Anthropic `signature`、Gemini `thoughtSignature`）
/// 包装为无状态可逆信封 `zp_sig:<proto>:<b64url>`，供客户端在多轮工具循环中原样回传。
pub fn wrap_foreign_signature(protocol: super::ProtocolKind, raw: &str) -> String {
    let b64 = zenpie_plugins_kit::b64url_encode(raw.as_bytes());
    format!("{FOREIGN_SIG_PREFIX}{}:{b64}", protocol.as_str())
}

/// 解析由 [`wrap_foreign_signature`] 生成的信封；非 `zp_sig:` 前缀或内容损坏时返回 `None`。
pub fn unwrap_foreign_signature(s: &str) -> Option<(super::ProtocolKind, String)> {
    let rest = s.strip_prefix(FOREIGN_SIG_PREFIX)?;
    let (proto_str, b64) = rest.split_once(':')?;
    if b64.is_empty() {
        return None;
    }
    let proto = super::ProtocolKind::parse(proto_str).ok()?;
    let bytes = zenpie_plugins_kit::b64url_decode(b64)?;
    let raw = String::from_utf8(bytes).ok()?;
    (!raw.is_empty()).then_some((proto, raw))
}

/// 判断字符串是否带有 `zp_sig:` 跨协议签名信封前缀（绝不得原样透传给原生上游）。
pub fn is_foreign_signature_envelope(s: &str) -> bool {
    s.starts_with(FOREIGN_SIG_PREFIX)
}

fn is_safe_anthropic_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// 将任意来源的 `tool_call_id` 编码为符合 Anthropic `^[A-Za-z0-9_-]{1,64}$` 约束的安全 ID：
/// - 已合法且不以 `zp_` 开头、长度 `<= 64` 时原样透传；
/// - 含特殊字符或以 `zp_` 开头时尝试 `zp_` + URL-safe Base64 无状态可逆编码；
/// - 若原 ID 或 Base64 转义后长度超过 64 字符，确定性回退至 64 字符哈希截断，防止突破 64 字符上限触发 400。
pub fn encode_safe_anthropic_id(id: &str) -> String {
    if id.is_empty() {
        return "toolu_0".into();
    }
    if is_safe_anthropic_id(id) && !id.starts_with(ANTHROPIC_ID_MARK) {
        if id.len() <= 64 {
            return id.to_string();
        }
        return bound_call_id_max(id, 64);
    }
    let b64 = zenpie_plugins_kit::b64url_encode(id.as_bytes());
    let encoded = format!("{ANTHROPIC_ID_MARK}{b64}");
    if encoded.len() <= 64 {
        return encoded;
    }
    let mut bounded = hash_call_id(id, 64);
    if let Some(rest) = bounded.strip_prefix(ANTHROPIC_ID_MARK) {
        bounded = format!("z__{rest}");
    }
    bounded
}

/// 还原由 [`encode_safe_anthropic_id`] 编码的原始 `tool_call_id`；非本编码器生成或已回退哈希截断的 ID 原样返回。
pub fn decode_safe_anthropic_id(id: &str) -> String {
    let Some(rest) = id.strip_prefix(ANTHROPIC_ID_MARK) else {
        return id.to_string();
    };
    if !is_safe_anthropic_id(rest) || rest.len() % 4 == 1 {
        return id.to_string();
    }
    let Some(raw) = zenpie_plugins_kit::b64url_decode(rest) else {
        return id.to_string();
    };
    let Ok(decoded) = String::from_utf8(raw) else {
        return id.to_string();
    };
    if decoded.is_empty() || encode_safe_anthropic_id(&decoded) != id {
        return id.to_string();
    }
    decoded
}

/// OpenAI Chat API 对 `tool_calls[].id` / `tool_call_id` 强制 40 字符上限。
pub const OPENAI_CHAT_CALL_ID_MAX: usize = 40;

/// 确定性截断超过 40 字符的 OpenAI Chat `tool_call_id`（空串兜底为 `"call_0"`）。
pub fn bound_chat_call_id(id: &str) -> String {
    let effective = if id.is_empty() { "call_0" } else { id };
    bound_call_id_max(effective, OPENAI_CHAT_CALL_ID_MAX)
}

/// 确定性截断超过 64 字符的 `tool_call_id`（Responses / Anthropic 上限），保证调用与结果映射一致。
pub fn bound_call_id(id: &str) -> String {
    bound_call_id_max(id, 64)
}

/// 确定性截断超过 `max_len` 字符的 `tool_call_id`（OpenAI Chat 上限 40，Responses 上限 64）。
pub fn bound_call_id_max(id: &str, max_len: usize) -> String {
    if id.len() <= max_len {
        return id.to_string();
    }
    hash_call_id(id, max_len)
}

/// 将任意 ID 清洗为 `[A-Za-z0-9_-]` 字符集并附带 64-bit FNV-1a 摘要，总长度不超过 `max_len`。
fn hash_call_id(id: &str, max_len: usize) -> String {
    let hash = zenpie_plugins_kit::fnv1a_64(id.as_bytes());
    if max_len <= 17 {
        let hex = format!("{hash:016x}");
        return hex[..max_len.min(hex.len())].to_string();
    }
    let keep = max_len - 17; // prefix + "_" + 16 hex = max_len
    let prefix: String = id
        .chars()
        .take(keep)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{prefix}_{hash:016x}")
}

/// 依次尝试多个候选键，返回首个非 `null` 且非空的字符串值（避免 `.get(a).or_else(|| .get(b))` 遇 `null` 短路）。
pub fn get_non_empty_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s);
        }
    }
    None
}

/// 同 [`get_non_empty_str`]，接受任意 `&Value`。
pub fn get_non_empty_str_val<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let obj = v.as_object()?;
    get_non_empty_str(obj, keys)
}

/// 依次尝试多个候选键，返回首个合法 `u64`（避免 JSON `null` 短路）。
pub fn get_u64_any(v: &Value, keys: &[&str]) -> Option<u64> {
    let obj = v.as_object()?;
    for key in keys {
        if let Some(n) = obj.get(*key).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

/// 在多个候选 `u64` 中优先返回首个非零值；若所有存在值均为 `0` 则返回 `Some(0)`，全缺失则返回 `None`。
pub fn pick_u64_prefer_nonzero(candidates: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
    let mut saw_zero = false;
    for val in candidates.into_iter().flatten() {
        if val > 0 {
            return Some(val);
        }
        saw_zero = true;
    }
    saw_zero.then_some(0)
}

/// 依次尝试多个候选键，优先返回首个非零 `u64`；若均存在但为 `0` 则返回 `Some(0)`。
pub fn get_u64_any_prefer_nonzero(v: &Value, keys: &[&str]) -> Option<u64> {
    let obj = v.as_object()?;
    pick_u64_prefer_nonzero(keys.iter().map(|key| obj.get(*key).and_then(Value::as_u64)))
}

/// 汇总 Anthropic 风格 `cache_creation.{ephemeral_5m_input_tokens, ephemeral_1h_input_tokens}`。
pub fn sum_cache_creation_object(u: &Value) -> Option<u64> {
    let cc = u.get("cache_creation")?;
    let t5 = cc.get("ephemeral_5m_input_tokens").and_then(Value::as_u64);
    let t1h = cc.get("ephemeral_1h_input_tokens").and_then(Value::as_u64);
    if t5.is_none() && t1h.is_none() {
        return None;
    }
    Some(t5.unwrap_or(0).saturating_add(t1h.unwrap_or(0)))
}

/// OpenAI Chat 与 OpenAI Responses 共享的混合缓存用量原始字段快照。
pub struct RawHybridUsage {
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub total_prompt_includes_cache: bool,
}

const CACHE_READ_DETAIL_KEYS: &[&str] = &[
    "cached_tokens",
    "cache_read_tokens",
    "cache_read_input_tokens",
];
const CACHE_WRITE_DETAIL_KEYS: &[&str] = &[
    "cache_write_tokens",
    "cache_creation_tokens",
    "cache_creation_input_tokens",
];
const CACHE_WRITE_TOP_KEYS: &[&str] = &[
    "cache_creation_input_tokens",
    "cache_write_input_tokens",
    "cache_write_tokens",
    "cache_creation_tokens",
];

/// 解析兼容 OpenAI Chat / Responses / Anthropic 风格缓存别名的用量对象。
pub fn parse_hybrid_usage_raw(v: Option<&Value>, prefer_responses: bool) -> Option<RawHybridUsage> {
    let u = v?;
    let (prompt_keys, output_keys, detail_a, detail_b, top_read_keys) = if prefer_responses {
        (
            &["input_tokens", "prompt_tokens"][..],
            &["output_tokens", "completion_tokens"][..],
            "input_tokens_details",
            "prompt_tokens_details",
            &[
                "cache_read_input_tokens",
                "cache_read_tokens",
                "cached_tokens",
                "prompt_cache_hit_tokens",
                "num_cached_tokens",
            ][..],
        )
    } else {
        (
            &["prompt_tokens", "input_tokens"][..],
            &["completion_tokens", "output_tokens"][..],
            "prompt_tokens_details",
            "input_tokens_details",
            &[
                "prompt_cache_hit_tokens",
                "cache_read_input_tokens",
                "cache_read_tokens",
                "cached_tokens",
                "num_cached_tokens",
            ][..],
        )
    };
    let prompt_tokens = get_u64_any(u, prompt_keys).unwrap_or(0);
    let output_tokens = get_u64_any(u, output_keys).unwrap_or(0);
    let total_tokens = u.get("total_tokens").and_then(Value::as_u64);
    let cached_tokens = pick_u64_prefer_nonzero([
        u.get(detail_a)
            .and_then(|d| get_u64_any_prefer_nonzero(d, CACHE_READ_DETAIL_KEYS)),
        u.get(detail_b)
            .and_then(|d| get_u64_any_prefer_nonzero(d, CACHE_READ_DETAIL_KEYS)),
        get_u64_any_prefer_nonzero(u, top_read_keys),
    ]);
    let cache_write_tokens = pick_u64_prefer_nonzero([
        u.get(detail_a)
            .and_then(|d| get_u64_any_prefer_nonzero(d, CACHE_WRITE_DETAIL_KEYS)),
        u.get(detail_b)
            .and_then(|d| get_u64_any_prefer_nonzero(d, CACHE_WRITE_DETAIL_KEYS)),
        get_u64_any_prefer_nonzero(u, CACHE_WRITE_TOP_KEYS),
        sum_cache_creation_object(u),
    ]);
    let total_prompt_includes_cache = if cached_tokens.is_some() || cache_write_tokens.is_some() {
        prompt_tokens
            >= cached_tokens
                .unwrap_or(0)
                .saturating_add(cache_write_tokens.unwrap_or(0))
    } else {
        true
    };
    let (out_detail_a, out_detail_b) = if prefer_responses {
        ("output_tokens_details", "completion_tokens_details")
    } else {
        ("completion_tokens_details", "output_tokens_details")
    };
    let reasoning_tokens = pick_u64_prefer_nonzero([
        u.get(out_detail_a)
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64),
        u.get(out_detail_b)
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64),
        u.get("reasoning_tokens").and_then(Value::as_u64),
    ]);
    if prompt_tokens == 0
        && output_tokens == 0
        && total_tokens.is_none()
        && cached_tokens.is_none()
        && cache_write_tokens.is_none()
        && reasoning_tokens.is_none()
    {
        return None;
    }
    Some(RawHybridUsage {
        prompt_tokens,
        output_tokens,
        total_tokens,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
        total_prompt_includes_cache,
    })
}

/// 将 OpenAI Chat / Responses 风格用量对象解析为规范化 `CanonicalUsage`。
pub fn parse_hybrid_usage(v: Option<&Value>, prefer_responses: bool) -> super::CanonicalUsage {
    let Some(raw) = parse_hybrid_usage_raw(v, prefer_responses) else {
        return super::CanonicalUsage::default();
    };
    if raw.total_prompt_includes_cache {
        super::CanonicalUsage::from_total_prompt(
            raw.prompt_tokens,
            raw.output_tokens,
            raw.total_tokens,
            raw.cached_tokens,
            raw.cache_write_tokens,
            raw.reasoning_tokens,
        )
    } else {
        super::CanonicalUsage {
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

/// 依次尝试多个候选键，返回首个合法 `i64`（避免 JSON `null` 短路）。
pub fn get_i64_any(v: &Value, keys: &[&str]) -> Option<i64> {
    let obj = v.as_object()?;
    for key in keys {
        if let Some(n) = obj.get(*key).and_then(Value::as_i64) {
            return Some(n);
        }
    }
    None
}

/// 在根 JSON Schema 内解析本地 `$ref`（支持 RFC 6901 JSON Pointer 含数组下标及 `$defs`/`definitions` 兜底）。
pub fn resolve_local_ref<'a>(
    ref_str: &str,
    root: &'a Value,
    defs: Option<&'a Map<String, Value>>,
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
    if let Some(d) = defs
        && let Some(v) = d.get(tail)
    {
        return Some(v);
    }
    for key in ["$defs", "definitions"] {
        if let Some(v) = root
            .get(key)
            .and_then(Value::as_object)
            .and_then(|m| m.get(tail))
        {
            return Some(v);
        }
    }
    None
}

fn resolve_branch_object<'a>(
    branch: &'a Value,
    root: &'a Value,
    depth: usize,
) -> Option<&'a Map<String, Value>> {
    if depth > 8 {
        return None;
    }
    let m = branch.as_object()?;
    if let Some(ref_str) = m.get("$ref").and_then(Value::as_str)
        && let Some(target) = resolve_local_ref(ref_str, root, None)
    {
        return resolve_branch_object(target, root, depth + 1);
    }
    Some(m)
}

fn extract_string_literals(schema: &Value) -> Option<Vec<String>> {
    let obj = schema.as_object()?;
    if let Some(c) = obj.get("const").and_then(Value::as_str) {
        return Some(vec![c.to_string()]);
    }
    if let Some(arr) = obj.get("enum").and_then(Value::as_array)
        && !arr.is_empty()
        && arr.iter().all(Value::is_string)
    {
        return Some(
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        );
    }
    None
}

fn merge_union_property(props: &mut Map<String, Value>, pk: &str, pv: &Value) {
    let Some(existing) = props.get_mut(pk) else {
        props.insert(pk.to_string(), pv.clone());
        return;
    };
    match (
        extract_string_literals(existing),
        extract_string_literals(pv),
    ) {
        (Some(mut lits), Some(more)) => {
            for item in more {
                if !lits.contains(&item) {
                    lits.push(item);
                }
            }
            if let Some(obj) = existing.as_object_mut() {
                obj.remove("const");
                obj.insert("type".into(), json!("string"));
                obj.insert("enum".into(), json!(lits));
            }
        }
        (Some(_), None) => {
            // 一支为枚举/常量、另一支为无约束 string，展宽为无约束 string
            if pv.get("type").and_then(Value::as_str) == Some("string")
                && let Some(obj) = existing.as_object_mut()
            {
                obj.remove("const");
                obj.remove("enum");
                obj.insert("type".into(), json!("string"));
            }
        }
        _ => {}
    }
}

/// 确保工具参数 JSON Schema 的根节点是 `type: "object"`，并把顶层 `oneOf` / `anyOf` / `allOf`（含 `$ref` 分支）
/// 折叠进对象属性（OpenAI / Anthropic / Gemini 均拒绝顶层无 `type: "object"`、`"properties": null` 或顶层含 union 的工具参数）。
pub fn ensure_object_root_schema(schema: &Value) -> Value {
    let Some(raw_obj) = schema.as_object() else {
        return json!({"type": "object", "properties": {}});
    };
    let obj = if let Some(ref_str) = raw_obj.get("$ref").and_then(Value::as_str)
        && let Some(resolved) = resolve_local_ref(ref_str, schema, None).and_then(Value::as_object)
    {
        resolved
    } else {
        raw_obj
    };
    let has_root_union =
        obj.contains_key("oneOf") || obj.contains_key("anyOf") || obj.contains_key("allOf");
    let is_object = obj.get("type").and_then(Value::as_str) == Some("object");
    if is_object && !has_root_union && !raw_obj.contains_key("$ref") {
        let mut cloned = obj.clone();
        if !cloned.get("properties").is_some_and(Value::is_object) {
            cloned.insert("properties".into(), json!({}));
        }
        // 仅移除非数组形态的 required（如 null）；保留显式 `required: []` 以兼容 OpenAI strict: true 零参工具
        if cloned.get("required").is_some_and(|r| !r.is_array()) {
            cloned.remove("required");
        }
        return Value::Object(cloned);
    }

    let had_required_array = obj.get("required").and_then(Value::as_array).is_some();
    let mut out = Map::new();
    for (k, v) in obj {
        if !matches!(k.as_str(), "oneOf" | "anyOf" | "allOf" | "$ref") {
            out.insert(k.clone(), v.clone());
        }
    }
    // 保留外层 $defs / definitions 以便嵌套属性 $ref 继续有效
    for key in ["$defs", "definitions"] {
        if !out.contains_key(key)
            && let Some(d) = raw_obj.get(key)
        {
            out.insert(key.into(), d.clone());
        }
    }

    let mut props = out
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut required: Vec<String> = out
        .get("required")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    // allOf：展开 $ref 并合并全部属性与 required
    if let Some(all) = obj.get("allOf").and_then(Value::as_array) {
        for branch in all {
            if let Some(bm) = resolve_branch_object(branch, schema, 0) {
                if let Some(bp) = bm.get("properties").and_then(Value::as_object) {
                    for (pk, pv) in bp {
                        props.entry(pk.clone()).or_insert_with(|| pv.clone());
                    }
                }
                if let Some(br) = bm.get("required").and_then(Value::as_array) {
                    for r in br.iter().filter_map(Value::as_str) {
                        if !required.iter().any(|x| x == r) {
                            required.push(r.to_string());
                        }
                    }
                }
            }
        }
    }

    // oneOf / anyOf：展开 $ref 并合并各分支属性（判别字段合并 enum），仅取所有非 null 分支的交集作为公共 required
    for union_key in ["oneOf", "anyOf"] {
        if let Some(branches) = obj.get(union_key).and_then(Value::as_array) {
            let mut common_req: Option<Vec<String>> = None;
            for branch in branches {
                let Some(bm) = resolve_branch_object(branch, schema, 0) else {
                    continue;
                };
                if bm.get("type").and_then(Value::as_str) == Some("null") {
                    continue;
                }
                if let Some(bp) = bm.get("properties").and_then(Value::as_object) {
                    for (pk, pv) in bp {
                        merge_union_property(&mut props, pk, pv);
                    }
                }
                let br: Vec<String> = bm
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
                    Some(prev) => prev.into_iter().filter(|x| br.contains(x)).collect(),
                });
            }
            if let Some(cr) = common_req {
                for r in cr {
                    if !required.iter().any(|x| x == &r) {
                        required.push(r);
                    }
                }
            }
        }
    }

    out.insert("type".into(), json!("object"));
    out.insert("properties".into(), Value::Object(props));
    if required.is_empty() && !had_required_array {
        out.remove("required");
    } else {
        out.insert("required".into(), json!(required));
    }
    Value::Object(out)
}
