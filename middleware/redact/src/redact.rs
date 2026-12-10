//! 请求侧：识别敏感值，换成占位符或假词，并在系统提示里追加「原样保留占位符」的说明。

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, Ipv6Addr};

use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value, json};

use crate::cache::{FieldCache, FieldResult};
use crate::crypto::{self, Key};
use crate::restore::placeholder_len;

/// 识别类型；`key()` 同时是设置 `types` 里的开关名和 meta 里的计数名。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Secret,
    Email,
    Phone,
    IdCard,
    Username,
    Hostname,
    Ip,
    Mac,
    Custom,
    CustomPattern,
}

impl Kind {
    pub const ALL: [Kind; 10] = [
        Kind::Secret,
        Kind::Email,
        Kind::Phone,
        Kind::IdCard,
        Kind::Username,
        Kind::Hostname,
        Kind::Ip,
        Kind::Mac,
        Kind::Custom,
        Kind::CustomPattern,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Kind::Secret => "secret",
            Kind::Email => "email",
            Kind::Phone => "phone",
            Kind::IdCard => "idcard",
            Kind::Username => "username",
            Kind::Hostname => "hostname",
            Kind::Ip => "ip",
            Kind::Mac => "mac",
            Kind::Custom => "custom",
            Kind::CustomPattern => "custom_pattern",
        }
    }

    /// 占位符里的 KIND；`None` 表示换成纯字母假词。
    fn tag(self) -> Option<&'static str> {
        match self {
            Kind::Secret => Some("SECRET"),
            Kind::Email => Some("EMAIL"),
            Kind::Phone => Some("PHONE"),
            Kind::IdCard => Some("IDCARD"),
            Kind::Hostname => Some("HOSTNAME"),
            Kind::Ip => Some("IP"),
            Kind::Mac => Some("MAC"),
            Kind::CustomPattern => Some("CUSTOM"),
            Kind::Username | Kind::Custom => None,
        }
    }
}

/// 自定义正则条数与单条长度上限。
pub const MAX_PATTERNS: usize = 32;
pub const MAX_PATTERN_CHARS: usize = 512;
/// 单条正则编译后的程序大小上限；超出按无效正则处理，防止一条正则占满插件内存。
pub const PATTERN_SIZE_LIMIT: usize = 1 << 20;
/// 单条正则惰性 DFA 的缓存上限（超出时 regex 自动清缓存或换引擎，不报错）。
const PATTERN_DFA_LIMIT: usize = 1 << 20;

/// 一条自定义正则：原文（不是字符串时为 `None`）与编译结果（失败原因不含正则原文）。
#[derive(Debug, Clone)]
pub struct Pattern {
    pub source: Option<String>,
    pub compiled: Result<Regex, String>,
}

impl Pattern {
    fn new(index: usize, v: &Value) -> Self {
        let source = v.as_str().map(str::to_string);
        let compiled = match &source {
            _ if index >= MAX_PATTERNS => Err(format!("超过 {MAX_PATTERNS} 条上限")),
            None => Err("不是字符串".into()),
            Some(p) if p.chars().count() > MAX_PATTERN_CHARS => {
                Err(format!("超过 {MAX_PATTERN_CHARS} 个字符"))
            }
            Some(p) => compile(p),
        };
        Pattern { source, compiled }
    }
}

/// 编译一条正则；失败时只给错误类别——regex 的语法错误信息会带出正则原文。
fn compile(p: &str) -> Result<Regex, String> {
    RegexBuilder::new(p)
        .size_limit(PATTERN_SIZE_LIMIT)
        .dfa_size_limit(PATTERN_DFA_LIMIT)
        .build()
        .map_err(|e| match e {
            regex::Error::Syntax(_) => "语法错误".to_string(),
            regex::Error::CompiledTooBig(_) => {
                format!("编译后超出 {} KiB 大小上限", PATTERN_SIZE_LIMIT >> 10)
            }
            _ => "无法编译".to_string(),
        })
}

/// 第几条（从 1 起）自定义正则无效，以及原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternError {
    pub index: usize,
    pub reason: String,
}

impl std::fmt::Display for PatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "custom_patterns 第 {} 条无效：{}",
            self.index, self.reason
        )
    }
}

/// 模块 `default` 的设置。
#[derive(Debug, Clone)]
pub struct Settings {
    off: Vec<Kind>,
    pub hostnames: Vec<String>,
    pub custom_words: Vec<String>,
    pub patterns: Vec<Pattern>,
}

impl Settings {
    pub fn parse(v: &Value) -> Self {
        let list = |k: &str| -> Vec<String> {
            let mut out: Vec<String> = v[k]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            out.sort();
            out.dedup();
            out
        };
        Settings {
            off: Kind::ALL
                .into_iter()
                .filter(|k| {
                    let nested = v["types"][k.key()].as_bool();
                    let flat_key = format!("type_{}", k.key());
                    let flat = v.get(&flat_key).and_then(Value::as_bool);
                    flat.or(nested) == Some(false)
                })
                .collect(),
            hostnames: list("hostnames"),
            custom_words: list("custom_words"),
            patterns: match &v["custom_patterns"] {
                Value::Null => Vec::new(),
                Value::Array(a) => a
                    .iter()
                    .enumerate()
                    .map(|(i, p)| Pattern::new(i, p))
                    .collect(),
                other => vec![Pattern::new(0, other)],
            },
        }
    }

    pub fn on(&self, k: Kind) -> bool {
        !self.off.contains(&k)
    }

    /// 影响替换结果的全部设置，用作字段缓存的失效指纹。
    fn fingerprint_material(&self) -> String {
        let off: Vec<&str> = self.off.iter().map(|k| k.key()).collect();
        let patterns: Vec<&Option<String>> = self.patterns.iter().map(|p| &p.source).collect();
        json!([off, self.hostnames, self.custom_words, patterns]).to_string()
    }

    /// 自定义正则开启时，第一条无效的正则；有它就该拒绝请求。
    pub fn pattern_error(&self) -> Option<PatternError> {
        if !self.on(Kind::CustomPattern) {
            return None;
        }
        self.patterns.iter().enumerate().find_map(|(i, p)| {
            p.compiled.as_ref().err().map(|reason| PatternError {
                index: i + 1,
                reason: reason.clone(),
            })
        })
    }
}

/// 覆盖的推理协议。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Protocol {
    Anthropic,
    OpenAi,
    /// OpenAI Responses（`/v1/responses`）。
    Responses,
    Gemini,
}

impl Protocol {
    /// 按网关路径判断；其余路径不处理。
    pub fn of(url: &str) -> Option<Self> {
        let path = url.split('?').next().unwrap_or_default();
        if path == "/v1/messages" {
            Some(Protocol::Anthropic)
        } else if path == "/v1/chat/completions" {
            Some(Protocol::OpenAi)
        } else if path == "/v1/responses" {
            Some(Protocol::Responses)
        } else if path.ends_with(":generateContent") || path.ends_with(":streamGenerateContent") {
            Some(Protocol::Gemini)
        } else {
            None
        }
    }
}

/// 追加到系统提示末尾的说明。
pub const NOTE: &str = "Some values in this conversation were replaced before it reached you. \
Secrets, e-mail addresses, phone numbers, ID card numbers, host names, IP and MAC addresses and other configured values appear as placeholders of the form {{KIND_xxxxxxxx}}; user names \
and some other words appear as made-up letter-only words, for example inside file paths. Copy every \
placeholder and made-up word exactly as written, in replies and in tool calls alike: keep the case, \
do not add spaces, do not split, shorten or translate them, and do not guess the real values.";

/// 一次请求的替换结果。
#[derive(Debug)]
pub struct Redacted {
    pub body: Vec<u8>,
    /// 占位符 / 假词 → 原文，只含本次实际替换到的条目。
    pub map: BTreeMap<String, String>,
    /// 各类型替换次数。
    pub counts: BTreeMap<&'static str, u64>,
}

/// 本机最多记住几个识别出的用户名。
pub const MAX_KNOWN_USERS: usize = 8;

/// 字段短于这个长度时不进缓存：扫描本身比算 HMAC 还便宜。
const CACHE_MIN_FIELD: usize = 256;

