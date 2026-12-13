//! `mcp-hub` 体积紧凑化与 JSON 辅助工具（纯 Rust，`#[inline(never)]` 抑制单态化膨胀）。

use serde_json::{Map, Value};

#[inline(never)]
pub(crate) fn sort_strings_dedup(items: &mut Vec<String>) {
    for i in 1..items.len() {
        let mut j = i;
        while j > 0 && items[j - 1] > items[j] {
            items.swap(j - 1, j);
            j -= 1;
        }
    }
    items.dedup();
}

#[inline(never)]
pub(crate) fn json_put(map: &mut Map<String, Value>, key: &str, val: Value) {
    map.insert(key.to_owned(), val);
}

#[inline(never)]
pub(crate) fn set_field(obj: &mut Value, key: &str, val: Value) {
    if let Some(map) = obj.as_object_mut() {
        map.insert(key.to_owned(), val);
    }
}

#[inline(never)]
pub(crate) fn opt_str_val(val: Option<&str>) -> Value {
    match val {
        Some(s) => Value::String(s.to_owned()),
        None => Value::Null,
    }
}

#[inline(never)]
pub(crate) fn parse_static_json(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or(Value::Null)
}

#[inline(never)]
pub(crate) fn cat2(a: &str, b: &str) -> String {
    let mut s = String::with_capacity(a.len() + b.len());
    s.push_str(a);
    s.push_str(b);
    s
}

#[inline(never)]
pub(crate) fn cat3(a: &str, b: &str, c: &str) -> String {
    let mut s = String::with_capacity(a.len() + b.len() + c.len());
    s.push_str(a);
    s.push_str(b);
    s.push_str(c);
    s
}

#[inline(never)]
pub(crate) fn cat4(a: &str, b: &str, c: &str, d: &str) -> String {
    let mut s = String::with_capacity(a.len() + b.len() + c.len() + d.len());
    s.push_str(a);
    s.push_str(b);
    s.push_str(c);
    s.push_str(d);
    s
}

#[inline(never)]
pub(crate) fn cat5(a: &str, b: &str, c: &str, d: &str, e: &str) -> String {
    let mut s = String::with_capacity(a.len() + b.len() + c.len() + d.len() + e.len());
    s.push_str(a);
    s.push_str(b);
    s.push_str(c);
    s.push_str(d);
    s.push_str(e);
    s
}

#[inline(never)]
pub(crate) fn strs_to_json(items: &[String]) -> Value {
    Value::Array(items.iter().map(|s| Value::String(s.clone())).collect())
}

pub(crate) trait IntoJsonVal {
    fn into_json_val(self) -> Value;
}

impl IntoJsonVal for Value {
    #[inline(always)]
    fn into_json_val(self) -> Value {
        self
    }
}

impl IntoJsonVal for &str {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        Value::String(self.to_owned())
    }
}

impl IntoJsonVal for String {
    #[inline(always)]
    fn into_json_val(self) -> Value {
        Value::String(self)
    }
}

impl IntoJsonVal for &String {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        Value::String(self.clone())
    }
}

impl IntoJsonVal for bool {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        Value::Bool(self)
    }
}

impl IntoJsonVal for usize {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        Value::from(self)
    }
}

impl IntoJsonVal for u32 {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        Value::from(self)
    }
}

impl IntoJsonVal for i32 {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        Value::from(self)
    }
}

impl IntoJsonVal for u64 {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        Value::from(self)
    }
}

impl IntoJsonVal for Option<u64> {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        match self {
            Some(v) => Value::from(v),
            None => Value::Null,
        }
    }
}

impl IntoJsonVal for Option<String> {
    #[inline(never)]
    fn into_json_val(self) -> Value {
        match self {
            Some(v) => Value::String(v),
            None => Value::Null,
        }
    }
}

impl IntoJsonVal for Vec<Value> {
    #[inline(always)]
    fn into_json_val(self) -> Value {
        Value::Array(self)
    }
}

#[inline(never)]
pub(crate) fn u_str(mut n: usize) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let mut buf = [0u8; 20];
    let mut idx = buf.len();
    while n > 0 {
        idx -= 1;
        buf[idx] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    String::from_utf8_lossy(&buf[idx..]).into_owned()
}

macro_rules! jobj {
    ($($k:literal : $e:expr),* $(,)?) => {{
        let mut m = serde_json::Map::new();
        $($crate::json_put(&mut m, $k, $crate::IntoJsonVal::into_json_val($e));)*
        serde_json::Value::Object(m)
    }};
}
