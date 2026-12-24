use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

use regex::{Regex, RegexBuilder};
use serde_json::{Map, Value, json};

use crate::cache::{CachedItem, FieldCache, FieldResult};
use crate::crypto::{self, Key};
use crate::restore::placeholder_len;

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

pub const MAX_PATTERNS: usize = 32;
pub const MAX_PATTERN_CHARS: usize = 512;
pub const PATTERN_SIZE_LIMIT: usize = 1 << 20;
const PATTERN_DFA_LIMIT: usize = 1 << 20;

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

#[derive(Debug, Clone)]
pub struct Settings {
    enabled_mask: u16,
    fingerprint_material: String,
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
        let mut enabled_mask = 0u16;
        let mut off_keys = Vec::new();
        for k in Kind::ALL {
            let nested = v["types"][k.key()].as_bool();
            let flat_key = format!("type_{}", k.key());
            let flat = v.get(&flat_key).and_then(Value::as_bool);
            if flat.or(nested) == Some(false) {
                off_keys.push(k.key());
            } else {
                enabled_mask |= 1u16 << (k as u8);
            }
        }
        let hostnames = list("hostnames");
        let custom_words = list("custom_words");
        let patterns: Vec<Pattern> = match &v["custom_patterns"] {
            Value::Null => Vec::new(),
            Value::Array(a) => a
                .iter()
                .enumerate()
                .map(|(i, p)| Pattern::new(i, p))
                .collect(),
            other => vec![Pattern::new(0, other)],
        };
        let pattern_sources: Vec<&Option<String>> = patterns.iter().map(|p| &p.source).collect();
        let fingerprint_material =
            json!([off_keys, hostnames, custom_words, pattern_sources]).to_string();
        Settings {
            enabled_mask,
            fingerprint_material,
            hostnames,
            custom_words,
            patterns,
        }
    }

    pub fn on(&self, k: Kind) -> bool {
        (self.enabled_mask & (1u16 << (k as u8))) != 0
    }

    pub(crate) fn any_enabled(&self) -> bool {
        self.enabled_mask != 0
    }

    pub(crate) fn fingerprint_material(&self) -> &str {
        &self.fingerprint_material
    }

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Protocol {
    Anthropic,
    OpenAi,
    Responses,
    Gemini,
}

impl Protocol {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "anthropic_messages" | "anthropic-messages" | "messages" | "claude" => {
                Some(Protocol::Anthropic)
            }
            "openai" | "openai_chat" | "openai-chat" | "chat" | "chat_completions" => {
                Some(Protocol::OpenAi)
            }
            "responses" | "openai_responses" | "openai-responses" => Some(Protocol::Responses),
            "gemini" | "google" | "google_gemini" => Some(Protocol::Gemini),
            _ => None,
        }
    }

    pub fn of(url: &str) -> Option<Self> {
        zenpie_plugins_kit::infer_protocol_from_path(url).and_then(Self::parse)
    }
}

pub const NOTE: &str = "Some values in this conversation were replaced before it reached you. \
Secrets, e-mail addresses, phone numbers, ID card numbers, host names, IP and MAC addresses and other configured values appear as placeholders of the form {{KIND_xxxxxxxx}}; user names \
and some other words appear as made-up letter-only words, for example inside file paths. Copy every \
placeholder and made-up word exactly as written, in replies and in tool calls alike: keep the case, \
do not add spaces, do not split, shorten or translate them, and do not guess the real values.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacedItem {
    pub kind: &'static str,
    pub original: String,
    pub replacement: String,
    pub display_original: String,
    pub display_replacement: String,
    pub count: u64,
}

#[derive(Debug)]
pub struct Redacted {
    pub body: Vec<u8>,
    pub map: BTreeMap<String, String>,
    pub counts: BTreeMap<&'static str, u64>,
    pub items: Vec<ReplacedItem>,
}

pub const MAX_KNOWN_USERS: usize = 8;
const CACHE_MIN_FIELD: usize = 64;
const MODE_PLAIN: u8 = 0;
const MODE_JSON_RAW: u8 = 1;
const MODE_JSON_PARSED: u8 = 2;

fn collect_home_users(s: &str, json_str: bool, users: &mut Vec<String>) {
    if s.len() < 7 || !has_path_sep(s.as_bytes()) {
        return;
    }
    for (a, b) in home_user_spans_in(s, json_str) {
        let name = &s[a..b];
        if !users.iter().any(|u| u == name) {
            users.push(name.to_string());
        }
    }
}