/// 替换请求体。`known_users` 是之前识别并缓存的用户名，本次新识别的会追加进去（只保留最近 8 个）。
/// `cache` 是本实例的字段缓存。没有可替换的内容或请求体不是 JSON 对象时返回 `None`（原样放行）。
pub fn redact_body(
    proto: Protocol,
    raw: &[u8],
    key: &Key,
    cfg: &Settings,
    known_users: &mut Vec<String>,
    cache: &mut FieldCache,
) -> Option<Redacted> {
    let mut v: Value = serde_json::from_slice(raw).ok().filter(Value::is_object)?;
    // 模型名不动：改了会被宿主当成越权
    let model = v.as_object_mut()?.remove("model");

    let mut users = known_users.clone();
    if cfg.on(Kind::Username) {
        walk(&mut v, None, &mut |_, s| {
            for (a, b) in home_user_spans(s) {
                let name = &s[a..b];
                if !users.iter().any(|u| u == name) {
                    users.push(name.to_string());
                }
            }
        });
        for u in &users[known_users.len()..] {
            known_users.push(u.clone());
        }
        let drop = known_users.len().saturating_sub(MAX_KNOWN_USERS);
        known_users.drain(..drop);
    }

    let mut sorted_users = users.clone();
    sorted_users.sort();
    let material = cfg.fingerprint_material();
    let fp = crypto::mac(
        key,
        &[
            b"field-cache-v1",
            material.as_bytes(),
            sorted_users.join("\n").as_bytes(),
        ],
    );
    cache.use_fingerprint(fp);
    let mut r = Redactor {
        key,
        cfg,
        users: &users,
        tokens: HashMap::new(),
        map: BTreeMap::new(),
        counts: BTreeMap::new(),
        cache: Some((fp, cache)),
    };
    walk(&mut v, None, &mut |_, s| r.redact(s));
    if r.map.is_empty() {
        return None;
    }
    let (map, counts) = (r.map, r.counts);

    if let (Some(m), Some(obj)) = (model, v.as_object_mut()) {
        obj.insert("model".into(), m);
    }
    add_note(proto, &mut v);
    Some(Redacted {
        body: serde_json::to_vec(&v).ok()?,
        map,
        counts,
    })
}

/// 逐个访问可改写的字符串（回调参数为所在字段名）。
///
/// 跳过：思考块（带签名，改了上游会拒）、Gemini `thought` 段与 `thoughtSignature`、
/// Responses 的 `reasoning` 项与 `encrypted_content`、内联二进制（带 `data` 与媒体类型的对象、`data:` URI）。
pub fn walk(v: &mut Value, key: Option<&str>, f: &mut dyn FnMut(Option<&str>, &mut String)) {
    match v {
        Value::String(s) if !s.starts_with("data:") => f(key, s),
        Value::Array(a) => a.iter_mut().for_each(|x| walk(x, None, f)),
        Value::Object(m) if !is_opaque(m) => {
            for (k, x) in m.iter_mut() {
                if !matches!(
                    k.as_str(),
                    "thoughtSignature" | "thought_signature" | "encrypted_content"
                ) {
                    walk(x, Some(k), f);
                }
            }
        }
        _ => {}
    }
}

fn is_opaque(m: &Map<String, Value>) -> bool {
    matches!(
        m.get("type").and_then(Value::as_str),
        Some("thinking" | "redacted_thinking" | "reasoning")
    ) || m.get("thought").and_then(Value::as_bool) == Some(true)
        || (m.contains_key("data")
            && ["media_type", "mime_type", "mimeType"]
                .iter()
                .any(|k| m.contains_key(*k)))
}

fn add_note(proto: Protocol, v: &mut Value) {
    let text_block = || json!({"type": "text", "text": NOTE});
    match proto {
        Protocol::Anthropic => match &mut v["system"] {
            Value::String(s) => {
                s.push_str("\n\n");
                s.push_str(NOTE);
            }
            Value::Array(a) => a.push(text_block()),
            other => *other = NOTE.into(),
        },
        Protocol::OpenAi => {
            let Some(msgs) = v.get_mut("messages").and_then(Value::as_array_mut) else {
                return;
            };
            let sys = msgs.iter_mut().find(|m| {
                matches!(
                    m.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                )
            });
            match sys.map(|m| &mut m["content"]) {
                Some(Value::String(s)) => {
                    s.push_str("\n\n");
                    s.push_str(NOTE);
                }
                Some(Value::Array(a)) => a.push(text_block()),
                _ => msgs.insert(0, json!({"role": "system", "content": NOTE})),
            }
        }
        Protocol::Responses => match &mut v["instructions"] {
            Value::String(s) => {
                s.push_str("\n\n");
                s.push_str(NOTE);
            }
            Value::Array(a) => a.push(json!({"role": "developer", "content": NOTE})),
            other => *other = NOTE.into(),
        },
        Protocol::Gemini => {
            let key = if v.get("system_instruction").is_some() {
                "system_instruction"
            } else {
                "systemInstruction"
            };
            let si = &mut v[key];
            match si.get_mut("parts").and_then(Value::as_array_mut) {
                Some(parts) => parts.push(json!({"text": NOTE})),
                None => *si = json!({"parts": [{"text": NOTE}]}),
            }
        }
    }
}

// ------------------------------------------------------------------ 替换

#[derive(Debug, Clone, Copy)]
struct Hit {
    start: usize,
    end: usize,
    kind: Kind,
}

struct Redactor<'a> {
    key: &'a Key,
    cfg: &'a Settings,
    users: &'a [String],
    tokens: HashMap<(Kind, String), String>,
    map: BTreeMap<String, String>,
    counts: BTreeMap<&'static str, u64>,
    /// 设置指纹与本实例的字段缓存；`None` 时不缓存。
    cache: Option<([u8; 32], &'a mut FieldCache)>,
}

