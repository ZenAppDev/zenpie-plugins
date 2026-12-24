use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use crate::redact::walk_wire;

const VALID_TAGS: &[&[u8]] = &[
    b"SECRET",
    b"EMAIL",
    b"PHONE",
    b"IDCARD",
    b"HOSTNAME",
    b"IP",
    b"MAC",
    b"CUSTOM",
];
const TAIL_LEN: usize = 8;
const MAX_PLACEHOLDER_SPACES: usize = 4;

#[derive(Debug, Default)]
pub struct Restore {
    map: HashMap<String, String>,
    words: Vec<String>,
    words_lower: HashMap<String, String>,
    word_first_alpha_mask: u32,
    word_min_len: usize,
    word_max_len: usize,
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_percent_ascii_delim(b: &[u8], i: usize) -> bool {
    if b.get(i) != Some(&b'%') {
        return false;
    }
    let (Some(hi), Some(lo)) = (
        b.get(i + 1).copied().and_then(hex_val),
        b.get(i + 2).copied().and_then(hex_val),
    ) else {
        return false;
    };
    let decoded = (hi << 4) | lo;
    decoded < 0x80 && !is_word(decoded)
}

pub(crate) fn placeholder_len(b: &[u8], strict: bool) -> Option<usize> {
    let rest = b.strip_prefix(b"{{")?;
    let ws1 = rest.iter().take_while(|c| **c == b' ').count();
    if (strict && ws1 > 0) || ws1 > MAX_PLACEHOLDER_SPACES {
        return None;
    }
    let rest = rest.get(ws1..)?;
    let kind_len = rest.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    let kind_slice = rest.get(..kind_len)?;
    let valid_tag = VALID_TAGS.iter().any(|tag| {
        if strict {
            kind_slice == *tag
        } else {
            kind_slice.eq_ignore_ascii_case(tag)
        }
    });
    if !valid_tag {
        return None;
    }
    let rest = rest.get(kind_len..)?.strip_prefix(b"_")?;
    let tail_len = rest
        .iter()
        .take_while(|c| {
            if strict {
                c.is_ascii_lowercase() || c.is_ascii_digit()
            } else {
                c.is_ascii_alphanumeric()
            }
        })
        .count();
    if tail_len != TAIL_LEN {
        return None;
    }
    let rest = rest.get(tail_len..)?;
    let ws2 = rest.iter().take_while(|c| **c == b' ').count();
    if (strict && ws2 > 0) || ws2 > MAX_PLACEHOLDER_SPACES {
        return None;
    }
    let n = 2 + ws1 + kind_len + 1 + tail_len + ws2 + 2;
    (n <= 64 && rest.get(ws2..)?.starts_with(b"}}")).then_some(n)
}

fn placeholder_prefix(t: &[u8]) -> bool {
    if t.len() >= 64 || t.first() != Some(&b'{') {
        return false;
    }
    let mut i = 1;
    let step = |i: &mut usize, f: fn(&u8) -> bool| {
        let n = t[*i..].iter().take_while(|c| f(c)).count();
        *i += n;
        n
    };
    if i == t.len() {
        return true;
    }
    if t[i] != b'{' {
        return false;
    }
    i += 1;
    if step(&mut i, |c| *c == b' ') > MAX_PLACEHOLDER_SPACES {
        return false;
    }
    if i == t.len() {
        return true;
    }
    let kind_start = i;
    let kind_len = step(&mut i, u8::is_ascii_alphabetic);
    let kind_slice = &t[kind_start..kind_start + kind_len];
    if i == t.len() {
        return VALID_TAGS.iter().any(|tag| {
            tag.len() >= kind_slice.len()
                && tag[..kind_slice.len()].eq_ignore_ascii_case(kind_slice)
        });
    }
    if !VALID_TAGS
        .iter()
        .any(|tag| kind_slice.eq_ignore_ascii_case(tag))
        || t[i] != b'_'
    {
        return false;
    }
    i += 1;
    let tail_len = step(&mut i, u8::is_ascii_alphanumeric);
    if tail_len > TAIL_LEN {
        return false;
    }
    if i == t.len() {
        return true;
    }
    if tail_len != TAIL_LEN {
        return false;
    }
    if step(&mut i, |c| *c == b' ') > MAX_PLACEHOLDER_SPACES {
        return false;
    }
    if i == t.len() {
        return true;
    }
    t[i] == b'}' && i + 1 == t.len()
}

impl Restore {
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        let map: HashMap<String, String> = entries.into_iter().collect();
        let mut words = Vec::new();
        let mut words_lower = HashMap::new();
        let mut word_first_alpha_mask = 0u32;
        let mut word_min_len = usize::MAX;
        let mut word_max_len = 0usize;
        for (k, v) in &map {
            if !k.starts_with("{{") && !k.is_empty() {
                let first = k.as_bytes()[0];
                if first.is_ascii_alphabetic() {
                    word_first_alpha_mask |= 1u32 << ((first | 0x20) - b'a');
                }
                word_min_len = word_min_len.min(k.len());
                word_max_len = word_max_len.max(k.len());
                words.push(k.clone());
                words_lower
                    .entry(k.to_ascii_lowercase())
                    .or_insert_with(|| v.clone());
            }
        }
        Restore {
            map,
            words,
            words_lower,
            word_first_alpha_mask,
            word_min_len,
            word_max_len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    #[inline]
    fn word_starts_with(&self, c: u8) -> bool {
        (self.word_first_alpha_mask & (1u32 << ((c | 0x20) - b'a'))) != 0
    }

    fn lookup_placeholder(&self, raw: &str) -> Option<&str> {
        if let Some(orig) = self.map.get(raw) {
            return Some(orig.as_str());
        }
        let inner = raw.strip_prefix("{{")?.strip_suffix("}}")?.trim();
        let (kind, tail) = inner.split_once('_')?;
        let mut buf = [0u8; 64];
        let total = 2 + kind.len() + 1 + tail.len() + 2;
        if total <= buf.len() {
            buf[0] = b'{';
            buf[1] = b'{';
            let mut p = 2;
            for &b in kind.as_bytes() {
                buf[p] = b.to_ascii_uppercase();
                p += 1;
            }
            buf[p] = b'_';
            p += 1;
            for &b in tail.as_bytes() {
                buf[p] = b.to_ascii_lowercase();
                p += 1;
            }
            buf[p] = b'}';
            buf[p + 1] = b'}';
            if let Ok(key) = std::str::from_utf8(&buf[..total]) {
                return self.map.get(key).map(String::as_str);
            }
        }
        let canonical = format!(
            "{{{{{}_{}}}}}",
            kind.to_ascii_uppercase(),
            tail.to_ascii_lowercase()
        );
        self.map.get(&canonical).map(String::as_str)
    }

    fn lookup_word(&self, raw: &str) -> Option<&str> {
        if raw.len() < self.word_min_len || raw.len() > self.word_max_len {
            return None;
        }
        if let Some(orig) = self.map.get(raw) {
            return Some(orig.as_str());
        }
        let bytes = raw.as_bytes();
        if bytes.len() <= 64 {
            let mut buf = [0u8; 64];
            for (dst, &src) in buf[..bytes.len()].iter_mut().zip(bytes) {
                *dst = src.to_ascii_lowercase();
            }
            if let Ok(lower) = std::str::from_utf8(&buf[..bytes.len()]) {
                return self.words_lower.get(lower).map(String::as_str);
            }
        }
        self.words_lower
            .get(&raw.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn push_original(out: &mut String, orig: &str, json: bool) {
        if json {
            let quoted = Value::from(orig).to_string();
            out.push_str(&quoted[1..quoted.len() - 1]);
        } else {
            out.push_str(orig);
        }
    }

    fn scan_opt(
        &self,
        s: &str,
        json: bool,
        mut boundary: bool,
        restored: &mut u64,
        miss: &mut u64,
    ) -> (Option<String>, bool) {
        let b = s.as_bytes();
        let mut out: Option<String> = None;
        let (mut i, mut last) = (0, 0);
        while i < b.len() {
            let c = b[i];
            if c == b'{' {
                if let Some(n) = placeholder_len(&b[i..], false) {
                    match self.lookup_placeholder(&s[i..i + n]) {
                        Some(orig) => {
                            let buf = out.get_or_insert_with(|| String::with_capacity(s.len()));
                            buf.push_str(&s[last..i]);
                            Self::push_original(buf, orig, json);
                            last = i + n;
                            *restored += 1;
                        }
                        None => *miss += 1,
                    }
                    i += n;
                } else {
                    i += 1;
                }
                boundary = true;
            } else if json && c == b'\\' {
                let step = if b.get(i + 1) == Some(&b'u')
                    && b.get(i + 2..i + 6)
                        .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
                {
                    6
                } else {
                    2
                };
                i = (i + step).min(b.len());
                boundary = true;
            } else if is_percent_ascii_delim(b, i) {
                i += 3;
                boundary = true;
            } else if is_word(c) {
                if boundary && c.is_ascii_alphabetic() && self.word_starts_with(c) {
                    let end = i + b[i..]
                        .iter()
                        .take_while(|x| x.is_ascii_alphabetic())
                        .count();
                    if !b.get(end).is_some_and(|x| is_word(*x))
                        && let Some(orig) = self.lookup_word(&s[i..end])
                    {
                        let buf = out.get_or_insert_with(|| String::with_capacity(s.len()));
                        buf.push_str(&s[last..i]);
                        Self::push_original(buf, orig, json);
                        last = end;
                        *restored += 1;
                    }
                    i = end;
                } else {
                    i += 1;
                }
                boundary = false;
            } else {
                i += 1;
                boundary = true;
            }
        }
        if let Some(buf) = out.as_mut() {
            buf.push_str(&s[last..]);
        }
        (out, boundary)
    }

    pub fn text(&self, s: &str, json: bool, miss: &mut u64) -> String {
        let mut restored = 0;
        self.text_with_counts(s, json, &mut restored, miss)
    }

    pub fn text_with_counts(
        &self,
        s: &str,
        json: bool,
        restored: &mut u64,
        miss: &mut u64,
    ) -> String {
        self.scan_opt(s, json, true, restored, miss)
            .0
            .unwrap_or_else(|| s.to_string())
    }

    #[cfg(test)]
    fn hold_from(&self, s: &str, json: bool) -> usize {
        self.hold_from_with_boundary(s, json, true)
    }

    fn hold_from_with_boundary(&self, s: &str, json: bool, mut boundary: bool) -> usize {
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if c == b'{' {
                if b.len() - i < 64 && placeholder_prefix(&b[i..]) {
                    return i;
                }
                if let Some(n) = placeholder_len(&b[i..], false) {
                    i += n;
                } else {
                    i += 1;
                }
                boundary = true;
            } else if json && c == b'\\' {
                if i + 1 == b.len() {
                    return i;
                }
                if b[i + 1] == b'u' {
                    let hex = b[i + 2..]
                        .iter()
                        .take(4)
                        .take_while(|x| x.is_ascii_hexdigit())
                        .count();
                    if i + 2 + hex == b.len() && hex < 4 {
                        return i;
                    }
                    if hex == 4 {
                        i += 6;
                        boundary = true;
                        continue;
                    }
                }
                i = (i + 2).min(b.len());
                boundary = true;
            } else if c == b'%' {
                if is_percent_ascii_delim(b, i) {
                    i += 3;
                    boundary = true;
                } else if !self.words.is_empty()
                    && (i + 1 == b.len() || (i + 2 == b.len() && matches!(b[i + 1], b'0'..=b'7')))
                {
                    return i;
                } else {
                    i += 1;
                    boundary = true;
                }
            } else if is_word(c) {
                if boundary && c.is_ascii_alphabetic() && self.word_starts_with(c) {
                    let end = i + b[i..]
                        .iter()
                        .take_while(|x| x.is_ascii_alphabetic())
                        .count();
                    if end == b.len() {
                        let tail = &b[i..];
                        if tail.len() <= self.word_max_len
                            && self.words.iter().any(|w| {
                                w.len() >= tail.len()
                                    && w.as_bytes()[..tail.len()].eq_ignore_ascii_case(tail)
                            })
                        {
                            return i;
                        }
                    }
                    i = end;
                } else {
                    i += 1;
                }
                boundary = false;
            } else {
                i += 1;
                boundary = true;
            }
        }
        b.len()
    }
}

type Key = (u64, u8, u64);

const TEXT: u8 = 0;
const ARGS: u8 = 1;
const LEGACY_FUNCTION_CALL_SUB: u64 = u64::MAX;
const OPENAI_FIELDS: [(u8, &str); 4] = [
    (TEXT, "content"),
    (2, "reasoning_content"),
    (3, "reasoning"),
    (4, "refusal"),
];

const RESPONSES_DELTAS: [(&str, u8, bool); 5] = [
    ("response.output_text.delta", TEXT, false),
    ("response.function_call_arguments.delta", ARGS, true),
    ("response.refusal.delta", 4, false),
    ("response.custom_tool_call_input.delta", 5, false),
    ("response.mcp_call_arguments.delta", 6, true),
];

fn is_anthropic_event(t: &str) -> bool {
    matches!(
        t,
        "message_start"
            | "content_block_start"
            | "content_block_delta"
            | "content_block_stop"
            | "message_delta"
            | "message_stop"
    )
}

struct Pending {
    text: String,
    boundary: bool,
    json: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Anthropic,
    OpenAi,
    Responses,
    Gemini,
}

pub struct Stream<'a> {
    r: &'a Restore,
    pending: BTreeMap<Key, Pending>,
    shape: Option<Shape>,
    template: Value,
    deltas: BTreeMap<Key, Value>,
    seq_shift: u64,
    last_seq: Option<u64>,
    pub restored: u64,
    pub miss: u64,
}

pub struct Emit {
    pub before: Vec<(Option<&'static str>, Value)>,
    pub changed: bool,
}

impl<'a> Stream<'a> {
    pub fn new(r: &'a Restore) -> Self {
        Stream {
            r,
            pending: BTreeMap::new(),
            shape: None,
            template: Value::Null,
            deltas: BTreeMap::new(),
            seq_shift: 0,
            last_seq: None,
            restored: 0,
            miss: 0,
        }
    }

