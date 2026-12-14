//! `mcp-hub` 体积紧凑化与 JSON 辅助工具（纯 Rust，`#[inline(never)]` 抑制单态化膨胀）。

use serde_json::{Map, Value};

#[inline(never)]
pub(crate) fn stable_sort_dyn(len: usize, swap_if_gt: &mut dyn FnMut(usize, usize) -> bool) {
    for i in 1..len {
        let mut j = i;
        while j > 0 && swap_if_gt(j - 1, j) {
            j -= 1;
        }
    }
}

pub(crate) fn stable_sort_by<T>(items: &mut [T], mut is_gt: impl FnMut(&T, &T) -> bool) {
    stable_sort_dyn(items.len(), &mut |a, b| {
        if is_gt(&items[a], &items[b]) {
            items.swap(a, b);
            true
        } else {
            false
        }
    });
}

#[inline(never)]
pub(crate) fn sort_strings_dedup(items: &mut Vec<String>) {
    stable_sort_by(items, |a, b| a > b);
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
pub(crate) fn parse_json_bytes(raw: &[u8]) -> Option<Value> {
    serde_json::from_slice(raw).ok()
}

#[inline(never)]
pub(crate) fn to_json_bytes(val: &Value) -> Vec<u8> {
    serde_json::to_vec(val).unwrap_or_default()
}

#[inline(never)]
pub(crate) fn opt_str_trimmed<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[inline(never)]
pub(crate) fn opt_u64_pos(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64).filter(|&n| n > 0)
}

#[inline(never)]
pub(crate) fn opt_bool(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

#[inline(never)]
pub(crate) fn put_opt_str(obj: &mut Value, key: &str, val: Option<&str>) {
    if let Some(s) = val.map(str::trim).filter(|s| !s.is_empty()) {
        set_field(obj, key, Value::String(s.to_owned()));
    }
}

#[inline(never)]
pub(crate) fn put_opt_u64(obj: &mut Value, key: &str, val: Option<u64>) {
    if let Some(n) = val {
        set_field(obj, key, Value::from(n));
    }
}

#[inline(never)]
pub(crate) fn del_fields(obj: &mut Value, keys: &[&str]) {
    if let Some(map) = obj.as_object_mut() {
        for k in keys {
            map.remove(*k);
        }
    }
}

#[inline(never)]
pub(crate) fn err_code(code: &str, msg: &str) -> zenpie_plugin::PluginError {
    zenpie_plugin::PluginError::new(code, msg)
}

#[inline(never)]
pub(crate) fn err_input(msg: &str) -> zenpie_plugin::PluginError {
    zenpie_plugin::PluginError::invalid_input(msg)
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub(crate) fn err_internal(msg: &str) -> zenpie_plugin::PluginError {
    zenpie_plugin::PluginError::internal(msg)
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
