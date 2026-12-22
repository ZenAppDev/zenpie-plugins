//! 官方插件共享工具库：
//! - 根模块：纯 Rust SHA-256 / HMAC-SHA256 / Base64 / RFC 3339 / 金额 / HTTP 头与目录协议归一化；
//! - [`agent`]：Agent 配置同步宏、私有 MCP 解析与合并原语；
//! - [`catalog`]：OpenAI 兼容与 Gemini 原生模型目录解析、推理档位、联网搜索能力与媒体模型分类；
//! - [`media`]：规范媒体路由、参考图提取、宽高比映射、`data:` URL、MIME 推断与 Gemini 多模态生图编解码；
//! - [`net`]：URL 安全校验、重定向防降级与有界 LRU 缓存；
//! - [`provider`]：供应商路由、鉴权头、白名单与目录字段归一化；
//! - [`quota`]：标准化供应商配额响应（`status` / `balance` / `windows` / `quota_pool`）；
//! - `wasm`（仅 `wasm32`）：有界 `BodyHandle` 读写、HTTP/JSON 封装与 KeyPool 凭证领取。

pub mod agent;
pub mod agent_skills;
pub mod catalog;
pub mod media;
pub mod net;
pub mod provider;
pub mod quota;
pub mod scrub;
#[cfg(target_arch = "wasm32")]
pub mod wasm;

use serde_json::{Value, json};

