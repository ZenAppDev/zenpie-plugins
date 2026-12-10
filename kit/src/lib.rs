//! 官方插件共享的小工具。纯函数部分可在原生目标上单测；`wasm` 模块只在 `wasm32` 上编译。

pub mod agent;

use serde_json::{Value, json};

/// 标准 Base64（带填充）编码。
pub fn b64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// 标准 Base64 解码；非法输入返回 `None`。
pub fn b64_decode(text: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let bytes: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().rev().take_while(|b| **b == b'=').count();
        let mut n = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            let v = if *b == b'=' { 0 } else { val(*b)? };
            n |= v << (18 - 6 * i);
        }
        let all = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&all[..3 - pad]);
    }
    Some(out)
}

/// WIT `http-header` JSON。
pub fn header(name: &str, value: &str) -> Value {
    json!({"name": name, "value": b64_encode(value.as_bytes())})
}

/// 从 WIT header 列表取一个头（大小写不敏感）。
pub fn header_value(headers: &Value, name: &str) -> Option<String> {
    headers.as_array()?.iter().find_map(|h| {
        let n = h.get("name")?.as_str()?;
        if !n.eq_ignore_ascii_case(name) {
            return None;
        }
        let raw = b64_decode(h.get("value")?.as_str()?)?;
        String::from_utf8(raw).ok()
    })
}

/// 去掉某些请求头（重设鉴权前清掉客户端带来的同名头）。
pub fn without_headers(headers: &Value, names: &[&str]) -> Vec<Value> {
    headers
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|h| {
                    h.get("name")
                        .and_then(Value::as_str)
                        .is_none_or(|n| !names.iter().any(|x| x.eq_ignore_ascii_case(n)))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// 上游状态码对应的 KeyPool 回报：`(outcome, retry_after_ms)`。
///
/// `401/403` 凭证失效立即摘除；`429` 按 `Retry-After` 冷却；`5xx` 暂时性错误按指数退避；其余视为 Key 正常
/// （`400` 等客户端错误不是 Key 的问题）。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    match status {
        401 | 403 => ("unauthorized", None),
        429 => ("rate-limited", retry_after_ms),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}

/// 解析 `Retry-After`（只支持秒数形式）为毫秒。
pub fn retry_after_ms(headers: &Value) -> Option<u64> {
    header_value(headers, "retry-after")?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|s| s * 1000)
}

/// 拼接基础地址与路径，避免双斜杠。
pub fn join_url(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

/// 取字符串字段。
pub fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

/// 网关向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = "/v1/embeddings";
/// 网关文档重排透传入口。
pub const RERANK_PATH: &str = "/v1/rerank";
/// 网关结构化判定（TypeSafe Jev `systemone`）透传入口。
pub const SYSTEMONE_PATH: &str = "/v1/systemone";

/// 非对话透传协议规范 ID 列表（`passthrough-protocols-scope.md` §2.1）。
pub const PASSTHROUGH_PROTOCOLS: [&str; 3] = ["embeddings", "rerank", "systemone"];

/// 将上游 `supported_apis` / `protocols` / `type` / `output_modalities` 字符串映射为插件目录协议名。
///
/// 对话协议保持插件目录既有惯例（OpenAI Chat 用 `"openai"`），透传协议统一用规范 ID
/// （`"embeddings"`、`"rerank"`、`"systemone"`）。
pub fn normalize_catalog_protocol(raw: &str) -> Option<&'static str> {
    let lower = raw.trim().to_ascii_lowercase();
    let stripped = lower
        .strip_prefix("/v1beta/")
        .or_else(|| lower.strip_prefix("v1beta/"))
        .or_else(|| lower.strip_prefix("/v1/"))
        .or_else(|| lower.strip_prefix("v1/"))
        .unwrap_or(lower.as_str())
        .trim_matches('/');
    match stripped {
        "openai" | "openai_chat" | "openai-chat" | "chat" | "chat.completions"
        | "chat_completions" | "chat/completions" => Some("openai"),
        "responses" | "openai_responses" | "openai-responses" => Some("openai_responses"),
        "anthropic" | "claude" | "messages" | "anthropic_messages" | "anthropic-messages" => {
            Some("anthropic")
        }
        "gemini"
        | "google"
        | "google_gemini"
        | "generatecontent"
        | "streamgeneratecontent"
        | ":generatecontent"
        | ":streamgeneratecontent" => Some("gemini"),
        "embeddings" | "embedding" | "openai_embeddings" | "openai-embeddings" => {
            Some("embeddings")
        }
        "rerank" | "reranking" | "openai_rerank" | "openai-rerank" | "cohere_rerank"
        | "cohere-rerank" => Some("rerank"),
        "systemone" | "system_one" | "system-one" | "decisions" | "decision" | "jev" => {
            Some("systemone")
        }
        _ => None,
    }
}

