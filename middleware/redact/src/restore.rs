//! 响应侧：把占位符和假词换回原文。
//!
//! 流式响应里一个占位符通常被拆进好几个增量事件，所以按「协议 + 内容块」分别维护一段扣住的尾巴：
//! 尾巴可能是占位符或假词的前缀时先不发，等下一段到了拼起来再还原；内容块结束时把剩下的补发出去。

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use crate::redact::walk;

/// 本次请求的还原表。
#[derive(Debug, Default)]
pub struct Restore {
    map: HashMap<String, String>,
    /// 假词（不以 `{{` 开头的条目），用于判断尾巴是不是假词前缀。
    words: Vec<String>,
    /// 假词小写 → 原文，供模型改了首字母或大小写时兜底还原（如 `Xadfas` ↔ `xadfas`）。
    words_lower: HashMap<String, String>,
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `{{KIND_tail}}` 形状的长度（宽松：KIND 为字母，tail 为字母数字，允许花括号内侧带空格），用于还原与统计改坏的占位符。
pub(crate) fn placeholder_len(b: &[u8]) -> Option<usize> {
    let rest = b.strip_prefix(b"{{")?;
    let ws1 = rest.iter().take_while(|c| **c == b' ').count();
    let rest = rest.get(ws1..)?;
    let kind = rest.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    let rest = rest.get(kind..)?.strip_prefix(b"_")?;
    let tail = rest
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric())
        .count();
    let rest = rest.get(tail..)?;
    let ws2 = rest.iter().take_while(|c| **c == b' ').count();
    let n = 2 + ws1 + kind + 1 + tail + ws2 + 2;
    (kind > 0 && tail > 0 && n <= 64 && rest.get(ws2..)?.starts_with(b"}}")).then_some(n)
}