/// Compute SHA-256 digest (FIPS 180-4, pure Rust, zero external dependencies).
#[inline(never)]
pub fn sha256_digest(data: &[u8]) -> [u8; 32] {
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
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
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
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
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

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Compute RFC 2104 HMAC-SHA256 (pure Rust, zero external dependencies).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k0 = [0u8; BLOCK];
    if key.len() > BLOCK {
        k0[..32].copy_from_slice(&sha256_digest(key));
    } else {
        k0[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(BLOCK + data.len());
    for b in k0 {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(data);
    let inner_hash = sha256_digest(&inner);

    let mut outer = [0u8; BLOCK + 32];
    for (dst, b) in outer[..BLOCK].iter_mut().zip(k0) {
        *dst = b ^ 0x5c;
    }
    outer[BLOCK..].copy_from_slice(&inner_hash);
    sha256_digest(&outer)
}

/// Encode bytes as lowercase hexadecimal.
pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Compute 64-bit FNV-1a hash (fast non-cryptographic digest for sharding / call-id hashing).
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Compute 64-char lowercase hex SHA-256 digest.
pub fn sha256_hex(data: &[u8]) -> String {
    hex_lower(&sha256_digest(data))
}

/// Compute 32-char (128-bit) lowercase hex SHA-256 prefix.
pub fn sha256_hex_prefix(input: &str) -> String {
    hex_lower(&sha256_digest(input.as_bytes())[..16])
}

/// Derive a deterministic UUIDv4-shaped identifier from arbitrary seed bytes.
pub fn uuid_v4_from_seed(seed: &[u8]) -> String {
    let h = sha256_hex(seed);
    let variant = (u8::from_str_radix(&h[16..17], 16).unwrap_or(0) & 3) | 8;
    format!(
        "{}-{}-4{}-{:x}{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        variant,
        &h[17..20],
        &h[20..32]
    )
}

/// RFC 3986 percent-encoding for URI components and query parameters.
pub fn percent_encode(input: &str) -> String {
    percent_encode_impl(input, false)
}

fn percent_encode_impl(input: &str, space_plus: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if space_plus && b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

pub(crate) fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strict RFC 3986 percent-decoding; returns `None` on malformed `%XX` or non-UTF-8 bytes.
pub fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// Split a shell-like command line respecting single/double quotes and backslash escapes.
pub fn tokenize_shell_like(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else if c == '\\' && q == '"' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                } else {
                    current.push(c);
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(c),
            },
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// `application/x-www-form-urlencoded` 单段编码（空格编码为 `+`）。
pub fn form_encode_component(input: &str) -> String {
    percent_encode_impl(input, true)
}

/// `application/x-www-form-urlencoded` 表单编码（空格编码为 `+`）。
pub fn form_urlencoded(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", form_encode_component(k), form_encode_component(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// URL-safe Base64（无 `=` 填充，符合 RFC 4648 §5 / PKCE / JWT）。
pub fn b64url_encode(data: &[u8]) -> String {
    b64_encode(data)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string()
}

/// URL-safe Base64 解码（自动补齐 `=` 填充并兼容标准 `+`/`/`）；非法输入返回 `None`。
pub fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    let mut normalized: String = text
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    match normalized.len() % 4 {
        0 => {}
        2 => normalized.push_str("=="),
        3 => normalized.push('='),
        _ => return None,
    }
    b64_decode(&normalized)
}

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
    let chunk_count = bytes.len() / 4;
    let mut out = Vec::with_capacity(chunk_count * 3);
    let (chunks, _) = bytes.as_chunks::<4>();
    for (chunk_idx, chunk) in chunks.iter().enumerate() {
        let pad = chunk.iter().rev().take_while(|b| **b == b'=').count();
        if pad > 2 || (pad > 0 && chunk_idx + 1 != chunk_count) {
            return None;
        }
        if chunk[..4 - pad].contains(&b'=') {
            return None;
        }
        let mut n = 0u32;
        for (i, &b) in chunk.iter().enumerate() {
            let v = if b == b'=' { 0 } else { val(b)? };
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

/// 不转发给上游的客户端凭据头与宿主保留 / 逐跳头。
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
];

/// 纯整数 RFC 3339 UTC 格式化（Howard Hinnant `civil_from_days`，零时间库依赖，Wasm 安全）。
pub fn format_unix_secs_rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem / 60 % 60,
        rem % 60
    )
}

/// 纯整数 UTC 日期键（`YYYY-MM-DD`，零时间库依赖，Wasm 安全）。
pub fn utc_date_from_secs(secs: i64) -> String {
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Howard Hinnant `days_from_civil`：公历 `(year, month, day)` 转 Unix 纪元天数（纯整数，Wasm 安全）。
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn max_day_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = y.rem_euclid(4) == 0 && (y.rem_euclid(100) != 0 || y.rem_euclid(400) == 0);
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

pub fn parse_json_f64(v: Option<&Value>) -> Option<f64> {
    let val = v?;
    let n = val
        .as_f64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
    n.is_finite().then_some(n)
}

/// 解析秒级或毫秒级 Unix 时间戳（支持整数、浮点数及数字字符串；`<= 0` 返回 `None`）。
pub fn parse_unix_timestamp_secs(v: Option<&Value>) -> Option<i64> {
    let val = v?;
    let raw = match val {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok()))
            .or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.trunc() as i64)
            })?,
        Value::String(s) => {
            let trimmed = s.trim();
            trimmed.parse::<i64>().ok().or_else(|| {
                trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(|f| f.trunc() as i64)
            })?
        }
        _ => return None,
    };
    if raw <= 0 {
        return None;
    }
    if raw >= 1_000_000_000_000 {
        Some(raw.div_euclid(1_000))
    } else {
        Some(raw)
    }
}

/// 将常见 UTC / ISO-8601 日期时间字符串解析为 Unix 秒。
pub fn parse_utc_datetime_to_unix_secs(raw: &str) -> Option<i64> {
    let normalized = parse_utc_datetime_to_rfc3339(raw)?;
    let date = &normalized[..10];
    let time = &normalized[11..19];
    let mut dp = date.split('-');
    let y = dp.next()?.parse::<i64>().ok()?;
    let m = dp.next()?.parse::<i64>().ok()?;
    let d = dp.next()?.parse::<i64>().ok()?;
    let mut tp = time.split(':');
    let hh = tp.next()?.parse::<i64>().ok()?;
    let mm = tp.next()?.parse::<i64>().ok()?;
    let ss = tp.next()?.parse::<i64>().ok()?;
    Some(days_from_civil(y, m, d) * 86_400 + hh * 3_600 + mm * 60 + ss)
}

