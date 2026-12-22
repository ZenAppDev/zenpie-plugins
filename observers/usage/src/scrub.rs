//! 预览片段独立词法密钥脱敏（零正则，即使未启用 `middleware-redact` 也能屏蔽常见令牌与密钥）。

pub use zenpie_plugins_kit::scrub::scrub_preview_secrets;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_bearer_basic_kv_and_key_prefixes_with_utf8() {
        let raw = "请使用 Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig \
                   和 Authorization: Basic dXNlcjpwYXNzd29yZA== \
                   以及 x-api-key: my_secret_header_value \
                   与 ?api_key=query_secret_987654 \
                   还有 sk-ant-1234567890abcdef、ksk_1234567890abcdef、ghp_1234567890abcdef、AIzaSyD1234567890abcd";
        let scrubbed = scrub_preview_secrets(raw);
        for leaked in [
            "eyJhbGciOiJIUzI1NiJ9",
            "dXNlcjpwYXNzd29yZA==",
            "my_secret_header_value",
            "query_secret_987654",
            "1234567890abcdef",
            "SyD1234567890abcd",
        ] {
            assert!(
                !scrubbed.contains(leaked),
                "secret leaked in preview: {leaked} -> {scrubbed}"
            );
        }
        assert!(scrubbed.contains("请使用 Authorization: Bearer [REDACTED]"));
        assert!(scrubbed.contains("Authorization: Basic [REDACTED]"));
        assert!(scrubbed.contains("x-api-key: [REDACTED]"));
        assert!(scrubbed.contains("api_key=[REDACTED]"));
        assert!(scrubbed.contains("sk-ant-[REDACTED]"));
        assert!(scrubbed.contains("ksk_[REDACTED]"));
        assert!(scrubbed.contains("ghp_[REDACTED]"));
        assert!(scrubbed.contains("AIza[REDACTED]"));
    }

    #[test]
    fn preserves_normal_text_untouched() {
        let text = "Summarize the Rust borrow checker rules in 3 bullets.";
        assert_eq!(scrub_preview_secrets(text), text);
    }
}
