//! Wasm-side OAuth helpers: persistent SHA-256 entropy stream, safe storage keys,
//! form POST helper, and `seed_hash`-bound refreshed credential caching.

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugin::guest::host;

use super::{http, load_json, save_json};
use crate::{header, header_value, str_of};

const ENTROPY_KEY: &str = "oauth-entropy-v1";

/// Advance plugin persistent entropy and return a fresh 32-byte digest (Core Wasm has no `getrandom`).
pub fn next_entropy(initial_seed: &str, label: &str, extra: &str) -> [u8; 32] {
    let mut st = load_json(ENTROPY_KEY);
    let prev = st
        .get("seed")
        .and_then(Value::as_str)
        .unwrap_or(initial_seed);
    let counter = st.get("counter").and_then(Value::as_u64).unwrap_or(0) + 1;
    let material = format!("{prev}\0{counter}\0{label}\0{extra}");
    let digest = crate::sha256_digest(material.as_bytes());
    let next_hex = crate::hex_lower(&digest);
    st = json!({ "seed": next_hex, "counter": counter });
    let _ = save_json(ENTROPY_KEY, &st);
    digest
}

/// Mix response headers (`date`, `x-request-id`, `cf-ray`) and salt into persistent entropy.
pub fn mix_server_entropy(initial_seed: &str, headers: &Value, salt: &str) {
    let date = header_value(headers, "date").unwrap_or_default();
    let req_id = header_value(headers, "x-request-id")
        .or_else(|| header_value(headers, "cf-ray"))
        .unwrap_or_default();
    let _ = next_entropy(
        initial_seed,
        "server-mix",
        &format!("{date}|{req_id}|{salt}"),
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

/// Send an `application/x-www-form-urlencoded` POST request and parse JSON (falling back to text).
pub fn post_form_json(
    url: &str,
    mut extra_headers: Vec<Value>,
    form_body: &str,
    timeout_ms: u32,
) -> Result<(u16, Value, Value), PluginError> {
    let mut headers = vec![
        header("accept", "application/json"),
        header("content-type", "application/x-www-form-urlencoded"),
    ];
    headers.append(&mut extra_headers);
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