/// `t` 能否再接上若干字符成为完整占位符。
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
    let _ = step(&mut i, |c| *c == b' ');
    if i == t.len() {
        return true;
    }
    let kind = step(&mut i, u8::is_ascii_alphabetic);
    if i == t.len() {
        return true;
    }
    if kind == 0 || t[i] != b'_' {
        return false;
    }
    i += 1;
    let tail = step(&mut i, u8::is_ascii_alphanumeric);
    if i == t.len() {
        return true;
    }
    if tail == 0 {
        return false;
    }
    let _ = step(&mut i, |c| *c == b' ');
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
        for (k, v) in &map {
            if !k.starts_with("{{") {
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
        }
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn lookup_placeholder(&self, raw: &str) -> Option<&str> {
        if let Some(orig) = self.map.get(raw) {
            return Some(orig.as_str());
        }
        let inner = raw.strip_prefix("{{")?.strip_suffix("}}")?.trim();
        let (kind, tail) = inner.split_once('_')?;
        let canonical = format!(
            "{{{{{}_{}}}}}",
            kind.to_ascii_uppercase(),
            tail.to_ascii_lowercase()
        );
        self.map.get(&canonical).map(String::as_str)
    }

    fn lookup_word(&self, raw: &str) -> Option<&str> {
        if let Some(orig) = self.map.get(raw) {
            return Some(orig.as_str());
        }
        self.words_lower
            .get(&raw.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn push_original(out: &mut String, orig: &str, json: bool) {
        if json {
            // 工具参数是 JSON 文本，原文里的引号、反斜杠要按 JSON 转义
            let quoted = Value::from(orig).to_string();
            out.push_str(&quoted[1..quoted.len() - 1]);
        } else {
            out.push_str(orig);
        }
    }

    /// 还原 `s`，返回结尾处是否处于词边界。`boundary` 为 `s` 开头前一位是否是词边界；
    /// `json` 表示 `s` 是 JSON 文本（转义序列算分隔）。
    fn scan(
        &self,
        s: &str,
        json: bool,
        mut boundary: bool,
        out: &mut String,
        restored: &mut u64,
        miss: &mut u64,
    ) -> bool {
        let b = s.as_bytes();
        let (mut i, mut last) = (0, 0);
        while i < b.len() {
            let c = b[i];
            if c == b'{' {
                if let Some(n) = placeholder_len(&b[i..]) {
                    match self.lookup_placeholder(&s[i..i + n]) {
                        Some(orig) => {
                            out.push_str(&s[last..i]);
                            Self::push_original(out, orig, json);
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
            } else if c == b'%'
                && b.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
            {
                // URL 百分号转义（如 `%2F`、`%5C`）视作路径分隔符，避免 `%2Fxadfas` 的十六进制尾字母粘连假词
                i += 3;
                boundary = true;
            } else if is_word(c) {
                if boundary && c.is_ascii_alphabetic() && !self.words.is_empty() {
                    let end = i + b[i..]
                        .iter()
                        .take_while(|x| x.is_ascii_alphabetic())
                        .count();
                    if !b.get(end).is_some_and(|x| is_word(*x))
                        && let Some(orig) = self.lookup_word(&s[i..end])
                    {
                        out.push_str(&s[last..i]);
                        Self::push_original(out, orig, json);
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
        out.push_str(&s[last..]);
        boundary
    }

    /// 一次性还原整段文本。
    pub fn text(&self, s: &str, json: bool, miss: &mut u64) -> String {
        let mut restored = 0;
        self.text_with_counts(s, json, &mut restored, miss)
    }

    /// 一次性还原整段文本，同时累计还原成功数与未命中占位符数。
    pub fn text_with_counts(
        &self,
        s: &str,
        json: bool,
        restored: &mut u64,
        miss: &mut u64,
    ) -> String {
        let mut out = String::with_capacity(s.len());
        self.scan(s, json, true, &mut out, restored, miss);
        out
    }

    /// 从哪里开始扣住：可能是占位符前缀、假词前缀，或 JSON / URL 里未闭合的转义序列。
    #[cfg(test)]
    fn hold_from(&self, s: &str, json: bool) -> usize {
        self.hold_from_with_boundary(s, json, true)
    }

    /// 与 [`Self::scan`] 采用一致的前向词法状态机定位流式扣留起点：
    /// 正确区分 `\\xadf`（字面反斜杠后跟假词前缀，必须从 `x` 扣留）与 `\nxadf`（换行转义后跟假词前缀），
    /// 并扣留跨块拆开的 `\u00` / `%2` 等半截转义。
    fn hold_from_with_boundary(&self, s: &str, json: bool, mut boundary: bool) -> usize {
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            if c == b'{' {
                if b.len() - i < 64 && placeholder_prefix(&b[i..]) {
                    return i;
                }
                if let Some(n) = placeholder_len(&b[i..]) {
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
                if i + 3 <= b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit()
                {
                    i += 3;
                    boundary = true;
                } else if !self.words.is_empty()
                    && (i + 1 == b.len() || (i + 2 == b.len() && b[i + 1].is_ascii_hexdigit()))
                {
                    return i;
                } else {
                    i += 1;
                    boundary = true;
                }
            } else if is_word(c) {
                if boundary && c.is_ascii_alphabetic() && !self.words.is_empty() {
                    let end = i + b[i..]
                        .iter()
                        .take_while(|x| x.is_ascii_alphabetic())
                        .count();
                    if end == b.len() {
                        let tail = &b[i..];
                        if self.words.iter().any(|w| {
                            w.len() >= tail.len()
                                && w.as_bytes()[..tail.len()].eq_ignore_ascii_case(tail)
                        }) {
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

// ------------------------------------------------------------------ 流式

/// 一段内容：(块 / choice / candidate 序号, 字段, 工具调用序号)。
type Key = (u64, u8, u64);

const TEXT: u8 = 0;
const ARGS: u8 = 1;
const LEGACY_FUNCTION_CALL_SUB: u64 = u64::MAX;
/// OpenAI 增量里会还原的文本字段（字段号从 2 起）。
const OPENAI_FIELDS: [(u8, &str); 4] = [
    (TEXT, "content"),
    (2, "reasoning_content"),
    (3, "reasoning"),
    (4, "refusal"),
];

/// Responses 里会还原的增量事件：(事件类型, 字段号, 是否 JSON 文本)。字段号与 OpenAI 的不冲突。
const RESPONSES_DELTAS: [(&str, u8, bool); 5] = [
    ("response.output_text.delta", TEXT, false),
    ("response.function_call_arguments.delta", ARGS, true),
    ("response.refusal.delta", 4, false),
    ("response.custom_tool_call_input.delta", 5, false),
    ("response.mcp_call_arguments.delta", 6, true),
];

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

/// 增量事件还原器（Anthropic / OpenAI / Responses / Gemini 的流式格式按事件形状识别）。
pub struct Stream<'a> {
    r: &'a Restore,
    pending: BTreeMap<Key, Pending>,
    shape: Option<Shape>,
    /// OpenAI / Gemini 补发 chunk 时沿用的顶层字段（id、model 等）。
    template: Value,
    /// Responses 补发增量时沿用的事件（item_id 等），按内容段记。
    deltas: BTreeMap<Key, Value>,
    /// Responses 补发事件插进来后，后面事件的 `sequence_number` 要顺延的量。
    seq_shift: u64,
    /// 最近一个发出的 Responses 事件的 `sequence_number`。
    last_seq: Option<u64>,
    /// 成功还原的占位符与假词总次数。
    pub restored: u64,
    /// 占位符形状但本次请求里找不到原文的个数。
    pub miss: u64,
}

/// 事件处理结果：需要先补发的事件（SSE `event:` 名, 数据），以及当前事件是否被改过。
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

    /// 把 `text` 接到 `key` 的尾巴后面，返回现在可以发出的部分；`last` 时不再扣留。
    fn feed(&mut self, key: Key, json: bool, text: &str, last: bool) -> String {
        let r = self.r;
        let p = self.pending.entry(key).or_insert(Pending {
            text: String::new(),
            boundary: true,
            json,
        });
        let mut s = std::mem::take(&mut p.text);
        s.push_str(text);
        let k = if last {
            s.len()
        } else {
            r.hold_from_with_boundary(&s, json, p.boundary)
        };
        let mut out = String::with_capacity(k);
        p.boundary = r.scan(
            &s[..k],
            json,
            p.boundary,
            &mut out,
            &mut self.restored,
            &mut self.miss,
        );
        p.text = s[k..].to_string();
        if last {
            self.pending.remove(&key);
        }
        out
    }

    /// 取出并还原满足条件的尾巴。
    fn drain(&mut self, pick: impl Fn(&Key) -> bool) -> Vec<(Key, String)> {
        let keys: Vec<Key> = self.pending.keys().copied().filter(|k| pick(k)).collect();
        let mut out = Vec::new();
        for k in keys {
            let p = self.pending.remove(&k).expect("刚取到的键");
            if p.text.is_empty() {
                continue;
            }
            let mut s = String::with_capacity(p.text.len());
            self.r.scan(
                &p.text,
                p.json,
                p.boundary,
                &mut s,
                &mut self.restored,
                &mut self.miss,
            );
            out.push((k, s));
        }
        out
    }

    /// 把尾巴做成补发事件。
    fn flush(&mut self, pick: impl Fn(&Key) -> bool) -> Vec<(Option<&'static str>, Value)> {
        let shape = self.shape;
        let tail = self.drain(pick);
        tail.into_iter()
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
                    v["candidates"] =
                        json!([{"index": idx, "content": {"role": "model", "parts": [{"text": text}]}}]);
                    Some((None, v))
                }
            })
            .collect()
    }

    /// 处理一个事件（原地改写）。
    pub fn event(&mut self, v: &mut Value) -> Emit {
        let mut emit = Emit {
            before: Vec::new(),
            changed: false,
        };
        let ev_type = v.get("type").and_then(Value::as_str).map(str::to_string);
        if let Some(t) = ev_type.as_deref()
            && (t.starts_with("response.")
                || (t == "error" && self.shape == Some(Shape::Responses)))
        {
            self.shape = Some(Shape::Responses);
            self.responses(t, v, &mut emit);
        } else if v.get("choices").is_some_and(Value::is_array) {
            self.shape = Some(Shape::OpenAi);
            self.template = json!({});
            for k in ["id", "object", "created", "model", "system_fingerprint"] {
                if let Some(x) = v.get(k) {
                    self.template[k] = x.clone();
                }
            }
            self.openai(v, &mut emit);
        } else if v.get("candidates").is_some_and(Value::is_array) {
            self.shape = Some(Shape::Gemini);
            self.template = json!({});
            for k in ["modelVersion", "responseId"] {
                if let Some(x) = v.get(k) {
                    self.template[k] = x.clone();
                }
            }
            self.gemini(v, &mut emit);
        } else if let Some(t) = ev_type.as_deref() {
            self.shape = Some(Shape::Anthropic);
            self.anthropic(t, v, &mut emit);
        }
        emit
    }

    /// 流结束：补发全部尾巴。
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
        if let Some(t) = slot.as_str() {
            let out = self.feed(key, json, t, last);
            if out != t {
                *slot = out.into();
                emit.changed = true;
            }
        }
    }

    fn whole(&mut self, v: &mut Value, emit: &mut Emit) {
        let mut restored = 0;
        let mut miss = 0;
        let r = self.r;
        walk(v, None, &mut |key, s| {
            let is_json = matches!(key, Some("arguments" | "partial_json"));
            let out = r.text_with_counts(s, is_json, &mut restored, &mut miss);
            if out != *s {
                *s = out;
                emit.changed = true;
            }
        });
        self.restored += restored;
        self.miss += miss;
    }

    fn anthropic(&mut self, t: &str, v: &mut Value, emit: &mut Emit) {
        let idx = v["index"].as_u64().unwrap_or(0);
        match t {
            "content_block_delta" => {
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
            "content_block_start" => {
                if let Some(b) = v.get_mut("content_block") {
                    self.whole(b, emit);
                }
            }
            "content_block_stop" => emit.before = self.flush(|k| k.0 == idx),
            "message_delta" | "message_stop" | "error" => emit.before = self.finish(),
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
                        self.whole(name, emit);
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
                        self.whole(name, emit);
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

    fn responses(&mut self, t: &str, v: &mut Value, emit: &mut Emit) {
        let item = v["output_index"].as_u64().unwrap_or(0);
        if let Some(&(_, field, json)) = RESPONSES_DELTAS.iter().find(|d| d.0 == t) {
            let key = (item, field, v["content_index"].as_u64().unwrap_or(0));
            self.deltas.insert(key, v.clone());
            if let Some(slot) = v.get_mut("delta") {
                self.set(slot, key, json, false, emit);
            }
        } else if !t.contains("reasoning") {
            // 推理内容和思考块一样不还原；其余事件先补发尾巴，再还原整个事件里的文本、条目和响应对象
            match t {
                "response.completed" | "response.failed" | "response.incomplete" | "error" => {
                    emit.before = self.finish();
                }
                _ if t.ends_with(".done") => emit.before = self.flush(|k| k.0 == item),
                _ => {}
            }
            self.whole(v, emit);
        }
        self.renumber(v, emit);
    }

    /// 补发事件插在当前事件之前，占用它的序号，后面的序号顺延，保持连续递增。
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
                        // 工具调用前若有扣留的前序文本，先刷出文本再处理 functionCall，保证段顺序不颠倒
                        if let Some((_, rest)) = self.drain(|k| *k == key).pop() {
                            if let Some(prev_pi) = last_text {
                                let slot = &mut parts[prev_pi]["text"];
                                *slot =
                                    format!("{}{rest}", slot.as_str().unwrap_or_default()).into();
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
                        if let Some(fc) = parts[pi].get_mut("functionCall") {
                            self.whole(fc, emit);
                        }
                    }
                }
            }
            if !last {
                continue;
            }
            // 收尾的 chunk：剩下的尾巴并进最后一个文本段，没有文本段就补一个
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

/// 还原非流式 JSON 响应体；Gemini 不带 `alt=sse` 的流式响应是 chunk 数组，按流处理。
pub fn restore_json(r: &Restore, body: &[u8], miss: &mut u64) -> Option<Vec<u8>> {
    let mut restored = 0;
    restore_json_with_counts(r, body, &mut restored, miss)
}

/// 还原非流式 JSON 响应体，同时输出成功还原次数与未命中占位符次数。
pub fn restore_json_with_counts(
    r: &Restore,
    body: &[u8],
    restored: &mut u64,
    miss: &mut u64,
) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let mut st = Stream::new(r);
    if let Value::Array(items) = &mut v {
        let mut out = Vec::with_capacity(items.len());
        for mut it in items.drain(..) {
            let e = st.event(&mut it);
            out.extend(e.before.into_iter().map(|(_, x)| x));
            out.push(it);
        }
        out.extend(st.finish().into_iter().map(|(_, x)| x));
        v = Value::Array(out);
    } else {
        // 整条消息：所有可改写字段一次还原（思考块照旧跳过）
        st.whole(
            &mut v,
            &mut Emit {
                before: Vec::new(),
                changed: false,
            },
        );
    }
    *restored += st.restored;
    *miss += st.miss;
    serde_json::to_vec(&v).ok()
}

// ------------------------------------------------------------------ SSE

/// SSE 字节流还原：按空行切出完整消息，`data:` 是 JSON 的交给 [`Stream`]，其余原样转发。
pub struct Sse<'a> {
    buf: Vec<u8>,
    stream: Stream<'a>,
}

fn write_event(out: &mut Vec<u8>, name: Option<&str>, v: &Value) {
    if let Some(n) = name {
        out.extend_from_slice(b"event: ");
        out.extend_from_slice(n.as_bytes());
        out.push(b'\n');
    }
    out.extend_from_slice(b"data: ");
    out.extend_from_slice(v.to_string().as_bytes());
    out.extend_from_slice(b"\n\n");
}

/// 第一个消息分隔（空行）的结束位置。
fn boundary(buf: &[u8]) -> Option<usize> {
    (0..buf.len()).find_map(|i| {
        let rest = &buf[i..];
        if rest.starts_with(b"\n\n") || rest.starts_with(b"\r\r") {
            Some(i + 2)
        } else if rest.starts_with(b"\r\n\r\n") {
            Some(i + 4)
        } else {
            None
        }
    })
}

impl<'a> Sse<'a> {
    pub fn new(r: &'a Restore) -> Self {
        Sse {
            buf: Vec::new(),
            stream: Stream::new(r),
        }
    }

    pub fn restored(&self) -> u64 {
        self.stream.restored
    }

    pub fn miss(&self) -> u64 {
        self.stream.miss
    }

    /// 喂一段上游字节，把能发的写进 `out`（游标推进 + 末尾单次 `drain`，O(N) 复杂度）。
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        let old_len = self.buf.len();
        self.buf.extend_from_slice(chunk);
        let mut cursor = 0usize;
        let mut search_from = old_len.saturating_sub(3);
        while let Some(rel_end) = boundary(&self.buf[search_from..]) {
            let end = search_from + rel_end;
            process_sse_message(&mut self.stream, &self.buf[cursor..end], out);
            cursor = end;
            search_from = end;
        }
        if cursor > 0 {
            self.buf.drain(..cursor);
        }
    }

    /// 上游结束：处理末尾缺空行的消息，再补发全部尾巴。
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if !self.buf.is_empty() {
            let msg = std::mem::take(&mut self.buf);
            process_sse_message(&mut self.stream, &msg, out);
        }
        for (name, v) in self.stream.finish() {
            write_event(out, name, &v);
        }
    }
}

fn process_sse_message(stream: &mut Stream<'_>, msg: &[u8], out: &mut Vec<u8>) {
    let Ok(text) = std::str::from_utf8(msg) else {
        out.extend_from_slice(msg);
        return;
    };
    let mut data: Option<String> = None;
    for line in text.lines() {
        if let Some(d) = line.strip_prefix("data:") {
            let d = d.strip_prefix(' ').unwrap_or(d);
            match &mut data {
                Some(acc) => {
                    acc.push('\n');
                    acc.push_str(d);
                }
                None => data = Some(d.to_string()),
            }
        }
    }
    let parsed = data
        .as_deref()
        .and_then(|d| serde_json::from_str::<Value>(d).ok())
        .filter(|v| v.is_object() || v.is_array());
    let Some(mut v) = parsed else {
        if data.is_some() {
            // 非 JSON 的 data（如 OpenAI 的 [DONE]）之前先把尾巴补发
            for (name, ev) in stream.finish() {
                write_event(out, name, &ev);
            }
        }
        out.extend_from_slice(msg);
        return;
    };
    let e = stream.event(&mut v);
    for (name, ev) in &e.before {
        write_event(out, *name, ev);
    }
    if !e.changed {
        out.extend_from_slice(msg);
        return;
    }
    for line in text.lines() {
        if !line.is_empty() && !line.starts_with("data:") {
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
    }
    out.extend_from_slice(b"data: ");
    out.extend_from_slice(v.to_string().as_bytes());
    out.extend_from_slice(b"\n\n");
}

#[cfg(test)]
mod tests;
