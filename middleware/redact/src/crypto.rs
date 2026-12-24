use aes_gcm_siv::aead::{Aead, KeyInit, Payload};
use aes_gcm_siv::{Aes256GcmSiv, Nonce};

pub type Key = [u8; 32];

pub const META_SEAL_DOMAIN: &str = "seal-meta-v1";
pub const HISTORY_SEAL_DOMAIN: &str = "seal-history-v1";

struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    #[inline(never)]
    fn compress(h: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for (&k, &word) in Self::K.iter().zip(&w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            Self::compress(&mut self.h, &self.buf);
            self.buf_len = 0;
            data = &data[need..];
        }
        let (chunks, rem) = data.as_chunks::<64>();
        for block in chunks {
            Self::compress(&mut self.h, block);
        }
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    fn update_len_prefixed(&mut self, part: &[u8]) {
        self.update(&(part.len() as u64).to_le_bytes());
        self.update(part);
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            Self::compress(&mut self.h, &self.buf);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress(&mut self.h, &self.buf);
        let mut out = [0u8; 32];
        for (i, word) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

pub fn derive_master(request_id: &str, body: &[u8]) -> Key {
    derive_master_from_parts(&[request_id.as_bytes(), body])
}

pub fn derive_master_from_parts(parts: &[&[u8]]) -> Key {
    const PREFIX: &[u8] = b"middleware-redact/master/v2";
    let mut hasher = Sha256::new();
    hasher.update_len_prefixed(PREFIX);
    for p in parts {
        hasher.update_len_prefixed(p);
    }
    hasher.finalize()
}

pub(crate) fn mac(key: &Key, parts: &[&[u8]]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    for p in parts {
        inner.update_len_prefixed(p);
    }
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_hash);
    outer.finalize()
}

#[inline]
fn sip_round(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13);
    *v1 ^= *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16);
    *v3 ^= *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21);
    *v3 ^= *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17);
    *v1 ^= *v2;
    *v2 = v2.rotate_left(32);
}

fn siphash13(k0: u64, k1: u64, mode: u8, data: &[u8]) -> u64 {
    let mut v0 = 0x736f_6d65_7073_6575u64 ^ k0;
    let mut v1 = 0x646f_7261_6e64_6f6du64 ^ k1;
    let mut v2 = 0x6c79_6765_6e65_7261u64 ^ k0 ^ u64::from(mode);
    let mut v3 = 0x7465_6462_7974_6573u64 ^ k1;
    let (chunks, rem) = data.as_chunks::<8>();
    for chunk in chunks {
        let m = u64::from_le_bytes(*chunk);
        v3 ^= m;
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }
    let mut last = ((data.len() as u64) & 0xff) << 56;
    for (i, &b) in rem.iter().enumerate() {
        last |= u64::from(b) << (i * 8);
    }
    v3 ^= last;
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= last;
    v2 ^= 0xff;
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^ v1 ^ v2 ^ v3
}

pub(crate) fn field_cache_keys(key: &Key, fp: &[u8; 32]) -> [u64; 4] {
    let raw = mac(key, &[b"field-cache-hash-v1", fp]);
    let (chunks, _) = raw.as_chunks::<8>();
    [
        u64::from_le_bytes(chunks[0]),
        u64::from_le_bytes(chunks[1]),
        u64::from_le_bytes(chunks[2]),
        u64::from_le_bytes(chunks[3]),
    ]
}

pub(crate) fn field_digest(keys: &[u64; 4], mode: u8, data: &[u8]) -> [u8; 32] {
    let h0 = siphash13(keys[0], keys[1], mode, data);
    let h1 = siphash13(keys[2], keys[3], mode ^ 0xa5, data);
    let len = data.len() as u64;
    let mix = h0 ^ h1.rotate_left(19) ^ u64::from(mode);
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&h0.to_le_bytes());
    out[8..16].copy_from_slice(&h1.to_le_bytes());
    out[16..24].copy_from_slice(&len.to_le_bytes());
    out[24..32].copy_from_slice(&mix.to_le_bytes());
    out
}

pub fn placeholder(key: &Key, kind: &str, original: &str) -> String {
    const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let d = mac(key, &[b"placeholder", kind.as_bytes(), original.as_bytes()]);
    let mut out = String::with_capacity(kind.len() + 13);
    out.push_str("{{");
    out.push_str(kind);
    out.push('_');
    for &b in &d[..8] {
        out.push(ALPHABET[usize::from(b) % 36] as char);
    }
    out.push_str("}}");
    out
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
