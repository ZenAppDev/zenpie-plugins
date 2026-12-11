//! 插件密钥派生、占位符 / 假词生成，以及 meta 里映射表的密封（AES-256-GCM-SIV）。
//!
//! 所有派生都基于同一把 32 字节主密钥，按用途加域分隔标签，互不复用。

use aes_gcm_siv::aead::{Aead, KeyInit, Payload};
use aes_gcm_siv::{Aes256GcmSiv, Nonce};
use zenpie_plugins_kit::{hmac_sha256, sha256_digest};

/// 插件主密钥。
pub type Key = [u8; 32];

/// 首次运行时派生主密钥。
///
/// shortcut: 宿主没有随机数导入，熵来自宿主用 getrandom 生成的 request_id（约 96 位）和当次原始请求体；
/// 客户端自带 `X-Zenpie-Request-Id` 时熵来自客户端。宿主补上随机数导入后改用它。
pub fn derive_master(request_id: &str, body: &[u8]) -> Key {
    const PREFIX: &[u8] = b"middleware-redact/master/v1\0";
    let mut buf = Vec::with_capacity(PREFIX.len() + request_id.len() + 1 + body.len());
    buf.extend_from_slice(PREFIX);
    buf.extend_from_slice(request_id.as_bytes());
    buf.push(0);
    buf.extend_from_slice(body);
    sha256_digest(&buf)
}

/// 以 `key` 对各部分（以 0 分隔）做 HMAC-SHA256。
pub(crate) fn mac(key: &Key, parts: &[&[u8]]) -> [u8; 32] {
    let total: usize = parts.iter().map(|p| p.len() + 1).sum();
    let mut buf = Vec::with_capacity(total);
    for p in parts {
        buf.extend_from_slice(p);
        buf.push(0);
    }
    hmac_sha256(key, &buf)
}

/// `{{KIND_xxxxxxxx}}`：同一密钥下同一原文永远得到同一占位符。
pub fn placeholder(key: &Key, kind: &str, original: &str) -> String {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let d = mac(key, &[b"placeholder", kind.as_bytes(), original.as_bytes()]);
    let tail: String = d[..8]
        .iter()
        .map(|b| ALPHABET[usize::from(*b) % 36] as char)
        .collect();
    format!("{{{{{kind}_{tail}}}}}")
}

/// 纯字母假词：长度跟原文一致（至少 6 位，降低撞上常见英文词的概率），逐位沿用原文大小写。
pub fn fake_word(key: &Key, original: &str) -> String {
    let d = mac(key, &[b"word", original.as_bytes()]);
    let len = original.chars().count().clamp(6, d.len());
    let mut cases = original
        .chars()
        .map(char::is_uppercase)
        .chain(std::iter::repeat(false));
    let mut word: String = d[..len]
        .iter()
        .map(|b| {
            let c = (b'a' + b % 26) as char;
            if cases.next().unwrap_or(false) {
                c.to_ascii_uppercase()
            } else {
                c
            }
        })
        .collect();
    if word == original {
        word.insert(0, 'q');
    }
    word
}

fn cipher(key: &Key, request_id: &str) -> (Aes256GcmSiv, [u8; 12]) {
    let k = mac(key, &[b"seal-key"]);
    let n = mac(key, &[b"seal-nonce", request_id.as_bytes()]);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&n[..12]);
    (
        Aes256GcmSiv::new_from_slice(&k).expect("32 字节密钥"),
        nonce,
    )
}

/// 密封映射表；request_id 进附加认证数据，密文挪到别的请求里解不开。
pub fn seal(key: &Key, request_id: &str, plain: &[u8]) -> Vec<u8> {
    let (c, nonce) = cipher(key, request_id);
    c.encrypt(
        Nonce::from_slice(&nonce),
        Payload {
            msg: plain,
            aad: request_id.as_bytes(),
        },
    )
    .expect("AES-GCM-SIV 加密不会失败")
}

/// 解封；密钥、request_id 或密文任一不符都返回 `None`。
pub fn open(key: &Key, request_id: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    let (c, nonce) = cipher(key, request_id);
    c.decrypt(
        Nonce::from_slice(&nonce),
        Payload {
            msg: sealed,
            aad: request_id.as_bytes(),
        },
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const K1: Key = [7; 32];
    const K2: Key = [9; 32];

    #[test]
    fn placeholder_is_deterministic_and_keyed() {
        let a = placeholder(&K1, "SECRET", "sk-test-0000aaaa1111bbbb2222");
        assert_eq!(
            a,
            placeholder(&K1, "SECRET", "sk-test-0000aaaa1111bbbb2222")
        );
        assert_ne!(
            a,
            placeholder(&K2, "SECRET", "sk-test-0000aaaa1111bbbb2222")
        );
        assert_ne!(a, placeholder(&K1, "IP", "sk-test-0000aaaa1111bbbb2222"));
        let tail = a
            .strip_prefix("{{SECRET_")
            .and_then(|t| t.strip_suffix("}}"))
            .unwrap();
        assert_eq!(tail.len(), 8);
        assert!(
            tail.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        );
    }

    #[test]
    fn fake_word_is_letters_and_keeps_case() {
        let w = fake_word(&K1, "Zorblax");
        assert_eq!(w, fake_word(&K1, "Zorblax"));
        assert_ne!(w, fake_word(&K2, "Zorblax"));
        assert_eq!(w.len(), 7);
        assert!(w.bytes().all(|b| b.is_ascii_alphabetic()));
        assert!(w.starts_with(|c: char| c.is_ascii_uppercase()));
        assert!(w[1..].bytes().all(|b| b.is_ascii_lowercase()));
        assert_eq!(fake_word(&K1, "qxz").len(), 6);
    }

    #[test]
    fn master_key_depends_on_request_id_and_body() {
        let k = derive_master("req_a", b"{}");
        assert_eq!(k, derive_master("req_a", b"{}"));
        assert_ne!(k, derive_master("req_b", b"{}"));
        assert_ne!(k, derive_master("req_a", b"[]"));
    }

    #[test]
    fn seal_binds_request_id_and_key() {
        let s = seal(&K1, "req_a", b"[1,2]");
        assert_eq!(open(&K1, "req_a", &s).as_deref(), Some(&b"[1,2]"[..]));
        assert!(open(&K1, "req_b", &s).is_none());
        assert!(open(&K2, "req_a", &s).is_none());
    }
}
