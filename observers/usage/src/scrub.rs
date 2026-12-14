//! 预览片段独立词法密钥脱敏（零正则，即使未启用 `middleware-redact` 也能屏蔽常见令牌与密钥）。

const SECRET_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-or-",
    "sk-",
    "ksk_",
    "zpk_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "github_pat_",
    "AIza",
    "nvapi-",
    "gsk_",
    "xai-",
    "tvly-",
    "AKIA",
];

const SECRET_KV_KEYS: &[&str] = &[
    "authorization",
    "x-api-key",
    "x-goog-api-key",
    "api-key",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "client_secret",
];

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b'+' | b'=')
}

fn is_boundary_before(bytes: &[u8], i: usize) -> bool {
    i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'
}

fn scan_token_end(bytes: &[u8], start: usize) -> usize {
    let mut end = start;
    while end < bytes.len() && is_token_byte(bytes[end]) {
        end += 1;
    }
    end
}

fn starts_with_ascii_ci(bytes: &[u8], i: usize, needle: &[u8]) -> bool {
    i + needle.len() <= bytes.len() && bytes[i..i + needle.len()].eq_ignore_ascii_case(needle)
}

/// 对预览文本执行无正则词法脱敏，屏蔽 `Bearer` 令牌、常见 API Key 前缀及敏感请求头/键值。
pub fn scrub_preview_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut copied = 0usize;

    while i < bytes.len() {
        // 1. `Bearer <token>` (case-insensitive)
        if is_boundary_before(bytes, i) && starts_with_ascii_ci(bytes, i, b"bearer ") {
            let mut val_start = i + 7;
            while val_start < bytes.len() && bytes[val_start] == b' ' {
                val_start += 1;
            }
            let val_end = scan_token_end(bytes, val_start);
            if val_end.saturating_sub(val_start) >= 6 {
                out.push_str(&input[copied..val_start]);
                out.push_str("[REDACTED]");
                copied = val_end;
                i = val_end;
                continue;
            }
        }

        // 2. Sensitive header / query / JSON key-value (`x-api-key: ...`, `api_key=...`, `"api_key": "..."`)
        if is_boundary_before(bytes, i) {
            let mut matched_kv = None;
            for key in SECRET_KV_KEYS {
                if starts_with_ascii_ci(bytes, i, key.as_bytes()) {
                    let mut pos = i + key.len();
                    if pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'') {
                        pos += 1;
                    }
                    while pos < bytes.len() && bytes[pos] == b' ' {
                        pos += 1;
                    }
                    if pos < bytes.len() && matches!(bytes[pos], b':' | b'=') {
                        pos += 1;
                        while pos < bytes.len() && bytes[pos] == b' ' {
                            pos += 1;
                        }
                        if pos < bytes.len() && matches!(bytes[pos], b'"' | b'\'') {
                            pos += 1;
                        }
                        if starts_with_ascii_ci(bytes, pos, b"bearer ") {
                            pos += 7;
                            while pos < bytes.len() && bytes[pos] == b' ' {
                                pos += 1;
                            }
                        } else if starts_with_ascii_ci(bytes, pos, b"basic ") {
                            pos += 6;
                            while pos < bytes.len() && bytes[pos] == b' ' {
                                pos += 1;
                            }
                        }
                        let val_end = scan_token_end(bytes, pos);
                        if val_end.saturating_sub(pos) >= 6 {
                            matched_kv = Some((pos, val_end));
                            break;
                        }
                    }
                }
            }
            if let Some((val_start, val_end)) = matched_kv {
                out.push_str(&input[copied..val_start]);
                out.push_str("[REDACTED]");
                copied = val_end;
                i = val_end;
                continue;
            }
        }

        // 3. Well-known API key prefixes (`sk-...`, `ksk_...`, `ghp_...`, `AIza...`, etc.)
        if is_boundary_before(bytes, i) {
            let mut matched_pref = None;
            for pref in SECRET_PREFIXES {
                if i + pref.len() <= bytes.len() && &bytes[i..i + pref.len()] == pref.as_bytes() {
                    let val_end = scan_token_end(bytes, i);
                    if val_end - i >= pref.len() + 8 {
                        matched_pref = Some((pref.len(), val_end));
                        break;
                    }
                }
            }
            if let Some((plen, val_end)) = matched_pref {
                out.push_str(&input[copied..i + plen]);
                out.push_str("[REDACTED]");
                copied = val_end;
                i = val_end;
                continue;
            }
        }

        i += 1;
    }

    if copied == 0 {
        input.to_string()
    } else {
        out.push_str(&input[copied..]);
        out
    }
}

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