    fn feed(&mut self, key: Key, json: bool, text: &str, last: bool) -> Option<String> {
        let r = self.r;
        let p = self.pending.entry(key).or_insert(Pending {
            text: String::new(),
            boundary: true,
            json,
        });
        if p.text.is_empty() {
            let k = if last {
                text.len()
            } else {
                r.hold_from_with_boundary(text, json, p.boundary)
            };
            let (out, next_boundary) = r.scan_opt(
                &text[..k],
                json,
                p.boundary,
                &mut self.restored,
                &mut self.miss,
            );
            p.boundary = next_boundary;
            if k < text.len() {
                p.text.push_str(&text[k..]);
                return Some(out.unwrap_or_else(|| text[..k].to_string()));
            }
            if last {
                self.pending.remove(&key);
            }
            return out;
        }
        let mut s = std::mem::take(&mut p.text);
        s.push_str(text);
        let k = if last {
            s.len()
        } else {
            r.hold_from_with_boundary(&s, json, p.boundary)
        };
        let (replaced, next_boundary) = r.scan_opt(
            &s[..k],
            json,
            p.boundary,
            &mut self.restored,
            &mut self.miss,
        );
        p.boundary = next_boundary;
        if k < s.len() {
            p.text.push_str(&s[k..]);
        }
        if last {
            self.pending.remove(&key);
        }
        let out = replaced.unwrap_or_else(|| {
            s.truncate(k);
            s
        });
        (out != text).then_some(out)
    }

