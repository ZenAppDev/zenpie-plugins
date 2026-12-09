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
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `{{KIND_tail}}` 形状的长度（宽松：KIND 为字母，tail 为字母数字），用于还原与统计改坏的占位符。
pub(crate) fn placeholder_len(b: &[u8]) -> Option<usize> {
    let rest = b.strip_prefix(b"{{")?;
    let kind = rest.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    let rest = rest.get(kind..)?.strip_prefix(b"_")?;
    let tail = rest
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric())
        .count();
    let n = 2 + kind + 1 + tail + 2;
    (kind > 0 && tail > 0 && n <= 64 && rest.get(tail..)?.starts_with(b"}}")).then_some(n)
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
    tail > 0 && t[i] == b'}' && i + 1 == t.len()
}

impl Restore {
    pub fn new(entries: impl IntoIterator<Item = (String, String)>) -> Self {
        let map: HashMap<String, String> = entries.into_iter().collect();
        let words = map
            .keys()
            .filter(|k| !k.starts_with("{{"))
            .cloned()
            .collect();
        Restore { map, words }
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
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
        miss: &mut u64,
    ) -> bool {
        let b = s.as_bytes();
        let (mut i, mut last) = (0, 0);
        while i < b.len() {
            let c = b[i];
            if c == b'{' {
                if let Some(n) = placeholder_len(&b[i..]) {
                    match self.map.get(&s[i..i + n]) {
                        Some(orig) => {
                            out.push_str(&s[last..i]);
                            Self::push_original(out, orig, json);
                            last = i + n;
                        }
                        None => *miss += 1,
                    }
                    i += n;
                } else {
                    i += 1;
                }
                boundary = true;
            } else if json && c == b'\\' {
                i = (i + if b.get(i + 1) == Some(&b'u') { 6 } else { 2 }).min(b.len());
                boundary = true;
            } else if is_word(c) {
                if boundary && c.is_ascii_alphabetic() && !self.words.is_empty() {
                    let end = i + b[i..]
                        .iter()
                        .take_while(|x| x.is_ascii_alphabetic())
                        .count();
                    if !b.get(end).is_some_and(|x| is_word(*x))
                        && let Some(orig) = self.map.get(&s[i..end])
                    {
                        out.push_str(&s[last..i]);
                        Self::push_original(out, orig, json);
                        last = end;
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
        let mut out = String::with_capacity(s.len());
        self.scan(s, json, true, &mut out, miss);
        out
    }

    /// 从哪里开始扣住：可能是占位符前缀、假词前缀或 JSON 里没配对的反斜杠。
    fn hold_from(&self, s: &str, json: bool) -> usize {
        let b = s.as_bytes();
        let mut k = b.len();
        if let Some(p) = (b.len().saturating_sub(63)..b.len())
            .find(|&p| b[p] == b'{' && placeholder_prefix(&b[p..]))
        {
            k = p;
        }
        if !self.words.is_empty() {
            let mut r = b.len()
                - b.iter()
                    .rev()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .count();
            if json && r > 0 && b[r - 1] == b'\\' {
                r += 1; // `\n` 之类转义里的字母不算词的一部分
            }
            if r < b.len() && self.words.iter().any(|w| w.as_bytes().starts_with(&b[r..])) {
                k = k.min(r);
            }
        }
        if json && b.iter().rev().take_while(|c| **c == b'\\').count() % 2 == 1 {
            k = k.min(b.len() - 1);
        }
        k
    }
}

// ------------------------------------------------------------------ 流式

/// 一段内容：(块 / choice / candidate 序号, 字段, 工具调用序号)。
type Key = (u64, u8, u64);

const TEXT: u8 = 0;
const ARGS: u8 = 1;
/// OpenAI 增量里会还原的文本字段（字段号从 2 起）。
const OPENAI_FIELDS: [(u8, &str); 4] = [
    (TEXT, "content"),
    (2, "reasoning_content"),
    (3, "reasoning"),
    (4, "refusal"),
];

/// Responses 里会还原的增量事件：(事件类型, 字段号, 是否 JSON 文本)。字段号与 OpenAI 的不冲突。
const RESPONSES_DELTAS: [(&str, u8, bool); 4] = [
    ("response.output_text.delta", TEXT, false),
    ("response.function_call_arguments.delta", ARGS, true),
    ("response.refusal.delta", 4, false),
    ("response.custom_tool_call_input.delta", 5, false),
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
        let k = if last { s.len() } else { r.hold_from(&s, json) };
        let mut out = String::with_capacity(k);
        p.boundary = r.scan(&s[..k], json, p.boundary, &mut out, &mut self.miss);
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
            self.r
                .scan(&p.text, p.json, p.boundary, &mut s, &mut self.miss);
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
                    let delta = if field == ARGS {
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
        if let Some(t) = v.get("type").and_then(Value::as_str).map(str::to_string) {
            if t.starts_with("response.") || (t == "error" && self.shape == Some(Shape::Responses))
            {
                self.shape = Some(Shape::Responses);
                self.responses(&t, v, &mut emit);
            } else {
                self.shape = Some(Shape::Anthropic);
                self.anthropic(&t, v, &mut emit);
            }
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
        let mut miss = 0;
        let r = self.r;
        walk(v, None, &mut |key, s| {
            let out = r.text(s, key == Some("arguments"), &mut miss);
            if out != *s {
                *s = out;
                emit.changed = true;
            }
        });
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
                for (pi, p) in parts.iter_mut().enumerate() {
                    if p.get("thought").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if let Some(slot) = p.get_mut("text") {
                        self.set(slot, key, false, false, emit);
                        last_text = Some(pi);
                    }
                    if let Some(fc) = p.get_mut("functionCall") {
                        self.whole(fc, emit);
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

    pub fn miss(&self) -> u64 {
        self.stream.miss
    }

    /// 喂一段上游字节，把能发的写进 `out`。
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        // 只在新到的数据附近找分隔，避免长消息被反复扫描
        let from = self.buf.len().saturating_sub(3);
        self.buf.extend_from_slice(chunk);
        let mut start = from;
        while let Some(end) = boundary(&self.buf[start..]).map(|e| start + e) {
            let msg: Vec<u8> = self.buf.drain(..end).collect();
            self.message(&msg, out);
            start = 0;
        }
    }

    /// 上游结束：处理末尾缺空行的消息，再补发全部尾巴。
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if !self.buf.is_empty() {
            let msg = std::mem::take(&mut self.buf);
            self.message(&msg, out);
        }
        for (name, v) in self.stream.finish() {
            write_event(out, name, &v);
        }
    }

    fn message(&mut self, msg: &[u8], out: &mut Vec<u8>) {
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
                for (name, ev) in self.stream.finish() {
                    write_event(out, name, &ev);
                }
            }
            out.extend_from_slice(msg);
            return;
        };
        let e = self.stream.event(&mut v);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    const PH: &str = "{{SECRET_k3j9x0aa}}";
    const SECRET: &str = "sk-test-Wq8Lm2Rv5Tz7Yb1Nc4Hd6Fj";
    const FAKE: &str = "qhrvxkpm";
    const USER: &str = "zorblax";

    fn table() -> Restore {
        Restore::new([
            (PH.to_string(), SECRET.to_string()),
            (FAKE.to_string(), USER.to_string()),
            ("{{IP_aa00bb11}}".to_string(), "10.4.5.6".to_string()),
        ])
    }

    fn sse(events: &[Value]) -> String {
        events
            .iter()
            .map(|e| format!("data: {e}\n\n"))
            .collect::<String>()
    }

    /// 把 SSE 字节流按任意大小切块喂进去，返回输出。
    fn run_sse(input: &str, chunk: usize) -> (String, u64) {
        let r = table();
        let mut s = Sse::new(&r);
        let mut out = Vec::new();
        for c in input.as_bytes().chunks(chunk) {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        (String::from_utf8(out).unwrap(), s.miss())
    }

    fn data_lines(out: &str) -> Vec<Value> {
        out.lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str(d).ok())
            .collect()
    }

    #[test]
    fn restores_text_and_words() {
        let r = table();
        let mut miss = 0;
        assert_eq!(
            r.text(
                &format!("key {PH} at /Users/{FAKE}/x, {FAKE}s {{{{SECRET_zzzzzzzz}}}}"),
                false,
                &mut miss
            ),
            format!("key {SECRET} at /Users/{USER}/x, {FAKE}s {{{{SECRET_zzzzzzzz}}}}")
        );
        assert_eq!(miss, 1);
    }

    #[test]
    fn json_context_escapes_original_and_sees_escapes_as_boundaries() {
        let r = Restore::new([
            (FAKE.to_string(), r#"a"b\c"#.to_string()),
            (PH.to_string(), SECRET.to_string()),
        ]);
        let mut miss = 0;
        assert_eq!(
            r.text(
                &format!(r#"{{"p":"x\n{FAKE}","k":"{PH}"}}"#),
                true,
                &mut miss
            ),
            format!(r#"{{"p":"x\na\"b\\c","k":"{SECRET}"}}"#)
        );
    }

    #[test]
    fn anthropic_stream_restores_placeholder_split_across_events() {
        let deltas = [
            "Your key is {",
            "{SECRET_k3",
            "j9x0aa}",
            "} and home /Users/qhr",
            "vxkpm/ ok",
        ];
        let mut events = vec![
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ];
        events.extend(deltas.iter().map(
            |t| json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": t}}),
        ));
        events.push(json!({"type": "content_block_stop", "index": 0}));
        let input = sse(&events);
        for chunk in [1, 7, 64, 4096] {
            let (out, miss) = run_sse(&input, chunk);
            let text: String = data_lines(&out)
                .iter()
                .filter_map(|v| v["delta"]["text"].as_str().map(str::to_string))
                .collect();
            assert_eq!(
                text,
                format!("Your key is {SECRET} and home /Users/{USER}/ ok"),
                "chunk={chunk}"
            );
            assert_eq!(miss, 0);
        }
    }

    #[test]
    fn anthropic_tool_input_json_is_restored_with_escaping() {
        let r = Restore::new([(FAKE.to_string(), r"C:\Users\zorblax".to_string())]);
        // 最后一段以假词前缀 "q" 结尾，会被扣住，直到 message_delta 前补发
        let parts = [r#"{"path": "qhr"#, r#"vxkpm\\notes", "n": "q"#];
        let mut events = vec![
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {}}}),
        ];
        events.extend(parts.iter().map(
            |t| json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": t}}),
        ));
        // 尾巴在 message_delta 之前补发
        events.push(json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}));
        let mut s = Sse::new(&r);
        let mut out = Vec::new();
        s.push(sse(&events).as_bytes(), &mut out);
        s.finish(&mut out);
        let out = String::from_utf8(out).unwrap();
        let json: String = data_lines(&out)
            .iter()
            .filter_map(|v| v["delta"]["partial_json"].as_str().map(str::to_string))
            .collect();
        let input: Value = serde_json::from_str(&format!("{json}\"}}")).unwrap();
        assert_eq!(input["path"], r"C:\Users\zorblax\notes");
        assert_eq!(input["n"], "q");
        let synth = out.find("event: content_block_delta").unwrap();
        assert!(synth < out.find("message_delta").unwrap());
    }

    #[test]
    fn openai_stream_restores_content_and_tool_arguments() {
        let base = json!({"id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1, "model": "m"});
        let chunk = |choice: Value| {
            let mut v = base.clone();
            v["choices"] = json!([choice]);
            v
        };
        let events = vec![
            chunk(json!({"index": 0, "delta": {"content": "ip {{IP_aa0"}})),
            chunk(json!({"index": 0, "delta": {"content": "0bb11}} done {"}})),
            chunk(
                json!({"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "run", "arguments": "{\"cmd\":\"cat {{SEC"}}]}}),
            ),
            chunk(
                json!({"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "RET_k3j9x0aa}}\"}"}}]}}),
            ),
            chunk(json!({"index": 0, "delta": {}, "finish_reason": "tool_calls"})),
        ];
        let mut input = sse(&events);
        input.push_str("data: [DONE]\n\n");
        let (out, _) = run_sse(&input, 5);
        let vals = data_lines(&out);
        let content: String = vals
            .iter()
            .filter_map(|v| {
                v["choices"][0]["delta"]["content"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect();
        assert_eq!(content, "ip 10.4.5.6 done {");
        let args: String = vals
            .iter()
            .filter_map(|v| {
                v["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect();
        assert_eq!(
            serde_json::from_str::<Value>(&args).unwrap()["cmd"],
            format!("cat {SECRET}")
        );
        // 补发的尾巴在带 finish_reason 的 chunk 之前，[DONE] 原样保留在最后
        let finish_at = vals
            .iter()
            .position(|v| v["choices"][0]["finish_reason"] == "tool_calls")
            .unwrap();
        assert_eq!(finish_at, vals.len() - 1);
        assert!(out.ends_with("data: [DONE]\n\n"));
        assert_eq!(vals[finish_at - 1]["id"], "chatcmpl-1");
    }

    #[test]
    fn custom_placeholder_split_across_tool_argument_chunks() {
        let r = Restore::new([(
            "{{CUSTOM_ab12cd34}}".to_string(),
            r#"pa"ss\word"#.to_string(),
        )]);
        let chunk = |args: &str| json!({"id": "c1", "choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": args}}]}}]});
        let events = [
            chunk("{\"pw\":\"{{CUS"),
            chunk("TOM_ab1"),
            chunk("2cd34}}\"}"),
            json!({"id": "c1", "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        ];
        let mut s = Sse::new(&r);
        let mut out = Vec::new();
        for c in sse(&events).as_bytes().chunks(4) {
            s.push(c, &mut out);
        }
        s.finish(&mut out);
        let args: String = data_lines(&String::from_utf8(out).unwrap())
            .iter()
            .filter_map(|v| {
                v["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect();
        assert_eq!(
            serde_json::from_str::<Value>(&args).unwrap()["pw"],
            r#"pa"ss\word"#
        );
        assert_eq!(s.miss(), 0);
    }

    #[test]
    fn responses_stream_restores_text_and_arguments_and_keeps_sequence() {
        let full = format!("key {PH} home /Users/{FAKE}");
        let args = r#"{"cmd":"cat {{IP_aa00bb11}}"}"#;
        let text = |d: &str| json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 1, "content_index": 0, "delta": d});
        let arg = |d: &str| json!({"type": "response.function_call_arguments.delta", "item_id": "fc_1", "output_index": 2, "delta": d});
        let mut events = vec![
            json!({"type": "response.created", "response": {"id": "resp_1", "output": []}}),
            json!({"type": "response.reasoning_summary_text.delta", "item_id": "rs_1", "output_index": 0, "delta": PH}),
            text("key {{SEC"),
            text(&format!("RET_k3j9x0aa}}}} home /Users/{}", &FAKE[..4])),
            // 最后一段是完整假词，但后面可能还有字母，会被扣住，直到 done 之前补发
            text(&FAKE[4..]),
            json!({"type": "response.output_text.done", "item_id": "msg_1", "output_index": 1, "content_index": 0, "text": full}),
            json!({"type": "response.output_item.done", "output_index": 1, "item": {"type": "message", "id": "msg_1", "content": [{"type": "output_text", "text": full}]}}),
            arg(&args[..14]),
            arg(&args[14..]),
            json!({"type": "response.function_call_arguments.done", "item_id": "fc_1", "output_index": 2, "arguments": args}),
            json!({"type": "response.completed", "response": {"id": "resp_1", "output": [
                {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": PH}], "encrypted_content": PH},
                {"type": "message", "id": "msg_1", "content": [{"type": "output_text", "text": full}]},
                {"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "run", "arguments": args}
            ]}}),
        ];
        for (n, e) in events.iter_mut().enumerate() {
            e["sequence_number"] = n.into();
        }
        let input: String = events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
            .collect();
        let want = format!("key {SECRET} home /Users/{USER}");
        for chunk in [1, 7, 4096] {
            let (out, miss) = run_sse(&input, chunk);
            let vals = data_lines(&out);
            let of = |t: &'static str| vals.iter().filter(move |v| v["type"] == t);
            let deltas: String = of("response.output_text.delta")
                .map(|v| v["delta"].as_str().unwrap())
                .collect();
            assert_eq!(deltas, want, "chunk={chunk}");
            let arg_text: String = of("response.function_call_arguments.delta")
                .map(|v| v["delta"].as_str().unwrap())
                .collect();
            assert_eq!(
                serde_json::from_str::<Value>(&arg_text).unwrap()["cmd"],
                "cat 10.4.5.6"
            );
            assert_eq!(
                of("response.output_text.done").next().unwrap()["text"],
                want
            );
            assert_eq!(
                of("response.output_item.done").next().unwrap()["item"]["content"][0]["text"],
                want
            );
            let done = of("response.completed").next().unwrap();
            assert_eq!(done["response"]["output"][1]["content"][0]["text"], want);
            assert_eq!(
                done["response"]["output"][2]["arguments"],
                r#"{"cmd":"cat 10.4.5.6"}"#
            );
            // 推理内容原样
            assert_eq!(done["response"]["output"][0]["summary"][0]["text"], PH);
            assert_eq!(done["response"]["output"][0]["encrypted_content"], PH);
            assert_eq!(
                of("response.reasoning_summary_text.delta").next().unwrap()["delta"],
                PH
            );
            // 补发的增量带同一个 item_id 和 SSE 事件名，序号连续递增
            let synth = vals.iter().position(|v| v["delta"] == USER).unwrap();
            assert_eq!(vals[synth]["item_id"], "msg_1");
            assert_eq!(vals[synth + 1]["type"], "response.output_text.done");
            assert!(out.contains(&format!(
                "event: response.output_text.delta\ndata: {}",
                vals[synth]
            )));
            let seq: Vec<u64> = vals
                .iter()
                .map(|v| v["sequence_number"].as_u64().unwrap())
                .collect();
            assert_eq!(
                seq,
                (0..vals.len() as u64).collect::<Vec<_>>(),
                "chunk={chunk}"
            );
            assert_eq!(miss, 0);
        }
    }

    #[test]
    fn gemini_stream_merges_tail_into_final_chunk() {
        let events = vec![
            json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"text": "at /Users/qhrv"}]}}]}),
            json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": [{"text": "xkpm"}]}, "finishReason": "STOP"}]}),
        ];
        let (out, _) = run_sse(&sse(&events), 3);
        let text: String = data_lines(&out)
            .iter()
            .filter_map(|v| {
                v["candidates"][0]["content"]["parts"][0]["text"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect();
        assert_eq!(text, format!("at /Users/{USER}"));
    }

    #[test]
    fn unfinished_stream_flushes_tail_at_end() {
        let events = [
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "cut {{SECRET_k3j9"}}),
        ];
        let (out, _) = run_sse(&sse(&events), 4096);
        let text: String = data_lines(&out)
            .iter()
            .filter_map(|v| v["delta"]["text"].as_str().map(str::to_string))
            .collect();
        assert_eq!(text, "cut {{SECRET_k3j9");
    }

    #[test]
    fn thinking_and_unrelated_events_pass_through_byte_exact() {
        let input = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"{{SECRET_k3j9x0aa}}\"}}\n\n: ping\n\nevent: ping\ndata: {\"type\": \"ping\"}\n\n";
        let (out, _) = run_sse(input, 9);
        assert_eq!(out, input);
    }

    #[test]
    fn non_streaming_bodies_are_restored() {
        let r = table();
        let mut miss = 0;
        let anthropic = json!({"type": "message", "content": [
            {"type": "text", "text": format!("use {PH}")},
            {"type": "tool_use", "id": "t", "name": "Bash", "input": {"command": format!("ls /home/{FAKE}")}},
            {"type": "thinking", "thinking": PH, "signature": "c2ln"}
        ]});
        let out: Value = serde_json::from_slice(
            &restore_json(&r, anthropic.to_string().as_bytes(), &mut miss).unwrap(),
        )
        .unwrap();
        assert_eq!(out["content"][0]["text"], format!("use {SECRET}"));
        assert_eq!(
            out["content"][1]["input"]["command"],
            format!("ls /home/{USER}")
        );
        assert_eq!(out["content"][2]["thinking"], PH);

        let openai = json!({"choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": PH,
            "tool_calls": [{"id": "c", "type": "function", "function": {"name": "f", "arguments": format!("{{\"p\":\"{PH}\"}}")}}]}}]});
        let out: Value = serde_json::from_slice(
            &restore_json(&r, openai.to_string().as_bytes(), &mut miss).unwrap(),
        )
        .unwrap();
        assert_eq!(out["choices"][0]["message"]["content"], SECRET);
        let args: Value = serde_json::from_str(
            out["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args["p"], SECRET);

        let responses = json!({"object": "response", "output": [
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": PH}], "encrypted_content": PH},
            {"type": "message", "content": [{"type": "output_text", "text": format!("at /Users/{FAKE}")}]},
            {"type": "function_call", "name": "f", "arguments": format!("{{\"p\":\"{PH}\"}}")}
        ]});
        let out: Value = serde_json::from_slice(
            &restore_json(&r, responses.to_string().as_bytes(), &mut miss).unwrap(),
        )
        .unwrap();
        assert_eq!(out["output"][0]["summary"][0]["text"], PH);
        assert_eq!(out["output"][0]["encrypted_content"], PH);
        assert_eq!(
            out["output"][1]["content"][0]["text"],
            format!("at /Users/{USER}")
        );
        let args: Value =
            serde_json::from_str(out["output"][2]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["p"], SECRET);

        let gemini = json!([
            {"candidates": [{"content": {"parts": [{"text": "a {{IP_aa"}]}}]},
            {"candidates": [{"content": {"parts": [{"text": "00bb11}}"}, {"functionCall": {"name": "f", "args": {"h": PH}}}]}, "finishReason": "STOP"}]}
        ]);
        let out: Value = serde_json::from_slice(
            &restore_json(&r, gemini.to_string().as_bytes(), &mut miss).unwrap(),
        )
        .unwrap();
        assert_eq!(out[0]["candidates"][0]["content"]["parts"][0]["text"], "a ");
        assert_eq!(
            out[1]["candidates"][0]["content"]["parts"][0]["text"],
            "10.4.5.6"
        );
        assert_eq!(
            out[1]["candidates"][0]["content"]["parts"][1]["functionCall"]["args"]["h"],
            SECRET
        );
        assert_eq!(miss, 0);
    }

    #[test]
    fn holdback_only_keeps_possible_prefixes() {
        let r = table();
        assert_eq!(r.hold_from("abc {{SEC", false), 4);
        assert_eq!(r.hold_from("abc {", false), 4);
        assert_eq!(r.hold_from("abc {x", false), 6);
        assert_eq!(r.hold_from("abc qhr", false), 4);
        assert_eq!(r.hold_from("abc hello", false), 9);
        assert_eq!(r.hold_from(r"abc \", true), 4);
        assert_eq!(r.hold_from(r"abc \nqhr", true), 6);
    }
}