/// 解析常见 UTC / ISO-8601 日期时间字符串并规范化为 RFC 3339 UTC（`YYYY-MM-DDTHH:MM:SSZ`）。
pub fn parse_utc_datetime_to_rfc3339(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() < 10 {
        return None;
    }
    let mut dp = s[..10].split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&m) || d < 1 || d > max_day_in_month(y, m) {
        return None;
    }
    let (hh, mm, ss, offset_secs) = if s.len() == 10 {
        (0, 0, 0, 0)
    } else {
        let sep = *s.as_bytes().get(10)?;
        if !matches!(sep, b'T' | b't' | b' ') || s.len() < 19 {
            return None;
        }
        let mut tp = s[11..19].split(':');
        let hh: i64 = tp.next()?.parse().ok()?;
        let mm: i64 = tp.next()?.parse().ok()?;
        let ss: i64 = tp.next()?.parse().ok()?;
        if tp.next().is_some()
            || !(0..=23).contains(&hh)
            || !(0..=59).contains(&mm)
            || !(0..=59).contains(&ss)
        {
            return None;
        }
        let mut rest = s[19..].trim();
        if let Some(after_dot) = rest.strip_prefix('.') {
            let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
            if frac_len == 0 {
                return None;
            }
            rest = after_dot[frac_len..].trim();
        }
        let offset = if rest.is_empty()
            || rest.eq_ignore_ascii_case("z")
            || rest.eq_ignore_ascii_case("utc")
            || rest.eq_ignore_ascii_case("gmt")
        {
            0
        } else {
            let sign = rest
                .as_bytes()
                .first()
                .copied()
                .filter(|b| matches!(b, b'+' | b'-'))?;
            let tz = &rest[1..];
            let (oh, om) = if let Some((h_s, m_s)) = tz.split_once(':') {
                (h_s.parse::<i64>().ok()?, m_s.parse::<i64>().ok()?)
            } else if tz.len() == 4 && tz.bytes().all(|b| b.is_ascii_digit()) {
                (tz[..2].parse::<i64>().ok()?, tz[2..].parse::<i64>().ok()?)
            } else if tz.len() == 2 && tz.bytes().all(|b| b.is_ascii_digit()) {
                (tz.parse::<i64>().ok()?, 0)
            } else {
                return None;
            };
            if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
                return None;
            }
            let mag = oh * 3_600 + om * 60;
            if sign == b'+' { mag } else { -mag }
        };
        (hh, mm, ss, offset)
    };
    let secs = days_from_civil(y, m, d) * 86_400 + hh * 3_600 + mm * 60 + ss - offset_secs;
    Some(format_unix_secs_rfc3339(secs))
}

/// 常见货币代码对应的符号；未知货币返回空串。
pub fn currency_symbol(currency: &str) -> &'static str {
    match currency.trim().to_ascii_uppercase().as_str() {
        "USD" | "$" => "$",
        "CNY" | "RMB" | "JPY" | "¥" => "¥",
        "EUR" | "€" => "€",
        "GBP" | "£" => "£",
        _ => "",
    }
}

/// 将金额与货币代码格式化为展示字符串（如 `"$12.34"`、`"-¥5.00"`）。
pub fn format_money(amount: f64, currency: &str) -> String {
    crate::quota::format_currency_display_dp(currency, amount, 2)
}

/// 校验 API Key 非空且只包含可见 ASCII 字符（拒绝空白、换行与控制字符）。
pub fn check_non_blank_key(
    secret: &str,
    provider_label: &str,
) -> Result<String, zenpie_plugin::PluginError> {
    let key = secret.trim();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(zenpie_plugin::PluginError::new(
            "unauthorized",
            format!("{provider_label} API Key 格式无效（不能为空或包含空白字符）"),
        ));
    }
    Ok(key.to_string())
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