    fn drain(&mut self, pick: impl Fn(&Key) -> bool) -> Vec<(Key, String)> {
        let keys: Vec<Key> = self.pending.keys().copied().filter(|k| pick(k)).collect();
        let mut out = Vec::new();
        for k in keys {
            let p = self.pending.remove(&k).expect("key exists");
            if p.text.is_empty() {
                continue;
            }
            let (replaced, _) = self.r.scan_opt(
                &p.text,
                p.json,
                p.boundary,
                &mut self.restored,
                &mut self.miss,
            );
            out.push((k, replaced.unwrap_or(p.text)));
        }
        out
    }

    fn flush(&mut self, pick: impl Fn(&Key) -> bool) -> Vec<(Option<&'static str>, Value)> {
        let shape = self.shape;
        let tail = self.drain(&pick);
        let events: Vec<_> = tail
            .into_iter()
            .filter_map(|((idx, field, sub), text)| match shape? {
                Shape::Anthropic => {
                    let delta = if field == ARGS {
                        json!({"type": "input_json_delta", "partial_json": text})
                    } else {
                        json!({"type": "text_delta", "text": text})
                    };
                    Some((
                        Some("content_block_delta"),
                        json!({"type": "content_block_delta", "index": idx, "delta": delta}),
                    ))
                }
                Shape::OpenAi => {
                    let delta = if field == ARGS && sub == LEGACY_FUNCTION_CALL_SUB {
                        json!({"function_call": {"arguments": text}})
                    } else if field == ARGS {
                        json!({"tool_calls": [{"index": sub, "function": {"arguments": text}}]})
                    } else {
                        let name = OPENAI_FIELDS.iter().find(|(f, _)| *f == field)?.1;
                        let mut d = json!({});
                        d[name] = text.into();
                        d
                    };
                    let mut v = self.template.clone();
                    v["choices"] = json!([{"index": idx, "delta": delta, "finish_reason": null}]);
                    Some((None, v))
                }
                Shape::Responses => {
                    let name = RESPONSES_DELTAS.iter().find(|d| d.1 == field)?.0;
                    let mut v = self.deltas.remove(&(idx, field, sub))?;
                    v["delta"] = text.into();
                    Some((Some(name), v))
                }
                Shape::Gemini => {
                    let mut v = self.template.clone();
                    v["candidates"] = json!([{"index": idx, "content": {"role": "model", "parts": [{"text": text}]}}]);
                    Some((None, v))
                }
            })
            .collect();
        self.deltas.retain(|k, _| !pick(k));
        events
    }

