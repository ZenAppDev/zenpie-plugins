use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugin::guest::host;

use crate::net::{cas_pack, cas_unpack};

pub const CAS_MAX_RETRIES: usize = 8;

pub fn read_cas_json(key: &str) -> (u64, Value) {
    let Ok(Some(raw)) = host::storage_read(key) else {
        return (0, Value::Null);
    };
    let (ver, body) = cas_unpack(&raw);
    let parsed = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    (ver, parsed)
}

pub fn cas_write_loop(key: &str, step: &mut dyn FnMut(Value) -> Value) -> Result<(), PluginError> {
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, raw_val) = read_cas_json(key);
        let next = step(raw_val);
        let payload = serde_json::to_vec(&next).unwrap_or_default();
        match host::storage_write(key, &cas_pack(ver, &payload)) {
            Ok(()) => return Ok(()),
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(e) => return Err(e),
        }
    }
    Err(PluginError::internal("存储并发写入冲突次数过多"))
}

pub fn update_cas_json<T, R>(
    key: &str,
    decode: impl Fn(&Value) -> T,
    encode: impl Fn(&T) -> Value,
    mut mutate: impl FnMut(&mut T) -> R,
) -> Result<R, PluginError> {
    let mut out = None;
    cas_write_loop(key, &mut |raw_val| {
        let mut state = decode(&raw_val);
        out = Some(mutate(&mut state));
        encode(&state)
    })?;
    out.ok_or_else(|| PluginError::internal("存储并发写入未执行"))
}