impl Redactor<'_> {
    fn redact(&mut self, s: &mut String) {
        let digest = match &self.cache {
            Some((fp, _)) if s.len() >= CACHE_MIN_FIELD => {
                Some(crypto::mac(self.key, &[b"field", fp, s.as_bytes()]))
            }
            _ => None,
        };
        if let (Some(d), Some((_, cache))) = (&digest, &mut self.cache)
            && let Some(hit) = cache.get(d)
        {
            for (t, o) in &hit.entries {
                self.map.entry(t.clone()).or_insert_with(|| o.clone());
            }
            for (k, n) in &hit.counts {
                *self.counts.entry(k).or_default() += n;
            }
            if let Some(out) = &hit.output {
                s.clone_from(out);
            }
            return;
        }

        let hits = self.hits(s);
        let mut entries = Vec::new();
        let mut counts: BTreeMap<&'static str, u64> = BTreeMap::new();
        let output = (!hits.is_empty()).then(|| {
            let mut out = String::with_capacity(s.len());
            let mut last = 0;
            for h in hits {
                out.push_str(&s[last..h.start]);
                let original = &s[h.start..h.end];
                let t = self.token(h.kind, original);
                out.push_str(&t);
                entries.push((t, original.to_string()));
                *counts.entry(h.kind.key()).or_default() += 1;
                last = h.end;
            }
            out.push_str(&s[last..]);
            out
        });
        for (k, n) in &counts {
            *self.counts.entry(k).or_default() += n;
        }
        if let Some(out) = &output {
            s.clone_from(out);
        }
        if let (Some(d), Some((_, cache))) = (digest, &mut self.cache) {
            entries.sort();
            entries.dedup();
            cache.put(
                d,
                FieldResult {
                    output,
                    entries,
                    counts: counts.into_iter().collect(),
                },
            );
        }
    }

    fn token(&mut self, kind: Kind, original: &str) -> String {
        let key = self.key;
        let t = self
            .tokens
            .entry((kind, original.to_string()))
            .or_insert_with(|| match kind.tag() {
                Some(tag) => crypto::placeholder(key, tag, original),
                None => crypto::fake_word(key, original),
            })
            .clone();
        self.map
            .entry(t.clone())
            .or_insert_with(|| original.to_string());
        t
    }

    fn hits(&self, s: &str) -> Vec<Hit> {
        let mut v = Vec::new();
        let on = |k| self.cfg.on(k);
        if on(Kind::Secret) {
            secrets(s, &mut v);
        }
        if on(Kind::Email) {
            emails(s, &mut v);
        }
        if on(Kind::Phone) {
            phones(s, &mut v);
        }
        if on(Kind::IdCard) {
            id_cards(s, &mut v);
        }
        if on(Kind::Ip) {
            ipv4(s, &mut v);
            ipv6(s, &mut v);
        }
        if on(Kind::Mac) {
            macs(s, &mut v);
        }
        if on(Kind::Hostname) {
            for h in &self.cfg.hostnames {
                terms(s, h, Kind::Hostname, true, &mut v);
            }
        }
        if on(Kind::Custom) {
            for w in &self.cfg.custom_words {
                terms(s, w, Kind::Custom, false, &mut v);
            }
        }
        if on(Kind::CustomPattern) {
            for p in &self.cfg.patterns {
                if let Ok(re) = &p.compiled {
                    pattern_hits(s, re, &mut v);
                }
            }
        }
        if on(Kind::Username) && !self.users.is_empty() {
            for (start, end) in home_user_spans(s) {
                v.push(Hit {
                    start,
                    end,
                    kind: Kind::Username,
                });
            }
            // 太短的名字单独出现时不换，免得把普通词也换掉；家目录路径里的照换
            for u in self.users.iter().filter(|u| u.len() >= 3) {
                terms(s, u, Kind::Username, false, &mut v);
            }
        }
        // 文本里原本就有的占位符（模型改坏或没能还原的）不再往里替换，免得出现嵌套占位符
        if s.contains("{{") {
            let b = s.as_bytes();
            let kept: Vec<(usize, usize)> = s
                .match_indices("{{")
                .filter_map(|(i, _)| placeholder_len(&b[i..]).map(|n| (i, i + n)))
                .collect();
            v.retain(|h| !kept.iter().any(|(a, z)| h.start < *z && *a < h.end));
        }
        // 重叠时类型取起点更早、更长的那个（完全相同时先登记的内置规则优先），范围取并集：
        // 只出一个占位符，也不会把另一个命中的剩余部分漏出去
        v.sort_by_key(|h| (h.start, Reverse(h.end)));
        let mut out: Vec<Hit> = Vec::with_capacity(v.len());
        for h in v {
            match out.last_mut() {
                Some(last) if h.start < last.end => last.end = last.end.max(h.end),
                _ => out.push(h),
            }
        }
        out
    }
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_tok(b: u8) -> bool {
    is_word(b) || b == b'-'
}

fn is_upper_digit(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

/// 服务商密钥前缀：前缀、尾部最短 / 最长长度、尾部字符类。
type Rule = (&'static str, usize, usize, fn(u8) -> bool);

const PREFIXED: &[Rule] = &[
    ("sk-", 20, usize::MAX, is_tok), // OpenAI、Anthropic sk-ant-、OpenRouter、DeepSeek 等
    ("ghp_", 30, usize::MAX, is_word),
    ("gho_", 30, usize::MAX, is_word),
    ("ghu_", 30, usize::MAX, is_word),
    ("ghs_", 30, usize::MAX, is_word),
    ("ghr_", 30, usize::MAX, is_word),
    ("github_pat_", 22, usize::MAX, is_word),
    ("glpat-", 20, usize::MAX, is_tok),
    ("xoxb-", 10, usize::MAX, is_tok),
    ("xoxp-", 10, usize::MAX, is_tok),
    ("xoxa-", 10, usize::MAX, is_tok),
    ("xoxr-", 10, usize::MAX, is_tok),
    ("xoxs-", 10, usize::MAX, is_tok),
    ("hf_", 30, usize::MAX, is_word),
    ("AIza", 35, 35, is_tok),
    ("AKIA", 16, 16, is_upper_digit),
    ("ASIA", 16, 16, is_upper_digit),
];

fn secrets(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let at_start = i == 0 || !is_tok(b[i - 1]);
        if !at_start
            || !matches!(
                b[i],
                b's' | b'g' | b'x' | b'h' | b'A' | b'e' | b'b' | b'B' | b'a'
            )
        {
            i += 1;
            continue;
        }
        let found = prefixed(b, i)
            .or_else(|| jwt(b, i))
            .map(|end| (i, end))
            .or_else(|| bearer(b, i))
            .or_else(|| aws_secret(b, i));
        match found {
            Some((start, end)) => {
                out.push(Hit {
                    start,
                    end,
                    kind: Kind::Secret,
                });
                i = end;
            }
            None => i += 1,
        }
    }
}

fn run(b: &[u8], from: usize, class: impl Fn(u8) -> bool) -> usize {
    b[from.min(b.len())..]
        .iter()
        .take_while(|c| class(**c))
        .count()
}

fn prefixed(b: &[u8], i: usize) -> Option<usize> {
    PREFIXED.iter().find_map(|(p, min, max, class)| {
        if !b[i..].starts_with(p.as_bytes()) {
            return None;
        }
        let start = i + p.len();
        let end = start + run(b, start, class);
        let n = end - start;
        (n >= *min && n <= *max && !b.get(end).is_some_and(|c| is_tok(*c))).then_some(end)
    })
}

/// `eyJ….eyJ….…` 三段式 JWT。
fn jwt(b: &[u8], i: usize) -> Option<usize> {
    let mut p = i;
    for seg in 0..3 {
        if seg < 2 && !b[p..].starts_with(b"eyJ") {
            return None;
        }
        let n = run(b, p, is_tok);
        if n < 10 {
            return None;
        }
        p += n;
        if seg < 2 {
            if b.get(p) != Some(&b'.') {
                return None;
            }
            p += 1;
        }
    }
    // 后面紧跟 `.xxx` 说明是更长的点分串，不当 JWT；句末的点可以
    let more = b.get(p) == Some(&b'.') && b.get(p + 1).is_some_and(|c| is_tok(*c));
    (!more).then_some(p)
}

/// `Bearer <token>`：只换令牌本身。
fn bearer(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if !b.get(i..i + 6)?.eq_ignore_ascii_case(b"bearer") {
        return None;
    }
    let sp = run(b, i + 6, |c| c == b' ' || c == b'\t');
    let start = i + 6 + sp;
    let n = run(b, start, |c| {
        c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
    });
    (sp > 0 && n >= 16).then_some((start, start + n))
}

/// `aws_secret_access_key = <40 位>`（大小写不限，允许引号、冒号与 JSON 转义）。
fn aws_secret(b: &[u8], i: usize) -> Option<(usize, usize)> {
    const NAME: &[u8] = b"aws_secret_access_key";
    if !b.get(i..i + NAME.len())?.eq_ignore_ascii_case(NAME) {
        return None;
    }
    let gap = run(b, i + NAME.len(), |c| {
        matches!(c, b' ' | b'\t' | b'"' | b'\'' | b'=' | b':' | b'\\')
    });
    let start = i + NAME.len() + gap;
    let n = run(b, start, |c| {
        c.is_ascii_alphanumeric() || c == b'/' || c == b'+'
    });
    (gap > 0 && n == 40).then_some((start, start + n))
}

fn ipv4(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !(is_word(b[i - 1]) || b[i - 1] == b'.');
        if !boundary || !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let n = run(b, i, |c| c.is_ascii_digit() || c == b'.');
        let raw_end = i + n;
        let end = if b[raw_end - 1] == b'.' {
            raw_end - 1
        } else {
            raw_end
        };
        let next_ok = !b.get(raw_end).is_some_and(|c| is_word(*c));
        if next_ok
            && let Ok(ip) = s[i..end].parse::<Ipv4Addr>()
            && !ip.is_loopback()
            && !ip.is_unspecified()
        {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::Ip,
            });
        }
        i = raw_end;
    }
}