    pub fn event(&mut self, v: &mut Value) -> Emit {
        let mut emit = Emit {
            before: Vec::new(),
            changed: false,
        };
        enum Kind {
            Responses,
            OpenAi,
            Gemini,
            Error,
            Anthropic,
            Other,
        }
        let kind = match v.get("type").and_then(Value::as_str) {
            Some(t) if t.starts_with("response.") => Kind::Responses,
            _ if v.get("choices").is_some_and(Value::is_array) => Kind::OpenAi,
            _ if v.get("candidates").is_some_and(Value::is_array) => Kind::Gemini,
            Some("error") => Kind::Error,
            Some(t) if is_anthropic_event(t) => Kind::Anthropic,
            _ => Kind::Other,
        };
        match kind {
            Kind::Responses => {
                self.shape = Some(Shape::Responses);
                self.responses(v, &mut emit);
            }
            Kind::OpenAi => {
                self.shape = Some(Shape::OpenAi);
                if self.template.is_null() {
                    self.template = json!({});
                    for k in ["id", "object", "created", "model", "system_fingerprint"] {
                        if let Some(x) = v.get(k) {
                            self.template[k] = x.clone();
                        }
                    }
                }
                self.openai(v, &mut emit);
            }
            Kind::Gemini => {
                self.shape = Some(Shape::Gemini);
                if self.template.is_null() {
                    self.template = json!({});
                    for k in ["modelVersion", "responseId"] {
                        if let Some(x) = v.get(k) {
                            self.template[k] = x.clone();
                        }
                    }
                }
                self.gemini(v, &mut emit);
            }
            Kind::Error => {
                if self.shape == Some(Shape::Responses) {
                    self.responses(v, &mut emit);
                } else if self.shape.is_some() {
                    emit.before = self.finish();
                }
            }
            Kind::Anthropic => {
                self.shape = Some(Shape::Anthropic);
                self.anthropic(v, &mut emit);
            }
            Kind::Other => {}
        }
        emit
    }

