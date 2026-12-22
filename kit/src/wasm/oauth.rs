//! Wasm-side OAuth helpers: persistent SHA-256 entropy stream, safe storage keys,
//! form POST helper, and `seed_hash`-bound refreshed credential caching.

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugin::guest::host;

use super::{http, load_json, save_json};
use crate::provider::oauth::{
    CasLockEnv, OAuthLockConfig, is_cached_oauth_superseded, is_cached_refresh_token_rotated,
    with_oauth_lock,
};
use crate::{header, header_value, str_of};

const ENTROPY_KEY: &str = "oauth-entropy-v1";
const VOLATILE_ENTROPY_NONCE_KEY: &str = "mem.oauth-entropy-nonce";

fn next_volatile_nonce() -> u64 {
    for _ in 0..16 {
        let (ver, cur) = match host::storage_read(VOLATILE_ENTROPY_NONCE_KEY) {
            Ok(Some(raw)) => {
                let (v, payload) = crate::net::cas_unpack(&raw);
                let n = if payload.len() == 8 {
                    let mut b = [0u8; 8];
                    b.copy_from_slice(payload);
                    u64::from_le_bytes(b)
                } else {
                    0
                };
                (v, n)
            }
            _ => (0, 0),
        };
        let next = cur.wrapping_add(1).max(1);
        let framed = crate::net::cas_pack(ver, &next.to_le_bytes());
        match host::storage_write(VOLATILE_ENTROPY_NONCE_KEY, &framed) {
            Ok(()) => return next,
            Err(e) if e.code == "state-mismatch" => continue,
            Err(_) => return next,
        }
    }
    1
}

pub fn next_entropy(initial_seed: &str, label: &str, extra: &str) -> [u8; 32] {
    next_entropy_at(initial_seed, 0, label, extra)
}

pub fn next_entropy_at(
    initial_seed: &str,
    now_unix_secs: u64,
    label: &str,
    extra: &str,
) -> [u8; 32] {
    let mut st = load_json(ENTROPY_KEY);
    let prev = st
        .get("seed")
        .and_then(Value::as_str)
        .unwrap_or(initial_seed);
    let counter = st.get("counter").and_then(Value::as_u64).unwrap_or(0) + 1;
    let volatile_nonce = next_volatile_nonce();
    let key = crate::sha256_digest(format!("{prev}\0{initial_seed}").as_bytes());
    let ctx = format!("{counter}\0{volatile_nonce}\0{now_unix_secs}\0{label}\0{extra}");
    let out = crate::hmac_sha256(&key, format!("out\0{ctx}").as_bytes());
    let rekey = crate::hmac_sha256(&key, format!("rekey\0{ctx}").as_bytes());
    st = json!({ "seed": crate::hex_lower(&rekey), "counter": counter });
    let _ = save_json(ENTROPY_KEY, &st);
    out
}

pub fn mix_server_entropy(initial_seed: &str, headers: &Value, salt: &str) {
    let date = header_value(headers, "date").unwrap_or_default();
    let req_id = header_value(headers, "x-request-id")
        .or_else(|| header_value(headers, "cf-ray"))
        .unwrap_or_default();
    let etag = header_value(headers, "etag").unwrap_or_default();
    let _ = next_entropy(
        initial_seed,
        "server-mix",
        &format!("{date}|{req_id}|{etag}|{salt}"),
    );
}

/// Safe host storage key for an in-flight OAuth flow (`[a-z0-9-]`, <= 43 bytes regardless of `auth_id`).
pub fn oauth_flow_storage_key(auth_id: &str) -> String {
    format!("oauth-flow-{}", crate::sha256_hex_prefix(auth_id))
}

/// Safe host storage key for cached refreshed tokens bound to `(pool, key_id)`.
pub fn oauth_token_cache_key(pool: &str, key_id: &str) -> String {
    format!(
        "oauth-token-{}",
        crate::sha256_hex_prefix(&format!("{pool}\0{key_id}"))
    )
}