fn compute_fingerprint(key: &Key, cfg: &Settings, users: &[String]) -> [u8; 32] {
    let mut sorted_users: Vec<&str> = users.iter().map(String::as_str).collect();
    sorted_users.sort_unstable();
    let joined = sorted_users.join("\n");
    crypto::mac(
        key,
        &[
            b"field-cache-v1",
            cfg.fingerprint_material().as_bytes(),
            joined.as_bytes(),
        ],
    )
}

pub fn redact_body(
    proto: Protocol,
    raw: &[u8],
    key: &Key,
    cfg: &Settings,
    known_users: &mut Vec<String>,
    cache: &mut FieldCache,
) -> Option<Redacted> {
    if !cfg.any_enabled() {
        return None;
    }
    let mut v: Value = serde_json::from_slice(raw).ok().filter(Value::is_object)?;
    let model = v.as_object_mut()?.remove("model");

    let fp_pre = compute_fingerprint(key, cfg, known_users);
    let mut cache_keys = crypto::field_cache_keys(key, &fp_pre);
    let can_skip_cached = cache.fingerprint() == fp_pre;

    let prev_users_len = known_users.len();
    let mut users = known_users.clone();
    if cfg.on(Kind::Username) {
        walk_wire(&mut v, None, false, &mut |is_json_str, s| {
            if s.len() < 7 || !has_path_sep(s.as_bytes()) {
                return;
            }
            if can_skip_cached && s.len() >= CACHE_MIN_FIELD {
                if is_json_str {
                    let d_parsed =
                        crypto::field_digest(&cache_keys, MODE_JSON_PARSED, s.as_bytes());
                    if cache.contains(&d_parsed) {
                        return;
                    }
                    let d_raw = crypto::field_digest(&cache_keys, MODE_JSON_RAW, s.as_bytes());
                    if cache.contains(&d_raw) {
                        return;
                    }
                } else {
                    let d = crypto::field_digest(&cache_keys, MODE_PLAIN, s.as_bytes());
                    if cache.contains(&d) {
                        return;
                    }
                }
            }
            if is_json_str
                && let Ok(mut parsed) = serde_json::from_str::<Value>(s)
                && (parsed.is_object() || parsed.is_array())
            {
                walk_wire(&mut parsed, None, true, &mut |_, leaf| {
                    collect_home_users(leaf, false, &mut users);
                });
            } else {
                collect_home_users(s, is_json_str, &mut users);
            }
        });
        for u in &users[prev_users_len..] {
            known_users.push(u.clone());
        }
        let drop = known_users.len().saturating_sub(MAX_KNOWN_USERS);
        known_users.drain(..drop);
    }

    let fp = if users.len() == prev_users_len {
        fp_pre
    } else {
        let updated = compute_fingerprint(key, cfg, &users);
        if updated != fp_pre {
            cache_keys = crypto::field_cache_keys(key, &updated);
        }
        updated
    };
    cache.use_fingerprint(fp);
    let mut r = Redactor {
        key,
        cfg,
        users: &users,
        tokens: HashMap::new(),
        map: BTreeMap::new(),
        counts: BTreeMap::new(),
        items: Vec::new(),
        item_index: HashMap::new(),
    };
    walk_wire(&mut v, None, false, &mut |is_json_str, s| {
        if is_json_str {
            r.redact_json_string(s, Some((&cache_keys, cache)));
        } else {
            r.redact(s, false, Some((&cache_keys, cache)), None);
        }
    });
    if r.map.is_empty() {
        return None;
    }
    let (map, counts, items) = (r.map, r.counts, r.items);

    if let (Some(m), Some(obj)) = (model, v.as_object_mut()) {
        obj.insert("model".into(), m);
    }
    add_note(proto, &mut v);
    Some(Redacted {
        body: serde_json::to_vec(&v).ok()?,
        map,
        counts,
        items,
    })
}

fn is_structural_protocol_key(key: &str) -> bool {
    matches!(
        key,
        "role"
            | "type"
            | "id"
            | "tool_use_id"
            | "tool_call_id"
            | "call_id"
            | "previous_response_id"
            | "format"
            | "file_data"
            | "input_audio"
            | "object"
            | "status"
            | "finish_reason"
            | "stop_reason"
    )
}

fn is_signature_key(key: &str) -> bool {
    matches!(
        key,
        "thoughtSignature" | "thought_signature" | "encrypted_content"
    )
}