    pub fn finish(&mut self) -> Vec<(Option<&'static str>, Value)> {
        let mut out = self.flush(|_| true);
        if let Some(last) = self.last_seq {
            for (n, (_, e)) in (last + 1..).zip(&mut out) {
                e["sequence_number"] = n.into();
            }
        }
        out
    }

    fn set(&mut self, slot: &mut Value, key: Key, json: bool, last: bool, emit: &mut Emit) {
        if let Some(t) = slot.as_str()
            && let Some(out) = self.feed(key, json, t, last)
        {
            *slot = out.into();
            emit.changed = true;
        }
    }

    fn whole(
        &mut self,
        v: &mut Value,
        parent_key: Option<&str>,
        in_payload: bool,
        emit: &mut Emit,
    ) {
        let mut restored = 0;
        let mut miss = 0;
        let r = self.r;
        walk_wire(v, parent_key, in_payload, &mut |is_json, s| {
            if let Some(out) = r.scan_opt(s, is_json, true, &mut restored, &mut miss).0 {
                *s = out;
                emit.changed = true;
            }
        });
        self.restored += restored;
        self.miss += miss;
    }

    fn anthropic(&mut self, v: &mut Value, emit: &mut Emit) {
        let idx = v["index"].as_u64().unwrap_or(0);
        match v.get("type").and_then(Value::as_str) {
            Some("content_block_delta") => {
                let Some(d) = v.get_mut("delta") else { return };
                match d["type"].as_str() {
                    Some("text_delta") => {
                        self.set(&mut d["text"], (idx, TEXT, 0), false, false, emit)
                    }
                    Some("input_json_delta") => {
                        self.set(&mut d["partial_json"], (idx, ARGS, 0), true, false, emit);
                    }
                    _ => {}
                }
            }
            Some("content_block_start") => {
                if let Some(b) = v.get_mut("content_block") {
                    self.whole(b, Some("content_block"), false, emit);
                }
            }
            Some("content_block_stop") => emit.before = self.flush(|k| k.0 == idx),
            Some("message_delta" | "message_stop") => emit.before = self.finish(),
            _ => {}
        }
    }