/// 将目录协议名映射为规范 `supported_apis` 标识。
pub fn canonical_supported_api(protocol: &str) -> Option<&'static str> {
    match normalize_catalog_protocol(protocol)? {
        "openai" => Some("chat.completions"),
        "openai_responses" => Some("responses"),
        "anthropic" => Some("messages"),
        "gemini" => Some("gemini"),
        "embeddings" => Some("embeddings"),
        "rerank" => Some("rerank"),
        "systemone" => Some("systemone"),
        _ => None,
    }
}

/// 判断协议名是否属于非对话透传协议（`embeddings`、`rerank`、`systemone`）。
pub fn is_passthrough_protocol(raw: &str) -> bool {
    matches!(
        normalize_catalog_protocol(raw),
        Some("embeddings" | "rerank" | "systemone")
    )
}

/// 按模型 ID 命名特征识别明显的非对话透传模型（用于上游 `/v1/models` 未返回 `supported_apis` / `protocols` 时）。
pub fn infer_passthrough_protocol_from_id(model_id: &str) -> Option<&'static str> {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let bare = lower
        .rsplit_once('/')
        .map_or(lower.as_str(), |(_, tail)| tail);
    if lower.contains("rerank") {
        return Some("rerank");
    }
    if lower.contains("embedding")
        || bare.starts_with("embo-")
        || bare.starts_with("embed-")
        || bare.contains("-embed-")
        || bare.ends_with("-embed")
    {
        return Some("embeddings");
    }
    if bare == "systemone"
        || bare.starts_with("systemone-")
        || bare.starts_with("system-one-")
        || bare.starts_with("system_one_")
        || bare == "jev"
        || bare.starts_with("jev-")
    {
        return Some("systemone");
    }
    None
}

fn push_unique_protocol(protocols: &mut Vec<String>, p: &str) {
    if !p.is_empty() && !protocols.iter().any(|x| x == p) {
        protocols.push(p.to_string());
    }
}