pub const QUOTA_EXHAUSTION_MARKERS: &[&str] = &[
    "insufficient_quota",
    "exceeded your current quota",
    "quota_exceeded",
    "quota exceeded",
    "quote_exceeded",
    "insufficient_balance",
    "insufficient balance",
    "out_of_credits",
    "out of credits",
    "billing_hard_limit",
    "credit_balance_too_low",
    "credit balance is too low",
    "account_deactivated",
    "balance_not_enough",
    "no_credit",
    "reject_no_credit",
    "arrears",
    "余额不足",
    "额度不足",
    "额度已用完",
    "配额已用尽",
    "配额不足",
    "欠费",
];

pub fn is_confirmed_quota_exhaustion_text(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    QUOTA_EXHAUSTION_MARKERS.iter().any(|m| lower.contains(m))
}

pub fn is_confirmed_quota_exhaustion(body: &Value) -> bool {
    let fields = [
        body.as_str(),
        body.pointer("/error/code").and_then(Value::as_str),
        body.pointer("/error/type").and_then(Value::as_str),
        body.pointer("/error/status").and_then(Value::as_str),
        body.pointer("/error/message").and_then(Value::as_str),
        body.pointer("/base_resp/status_msg")
            .and_then(Value::as_str),
        body.get("code").and_then(Value::as_str),
        body.get("type").and_then(Value::as_str),
        body.get("message").and_then(Value::as_str),
        body.get("detail").and_then(Value::as_str),
    ];
    fields
        .into_iter()
        .flatten()
        .any(is_confirmed_quota_exhaustion_text)
}

pub fn is_json_error_envelope(body: &Value) -> bool {
    if body.get("type").and_then(Value::as_str) == Some("error") {
        return true;
    }
    match body.get("error") {
        Some(Value::Null) | Some(Value::Bool(false)) | None => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(_) => true,
    }
}

pub fn key_outcome_for_response(
    status: u16,
    retry_after_ms: Option<u64>,
    body: Option<&Value>,
) -> (&'static str, Option<u64>) {
    match status {
        401 | 403 => ("unauthorized", None),
        402 => ("quota-exhausted", retry_after_ms),
        400 | 429 if body.is_some_and(is_confirmed_quota_exhaustion) => {
            ("quota-exhausted", retry_after_ms)
        }
        429 => ("rate-limited", retry_after_ms),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}

pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    key_outcome_for_response(status, retry_after_ms, None)
}

fn parse_http_month(mon: &str) -> Option<i64> {
    match mon.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

pub fn parse_http_date_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let rest = s.split_once(',').map_or(s, |(_, tail)| tail.trim());
    let parts: Vec<&str> = rest.split_whitespace().collect();
    let (day, month, year, time_str) = match parts.as_slice() {
        [d, m, y, t, ..] if d.len() <= 2 && y.len() == 4 => (
            d.parse::<i64>().ok()?,
            parse_http_month(m)?,
            y.parse::<i64>().ok()?,
            *t,
        ),
        [dmy, t, ..] if dmy.contains('-') => {
            let mut it = dmy.split('-');
            let d = it.next()?.parse::<i64>().ok()?;
            let m = parse_http_month(it.next()?)?;
            let yy = it.next()?.parse::<i64>().ok()?;
            (d, m, if yy < 100 { 2000 + yy } else { yy }, *t)
        }
        [_, m, d, t, y] if y.len() == 4 => (
            d.parse::<i64>().ok()?,
            parse_http_month(m)?,
            y.parse::<i64>().ok()?,
            *t,
        ),
        _ => return None,
    };
    if day < 1 || day > max_day_in_month(year, month) {
        return None;
    }
    let mut tp = time_str.split(':');
    let (hh, mm, ss) = (
        tp.next()?.parse::<i64>().ok()?,
        tp.next()?.parse::<i64>().ok()?,
        tp.next()?.parse::<i64>().ok()?,
    );
    if tp.next().is_some()
        || !(0..=23).contains(&hh)
        || !(0..=59).contains(&mm)
        || !(0..=59).contains(&ss)
    {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hh * 3_600 + mm * 60 + ss)
}

