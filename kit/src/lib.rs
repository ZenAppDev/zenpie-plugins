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
}
