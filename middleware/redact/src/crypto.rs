use aes_gcm_siv::aead::{Aead, KeyInit, Payload};
use aes_gcm_siv::{Aes256GcmSiv, Nonce};
use zenpie_plugins_kit::{hmac_sha256, sha256_digest};

pub type Key = [u8; 32];

pub const META_SEAL_DOMAIN: &str = "seal-meta-v1";
pub const HISTORY_SEAL_DOMAIN: &str = "seal-history-v1";

pub fn derive_master(request_id: &str, body: &[u8]) -> Key {
    derive_master_from_parts(&[request_id.as_bytes(), body])
}

pub fn derive_master_from_parts(parts: &[&[u8]]) -> Key {
    const PREFIX: &[u8] = b"middleware-redact/master/v2";
    let total: usize = 8 + PREFIX.len() + parts.iter().map(|p| 8 + p.len()).sum::<usize>();
    let mut buf = Vec::with_capacity(total);
    buf.extend_from_slice(&(PREFIX.len() as u64).to_le_bytes());
    buf.extend_from_slice(PREFIX);
    for p in parts {
        buf.extend_from_slice(&(p.len() as u64).to_le_bytes());
        buf.extend_from_slice(p);
    }
    sha256_digest(&buf)
}

pub(crate) fn mac(key: &Key, parts: &[&[u8]]) -> [u8; 32] {
    let total: usize = parts.iter().map(|p| 8 + p.len()).sum();
    let mut buf = Vec::with_capacity(total);
    for p in parts {
        buf.extend_from_slice(&(p.len() as u64).to_le_bytes());
        buf.extend_from_slice(p);
    }
    hmac_sha256(key, &buf)
}

pub fn placeholder(key: &Key, kind: &str, original: &str) -> String {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let d = mac(key, &[b"placeholder", kind.as_bytes(), original.as_bytes()]);
    let tail: String = d[..8]
        .iter()
        .map(|b| ALPHABET[usize::from(*b) % 36] as char)
        .collect();
    format!("{{{{{kind}_{tail}}}}}")
}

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

fn cipher(key: &Key, domain: &str, aad: &str) -> (Aes256GcmSiv, Nonce) {
    let k = mac(key, &[b"seal-key-v2", domain.as_bytes()]);
    let n = mac(key, &[b"seal-nonce-v2", domain.as_bytes(), aad.as_bytes()]);
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&n[..12]);
    (
        Aes256GcmSiv::new_from_slice(&k).expect("32-byte key"),
        Nonce::from(nonce),
    )
}

pub fn seal_domain(key: &Key, domain: &str, aad: &str, plain: &[u8]) -> Vec<u8> {
    let (c, nonce) = cipher(key, domain, aad);
    c.encrypt(
        &nonce,
        Payload {
            msg: plain,
            aad: aad.as_bytes(),
        },
    )
    .expect("AES-GCM-SIV encrypt")
}

pub fn open_domain(key: &Key, domain: &str, aad: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    let (c, nonce) = cipher(key, domain, aad);
    c.decrypt(
        &nonce,
        Payload {
            msg: sealed,
            aad: aad.as_bytes(),
        },
    )
    .ok()
}

pub fn seal(key: &Key, request_id: &str, plain: &[u8]) -> Vec<u8> {
    seal_domain(key, META_SEAL_DOMAIN, request_id, plain)
}

pub fn open(key: &Key, request_id: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    open_domain(key, META_SEAL_DOMAIN, request_id, sealed)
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