pub fn post_form_json(
    url: &str,
    mut extra_headers: Vec<Value>,
    form_body: &str,
    timeout_ms: u32,
) -> Result<(u16, Value, Value), PluginError> {
    let mut headers = Vec::with_capacity(extra_headers.len() + 2);
    headers.append(&mut extra_headers);
    if !headers.iter().any(|h| {
        h.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case("accept"))
    }) {
        headers.push(header("accept", "application/json"));
    }
    if !headers.iter().any(|h| {
        h.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.eq_ignore_ascii_case("content-type"))
    }) {
        headers.push(header("content-type", "application/x-www-form-urlencoded"));
    }
    let (status, resp_headers, raw) =
        http("POST", url, headers, Some(form_body.as_bytes()), timeout_ms)?;
    let parsed = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
    Ok((status, resp_headers, parsed))
}

/// Load a cached refreshed OAuth JSON object if its `seed_hash` matches the current KeyPool entry.
pub fn load_cached_oauth_json(pool: &str, key_id: &str, expected_seed_hash: &str) -> Option<Value> {
    let cached = load_json(&oauth_token_cache_key(pool, key_id));
    if str_of(&cached, "seed_hash") == expected_seed_hash {
        Some(cached)
    } else {
        None
    }
}

/// Persist refreshed OAuth JSON bound to `seed_hash`.
pub fn save_cached_oauth_json(pool: &str, key_id: &str, seed_hash: &str, mut payload: Value) {
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("seed_hash".into(), json!(seed_hash));
    }
    let _ = save_json(&oauth_token_cache_key(pool, key_id), &payload);
}

/// Delete cached refreshed token and report `unauthorized` when refresh returns `needs-reauth`.
pub fn clear_cached_oauth(pool: &str, key_id: &str) {
    let _ = host::storage_delete(&oauth_token_cache_key(pool, key_id));
}

/// 仅当隔离缓存尚未被更新的 `seed_hash` 覆盖时才删除缓存；若缓存已属于新的 `seed_hash`（如宿主刚写回轮换凭据或用户重新登录），
/// 返回 `false` 且保留缓存，调用方亦不应向 KeyPool 上报 `unauthorized`。
pub fn clear_cached_oauth_if_seed_matches(
    pool: &str,
    key_id: &str,
    expected_seed_hash: &str,
) -> bool {
    let cached = load_json(&oauth_token_cache_key(pool, key_id));
    if is_cached_oauth_superseded(&cached, expected_seed_hash) {
        return false;
    }
    clear_cached_oauth(pool, key_id);
    true
}

/// 若隔离缓存中的 `refresh_token` 已与本次失败的 `failed_refresh_token` 不同（说明另一并发请求已完成轮换），
/// 则返回该更新后的缓存 JSON，避免 `needs-reauth` 路径误删新缓存并错误向 KeyPool 上报 `unauthorized`。
pub fn load_newer_cached_oauth_if_rotated(
    pool: &str,
    key_id: &str,
    seed_hash: &str,
    failed_refresh_token: Option<&str>,
) -> Option<Value> {
    let cached = load_cached_oauth_json(pool, key_id, seed_hash)?;
    if is_cached_refresh_token_rotated(&cached, failed_refresh_token) {
        Some(cached)
    } else {
        None
    }
}

struct HostCasLockEnv;

impl CasLockEnv for HostCasLockEnv {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
        host::storage_read(key)
    }

    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
        host::storage_write(key, data)
    }

    fn sleep_ms(&self, ms: u64) {
        host::sleep_ms(ms);
    }
}

/// 使用宿主 `mem.*` 乐观 CAS 易失锁串行化 `(pool, key_id)` 的 OAuth 令牌刷新。
///
/// 回调参数 `acquired == true` 表示已独占刷新锁；`false` 表示等待锁超时（调用方可最后复核缓存，不得再发起重复刷新）。
pub fn with_oauth_refresh_lock<T>(
    pool: &str,
    key_id: &str,
    now_unix_secs: u64,
    f: impl FnOnce(bool) -> Result<T, PluginError>,
) -> Result<T, PluginError> {
    let env = HostCasLockEnv;
    with_oauth_lock(
        &env,
        pool,
        key_id,
        now_unix_secs,
        &OAuthLockConfig::default(),
        f,
    )
}