fn ipv6(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !(is_word(b[i - 1]) || matches!(b[i - 1], b'.' | b':'));
        if !boundary || !(b[i].is_ascii_hexdigit() || b[i] == b':') {
            i += 1;
            continue;
        }
        let n = run(b, i, |c| c.is_ascii_hexdigit() || c == b':' || c == b'.');
        let raw_end = i + n;
        let mut end = raw_end;
        // 句末的单个 '.' 或 ':' 不算地址（结尾的 "::" 是合法写法）
        if b[end - 1] == b'.' || (b[end - 1] == b':' && (n < 2 || b[end - 2] != b':')) {
            end -= 1;
        }
        let cand = &s[i..end];
        let colons = cand.bytes().filter(|c| *c == b':').count();
        let hex = cand.bytes().filter(u8::is_ascii_hexdigit).count();
        let next_ok = !b.get(raw_end).is_some_and(|c| is_word(*c));
        if next_ok
            && colons >= 2
            && hex >= 4
            && let Ok(ip) = cand.parse::<Ipv6Addr>()
            && !ip.is_loopback()
            && !ip.is_unspecified()
            && !ip
                .to_ipv4_mapped()
                .is_some_and(|m| m.is_loopback() || m.is_unspecified())
        {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::Ip,
            });
        }
        i = raw_end;
    }
}

/// `i` 前一位是 JSON 文本里的 `\n` `\t` `\r` 转义（工具参数这类 JSON 字符串里会出现），算作分隔。
fn after_escape(b: &[u8], i: usize) -> bool {
    i >= 2 && b[i - 2] == b'\\' && matches!(b[i - 1], b'n' | b't' | b'r')
}

fn is_local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_domain(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-')
}

/// 邮箱（含 git 作者行 `Name <email>` 与 noreply 地址）。
fn emails(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    for (at, _) in s.match_indices('@') {
        let mut start = at - b[..at].iter().rev().take_while(|c| is_local(**c)).count();
        if start < at && after_escape(b, start + 1) {
            start += 1;
        }
        while start < at && matches!(b[start], b'.' | b'+' | b'-') {
            start += 1;
        }
        let mut end = at + 1 + run(b, at + 1, is_domain);
        while end > at + 1 && matches!(b[end - 1], b'.' | b'-') {
            end -= 1;
        }
        let labels: Vec<&str> = s[at + 1..end].split('.').collect();
        let tld = labels.last().copied().unwrap_or_default();
        let valid = start < at
            && labels.len() >= 2
            && labels
                .iter()
                .all(|l| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-'))
            && tld.len() >= 2
            && tld.bytes().all(|c| c.is_ascii_alphabetic());
        // `icon@2x.png` 这类倍图文件名
        let retina = labels[0].len() >= 2
            && labels[0].ends_with('x')
            && labels[0][..labels[0].len() - 1]
                .bytes()
                .all(|c| c.is_ascii_digit());
        // scp 式 `git@github.com:org/repo.git`
        let scp =
            b.get(end) == Some(&b':') && b.get(end + 1).is_some_and(|c| !c.is_ascii_whitespace());
        if valid && !retina && !scp {
            out.push(Hit {
                start,
                end,
                kind: Kind::Email,
            });
        }
    }
}

/// 电话号码的左边界：前面不能是字母、数字、小数点、`+`、`/`，也不能是贴着字母数字的 `-`。
fn phone_left_ok(b: &[u8], i: usize) -> bool {
    if i == 0 || after_escape(b, i) {
        return true;
    }
    match b[i - 1] {
        p if is_word(p) || matches!(p, b'.' | b'+' | b'/') => false,
        b'-' => !(i >= 2 && b[i - 2].is_ascii_alphanumeric()),
        _ => true,
    }
}

/// 电话号码的右边界：后面不能是字母数字，也不能是接着数字的 `.` `-` `/` `:`（小数、版本号、时间）。
fn phone_right_ok(b: &[u8], end: usize) -> bool {
    match b.get(end) {
        None => true,
        Some(c) if is_word(*c) => false,
        Some(b'.' | b'-' | b'/' | b':') => !b.get(end + 1).is_some_and(u8::is_ascii_digit),
        _ => true,
    }
}

/// 大陆手机号 `1[3-9]` 开头 11 位，第 3、7 位后可各有一个空格或横线；返回结束位置。
fn cn_mobile(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'1') || !b.get(i + 1).is_some_and(|c| (b'3'..=b'9').contains(c)) {
        return None;
    }
    let (mut p, mut n) = (i, 0);
    while n < 11 {
        match b.get(p) {
            Some(c) if c.is_ascii_digit() => n += 1,
            Some(b' ' | b'-') if (n == 3 || n == 7) && b[p - 1].is_ascii_digit() => {}
            _ => return None,
        }
        p += 1;
    }
    Some(p)
}

/// 可选 `+86` / `86` 前缀（后面可有一个空格或横线）加大陆手机号。
fn cn_phone(b: &[u8], i: usize) -> Option<usize> {
    let prefixed = [&b"+86"[..], b"86"].iter().find_map(|pre| {
        let mut q = i + pre.len();
        if !b[i..].starts_with(pre) {
            return None;
        }
        if matches!(b.get(q), Some(b' ' | b'-')) {
            q += 1;
        }
        cn_mobile(b, q)
    });
    prefixed.or_else(|| cn_mobile(b, i))
}

/// `+` 国家码开头的国际号码：数字段之间可有一个空格、横线或括号，合计 10–15 位数字。
fn intl_phone(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'+') || !b.get(i + 1).is_some_and(|c| (b'1'..=b'9').contains(c)) {
        return None;
    }
    let (mut p, mut end, mut digits, mut seps, mut open) = (i + 1, i + 1, 0usize, 0, false);
    while let Some(&c) = b.get(p) {
        match c {
            b'0'..=b'9' => {
                digits += 1;
                seps = 0;
                end = p + 1;
            }
            b' ' | b'-' if seps == 0 || (seps == 1 && b[p - 1] == b')') => seps += 1,
            b'(' if !open && (seps == 0 || b[p - 1] == b' ') => {
                open = true;
                seps += 1;
            }
            b')' if open && b[p - 1].is_ascii_digit() => {
                open = false;
                seps += 1;
            }
            _ => break,
        }
        p += 1;
    }
    let count = |c: u8| b[i..end].iter().filter(|x| **x == c).count();
    let balanced = count(b'(') == count(b')');
    ((10..=15).contains(&digits) && balanced).then_some(end)
}

fn phones(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !(b[i].is_ascii_digit() || b[i] == b'+') || !phone_left_ok(b, i) {
            i += 1;
            continue;
        }
        match cn_phone(b, i)
            .or_else(|| intl_phone(b, i))
            .filter(|end| phone_right_ok(b, *end))
        {
            Some(end) => {
                out.push(Hit {
                    start: i,
                    end,
                    kind: Kind::Phone,
                });
                i = end;
            }
            None => i += 1,
        }
    }
}

/// 中国大陆居民身份证号（GB 11643）：18 位，第 7–14 位是合法出生日期，末位校验码正确。
fn id_cards(s: &str, out: &mut Vec<Hit>) {
    const W: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK: &[u8; 11] = b"10X98765432";
    let b = s.as_bytes();
    let num = |p: usize, n: usize| {
        b[p..p + n]
            .iter()
            .fold(0, |a, c| a * 10 + u32::from(c - b'0'))
    };
    let mut i = 0;
    while i + 18 <= b.len() {
        let left = i == 0 || after_escape(b, i) || !is_word(b[i - 1]);
        let n = run(b, i, |c| c.is_ascii_digit());
        if !left || !(n == 18 || (n == 17 && matches!(b[i + 17], b'X' | b'x'))) {
            i += 1;
            continue;
        }
        let end = i + 18;
        let last = b[end - 1].to_ascii_uppercase();
        let sum: u32 = (0..17).map(|k| u32::from(b[i + k] - b'0') * W[k]).sum();
        let (y, m, d) = (num(i + 6, 4), num(i + 10, 2), num(i + 12, 2));
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let days = match m {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => 0,
        };
        if last == CHECK[(sum % 11) as usize]
            && (1900..=2099).contains(&y)
            && (1..=days).contains(&d)
            && !b.get(end).is_some_and(|c| is_word(*c))
        {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::IdCard,
            });
            i = end;
        } else {
            i += 1;
        }
    }
}

