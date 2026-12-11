//! 官方插件共享的小工具。纯函数部分可在原生目标上单测；`wasm` 模块只在 `wasm32` 上编译。

pub mod agent;

use serde_json::{Value, json};

/// Compute SHA-256 digest (FIPS 180-4, pure Rust, zero external dependencies).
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
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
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

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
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

/// 从 JSON 数值或数字字符串解析有限浮点数。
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
    if !amount.is_finite() {
        return String::new();
    }
    let abs_fmt = format!("{:.2}", amount.abs());
    let sign = if amount < 0.0 && abs_fmt != "0.00" {
        "-"
    } else {
        ""
    };
    let sym = currency_symbol(currency);
    if !sym.is_empty() {
        format!("{sign}{sym}{abs_fmt}")
    } else {
        let code = currency.trim().to_ascii_uppercase();
        if code.is_empty() {
            format!("{sign}{abs_fmt}")
        } else {
            format!("{sign}{abs_fmt} {code}")
        }
    }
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

/// 非对话透传协议规范 ID 列表。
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

    /// 从指定 KeyPool 领一把凭据，保留宿主的错误码并注明池名。
    pub fn acquire_key(pool: &str) -> Result<(String, String), PluginError> {
        host::keypool_acquire(pool)
            .map_err(|e| PluginError::new(&e.code, format!("KeyPool `{pool}`：{}", e.message)))
    }

    /// 带 Bearer Key 与 JSON Accept 的元数据请求头。
    pub fn bearer_json_headers(key: &str) -> Vec<Value> {
        vec![
            super::header("accept", "application/json"),
            super::header("authorization", &format!("Bearer {key}")),
        ]
    }

    /// `http-send` 失败时回报 KeyPool：仅传输层失败（超时/不可达/内部错误）触发短暂冷却。
    pub fn report_send_failure(pool: &str, key_id: &str, e: &PluginError) {
        if matches!(
            e.code.as_str(),
            "timeout" | "device-unavailable" | "internal"
        ) {
            host::keypool_report(pool, key_id, "transient-error", None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_percent_encode_match_standards() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        assert_eq!(sha256_hex_prefix("abc"), "ba7816bf8f01cfea414140de5dae2223");
        let id = uuid_v4_from_seed(b"zenpie-seed-1");
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));

        assert_eq!(percent_encode("abc-_.~123"), "abc-_.~123");
        assert_eq!(percent_encode("a/b c?d=e"), "a%2Fb%20c%3Fd%3De");
        assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_date_from_secs(1_735_689_600), "2025-01-01");
    }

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

    #[test]
    fn hmac_sha256_matches_rfc4231_test_vectors() {
        // Test Case 1
        assert_eq!(
            hex_lower(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // Test Case 2
        assert_eq!(
            hex_lower(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Test Case 3
        assert_eq!(
            hex_lower(&hmac_sha256(&[0xaa; 20], &[0xdd; 50])),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
        // Test Case 4
        let key4: Vec<u8> = (0x01u8..=0x19).collect();
        assert_eq!(
            hex_lower(&hmac_sha256(&key4, &[0xcd; 50])),
            "82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"
        );
        // Test Case 5 (128-bit truncation prefix)
        assert_eq!(
            &hex_lower(&hmac_sha256(&[0x0c; 20], b"Test With Truncation"))[..32],
            "a3b6167473100ee06e0c796c2955552b"
        );
        // Test Case 6 (key > 64 bytes)
        assert_eq!(
            hex_lower(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
        // Test Case 7 (key > 64 bytes, data > 64 bytes)
        assert_eq!(
            hex_lower(&hmac_sha256(
                &[0xaa; 131],
                b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm."
            )),
            "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"
        );
    }

    #[test]
    fn provider_shared_helpers_work_across_formats() {
        assert_eq!(parse_json_f64(Some(&json!(12.5))), Some(12.5));
        assert_eq!(parse_json_f64(Some(&json!(" 42.50 "))), Some(42.5));
        assert_eq!(parse_json_f64(Some(&json!("bad"))), None);
        assert_eq!(parse_json_f64(None), None);

        assert_eq!(
            parse_unix_timestamp_secs(Some(&json!(1_735_689_600))),
            Some(1_735_689_600)
        );
        assert_eq!(
            parse_unix_timestamp_secs(Some(&json!(1_735_689_600_123_i64))),
            Some(1_735_689_600)
        );
        assert_eq!(
            parse_unix_timestamp_secs(Some(&json!("1735689600"))),
            Some(1_735_689_600)
        );
        assert_eq!(parse_unix_timestamp_secs(Some(&json!(0))), None);
        assert_eq!(parse_unix_timestamp_secs(Some(&json!(-5))), None);

        assert_eq!(
            parse_utc_datetime_to_rfc3339("2026-04-01"),
            Some("2026-04-01T00:00:00Z".into())
        );
        assert_eq!(
            parse_utc_datetime_to_rfc3339("2026-04-01T12:34:56.789Z"),
            Some("2026-04-01T12:34:56Z".into())
        );
        assert_eq!(
            parse_utc_datetime_to_rfc3339("2026-04-01 12:34:56 UTC"),
            Some("2026-04-01T12:34:56Z".into())
        );
        assert_eq!(
            parse_utc_datetime_to_rfc3339("2026-04-01T20:34:56+08:00"),
            Some("2026-04-01T12:34:56Z".into())
        );
        assert_eq!(parse_utc_datetime_to_rfc3339("2026-02-30"), None);
        assert_eq!(parse_utc_datetime_to_rfc3339("not-a-date"), None);

        assert_eq!(currency_symbol("usd"), "$");
        assert_eq!(currency_symbol("CNY"), "¥");
        assert_eq!(currency_symbol("eur"), "€");
        assert_eq!(currency_symbol("gbp"), "£");
        assert_eq!(currency_symbol("cad"), "");

        assert_eq!(format_money(12.345, "USD"), "$12.35");
        assert_eq!(format_money(-5.0, "CNY"), "-¥5.00");
        assert_eq!(format_money(-0.001, "USD"), "$0.00");
        assert_eq!(format_money(9.5, "cad"), "9.50 CAD");
        assert_eq!(format_money(f64::NAN, "USD"), "");

        assert_eq!(
            check_non_blank_key("  sk-test-123 \n", "Test").as_deref(),
            Ok("sk-test-123")
        );
        assert_eq!(
            check_non_blank_key("   ", "Test").unwrap_err().code,
            "unauthorized"
        );
        assert_eq!(
            check_non_blank_key("sk bad", "Test").unwrap_err().code,
            "unauthorized"
        );
    }
}
