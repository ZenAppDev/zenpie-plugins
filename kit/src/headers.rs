//! WIT HTTP 头编解码与出站安全过滤。

use serde_json::{Value, json};

use crate::{b64_decode, b64_encode};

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

/// 不转发给上游的客户端凭据头、宿主保留 / 逐跳头与反代 / CDN 入站追踪头。
///
/// 支持以 `*` 结尾的前缀通配模式（如 `"x-forwarded-*"`、`"cf-*"`），由 [`without_headers`] 大小写不敏感匹配。
pub const STRIPPED_HEADERS: &[&str] = &[
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "api-key",
    "proxy-authorization",
    "cookie",
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "te",
    "trailer",
    "keep-alive",
    "proxy-connection",
    "expect",
    "accept-encoding",
    // 反代 / CDN 入站追踪与防环路头：不得透传给上游供应商
    "forwarded",
    "via",
    "cdn-loop",
    "x-real-ip",
    "true-client-ip",
    "x-original-forwarded-for",
    "x-client-ip",
    "fastly-client-ip",
    "fly-client-ip",
    "x-envoy-external-address",
    "x-amzn-trace-id",
    "x-cloud-trace-context",
    "x-forwarded-*",
    "cf-*",
];

fn header_matches_pattern(name: &str, pattern: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        name.len() >= prefix.len()
            && name.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    } else {
        pattern.eq_ignore_ascii_case(name)
    }
}

/// 去掉匹配指定名称或前缀模式（以 `*` 结尾，大小写不敏感）的请求头。
pub fn without_headers(headers: &Value, names: &[&str]) -> Vec<Value> {
    headers
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|h| {
                    h.get("name")
                        .and_then(Value::as_str)
                        .is_none_or(|n| !names.iter().any(|pat| header_matches_pattern(n, pat)))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stripped_headers_drop_reverse_proxy_and_cdn_headers() {
        let client_headers = Value::Array(vec![
            header("CDN-Loop", "cloudflare"),
            header("CF-Connecting-IP", "203.0.113.10"),
            header("CF-IPCountry", "CN"),
            header("CF-Ray", "a72b8b283bd42271-SJC"),
            header("CF-Visitor", r#"{"scheme":"https"}"#),
            header("X-Forwarded-For", "203.0.113.10"),
            header("X-Forwarded-Host", "zenpie.example.com"),
            header("X-Forwarded-Proto", "https"),
            header("X-Real-IP", "203.0.113.10"),
            header("True-Client-IP", "203.0.113.10"),
            header("Forwarded", "for=203.0.113.10;proto=https"),
            header("Via", "1.1 Caddy"),
            header("Authorization", "Bearer zpk_secret"),
            header("User-Agent", "pi-client/1.0"),
            header("openai-beta", "responses=experimental"),
            header("anthropic-version", "2023-06-01"),
        ]);

        let kept = Value::Array(without_headers(&client_headers, STRIPPED_HEADERS));
        for forbidden in [
            "cdn-loop",
            "cf-connecting-ip",
            "cf-ipcountry",
            "cf-ray",
            "cf-visitor",
            "x-forwarded-for",
            "x-forwarded-host",
            "x-forwarded-proto",
            "x-real-ip",
            "true-client-ip",
            "forwarded",
            "via",
            "authorization",
        ] {
            assert!(
                header_value(&kept, forbidden).is_none(),
                "反代/CDN 或凭据头 `{forbidden}` 应被 STRIPPED_HEADERS 剥离"
            );
        }
        assert_eq!(
            header_value(&kept, "user-agent").as_deref(),
            Some("pi-client/1.0")
        );
        assert_eq!(
            header_value(&kept, "openai-beta").as_deref(),
            Some("responses=experimental")
        );
        assert_eq!(
            header_value(&kept, "anthropic-version").as_deref(),
            Some("2023-06-01")
        );
    }
}