    fn openai(&mut self, v: &mut Value, emit: &mut Emit) {
        let Some(choices) = v.get_mut("choices").and_then(Value::as_array_mut) else {
            return;
        };
        let mut finished = Vec::new();
        for (pos, ch) in choices.iter_mut().enumerate() {
            let ci = ch["index"].as_u64().unwrap_or(pos as u64);
            let last = ch.get("finish_reason").is_some_and(|f| !f.is_null());
            if let Some(d) = ch.get_mut("delta") {
                for (field, name) in OPENAI_FIELDS {
                    if let Some(slot) = d.get_mut(name) {
                        self.set(slot, (ci, field, 0), false, last, emit);
                    }
                }
                if let Some(fc) = d.get_mut("function_call") {
                    if let Some(name) = fc.get_mut("name") {
                        self.whole(name, Some("name"), true, emit);
                    }
                    if let Some(args) = fc.get_mut("arguments") {
                        self.set(args, (ci, ARGS, LEGACY_FUNCTION_CALL_SUB), true, last, emit);
                    }
                }
                for (tp, tc) in d
                    .get_mut("tool_calls")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let ti = tc["index"].as_u64().unwrap_or(tp as u64);
                    let Some(f) = tc.get_mut("function") else {
                        continue;
                    };
                    if let Some(name) = f.get_mut("name") {
                        self.whole(name, Some("name"), true, emit);
                    }
                    if let Some(args) = f.get_mut("arguments") {
                        self.set(args, (ci, ARGS, ti), true, last, emit);
                    }
                }
            }
            if last {
                finished.push(ci);
            }
        }
        for ci in finished {
            emit.before.extend(self.flush(|k| k.0 == ci));
        }
    }

    fn responses(&mut self, v: &mut Value, emit: &mut Emit) {
        let item = v["output_index"].as_u64().unwrap_or(0);
        let delta_spec = v
            .get("type")
            .and_then(Value::as_str)
            .and_then(|t| RESPONSES_DELTAS.iter().find(|d| d.0 == t).copied());
        if let Some((_, field, json)) = delta_spec {
            let key = (item, field, v["content_index"].as_u64().unwrap_or(0));
            self.deltas.entry(key).or_insert_with(|| v.clone());
            if let Some(slot) = v.get_mut("delta") {
                self.set(slot, key, json, false, emit);
            }
        } else {
            let (skip_reasoning, flush_all, flush_item) =
                match v.get("type").and_then(Value::as_str) {
                    Some(t) if t.contains("reasoning") => (true, false, false),
                    Some(
                        "response.completed" | "response.failed" | "response.incomplete" | "error",
                    ) => (false, true, false),
                    Some(t) if t.ends_with(".done") => (false, false, true),
                    _ => (false, false, false),
                };
            if !skip_reasoning {
                if flush_all {
                    emit.before = self.finish();
                } else if flush_item {
                    emit.before = self.flush(|k| k.0 == item);
                }
                self.whole(v, None, false, emit);
            }
        }
        self.renumber(v, emit);
    }

    fn renumber(&mut self, v: &mut Value, emit: &mut Emit) {
        let Some(n) = v.get("sequence_number").and_then(Value::as_u64) else {
            return;
        };
        for (n, (_, e)) in (n + self.seq_shift..).zip(&mut emit.before) {
            e["sequence_number"] = n.into();
        }
        self.seq_shift += emit.before.len() as u64;
        if self.seq_shift > 0 {
            v["sequence_number"] = (n + self.seq_shift).into();
            emit.changed = true;
        }
        self.last_seq = Some(n + self.seq_shift);
    }