pub(crate) fn walk_wire(
    v: &mut Value,
    parent_key: Option<&str>,
    in_payload: bool,
    f: &mut dyn FnMut(bool, &mut String),
) {
    match v {
        Value::String(s) if !s.starts_with("data:") => f(false, s),
        Value::Array(a) => a.iter_mut().for_each(|x| walk_wire(x, None, in_payload, f)),
        Value::Object(m) if !is_opaque(m) => {
            let (is_tool_use, is_json_args_parent, is_partial_json_parent) = {
                let obj_type = m.get("type").and_then(Value::as_str);
                (
                    obj_type == Some("tool_use"),
                    matches!(parent_key, Some("function" | "function_call"))
                        || matches!(
                            obj_type,
                            Some(
                                "function_call"
                                    | "mcp_call"
                                    | "response.function_call_arguments.done"
                                    | "response.mcp_call_arguments.done"
                            )
                        ),
                    obj_type == Some("input_json_delta"),
                )
            };
            let is_fn_call = parent_key == Some("functionCall")
                || (m.contains_key("name") && m.contains_key("args"));
            let is_fn_resp = parent_key == Some("functionResponse");
            for (k, x) in m.iter_mut() {
                if is_signature_key(k) {
                    continue;
                }
                if !in_payload {
                    if is_structural_protocol_key(k) {
                        continue;
                    }
                    if (k == "arguments" && is_json_args_parent)
                        || (k == "partial_json" && is_partial_json_parent)
                    {
                        if let Value::String(s) = x {
                            if !s.starts_with("data:") {
                                f(true, s);
                            }
                        } else {
                            walk_wire(x, Some(k), false, f);
                        }
                        continue;
                    }
                    if (k == "input" && is_tool_use)
                        || (k == "args" && is_fn_call)
                        || (k == "response" && is_fn_resp)
                    {
                        walk_wire(x, Some(k), true, f);
                        continue;
                    }
                }
                walk_wire(x, Some(k), in_payload, f);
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
            && ["media_type", "mime_type", "mimeType", "format"]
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

#[derive(Debug, Clone, Copy)]
struct Hit {
    start: usize,
    end: usize,
    kind: Kind,
}

fn extract_path_prefix(s: &str, start: usize, kind: Kind, hits: &[Hit]) -> Option<String> {
    if start == 0 || !matches!(kind, Kind::Username | Kind::Custom | Kind::CustomPattern) {
        return None;
    }
    let b = s.as_bytes();
    let last_sep = b[start - 1];
    if !matches!(last_sep, b'/' | b'\\') {
        return None;
    }
    let sep_char = if last_sep == b'\\' { '\\' } else { '/' };
    let mut seg_end = start;
    while seg_end > 0 && matches!(b[seg_end - 1], b'/' | b'\\') && start - (seg_end - 1) <= 4 {
        seg_end -= 1;
    }
    let is_seg = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.');
    let mut seg_start = seg_end;
    while seg_start > 0 && is_seg(b[seg_start - 1]) {
        seg_start -= 1;
    }
    if seg_start == seg_end || seg_end - seg_start > 24 {
        return None;
    }
    if hits
        .iter()
        .any(|other| other.start < seg_end && seg_start < other.end)
    {
        return None;
    }
    let seg = &s[seg_start..seg_end];
    if seg_start > 0 && matches!(b[seg_start - 1], b'/' | b'\\') {
        let mut pre = seg_start;
        while pre > 0 && matches!(b[pre - 1], b'/' | b'\\') && seg_start - (pre - 1) <= 4 {
            pre -= 1;
        }
        if pre >= 2
            && b[pre - 1] == b':'
            && b[pre - 2].is_ascii_alphabetic()
            && (pre == 2 || !is_seg(b[pre - 3]))
        {
            return Some(format!("{}:{sep_char}{seg}{sep_char}", b[pre - 2] as char));
        }
        return Some(format!("{sep_char}{seg}{sep_char}"));
    }
    Some(format!("{seg}{sep_char}"))
}

struct FieldDelta {
    entries: Vec<(String, String)>,
    counts: BTreeMap<&'static str, u64>,
    items: Vec<CachedItem>,
    item_idx: HashMap<String, usize>,
}

impl FieldDelta {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            counts: BTreeMap::new(),
            items: Vec::new(),
            item_idx: HashMap::new(),
        }
    }

    fn record(
        &mut self,
        kind: &'static str,
        original: &str,
        replacement: &str,
        disp_orig: String,
        disp_rep: String,
    ) {
        if let Some(&idx) = self.item_idx.get(replacement) {
            let ci = &mut self.items[idx];
            ci.count += 1;
            if ci.display_original == ci.original && disp_orig != original {
                ci.display_original = disp_orig;
                ci.display_replacement = disp_rep;
            }
        } else {
            self.item_idx
                .insert(replacement.to_string(), self.items.len());
            self.items.push(CachedItem {
                kind,
                original: original.to_string(),
                replacement: replacement.to_string(),
                display_original: disp_orig,
                display_replacement: disp_rep,
                count: 1,
            });
        }
        self.entries
            .push((replacement.to_string(), original.to_string()));
        *self.counts.entry(kind).or_default() += 1;
    }

    fn into_result(mut self, output: Option<String>) -> FieldResult {
        self.entries.sort();
        self.entries.dedup();
        FieldResult {
            output,
            entries: self.entries,
            counts: self.counts.into_iter().collect(),
            items: self.items,
        }
    }
}

struct Redactor<'a> {
    key: &'a Key,
    cfg: &'a Settings,
    users: &'a [String],
    tokens: HashMap<(Kind, String), String>,
    map: BTreeMap<String, String>,
    counts: BTreeMap<&'static str, u64>,
    items: Vec<ReplacedItem>,
    item_index: HashMap<String, usize>,
}

impl Redactor<'_> {
    fn apply_cached(&mut self, hit: &FieldResult, s: &mut String) -> bool {
        for (t, o) in &hit.entries {
            self.map.entry(t.clone()).or_insert_with(|| o.clone());
        }
        for &(k, n) in &hit.counts {
            *self.counts.entry(k).or_default() += n;
        }
        for item in &hit.items {
            self.record_item(
                item.kind,
                &item.original,
                &item.replacement,
                &item.display_original,
                &item.display_replacement,
                item.count,
            );
        }
        if let Some(out) = &hit.output {
            s.clone_from(out);
            true
        } else {
            false
        }
    }

    fn record_item(
        &mut self,
        kind: &'static str,
        original: &str,
        replacement: &str,
        disp_orig: &str,
        disp_rep: &str,
        count: u64,
    ) {
        if let Some(&idx) = self.item_index.get(replacement) {
            let entry = &mut self.items[idx];
            entry.count = entry.count.saturating_add(count);
            if entry.display_original == entry.original && disp_orig != original {
                entry.display_original = disp_orig.to_string();
                entry.display_replacement = disp_rep.to_string();
            }
        } else {
            let idx = self.items.len();
            self.item_index.insert(replacement.to_string(), idx);
            self.items.push(ReplacedItem {
                kind,
                original: original.to_string(),
                replacement: replacement.to_string(),
                display_original: disp_orig.to_string(),
                display_replacement: disp_rep.to_string(),
                count,
            });
        }
    }

    fn redact_json_string(
        &mut self,
        s: &mut String,
        mut cache: Option<(&[u64; 4], &mut FieldCache)>,
    ) {
        if let Some((keys, fc)) = cache.as_mut()
            && s.len() >= CACHE_MIN_FIELD
        {
            let d = crypto::field_digest(keys, MODE_JSON_PARSED, s.as_bytes());
            if let Some(hit) = fc.get(&d) {
                self.apply_cached(hit, s);
                return;
            }
        }
        if let Ok(mut parsed) = serde_json::from_str::<Value>(s)
            && (parsed.is_object() || parsed.is_array())
        {
            let cache_outer = cache.is_some() && s.len() >= CACHE_MIN_FIELD;
            let outer_digest = cache
                .as_ref()
                .filter(|_| cache_outer)
                .map(|(keys, _)| crypto::field_digest(keys, MODE_JSON_PARSED, s.as_bytes()));
            let mut delta = cache_outer.then(FieldDelta::new);
            let mut changed = false;
            walk_wire(&mut parsed, None, true, &mut |_, leaf| {
                if self.redact(leaf, false, None, delta.as_mut()) {
                    changed = true;
                }
            });
            let output = if changed {
                serde_json::to_string(&parsed).ok()
            } else {
                None
            };
            if let Some(out) = &output {
                s.clone_from(out);
            }
            if let (Some(d), Some(delta), Some((_, fc))) = (outer_digest, delta, cache) {
                fc.put(d, delta.into_result(output));
            }
            return;
        }
        self.redact(s, true, cache, None);
    }

    fn redact(
        &mut self,
        s: &mut String,
        json_str: bool,
        mut cache: Option<(&[u64; 4], &mut FieldCache)>,
        mut outer_delta: Option<&mut FieldDelta>,
    ) -> bool {
        let digest = match cache.as_ref() {
            Some((keys, _)) if s.len() >= CACHE_MIN_FIELD => {
                let mode = if json_str { MODE_JSON_RAW } else { MODE_PLAIN };
                Some(crypto::field_digest(keys, mode, s.as_bytes()))
            }
            _ => None,
        };
        if let (Some(d), Some((_, fc))) = (&digest, cache.as_mut())
            && let Some(hit) = fc.get(d)
        {
            return self.apply_cached(hit, s);
        }

        let hits = self.hits(s, json_str);
        let mut local_delta = digest.is_some().then(FieldDelta::new);
        let output = (!hits.is_empty()).then(|| {
            let mut out = String::with_capacity(s.len());
            let mut last = 0;
            for h in &hits {
                out.push_str(&s[last..h.start]);
                let original = &s[h.start..h.end];
                let t = self.token(h.kind, original);
                out.push_str(&t);
                let (disp_orig, disp_rep) = match extract_path_prefix(s, h.start, h.kind, &hits) {
                    Some(pre) => (format!("{pre}{original}"), format!("{pre}{t}")),
                    None => (original.to_string(), t.clone()),
                };
                self.record_item(h.kind.key(), original, &t, &disp_orig, &disp_rep, 1);
                *self.counts.entry(h.kind.key()).or_default() += 1;
                if let Some(d) = local_delta.as_mut() {
                    d.record(
                        h.kind.key(),
                        original,
                        &t,
                        disp_orig.clone(),
                        disp_rep.clone(),
                    );
                }
                if let Some(d) = outer_delta.as_deref_mut() {
                    d.record(h.kind.key(), original, &t, disp_orig, disp_rep);
                }
                last = h.end;
            }
            out.push_str(&s[last..]);
            out
        });
        let changed = if let Some(out) = &output {
            s.clone_from(out);
            true
        } else {
            false
        };
        if let (Some(d), Some(delta), Some((_, fc))) = (digest, local_delta, cache) {
            fc.put(d, delta.into_result(output));
        }
        changed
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

    fn hits(&self, s: &str, json_str: bool) -> Vec<Hit> {
        let mut v = Vec::new();
        let on = |k| self.cfg.on(k);
        let scan_home_users = on(Kind::Username) && !self.users.is_empty();
        let has_open_brace2 =
            scan_builtin(s, json_str, self.cfg.enabled_mask, scan_home_users, &mut v);
        if on(Kind::Hostname) {
            for h in &self.cfg.hostnames {
                terms(s, h, Kind::Hostname, true, json_str, &mut v);
            }
        }
        if on(Kind::Custom) {
            for w in &self.cfg.custom_words {
                terms(s, w, Kind::Custom, false, json_str, &mut v);
            }
        }
        if on(Kind::CustomPattern) {
            for p in &self.cfg.patterns {
                if let Ok(re) = &p.compiled {
                    pattern_hits(s, re, &mut v);
                }
            }
        }
        if scan_home_users {
            for u in self.users.iter().filter(|u| u.len() >= 3) {
                terms(s, u, Kind::Username, false, json_str, &mut v);
            }
        }
        if v.is_empty() {
            return v;
        }
        if has_open_brace2 {
            let b = s.as_bytes();
            let kept: Vec<(usize, usize)> = s
                .match_indices("{{")
                .filter_map(|(i, _)| placeholder_len(&b[i..], true).map(|n| (i, i + n)))
                .collect();
            if !kept.is_empty() {
                v.retain(|h| !kept.iter().any(|(a, z)| h.start >= *a && h.end <= *z));
            }
        }
        if v.len() > 1 {
            v.sort_by_key(|h| (h.start, Reverse(h.end)));
            let mut out: Vec<Hit> = Vec::with_capacity(v.len());
            for h in v {
                match out.last_mut() {
                    Some(last) if h.start < last.end => last.end = last.end.max(h.end),
                    _ => out.push(h),
                }
            }
            out
        } else {
            v
        }
    }
}

mod detectors;
#[cfg(test)]
use detectors::home_user_spans;
use detectors::{has_path_sep, home_user_spans_in, pattern_hits, scan_builtin, terms};

#[cfg(test)]
mod tests;