/// 从上游单条模型 JSON 对象中提取显式声明或推导出的透传/多协议元数据。
///
/// 返回 `(recognized_protocols, preserved_supported_apis)`：
/// - `preserved_supported_apis` 原样保留上游 `supported_apis` 非空字符串项；若上游未给 `supported_apis`
///   但由 `type` / `output_modalities` / 模型 ID 识别出纯透传协议，则填入对应规范 API 名。
/// - `recognized_protocols` 按规范顺序去重输出识别到的协议列表；若上游未给出任何协议线索且模型 ID
///   也不属于已知透传命名，返回空列表（由各供应商插件按自身默认对话协议补齐）。
pub fn extract_model_protocols_and_apis(
    model_id: &str,
    obj: &serde_json::Map<String, Value>,
) -> (Vec<String>, Vec<String>) {
    let mut protocols: Vec<String> = Vec::new();

    let mut preserved_apis: Vec<String> = Vec::new();
    if let Some(arr) = obj.get("supported_apis").and_then(Value::as_array) {
        for item in arr.iter().filter_map(Value::as_str) {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !preserved_apis.iter().any(|x| x == trimmed) {
                preserved_apis.push(trimmed.to_string());
            }
            if let Some(proto) = normalize_catalog_protocol(trimmed) {
                push_unique_protocol(&mut protocols, proto);
            }
        }
    }

    let mut explicit_protocols: Vec<String> = Vec::new();
    if let Some(arr) = obj.get("protocols").and_then(Value::as_array) {
        for item in arr.iter().filter_map(Value::as_str) {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            let norm = normalize_catalog_protocol(trimmed)
                .map(str::to_string)
                .unwrap_or_else(|| trimmed.to_ascii_lowercase());
            if !explicit_protocols.iter().any(|x| x == &norm) {
                explicit_protocols.push(norm);
            }
        }
    }

    // 若 supported_apis 仅声明了纯透传协议，则以其为准（防止旧缓存兜底 ["openai"] 残留，对齐 §4.1）；
    // 否则合并上游显式声明的 protocols。
    let apis_pure_passthrough =
        !protocols.is_empty() && protocols.iter().all(|p| is_passthrough_protocol(p));
    if !apis_pure_passthrough {
        let mut merged = explicit_protocols;
        for p in protocols {
            if !merged.iter().any(|x| x == &p) {
                merged.push(p);
            }
        }
        protocols = merged;
    }

    if protocols.is_empty() {
        for field in [
            obj.get("type"),
            obj.get("task"),
            obj.get("capabilities").and_then(|c| c.get("type")),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(raw) = field.as_str()
                && let Some(proto) = normalize_catalog_protocol(raw)
                && is_passthrough_protocol(proto)
            {
                push_unique_protocol(&mut protocols, proto);
            }
        }
    }

    if protocols.is_empty()
        && let Some(mods) = obj
            .get("output_modalities")
            .or_else(|| {
                obj.get("architecture")
                    .and_then(|a| a.get("output_modalities"))
            })
            .and_then(Value::as_array)
    {
        for m in mods.iter().filter_map(Value::as_str) {
            if let Some(proto) = normalize_catalog_protocol(m)
                && is_passthrough_protocol(proto)
            {
                push_unique_protocol(&mut protocols, proto);
            }
        }
    }

    if protocols.is_empty()
        && let Some(proto) = infer_passthrough_protocol_from_id(model_id)
    {
        push_unique_protocol(&mut protocols, proto);
    }

    if preserved_apis.is_empty()
        && !protocols.is_empty()
        && protocols.iter().all(|p| is_passthrough_protocol(p))
    {
        for p in &protocols {
            if let Some(api) = canonical_supported_api(p)
                && !preserved_apis.iter().any(|x| x == api)
            {
                preserved_apis.push(api.to_string());
            }
        }
    }

    (protocols, preserved_apis)
}

/// wasm 端的宿主调用便捷封装。
#[cfg(target_arch = "wasm32")]
pub mod wasm {
    use serde_json::{Value, json};
    use zenpie_plugin::PluginError;
    use zenpie_plugin::guest::host;

    /// 发请求并读完整个响应体，返回 `(status, headers, body bytes)`。
    pub fn http(
        method: &str,
        url: &str,
        headers: Vec<Value>,
        body: Option<&[u8]>,
        timeout_ms: u32,
    ) -> Result<(u16, Value, Vec<u8>), PluginError> {
        let handle = body.map(host::body_from_bytes);
        let resp = host::http_send(&json!({
            "method": method, "url": url, "headers": headers, "body": handle, "timeout-ms": timeout_ms,
        }))?;
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let body =
            host::body_read_all(resp.get("body").and_then(Value::as_u64).unwrap_or(0) as u32)?;
        Ok((
            status,
            resp.get("headers").cloned().unwrap_or(Value::Null),
            body,
        ))
    }