    fn flush_gemini_text_before_part(
        &mut self,
        ci: u64,
        key: Key,
        parts: &mut [Value],
        last_text: Option<usize>,
        emit: &mut Emit,
    ) {
        if let Some((_, rest)) = self.drain(|k| *k == key).pop() {
            if let Some(prev_pi) = last_text {
                let slot = &mut parts[prev_pi]["text"];
                *slot = format!("{}{rest}", slot.as_str().unwrap_or_default()).into();
                emit.changed = true;
            } else {
                let mut synth = self.template.clone();
                synth["candidates"] = json!([{
                    "index": ci,
                    "content": {"role": "model", "parts": [{"text": rest}]}
                }]);
                emit.before.push((None, synth));
            }
        }
    }

    fn gemini(&mut self, v: &mut Value, emit: &mut Emit) {
        let Some(cands) = v.get_mut("candidates").and_then(Value::as_array_mut) else {
            return;
        };
        for (pos, c) in cands.iter_mut().enumerate() {
            let ci = c["index"].as_u64().unwrap_or(pos as u64);
            let last = c.get("finishReason").is_some_and(|f| !f.is_null());
            let key = (ci, TEXT, 0);
            let mut last_text = None;
            if let Some(parts) = c
                .pointer_mut("/content/parts")
                .and_then(Value::as_array_mut)
            {
                for pi in 0..parts.len() {
                    if parts[pi].get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if let Some(slot) = parts[pi].get_mut("text") {
                        self.set(slot, key, false, false, emit);
                        last_text = Some(pi);
                    }
                    if parts[pi].get("functionCall").is_some() {
                        self.flush_gemini_text_before_part(ci, key, parts, last_text, emit);
                        if let Some(fc) = parts[pi].get_mut("functionCall") {
                            self.whole(fc, Some("functionCall"), false, emit);
                        }
                    }
                    if parts[pi].get("executableCode").is_some() {
                        self.flush_gemini_text_before_part(ci, key, parts, last_text, emit);
                        if let Some(ec) = parts[pi].get_mut("executableCode") {
                            self.whole(ec, Some("executableCode"), false, emit);
                        }
                    }
                    if parts[pi].get("codeExecutionResult").is_some() {
                        self.flush_gemini_text_before_part(ci, key, parts, last_text, emit);
                        if let Some(er) = parts[pi].get_mut("codeExecutionResult") {
                            self.whole(er, Some("codeExecutionResult"), false, emit);
                        }
                    }
                }
            }
            if !last {
                continue;
            }
            let Some((_, rest)) = self.drain(|k| *k == key).pop() else {
                continue;
            };
            emit.changed = true;
            match last_text {
                Some(pi) => {
                    let slot = &mut c["content"]["parts"][pi]["text"];
                    *slot = format!("{}{rest}", slot.as_str().unwrap_or_default()).into();
                }
                None => {
                    let content = &mut c["content"];
                    if !content.is_object() {
                        *content = json!({"role": "model"});
                    }
                    match content.get_mut("parts").and_then(Value::as_array_mut) {
                        Some(parts) => parts.push(json!({"text": rest})),
                        None => content["parts"] = json!([{"text": rest}]),
                    }
                }
            }
        }
    }
}

pub fn restore_json(r: &Restore, body: &[u8], miss: &mut u64) -> Option<Vec<u8>> {
    let mut restored = 0;
    restore_json_with_counts(r, body, &mut restored, miss)
}

pub fn restore_json_with_counts(
    r: &Restore,
    body: &[u8],
    restored: &mut u64,
    miss: &mut u64,
) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let mut st = Stream::new(r);
    let mut changed = false;
    if let Value::Array(items) = &mut v {
        let mut out = Vec::with_capacity(items.len());
        for mut it in items.drain(..) {
            let e = st.event(&mut it);
            changed |= e.changed || !e.before.is_empty();
            out.extend(e.before.into_iter().map(|(_, x)| x));
            out.push(it);
        }
        let tail = st.finish();
        changed |= !tail.is_empty();
        out.extend(tail.into_iter().map(|(_, x)| x));
        v = Value::Array(out);
    } else {
        let mut emit = Emit {
            before: Vec::new(),
            changed: false,
        };
        st.whole(&mut v, None, false, &mut emit);
        changed = emit.changed;
    }
    *restored += st.restored;
    *miss += st.miss;
    if !changed {
        return None;
    }
    serde_json::to_vec(&v).ok()
}

mod sse;
pub use sse::Sse;

#[cfg(test)]
mod tests;