/// MAC 地址：6 组两位十六进制，统一用 `:` 或 `-` 分隔；全 0 与广播地址不换。
fn macs(s: &str, out: &mut Vec<Hit>) {
    let b = s.as_bytes();
    // 前后紧挨的是更多「十六进制 + 分隔符」时说明是更长的串（IPv6、更多组），不算
    let chained = |sep: u8, c: Option<&u8>| c.is_some_and(|c| c.is_ascii_hexdigit() || *c == sep);
    let mut i = 0;
    while i + 17 <= b.len() {
        let sep = b[i + 2];
        let shape = matches!(sep, b':' | b'-')
            && (0..6).all(|g| {
                let p = i + g * 3;
                b[p].is_ascii_hexdigit()
                    && b[p + 1].is_ascii_hexdigit()
                    && (g == 5 || b[p + 2] == sep)
            });
        let end = i + 17;
        let left = i == 0
            || after_escape(b, i)
            || !(is_word(b[i - 1])
                || (matches!(b[i - 1], b':' | b'-' | b'.')
                    && i >= 2
                    && chained(sep, b.get(i - 2))));
        let right = match b.get(end) {
            None => true,
            Some(c) if is_word(*c) => false,
            Some(b':' | b'-' | b'.') => !chained(sep, b.get(end + 1)),
            _ => true,
        };
        let special = || {
            let hex = b[i..end].iter().filter(|c| **c != sep);
            hex.clone().all(|c| *c == b'0') || hex.clone().all(|c| c.eq_ignore_ascii_case(&b'f'))
        };
        if shape && left && right && !special() {
            out.push(Hit {
                start: i,
                end,
                kind: Kind::Mac,
            });
            i = end;
        } else {
            i += 1;
        }
    }
}

/// 自定义正则：有捕获组时只换第 1 组，否则换整个匹配；短于 3 个字符的跳过。
fn pattern_hits(s: &str, re: &Regex, out: &mut Vec<Hit>) {
    let group = usize::from(re.captures_len() > 1);
    for m in re.captures_iter(s).filter_map(|c| c.get(group)) {
        if m.as_str().chars().nth(2).is_some() {
            out.push(Hit {
                start: m.start(),
                end: m.end(),
                kind: Kind::CustomPattern,
            });
        }
    }
}

/// 整词匹配固定值；主机名把 `-` 也当词内字符（`mbp` 不会命中 `mbp-2`）。
fn terms(s: &str, term: &str, kind: Kind, host: bool, out: &mut Vec<Hit>) {
    let inner = |c: char| c.is_ascii_alphanumeric() || c == '_' || (host && c == '-');
    for (start, _) in s.match_indices(term) {
        let end = start + term.len();
        let before = s[..start].chars().next_back().is_none_or(|c| !inner(c));
        let after = s[end..].chars().next().is_none_or(|c| !inner(c));
        if before && after {
            out.push(Hit { start, end, kind });
        }
    }
}

/// 家目录根下不是真实用户的目录，以及文档里常见的示例名。
const NOT_USERS: &[&str] = &[
    "Shared", "Public", "Default", "All", "Guest", "user", "username", "yourname", "you", "me",
];

