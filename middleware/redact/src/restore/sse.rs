use std::borrow::Cow;

use serde_json::Value;

use super::{Restore, Stream};

const MAX_SSE_BUFFER: usize = 16 * 1024 * 1024;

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
    let _ = serde_json::to_writer(&mut *out, v);
    out.extend_from_slice(b"\n\n");
}

fn line_ending_len(b: &[u8]) -> usize {
    if b.starts_with(b"\r\n") {
        2
    } else if matches!(b.first(), Some(b'\n' | b'\r')) {
        1
    } else {
        0
    }
}

fn boundary(buf: &[u8]) -> Option<usize> {
    for i in 0..buf.len() {
        let e1 = line_ending_len(&buf[i..]);
        if e1 == 0 {
            continue;
        }
        let next = i + e1;
        if next >= buf.len() {
            break;
        }
        let e2 = line_ending_len(&buf[next..]);
        if e2 == 0 {
            continue;
        }
        if e2 == 1 && buf[next] == b'\r' && next + 1 == buf.len() {
            break;
        }
        return Some(next + e2);
    }
    None
}

fn for_each_sse_line<'a>(mut s: &'a str, mut f: impl FnMut(&'a str)) {
    while !s.is_empty() {
        let b = s.as_bytes();
        let mut end = 0;
        while end < b.len() && b[end] != b'\n' && b[end] != b'\r' {
            end += 1;
        }
        f(&s[..end]);
        if end == b.len() {
            break;
        }
        let skip = if b[end] == b'\r' && b.get(end + 1) == Some(&b'\n') {
            2
        } else {
            1
        };
        s = &s[end + skip..];
    }
}

fn ends_with_sse_separator(out: &[u8]) -> bool {
    out.ends_with(b"\n\n")
        || out.ends_with(b"\r\n\r\n")
        || out.ends_with(b"\r\r")
        || out.ends_with(b"\r\n\n")
        || out.ends_with(b"\n\r\n")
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
        if self.buf.len() > MAX_SSE_BUFFER {
            for (name, v) in self.stream.finish() {
                write_event(out, name, &v);
            }
            out.extend_from_slice(&self.buf);
            self.buf.clear();
        }
    }

    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if !self.buf.is_empty() {
            let msg = std::mem::take(&mut self.buf);
            process_sse_message(&mut self.stream, &msg, out);
        }
        let tail = self.stream.finish();
        if !tail.is_empty() {
            if !out.is_empty() && !ends_with_sse_separator(out) {
                if out.ends_with(b"\r\n") {
                    out.extend_from_slice(b"\r\n");
                } else if out.ends_with(b"\n") {
                    out.push(b'\n');
                } else if out.ends_with(b"\r") {
                    out.push(b'\r');
                } else {
                    out.extend_from_slice(b"\n\n");
                }
            }
            for (name, v) in tail {
                write_event(out, name, &v);
            }
        }
    }
}

fn process_sse_message(stream: &mut Stream<'_>, msg: &[u8], out: &mut Vec<u8>) {
    let Ok(text) = std::str::from_utf8(msg) else {
        out.extend_from_slice(msg);
        return;
    };
    let mut data: Option<Cow<'_, str>> = None;
    for_each_sse_line(text, |line| {
        if let Some(d) = line.strip_prefix("data:") {
            let d = d.strip_prefix(' ').unwrap_or(d);
            match &mut data {
                Some(acc) => {
                    let owned = acc.to_mut();
                    owned.push('\n');
                    owned.push_str(d);
                }
                None => data = Some(Cow::Borrowed(d)),
            }
        }
    });
    let parsed = data
        .as_deref()
        .and_then(|d| serde_json::from_str::<Value>(d).ok())
        .filter(|v| v.is_object() || v.is_array());
    let Some(mut v) = parsed else {
        if data.as_deref().map(str::trim) == Some("[DONE]") {
            for (name, ev) in stream.finish() {
                write_event(out, name, &ev);
            }
        }
        out.extend_from_slice(msg);
        return;
    };
    let mut before = Vec::new();
    let mut changed = false;
    match &mut v {
        Value::Object(_) => {
            let e = stream.event(&mut v);
            before = e.before;
            changed = e.changed;
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                let e = stream.event(item);
                before.extend(e.before);
                changed |= e.changed;
            }
        }
        _ => {}
    }
    for (name, ev) in &before {
        write_event(out, *name, ev);
    }
    if !changed {
        out.extend_from_slice(msg);
        return;
    }
    for_each_sse_line(text, |line| {
        if !line.is_empty() && !line.starts_with("data:") {
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
    });
    out.extend_from_slice(b"data: ");
    let _ = serde_json::to_writer(&mut *out, &v);
    out.extend_from_slice(b"\n\n");
}