    /// 发 JSON 请求并把响应解析成 JSON（非 JSON 时返回原文字符串）。
    pub fn http_json(
        method: &str,
        url: &str,
        mut headers: Vec<Value>,
        body: Option<&Value>,
        timeout_ms: u32,
    ) -> Result<(u16, Value, Value), PluginError> {
        let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default());
        if bytes.is_some() {
            headers.push(super::header("content-type", "application/json"));
        }
        headers.push(super::header("accept", "application/json"));
        let (status, h, raw) = http(method, url, headers, bytes.as_deref(), timeout_ms)?;
        let v = serde_json::from_slice(&raw)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
        Ok((status, h, v))
    }

    /// 读本插件某个模块的设置。
    pub fn settings(module: &str) -> Value {
        host::settings(module, None).unwrap_or_else(|_| json!({}))
    }

    /// 读存储里的 JSON（不存在或损坏时为 `null`）。
    pub fn load_json(key: &str) -> Value {
        host::storage_read(key)
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null)
    }

    /// 写存储 JSON。
    pub fn save_json(key: &str, v: &Value) -> Result<(), PluginError> {
        host::storage_write(key, &serde_json::to_vec(v).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip() {
        for s in ["", "a", "ab", "abc", "Bearer sk-123", "中文"] {
            assert_eq!(
                b64_decode(&b64_encode(s.as_bytes())).expect("decode"),
                s.as_bytes()
            );
        }
        assert_eq!(b64_encode(b"text/event-stream"), "dGV4dC9ldmVudC1zdHJlYW0=");
        assert!(b64_decode("@@@@").is_none());
    }

    #[test]
    fn headers_and_outcomes() {
        let h = json!([header("Retry-After", "30"), header("x-a", "1")]);
        assert_eq!(header_value(&h, "retry-after").as_deref(), Some("30"));
        assert_eq!(retry_after_ms(&h), Some(30_000));
        assert_eq!(without_headers(&h, &["X-A"]).len(), 1);
        assert_eq!(key_outcome(429, Some(5)), ("rate-limited", Some(5)));
        assert_eq!(key_outcome(401, None).0, "unauthorized");
        assert_eq!(key_outcome(503, None).0, "transient-error");
        assert_eq!(key_outcome(400, None).0, "ok");
        assert_eq!(join_url("https://a.com/", "/v1/x"), "https://a.com/v1/x");
    }

    #[test]
    fn passthrough_protocol_normalization_and_metadata_extraction() {
        for alias in [
            "embeddings",
            "embedding",
            "openai_embeddings",
            "openai-embeddings",
            "/v1/embeddings",
        ] {
            assert_eq!(normalize_catalog_protocol(alias), Some("embeddings"));
            assert!(is_passthrough_protocol(alias));
        }
        for alias in [
            "rerank",
            "reranking",
            "openai_rerank",
            "cohere_rerank",
            "/v1/rerank",
        ] {
            assert_eq!(normalize_catalog_protocol(alias), Some("rerank"));
            assert!(is_passthrough_protocol(alias));
        }
        for alias in [
            "systemone",
            "system_one",
            "system-one",
            "decisions",
            "decision",
            "jev",
            "/v1/systemone",
        ] {
            assert_eq!(normalize_catalog_protocol(alias), Some("systemone"));
            assert!(is_passthrough_protocol(alias));
        }
        assert_eq!(
            normalize_catalog_protocol("chat.completions"),
            Some("openai")
        );
        assert!(!is_passthrough_protocol("chat.completions"));
        assert_eq!(
            normalize_catalog_protocol("responses"),
            Some("openai_responses")
        );

        assert_eq!(
            infer_passthrough_protocol_from_id("text-embedding-3-large"),
            Some("embeddings")
        );
        assert_eq!(
            infer_passthrough_protocol_from_id("embo-01"),
            Some("embeddings")
        );
        assert_eq!(
            infer_passthrough_protocol_from_id("baai/bge-reranker-v2-m3"),
            Some("rerank")
        );
        assert_eq!(
            infer_passthrough_protocol_from_id("typesafe/jev-router-v1"),
            Some("systemone")
        );
        assert_eq!(infer_passthrough_protocol_from_id("gpt-5.2"), None);

        let pure_api = json!({
            "id": "custom-model",
            "protocols": ["openai"],
            "supported_apis": ["decisions"]
        });
        let (protos, apis) =
            extract_model_protocols_and_apis("custom-model", pure_api.as_object().expect("obj"));
        assert_eq!(protos, vec!["systemone"]);
        assert_eq!(apis, vec!["decisions"]);

        let hybrid = json!({
            "id": "hybrid-1",
            "supported_apis": ["chat.completions", "embeddings"]
        });
        let (protos, apis) =
            extract_model_protocols_and_apis("hybrid-1", hybrid.as_object().expect("obj"));
        assert_eq!(protos, vec!["openai", "embeddings"]);
        assert_eq!(apis, vec!["chat.completions", "embeddings"]);
    }
}