fn is_sep(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

/// 家目录路径（`/Users/<名>`、`/home/<名>`、`C:\Users\<名>`、WSL 的 `/mnt/c/Users/<名>`）里用户名的字节区间。
pub fn home_user_spans(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let is_name = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-');
    let mut out = Vec::new();
    for root in ["Users", "home"] {
        for (i, _) in s.match_indices(root) {
            let Some(p) = i.checked_sub(1).filter(|p| is_sep(b[*p])) else {
                continue;
            };
            // 分隔符前面还是路径段（如 src/home/）说明不是根目录；WSL 盘符例外
            let rooted = p == 0 || !(is_name(b[p - 1]) || b[p - 1] == b'~');
            let wsl = p >= 6 && &b[p - 6..p - 1] == b"/mnt/" && b[p - 1].is_ascii_alphabetic();
            if !rooted && !(root == "Users" && wsl) {
                continue;
            }
            let after = i + root.len();
            let seps = run(b, after, is_sep);
            if seps == 0 || seps > 2 {
                continue;
            }
            let start = after + seps;
            let mut end = start + run(b, start, is_name);
            while end > start && b[end - 1] == b'.' {
                end -= 1;
            }
            let name = &s[start..end];
            if !name.is_empty()
                && name.len() <= 64
                && !name.starts_with('.')
                && !NOT_USERS.contains(&name)
            {
                out.push((start, end));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: Key = [3; 32];

    fn cfg(v: Value) -> Settings {
        Settings::parse(&v)
    }

    /// 对单个字符串做替换，返回 (结果, 映射)。
    fn redact_str(
        s: &str,
        settings: &Settings,
        users: &[String],
    ) -> (String, BTreeMap<String, String>) {
        let mut r = Redactor {
            key: &KEY,
            cfg: settings,
            users,
            tokens: HashMap::new(),
            map: BTreeMap::new(),
            counts: BTreeMap::new(),
            cache: None,
        };
        let mut s = s.to_string();
        r.redact(&mut s);
        (s, r.map)
    }

    fn kinds(s: &str) -> Vec<(String, Kind)> {
        let r = Redactor {
            key: &KEY,
            cfg: &cfg(json!({})),
            users: &[],
            tokens: HashMap::new(),
            map: BTreeMap::new(),
            counts: BTreeMap::new(),
            cache: None,
        };
        r.hits(s)
            .into_iter()
            .map(|h| (s[h.start..h.end].to_string(), h.kind))
            .collect()
    }

    /// 编造的测试密钥：前缀加上按固定规律排出的字符（源码里不写完整的密钥样式字符串）。
    fn made_up(prefix: &str, n: usize, alphabet: &str) -> String {
        let a = alphabet.as_bytes();
        let tail: String = (0..n).map(|i| a[(i * 7 + 3) % a.len()] as char).collect();
        format!("{prefix}{tail}")
    }

    const MIXED: &str = "q7Wm2Zr9Lk4Xv8Pn3Jt6Hb5Fd1Gs0Yc";
    const UPPER: &str = "Q7WM2ZR9LK4XV8PN3JT6HB5FD1GS0YC";

    #[test]
    fn detects_provider_keys_and_tokens() {
        let cases = [
            made_up("sk-proj-", 24, MIXED),
            made_up("sk-ant-api03-", 30, MIXED),
            made_up("ghp_", 36, MIXED),
            made_up("github_pat_11", 30, MIXED),
            made_up("AKIA", 16, UPPER),
            made_up("AIza", 35, MIXED),
            made_up("xoxb-", 20, MIXED),
            format!(
                "eyJ{}.eyJ{}.{}",
                made_up("", 16, MIXED),
                made_up("", 20, MIXED),
                made_up("", 24, MIXED)
            ),
        ];
        for c in cases {
            assert_eq!(
                kinds(&format!("key: {c}.")),
                [(c.clone(), Kind::Secret)],
                "{c}"
            );
        }
        // Bearer 只换令牌；AWS secret 只换值
        let token = made_up("", 24, MIXED);
        assert_eq!(
            kinds(&format!("Authorization: Bearer {token}")),
            [(token, Kind::Secret)]
        );
        let aws = made_up("", 40, MIXED);
        assert_eq!(
            kinds(&format!("aws_secret_access_key = \"{aws}\"")),
            [(aws, Kind::Secret)]
        );
        // 普通词、太短的、嵌在别的词里的不算
        let embedded = made_up("mask-", 24, MIXED);
        for s in [
            "pip install sk-learn",
            embedded.as_str(),
            "Bearer $TOKEN",
            "AKIA123",
        ] {
            assert!(kinds(s).is_empty(), "{s}");
        }
    }

    #[test]
    fn detects_ips_but_not_loopback() {
        assert_eq!(
            kinds("ssh 10.20.30.40 then curl http://203.0.113.9:8080/x and [fe80::1c2b:3a4d]:22"),
            [
                ("10.20.30.40".to_string(), Kind::Ip),
                ("203.0.113.9".to_string(), Kind::Ip),
                ("fe80::1c2b:3a4d".to_string(), Kind::Ip),
            ]
        );
        assert_eq!(
            kinds("2001:db8:85a3::8a2e:370:7334."),
            [("2001:db8:85a3::8a2e:370:7334".to_string(), Kind::Ip)]
        );
        for s in [
            "127.0.0.1",
            "listen 0.0.0.0:80",
            "::1",
            "::ffff:127.0.0.1",
            "version 1.2.3.4.5",
            "at 12:30:45",
            "std::fmt",
            "999.1.1.1",
        ] {
            assert!(kinds(s).is_empty(), "{s}");
        }
    }

    #[test]
    fn finds_usernames_in_home_paths() {
        let names = |s: &str| -> Vec<String> {
            home_user_spans(s)
                .into_iter()
                .map(|(a, b)| s[a..b].to_string())
                .collect()
        };
        assert_eq!(names("cd /Users/zorblax/code"), ["zorblax"]);
        assert_eq!(names("/home/quellyn."), ["quellyn"]);
        assert_eq!(names(r"C:\Users\Vantrel\AppData"), ["Vantrel"]);
        assert_eq!(names(r#"{"p":"C:\\Users\\vantrel\\x"}"#), ["vantrel"]);
        assert_eq!(names("/mnt/c/Users/vantrel/x"), ["vantrel"]);
        assert_eq!(names("file:///Users/zorblax/a.txt"), ["zorblax"]);
        for s in [
            "src/home/index.ts",
            "~/home/project",
            "/Users/Shared/x",
            "/home/",
        ] {
            assert!(names(s).is_empty(), "{s}");
        }
    }

    #[test]
    fn replaces_username_everywhere_once_known() {
        let users = vec!["zorblax".to_string(), "qa".to_string()];
        let s = "drwxr-xr-x  5 zorblax  staff  160 /Users/zorblax/p /Users/qa/x qa zorblaxy";
        let (out, map) = redact_str(s, &cfg(json!({})), &users);
        let fake = crypto::fake_word(&KEY, "zorblax");
        let fake_qa = crypto::fake_word(&KEY, "qa");
        assert_eq!(
            out,
            format!(
                "drwxr-xr-x  5 {fake}  staff  160 /Users/{fake}/p /Users/{fake_qa}/x qa zorblaxy"
            )
        );
        assert_eq!(map[&fake], "zorblax");
    }

    #[test]
    fn custom_words_and_hostnames_match_whole_words() {
        let settings =
            cfg(json!({"custom_words": ["Nebulon"], "hostnames": ["build-07.corp.example"]}));
        let (out, _) = redact_str(
            "Nebulon NebulonX ssh build-07.corp.example build-07.corp.example-2",
            &settings,
            &[],
        );
        let w = crypto::fake_word(&KEY, "Nebulon");
        let h = crypto::placeholder(&KEY, "HOSTNAME", "build-07.corp.example");
        assert_eq!(out, format!("{w} NebulonX ssh {h} build-07.corp.example-2"));
    }

    /// 只看某一类的命中。
    fn only(s: &str, kind: Kind) -> Vec<String> {
        kinds(s)
            .into_iter()
            .filter(|(_, k)| *k == kind)
            .map(|(t, _)| t)
            .collect()
    }

    #[test]
    fn detects_emails() {
        let cases = [
            (
                "contact: qa.tester+demo@mail.example.org.",
                "qa.tester+demo@mail.example.org",
            ),
            (
                "Author: Zorb Lax <zorb.lax@corp-mail.example.net>",
                "zorb.lax@corp-mail.example.net",
            ),
            (
                "Co-authored-by: bot <12345678+bot@users.noreply.github.com>",
                "12345678+bot@users.noreply.github.com",
            ),
            (
                r#"{"body":"hi\nlead@team.example.io"}"#,
                "lead@team.example.io",
            ),
            (
                "mailto:Ops-Team@Example.COM?subject=x",
                "Ops-Team@Example.COM",
            ),
        ];
        for (s, want) in cases {
            assert_eq!(only(s, Kind::Email), [want], "{s}");
        }
        for s in [
            "icon@2x.png",
            "git clone git@github.com:org/repo.git",
            "npm i left-pad@1.3.0",
            "import x from '@scope/pkg'",
            "ssh admin@localhost",
            "@app.route('/x')",
            "a@b",
            "user@-bad.example.com",
        ] {
            assert!(only(s, Kind::Email).is_empty(), "{s}");
        }
    }

    #[test]
    fn detects_phone_numbers() {
        let cases = [
            ("call 13812345678 now", "13812345678"),
            ("+86 138 1234 5678", "+86 138 1234 5678"),
            ("86-139-8765-4321.", "86-139-8765-4321"),
            ("tel:+8615012345678", "+8615012345678"),
            ("电话：13987654321。", "13987654321"),
            ("US +1 415 555 0123, ok", "+1 415 555 0123"),
            ("UK +44 20 7946 0958", "+44 20 7946 0958"),
            ("+1 (415) 555-0123", "+1 (415) 555-0123"),
        ];
        for (s, want) in cases {
            assert_eq!(only(s, Kind::Phone), [want], "{s}");
        }
        for s in [
            "ts=1712345678901",
            "order 13812345678901",
            "v1.13812345678",
            "13812345678.5",
            "id a13812345678",
            "sha 9f13812345678ab",
            "12812345678",
            "1381234567",
            "/orders/13812345678",
            "build-13812345678",
            "2024-05-06 13:45:12 +0800",
            "+12345",
            "uuid 550e8400-e29b-41d4-a716-446655440000",
            "+1 (415 555 0123",
        ] {
            assert!(only(s, Kind::Phone).is_empty(), "{s}");
        }
    }

    #[test]
    fn detects_id_card_numbers() {
        for id in [
            "110105199003071239",
            "440306198512312343",
            "330102200002294569",
            "45010319920614005X",
            "45010319920614005x",
        ] {
            assert_eq!(only(&format!("身份证：{id}。"), Kind::IdCard), [id], "{id}");
        }
        assert_eq!(
            only(r#"{"note":"id\n110105199003071239"}"#, Kind::IdCard),
            ["110105199003071239"]
        );
        for s in [
            "110105199003071230",  // 校验位不对
            "110105199013071232",  // 13 月
            "110105199002301231",  // 2 月 30 日
            "110105190002291239",  // 1900 年不是闰年
            "1110105199003071239", // 嵌在更长数字串里
            "1101051990030712390",
            "a110105199003071239",
            "110105199003071239b",
            "11010519900307123", // 17 位
        ] {
            assert!(only(s, Kind::IdCard).is_empty(), "{s}");
            assert!(only(s, Kind::Phone).is_empty(), "{s}");
        }
    }

    #[test]
    fn detects_mac_addresses() {
        let cases = [
            ("ether 3c:22:fb:1a:2b:3c txqueuelen", "3c:22:fb:1a:2b:3c"),
            ("Physical Address: 3C-22-FB-1A-2B-3D", "3C-22-FB-1A-2B-3D"),
            ("HWaddr 02:42:ac:11:00:02.", "02:42:ac:11:00:02"),
        ];
        for (s, want) in cases {
            assert_eq!(only(s, Kind::Mac), [want], "{s}");
        }
        for s in [
            "00:00:00:00:00:00",
            "FF:FF:FF:FF:FF:FF",
            "at 12:34:56",
            "fe80::1c2b:3a4d",
            "fe:80:00:00:00:00:00:01",
            "aa:bb:cc:dd:ee:ff:00",
            "3c:22:fb:1a:2b",
            "3c:22-fb:1a:2b:3c",
            "550e8400-e29b-41d4-a716-446655440000",
            "sha 3c22fb1a2b3c4d5e",
            "x3c:22:fb:1a:2b:3c",
        ] {
            assert!(only(s, Kind::Mac).is_empty(), "{s}");
        }
    }

    #[test]
    fn git_log_and_ifconfig_lines_only_lose_personal_values() {
        let s = "commit 9f8e7d6c\nAuthor: Zorb Lax <zorb.lax@corp-mail.example.net>\nDate:   Mon May 6 12:34:56 2024 +0800\n\nether 3c:22:fb:1a:2b:3c call 13812345678";
        let got: Vec<Kind> = kinds(s).into_iter().map(|(_, k)| k).collect();
        assert_eq!(got, [Kind::Email, Kind::Mac, Kind::Phone]);
        let (out, map) = redact_str(s, &cfg(json!({})), &[]);
        assert!(
            out.contains("<{{EMAIL_")
                && out.contains("ether {{MAC_")
                && out.contains("call {{PHONE_")
        );
        assert!(out.contains("12:34:56 2024 +0800"));
        assert_eq!(map.len(), 3);
    }

    #[test]
    fn custom_patterns_replace_first_group_or_whole_match() {
        let settings = cfg(json!({"custom_patterns": [r"password=(\S+)", r"ACME-\d{4}"]}));
        let (out, map) = redact_str("password=Hunter2x! ticket ACME-1234 ok", &settings, &[]);
        let pw = crypto::placeholder(&KEY, "CUSTOM", "Hunter2x!");
        let ticket = crypto::placeholder(&KEY, "CUSTOM", "ACME-1234");
        assert_eq!(out, format!("password={pw} ticket {ticket} ok"));
        assert_eq!(map[&pw], "Hunter2x!");
    }

    #[test]
    fn custom_patterns_skip_short_matches() {
        let settings = cfg(json!({"custom_patterns": [r"id=(\w+)", r"[a-z]{2}\d"]}));
        let (out, _) = redact_str("id=ab id=abc ok", &settings, &[]);
        let p = crypto::placeholder(&KEY, "CUSTOM", "abc");
        assert_eq!(out, format!("id=ab id={p} ok"));
        // 不足 3 个字符的匹配不换，多字节字符按字符数算
        let settings = cfg(json!({"custom_patterns": ["码.", "x"]}));
        assert_eq!(redact_str("密码是 x", &settings, &[]).0, "密码是 x");
    }

    #[test]
    fn invalid_patterns_are_reported_by_index_without_source() {
        let bad = cfg(json!({"custom_patterns": ["ok\\d+", "secret-(\\w+"]}));
        let e = bad.pattern_error().unwrap();
        assert_eq!(e.index, 2);
        assert_eq!(e.reason, "语法错误");
        assert!(!e.to_string().contains("secret-"), "{e}");
        // 编译后过大的正则按无效处理（原文不到 512 个字符）
        let big = cfg(json!({"custom_patterns": [r"\w{200}"]}));
        let e = big.pattern_error().unwrap();
        assert_eq!(
            (e.index, e.reason.as_str()),
            (1, "编译后超出 1024 KiB 大小上限")
        );
        assert!(
            cfg(json!({"custom_patterns": [r"\w{20}"]}))
                .pattern_error()
                .is_none()
        );
        // 关掉开关时不拒绝
        let off = cfg(json!({"types": {"custom_pattern": false}, "custom_patterns": ["("]}));
        assert!(off.pattern_error().is_none());
        // 条数、长度、类型
        let many: Vec<String> = (0..=MAX_PATTERNS).map(|i| format!("tag{i}")).collect();
        assert_eq!(
            cfg(json!({"custom_patterns": many}))
                .pattern_error()
                .unwrap()
                .index,
            33
        );
        let long = "a".repeat(MAX_PATTERN_CHARS + 1);
        let e = cfg(json!({"custom_patterns": [long]}))
            .pattern_error()
            .unwrap();
        assert_eq!((e.index, e.reason.as_str()), (1, "超过 512 个字符"));
        let e = cfg(json!({"custom_patterns": ["abc", 42]}))
            .pattern_error()
            .unwrap();
        assert_eq!((e.index, e.reason.as_str()), (2, "不是字符串"));
        assert!(
            cfg(json!({"custom_patterns": [r"(?i)acme-\d+"]}))
                .pattern_error()
                .is_none()
        );
    }

    #[test]
    fn custom_patterns_never_nest_placeholders() {
        // 与内置规则重叠：完全重合时内置规则优先，只出一个占位符
        let key = made_up("sk-proj-", 24, MIXED);
        let settings = cfg(json!({"custom_patterns": [r"key=(\S+)", r"[a-z]+-[a-z]+-\w+"]}));
        let (out, map) = redact_str(&format!("key={key}"), &settings, &[]);
        assert_eq!(
            out,
            format!("key={}", crypto::placeholder(&KEY, "SECRET", &key))
        );
        assert_eq!(map.len(), 1);
        // 部分重叠：起点更早的自定义命中定类型，范围取并集，密钥不会漏出剩余部分
        let settings = cfg(json!({"custom_patterns": ["y=sk"]}));
        let (out, map) = redact_str(&format!("key={key}"), &settings, &[]);
        let union = format!("y={key}");
        assert_eq!(
            out,
            format!("ke{}", crypto::placeholder(&KEY, "CUSTOM", &union))
        );
        assert_eq!(map.values().collect::<Vec<_>>(), [&union]);
        // 文本里已有的占位符（模型改坏、没能还原的）不再被替换
        let settings = cfg(json!({"custom_patterns": [r"[a-z0-9_]{3,}", r"SECRET_\w+"]}));
        let (out, _) = redact_str("left {{SECRET_ab12cd34}} right", &settings, &[]);
        assert!(out.contains(" {{SECRET_ab12cd34}} "), "{out}");
        assert_eq!(out.matches("{{").count(), 3, "{out}");
    }

    #[test]
    fn custom_patterns_skip_thinking_and_binary() {
        let raw = serde_json::to_vec(&json!({"messages": [{"role": "assistant", "content": [
            {"type": "thinking", "thinking": "ACME-1234", "signature": "c2ln"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "ACME-1234"}},
            {"type": "text", "text": "ACME-1234"}
        ]}]}))
        .unwrap();
        let settings = cfg(json!({"custom_patterns": [r"ACME-\d{4}"]}));
        let r = redact_body(
            Protocol::Anthropic,
            &raw,
            &KEY,
            &settings,
            &mut Vec::new(),
            &mut FieldCache::default(),
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        let c = &v["messages"][0]["content"];
        assert_eq!(c[0]["thinking"], "ACME-1234");
        assert_eq!(c[1]["source"]["data"], "ACME-1234");
        assert!(c[2]["text"].as_str().unwrap().starts_with("{{CUSTOM_"));
        assert_eq!(r.counts["custom_pattern"], 1);
    }

    #[test]
    fn type_switches_turn_detectors_off() {
        let settings = cfg(json!({"types": {"ip": false}}));
        let (out, _) = redact_str("10.1.2.3 sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F", &settings, &[]);
        assert!(out.starts_with("10.1.2.3 {{SECRET_"));
        let s = "a.b@mail.example.org 13812345678 3c:22:fb:1a:2b:3c 110105199003071239";
        let off =
            cfg(json!({"types": {"email": false, "phone": false, "mac": false, "idcard": false}}));
        assert_eq!(redact_str(s, &off, &[]).0, s);
        let (out, _) = redact_str(s, &cfg(json!({})), &[]);
        assert!(out.starts_with("{{EMAIL_") && out.contains(" {{PHONE_"));
        assert!(out.contains(" {{MAC_") && out.contains(" {{IDCARD_"));
    }

    fn body(proto: Protocol, v: Value) -> (Value, Redacted) {
        let raw = serde_json::to_vec(&v).unwrap();
        let mut users = Vec::new();
        let r = redact_body(
            proto,
            &raw,
            &KEY,
            &cfg(json!({})),
            &mut users,
            &mut FieldCache::default(),
        )
        .unwrap();
        (serde_json::from_slice(&r.body).unwrap(), r)
    }

    #[test]
    fn anthropic_body_keeps_thinking_and_model_and_appends_note() {
        let (v, r) = body(
            Protocol::Anthropic,
            json!({
                "model": "claude-test",
                "system": [{"type": "text", "text": "cwd /Users/zorblax/app"}],
                "messages": [
                    {"role": "user", "content": "token sk-proj-Qx7mVb2LkP9sRt4WnZc8Yd3F"},
                    {"role": "assistant", "content": [
                        {"type": "thinking", "thinking": "/Users/zorblax", "signature": "c2ln"},
                        {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "/Users/zorblax/a"}}
                    ]}
                ]
            }),
        );
        let fake = crypto::fake_word(&KEY, "zorblax");
        assert_eq!(v["model"], "claude-test");
        assert_eq!(v["system"][0]["text"], format!("cwd /Users/{fake}/app"));
        assert_eq!(v["system"][1]["text"], NOTE);
        assert_eq!(v["messages"][1]["content"][0]["thinking"], "/Users/zorblax");
        assert_eq!(
            v["messages"][1]["content"][1]["input"]["file_path"],
            format!("/Users/{fake}/a")
        );
        assert_eq!(r.counts["username"], 2);
        assert_eq!(r.counts["secret"], 1);
        assert_eq!(r.map.len(), 2);
    }

    #[test]
    fn note_goes_to_each_protocols_system_slot() {
        let (v, _) = body(
            Protocol::OpenAi,
            json!({"model": "m", "messages": [{"role": "user", "content": "ip 10.9.8.7"}]}),
        );
        assert_eq!(v["messages"][0], json!({"role": "system", "content": NOTE}));
        let (v, _) = body(
            Protocol::OpenAi,
            json!({"model": "m", "messages": [{"role": "system", "content": "be brief"}, {"role": "user", "content": "ip 10.9.8.7"}]}),
        );
        assert_eq!(v["messages"][0]["content"], format!("be brief\n\n{NOTE}"));
        let (v, _) = body(
            Protocol::Gemini,
            json!({"contents": [{"role": "user", "parts": [{"text": "ip 10.9.8.7"}]}]}),
        );
        assert_eq!(v["systemInstruction"], json!({"parts": [{"text": NOTE}]}));
        let (v, _) = body(
            Protocol::Anthropic,
            json!({"system": "be brief", "messages": [{"role": "user", "content": "ip 10.9.8.7"}]}),
        );
        assert_eq!(v["system"], format!("be brief\n\n{NOTE}"));
        let (v, _) = body(
            Protocol::Responses,
            json!({"instructions": "be brief", "input": "ip 10.9.8.7"}),
        );
        assert_eq!(v["instructions"], format!("be brief\n\n{NOTE}"));
        let (v, _) = body(Protocol::Responses, json!({"input": "ip 10.9.8.7"}));
        assert_eq!(v["instructions"], NOTE);
    }

    #[test]
    fn responses_body_rewrites_input_items_but_not_reasoning() {
        let secret = made_up("sk-proj-", 24, MIXED);
        let (v, r) = body(
            Protocol::Responses,
            json!({
                "model": "gpt-test",
                "input": [
                    {"type": "message", "role": "user", "content": [{"type": "input_text", "text": format!("use {secret}")}]},
                    {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "ip 10.1.2.3"}], "encrypted_content": "gAAA 10.1.2.3"},
                    {"type": "function_call", "call_id": "call_1", "name": "ssh", "arguments": "{\"host\":\"10.1.2.3\"}"},
                    {"type": "function_call_output", "call_id": "call_1", "output": "connected to 10.1.2.3"}
                ]
            }),
        );
        let ip = r.map.iter().find(|(_, o)| *o == "10.1.2.3").unwrap().0;
        let items = &v["input"];
        assert_eq!(v["model"], "gpt-test");
        assert!(
            !items[0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(&secret)
        );
        assert_eq!(items[1]["summary"][0]["text"], "ip 10.1.2.3");
        assert_eq!(items[1]["encrypted_content"], "gAAA 10.1.2.3");
        let args: Value = serde_json::from_str(items[2]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(&args["host"], ip);
        assert_eq!(items[3]["output"], format!("connected to {ip}"));
        assert_eq!(v["instructions"], NOTE);
        assert_eq!((r.counts["secret"], r.counts["ip"]), (1, 2));

        // input 也可以是一个字符串
        let (v, _) = body(Protocol::Responses, json!({"input": "ip 10.1.2.3"}));
        assert_eq!(v["input"], format!("ip {ip}"));
    }

    #[test]
    fn field_cache_gives_same_result_and_resets_on_settings_change() {
        let filler = "lorem ipsum dolor sit amet ".repeat(12);
        let msg = |i: usize| json!({"role": "user", "content": format!("{filler} turn {i} host 10.0.{i}.9 /Users/zorblax/p{i} ACME-{i:04}")});
        let convo = |n: usize| {
            serde_json::to_vec(
                &json!({"model": "m", "messages": (0..n).map(msg).collect::<Vec<_>>()}),
            )
            .unwrap()
        };
        let settings = cfg(json!({"custom_patterns": [r"ACME-\d{4}"]}));
        let run = |raw: &[u8], cache: &mut FieldCache, settings: &Settings| {
            let mut users = vec!["zorblax".to_string()];
            redact_body(Protocol::OpenAi, raw, &KEY, settings, &mut users, cache).unwrap()
        };
        let mut cache = FieldCache::default();
        run(&convo(5), &mut cache, &settings);
        assert_eq!(cache.len(), 5);
        // 第 2 轮多两条消息：旧字段命中缓存，结果与不用缓存时完全一致
        let warm = run(&convo(7), &mut cache, &settings);
        assert_eq!(cache.len(), 7);
        let cold = run(&convo(7), &mut FieldCache::default(), &settings);
        assert_eq!(warm.body, cold.body);
        assert_eq!(warm.map, cold.map);
        assert_eq!(warm.counts, cold.counts);
        assert_eq!(warm.counts["custom_pattern"], 7);
        // 设置一变整体失效
        let changed = cfg(json!({"custom_patterns": [r"ACME-\d{4}"], "custom_words": ["Nebulon"]}));
        run(&convo(2), &mut cache, &changed);
        assert_eq!(cache.len(), 2);
        // 已知用户名变了也失效
        let mut users = vec!["zorblax".to_string(), "quellyn".to_string()];
        redact_body(
            Protocol::OpenAi,
            &convo(1),
            &KEY,
            &changed,
            &mut users,
            &mut cache,
        )
        .unwrap();
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn untouched_bodies_pass_through() {
        let raw = br#"{"model":"m","messages":[{"role":"user","content":"hello 127.0.0.1"}]}"#;
        assert!(
            redact_body(
                Protocol::OpenAi,
                raw,
                &KEY,
                &cfg(json!({})),
                &mut Vec::new(),
                &mut FieldCache::default()
            )
            .is_none()
        );
        assert!(
            redact_body(
                Protocol::OpenAi,
                b"not json",
                &KEY,
                &cfg(json!({})),
                &mut Vec::new(),
                &mut FieldCache::default()
            )
            .is_none()
        );
    }

    #[test]
    fn learned_usernames_are_cached_and_capped() {
        let mut users: Vec<String> = (0..MAX_KNOWN_USERS)
            .map(|i| format!("olduser{i}"))
            .collect();
        let raw = br#"{"messages":[{"role":"user","content":"ls /home/quellyn"}]}"#;
        let r = redact_body(
            Protocol::OpenAi,
            raw,
            &KEY,
            &cfg(json!({})),
            &mut users,
            &mut FieldCache::default(),
        )
        .unwrap();
        assert_eq!(users.len(), MAX_KNOWN_USERS);
        assert_eq!(users.last().map(String::as_str), Some("quellyn"));
        assert!(!users.contains(&"olduser0".to_string()));
        assert_eq!(r.counts["username"], 1);
    }

    #[test]
    fn protocol_by_path() {
        assert_eq!(Protocol::of("/v1/messages"), Some(Protocol::Anthropic));
        assert_eq!(Protocol::of("/v1/chat/completions"), Some(Protocol::OpenAi));
        assert_eq!(Protocol::of("/v1/responses"), Some(Protocol::Responses));
        assert_eq!(
            Protocol::of("/v1beta/models/gemini-x:streamGenerateContent?alt=sse"),
            Some(Protocol::Gemini)
        );
        assert_eq!(Protocol::of("/v1/models"), None);
    }
}