fn parse_decimal_scaled_ceil(s: &str, frac_digits: usize) -> Option<u64> {
    let scale = 10u64.pow(frac_digits as u32);
    if let Ok(v) = s.parse::<u64>() {
        return Some(v.saturating_mul(scale));
    }
    let (whole, frac) = s.split_once('.')?;
    if (whole.is_empty() && frac.is_empty())
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let w = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?
    };
    let fb = frac.as_bytes();
    let mut frac_val = 0u64;
    for i in 0..frac_digits {
        frac_val = frac_val * 10 + fb.get(i).map_or(0, |b| u64::from(b - b'0'));
    }
    let extra = u64::from(fb.len() > frac_digits && fb[frac_digits..].iter().any(|&b| b != b'0'));
    Some(
        w.saturating_mul(scale)
            .saturating_add(frac_val)
            .saturating_add(extra),
    )
}

pub fn retry_after_ms(headers: &Value) -> Option<u64> {
    if let Some(raw_ms) = header_value(headers, "retry-after-ms")
        && let Some(ms) = parse_decimal_scaled_ceil(raw_ms.trim(), 0)
    {
        return Some(ms);
    }
    let raw = header_value(headers, "retry-after")?;
    let trimmed = raw.trim();
    if let Some(ms) = parse_decimal_scaled_ceil(trimmed, 3) {
        return Some(ms);
    }
    let target = parse_http_date_secs(trimmed)?;
    let now = header_value(headers, "date").and_then(|d| parse_http_date_secs(&d))?;
    let delta = target.saturating_sub(now);
    (delta > 0).then(|| (delta as u64).saturating_mul(1_000))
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

/// Extract `(call_object, action_name)` from `ui-decl#invoke-action` arguments.
pub fn action_call(args: &Value) -> (&Value, &str) {
    let call = args.get("call").unwrap_or(args);
    let action = str_of(call, "action");
    (call, action)
}

/// Wrap a JSON payload or text string as a standard MCP `CallToolResult` (`isError: false`).
pub fn mcp_text_result(payload: &Value) -> Value {
    let text = match payload {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
    };
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": false,
    })
}

/// Wrap a tool error message as a standard MCP `CallToolResult` (`isError: true`).
pub fn mcp_error_result(message: impl Into<String>) -> Value {
    json!({
        "content": [{"type": "text", "text": message.into()}],
        "isError": true,
    })
}

/// Infer standard chat wire protocol ID from a request URL path (fallback when `ctx.protocol` is absent).
pub fn infer_protocol_from_path(path: &str) -> Option<&'static str> {
    let clean = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    if clean == "/v1/messages" || clean == "/messages" || clean == "/v1/messages/count_tokens" {
        return Some("anthropic");
    }
    if clean == "/v1/chat/completions" || clean == "/chat/completions" {
        return Some("openai_chat");
    }
    if clean == "/v1/responses" || clean == "/responses" {
        return Some("openai_responses");
    }
    if clean.ends_with(":generateContent") || clean.ends_with(":streamGenerateContent") {
        return Some("gemini");
    }
    None
}

pub const EMBEDDINGS_PATH: &str = "/v1/embeddings";
pub const RERANK_PATH: &str = "/v1/rerank";
pub const SYSTEMONE_PATH: &str = "/v1/systemone";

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
        "rerank" | "reranker" | "rerankers" | "reranking" | "openai_rerank" | "openai-rerank"
        | "cohere_rerank" | "cohere-rerank" => Some("rerank"),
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

#[cfg(test)]
mod tests;
