//! Pure OAuth helpers shared by subscription provider plugins (PKCE callback parsing,
//! error extraction, interval clamping, and ASCII token validation).

use serde_json::Value;
use zenpie_plugin::PluginError;

/// Validate a non-empty ASCII graphic token (no whitespace or control characters).
pub fn check_ascii_token(raw: &str, label: &str) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(PluginError::new(
            "unauthorized",
            format!("{label} 无效（不能为空或包含空白或控制字符）"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Extract a non-empty trimmed string from an optional JSON value.
pub fn non_empty_value_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extract a concise human-readable error message from a standard OAuth JSON error payload.
pub fn extract_oauth_error_detail(body: &Value) -> Option<String> {
    let err_desc = non_empty_value_str(body.get("error_description"))
        .or_else(|| non_empty_value_str(body.pointer("/error/message")))
        .or_else(|| non_empty_value_str(body.get("message")))
        .or_else(|| non_empty_value_str(body.get("detail")));
    let err_code = non_empty_value_str(body.get("error"))
        .or_else(|| non_empty_value_str(body.pointer("/error/code")));
    match (err_code, err_desc) {
        (Some(c), Some(d)) if c != d => Some(format!("{d}（{c}）")),
        (Some(c), _) => Some(c),
        (None, Some(d)) => Some(d),
        (None, None) => body
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(160).collect()),
    }
}

/// Parse an OAuth device-flow polling interval (number or numeric string) clamped to `[2, 15]`s.
pub fn parse_interval_secs(v: Option<&Value>, default: u64) -> u64 {
    v.and_then(|raw| {
        raw.as_u64()
            .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    })
    .unwrap_or(default)
    .clamp(2, 15)
}

/// Decode `application/x-www-form-urlencoded` values (`+` -> space, `%XX` -> byte).
pub fn percent_decode_form(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a user-pasted PKCE callback URL, query string, or raw authorization code,
/// validating `state` against `expected_state` when present.
pub fn parse_pkce_callback_input(
    raw_input: &str,
    expected_state: &str,
    provider_label: &str,
) -> Result<String, PluginError> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return Err(PluginError::new(
            "refused",
            "等待浏览器登录完成并粘贴回调链接或授权码",
        ));
    }

    let query_part = if let Some((_, q)) = trimmed.split_once('?') {
        Some(q.split('#').next().unwrap_or(q))
    } else if trimmed.contains("code=") || trimmed.contains("error=") {
        Some(trimmed.split('#').next().unwrap_or(trimmed))
    } else {
        None
    };

    if let Some(query) = query_part {
        let mut code: Option<String> = None;
        let mut state: Option<String> = None;
        let mut oauth_err: Option<String> = None;
        let mut oauth_err_desc: Option<String> = None;
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let decoded = percent_decode_form(v);
            match k {
                "code" if !decoded.trim().is_empty() => code = Some(decoded.trim().to_string()),
                "state" if !decoded.trim().is_empty() => state = Some(decoded.trim().to_string()),
                "error" if !decoded.trim().is_empty() => {
                    oauth_err = Some(decoded.trim().to_string())
                }
                "error_description" if !decoded.trim().is_empty() => {
                    oauth_err_desc = Some(decoded.trim().to_string())
                }
                _ => {}
            }
        }
        if let Some(err) = oauth_err {
            let msg = match oauth_err_desc {
                Some(desc) => format!("{provider_label} 授权被拒绝：{err}（{desc}）"),
                None => format!("{provider_label} 授权被拒绝：{err}"),
            };
            return Err(PluginError::new("needs-reauth", msg));
        }
        if let Some(actual_state) = state
            && !expected_state.is_empty()
            && actual_state != expected_state
        {
            return Err(PluginError::new(
                "state-mismatch",
                "回调链接中的 state 与本次登录会话不匹配，请重新发起登录",
            ));
        }
        return code.ok_or_else(|| {
            PluginError::invalid_input("回调链接中缺少 `code` 参数，请粘贴完整回调地址或授权码")
        });
    }

    if trimmed.chars().any(char::is_whitespace) {
        return Err(PluginError::invalid_input(
            "授权码格式无效（不能包含空白字符）",
        ));
    }
    Ok(trimmed.to_string())
}

/// 易失 CAS 刷新锁的默认租约秒数（覆盖单次 `/oauth/token` 控制面请求超时并留余量）。
pub const OAUTH_LOCK_TTL_SECS: u64 = 30;
/// 等待并发刷新锁的最大毫秒数（略大于单次控制面超时）。
pub const OAUTH_LOCK_MAX_WAIT_MS: u64 = 22_000;
/// 用于跨并发 Wasm 实例分配唯一锁持有者标识的易失 CAS 计数器键。
pub const OAUTH_LOCK_NONCE_KEY: &str = "mem.oauth-lock-nonce";

/// 计算 `(pool, key_id)` 对应的易失 CAS 刷新锁存储键（`mem.oauth-lock-<sha256前32hex>`）。
pub fn oauth_refresh_lock_key(pool: &str, key_id: &str) -> String {
    format!(
        "mem.oauth-lock-{}",
        crate::sha256_hex_prefix(&format!("{pool}\0{key_id}"))
    )
}

/// 从缓存的 OAuth JSON 中提取 `refresh_token`（兼容 `refresh_token`、`refreshToken` 及 `tokens.refresh_token`）。
pub fn extract_cached_refresh_token(cached: &Value) -> Option<String> {
    non_empty_value_str(cached.get("refresh_token"))
        .or_else(|| non_empty_value_str(cached.get("refreshToken")))
        .or_else(|| non_empty_value_str(cached.pointer("/tokens/refresh_token")))
}

/// 判断隔离缓存中的 `refresh_token` 是否已与本次失败的 `failed_refresh_token` 不同（说明已有并发请求完成轮换）。
pub fn is_cached_refresh_token_rotated(cached: &Value, failed_refresh_token: Option<&str>) -> bool {
    let Some(failed) = failed_refresh_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    extract_cached_refresh_token(cached).is_some_and(|cached_rt| cached_rt != failed)
}

/// 判断隔离缓存条目是否已被另一个 `seed_hash` 覆盖（例如宿主已写回轮换凭据或用户重新登录）。
pub fn is_cached_oauth_superseded(cached: &Value, expected_seed_hash: &str) -> bool {
    let Some(cached_seed) = non_empty_value_str(cached.get("seed_hash")) else {
        return false;
    };
    cached_seed != expected_seed_hash
}

/// 乐观 CAS 刷新锁所需的宿主能力抽象（Wasm 端直连 `host::storage_*`/`host::sleep_ms`，原生单测可注入内存实现）。
pub trait CasLockEnv {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError>;
    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError>;
    fn sleep_ms(&self, ms: u64);
}

/// 易失 CAS 刷新锁的超时与退避参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OAuthLockConfig {
    /// 锁租约有效期（秒）；超过后允许其他并发调用接管防死锁。
    pub lease_ttl_secs: u64,
    /// 未抢到锁时的最大等待毫秒数。
    pub max_wait_ms: u64,
    /// 首次自旋退避毫秒数。
    pub initial_backoff_ms: u64,
    /// 自旋退避上限毫秒数。
    pub max_backoff_ms: u64,
}

impl Default for OAuthLockConfig {
    fn default() -> Self {
        Self {
            lease_ttl_secs: OAUTH_LOCK_TTL_SECS,
            max_wait_ms: OAUTH_LOCK_MAX_WAIT_MS,
            initial_backoff_ms: 50,
            max_backoff_ms: 250,
        }
    }
}

/// 已成功持有的易失 CAS 刷新锁租约。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthLockLease {
    pub key: String,
    pub owner: String,
}

#[derive(Debug, Default)]
struct ParsedLockState {
    owner: Option<String>,
    expires_at: Option<u64>,
}

fn parse_lock_payload(payload: &[u8]) -> ParsedLockState {
    let Ok(val) = serde_json::from_slice::<Value>(payload) else {
        return ParsedLockState::default();
    };
    ParsedLockState {
        owner: non_empty_value_str(val.get("owner")),
        expires_at: val
            .get("expires_at")
            .and_then(Value::as_u64)
            .filter(|&t| t > 0),
    }
}

fn next_lock_owner(env: &impl CasLockEnv, key: &str, now_unix_secs: u64) -> String {
    for _ in 0..32 {
        let (ver, cur) = match env.read(OAUTH_LOCK_NONCE_KEY) {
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
        match env.write(OAUTH_LOCK_NONCE_KEY, &framed) {
            Ok(()) => return format!("o{next}"),
            Err(e) if e.code == "state-mismatch" => continue,
            Err(_) => break,
        }
    }
    format!(
        "f{}-{}",
        now_unix_secs,
        crate::sha256_hex_prefix(&format!("{key}\0{now_unix_secs}"))
    )
}

fn try_acquire_lock_once(
    env: &impl CasLockEnv,
    key: &str,
    owner: &str,
    effective_now: u64,
    waited_ms: u64,
    lease_ttl_secs: u64,
) -> Result<bool, PluginError> {
    let (ver, state) = match env.read(key)? {
        Some(raw) => {
            let (v, payload) = crate::net::cas_unpack(&raw);
            (v, parse_lock_payload(payload))
        }
        None => (0, ParsedLockState::default()),
    };

    if state.owner.is_some() {
        let expired = match state.expires_at {
            Some(exp) if effective_now > 0 => effective_now >= exp,
            _ => waited_ms >= lease_ttl_secs.saturating_mul(1000),
        };
        if !expired {
            return Ok(false);
        }
    }

    let expires_at = (effective_now > 0).then(|| effective_now.saturating_add(lease_ttl_secs));
    let payload = serde_json::to_vec(&serde_json::json!({
        "owner": owner,
        "expires_at": expires_at,
    }))
    .unwrap_or_default();
    let framed = crate::net::cas_pack(ver, &payload);
    match env.write(key, &framed) {
        Ok(()) => Ok(true),
        Err(e) if e.code == "state-mismatch" => Ok(false),
        Err(e) => Err(e),
    }
}

/// 尝试获取 `(pool, key_id)` 的易失 CAS 刷新锁；若在 `max_wait_ms` 内始终被其他未过期持有者占用，返回 `Ok(None)`。
pub fn acquire_oauth_lock(
    env: &impl CasLockEnv,
    pool: &str,
    key_id: &str,
    now_unix_secs: u64,
    cfg: &OAuthLockConfig,
) -> Result<Option<OAuthLockLease>, PluginError> {
    let key = oauth_refresh_lock_key(pool, key_id);
    let owner = next_lock_owner(env, &key, now_unix_secs);
    let mut waited_ms: u64 = 0;
    let mut backoff_ms = cfg.initial_backoff_ms.max(1);
    let max_backoff_ms = cfg.max_backoff_ms.max(backoff_ms);

    loop {
        let effective_now = if now_unix_secs > 0 {
            now_unix_secs.saturating_add(waited_ms / 1000)
        } else {
            0
        };
        if try_acquire_lock_once(
            env,
            &key,
            &owner,
            effective_now,
            waited_ms,
            cfg.lease_ttl_secs,
        )? {
            return Ok(Some(OAuthLockLease { key, owner }));
        }
        if waited_ms >= cfg.max_wait_ms {
            return Ok(None);
        }
        let step = backoff_ms
            .min(cfg.max_wait_ms.saturating_sub(waited_ms))
            .max(1);
        env.sleep_ms(step);
        waited_ms = waited_ms.saturating_add(step);
        backoff_ms = backoff_ms.saturating_add(50).min(max_backoff_ms);
    }
}

/// 释放已持有的易失 CAS 刷新锁（仅当锁仍归当前 `owner` 时才以 CAS 清空，避免误删接管者的新租约）。
pub fn release_oauth_lock(env: &impl CasLockEnv, lease: &OAuthLockLease) {
    for _ in 0..4 {
        let Ok(Some(raw)) = env.read(&lease.key) else {
            return;
        };
        let (ver, payload) = crate::net::cas_unpack(&raw);
        let state = parse_lock_payload(payload);
        if state.owner.as_deref() != Some(lease.owner.as_str()) {
            return;
        }
        let framed = crate::net::cas_pack(ver, b"{}");
        match env.write(&lease.key, &framed) {
            Ok(()) => return,
            Err(e) if e.code == "state-mismatch" => continue,
            Err(_) => return,
        }
    }
}

struct LeaseGuard<'a, E: CasLockEnv> {
    env: &'a E,
    lease: Option<OAuthLockLease>,
}

impl<E: CasLockEnv> Drop for LeaseGuard<'_, E> {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            release_oauth_lock(self.env, &lease);
        }
    }
}

/// 在易失 CAS 刷新锁保护下执行回调 `f(acquired)`：
/// - `acquired == true`：当前调用独占刷新锁，退出作用域时自动按 owner 校验安全释放；
/// - `acquired == false`：等待锁超时，回调可做最后一次缓存复核但不得再发起重复刷新请求。
pub fn with_oauth_lock<E, T>(
    env: &E,
    pool: &str,
    key_id: &str,
    now_unix_secs: u64,
    cfg: &OAuthLockConfig,
    f: impl FnOnce(bool) -> Result<T, PluginError>,
) -> Result<T, PluginError>
where
    E: CasLockEnv,
{
    let lease = acquire_oauth_lock(env, pool, key_id, now_unix_secs, cfg)?;
    let acquired = lease.is_some();
    let _guard = LeaseGuard { env, lease };
    f(acquired)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;

    #[derive(Default)]
    struct Entry {
        version: u64,
        cas_framed: bool,
        payload: Vec<u8>,
    }

    type SleepHook = Box<dyn FnMut(u64, &mut BTreeMap<String, Entry>)>;

    struct MockCasEnv {
        entries: RefCell<BTreeMap<String, Entry>>,
        slept_ms: RefCell<u64>,
        on_sleep: RefCell<Option<SleepHook>>,
    }

    impl MockCasEnv {
        fn new() -> Self {
            Self {
                entries: RefCell::new(BTreeMap::new()),
                slept_ms: RefCell::new(0),
                on_sleep: RefCell::new(None),
            }
        }

        fn with_on_sleep(f: impl FnMut(u64, &mut BTreeMap<String, Entry>) + 'static) -> Self {
            let env = Self::new();
            *env.on_sleep.borrow_mut() = Some(Box::new(f));
            env
        }
    }

    impl CasLockEnv for MockCasEnv {
        fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError> {
            let map = self.entries.borrow();
            let Some(e) = map.get(key) else {
                return Ok(None);
            };
            if e.cas_framed {
                Ok(Some(crate::net::cas_pack(e.version, &e.payload)))
            } else {
                Ok(Some(e.payload.clone()))
            }
        }

        fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError> {
            let (expected, cas_framed, payload) =
                if data.len() >= 16 && &data[..8] == crate::net::CAS_MAGIC {
                    let (v, p) = crate::net::cas_unpack(data);
                    (Some(v), true, p)
                } else {
                    (None, false, data)
                };
            let mut map = self.entries.borrow_mut();
            let actual = map.get(key).map_or(0, |e| e.version);
            if let Some(exp) = expected
                && actual != exp
            {
                return Err(PluginError::new("state-mismatch", "CAS 版本冲突"));
            }
            let next_ver = actual.wrapping_add(1).max(1);
            map.insert(
                key.to_string(),
                Entry {
                    version: next_ver,
                    cas_framed,
                    payload: payload.to_vec(),
                },
            );
            Ok(())
        }

        fn sleep_ms(&self, ms: u64) {
            *self.slept_ms.borrow_mut() += ms;
            let total = *self.slept_ms.borrow();
            if let Some(cb) = self.on_sleep.borrow_mut().as_mut() {
                cb(total, &mut self.entries.borrow_mut());
            }
        }
    }

    #[test]
    fn cas_lock_acquire_wait_and_release() {
        let env = MockCasEnv::new();
        let cfg = OAuthLockConfig {
            lease_ttl_secs: 30,
            max_wait_ms: 200,
            initial_backoff_ms: 50,
            max_backoff_ms: 100,
        };
        let lease1 = acquire_oauth_lock(&env, "codex", "1", 1000, &cfg)
            .expect("acquire 1")
            .expect("lease 1");
        // 锁未释放且未过期时，第二个调用应等待超时返回 None
        let lease2 = acquire_oauth_lock(&env, "codex", "1", 1005, &cfg).expect("acquire 2");
        assert!(lease2.is_none());
        assert_eq!(*env.slept_ms.borrow(), 200);

        // 释放后立即可重新获取
        release_oauth_lock(&env, &lease1);
        let lease3 = acquire_oauth_lock(&env, "codex", "1", 1006, &cfg)
            .expect("acquire 3")
            .expect("lease 3");
        assert_ne!(lease3.owner, lease1.owner);
        release_oauth_lock(&env, &lease3);
    }

    #[test]
    fn cas_lock_expired_lease_takeover_and_stale_release_ignored() {
        let env = MockCasEnv::new();
        let cfg = OAuthLockConfig {
            lease_ttl_secs: 30,
            max_wait_ms: 100,
            initial_backoff_ms: 20,
            max_backoff_ms: 50,
        };
        let stale_lease = acquire_oauth_lock(&env, "codex", "1", 1000, &cfg)
            .expect("acquire 1")
            .expect("lease 1");
        // 30 秒租约到期后，新调用可直接接管
        let active_lease = acquire_oauth_lock(&env, "codex", "1", 1030, &cfg)
            .expect("takeover")
            .expect("lease 2");
        assert_ne!(active_lease.owner, stale_lease.owner);

        // 旧持有者延迟释放时，不得误删新持有者的锁
        release_oauth_lock(&env, &stale_lease);
        let contested = acquire_oauth_lock(&env, "codex", "1", 1031, &cfg).expect("contested");
        assert!(contested.is_none(), "旧持有者释放不应破坏当前持有者的租约");

        release_oauth_lock(&env, &active_lease);
    }

    #[test]
    fn cas_lock_wakes_when_holder_releases_during_sleep() {
        let key = oauth_refresh_lock_key("codex", "1");
        let key_clone = key.clone();
        let env = MockCasEnv::with_on_sleep(move |total_ms, map| {
            if total_ms >= 50
                && let Some(e) = map.get_mut(&key_clone)
            {
                e.version += 1;
                e.payload = b"{}".to_vec();
            }
        });
        let cfg = OAuthLockConfig {
            lease_ttl_secs: 30,
            max_wait_ms: 500,
            initial_backoff_ms: 50,
            max_backoff_ms: 100,
        };
        let holder = acquire_oauth_lock(&env, "codex", "1", 2000, &cfg)
            .expect("holder")
            .expect("lease");
        assert!(!holder.owner.is_empty());

        let got = with_oauth_lock(&env, "codex", "1", 2001, &cfg, Ok).expect("with lock");
        assert!(got);
        assert_eq!(*env.slept_ms.borrow(), 50);
    }

    #[test]
    fn rotated_refresh_token_detection_covers_all_field_shapes() {
        assert!(is_cached_refresh_token_rotated(
            &json!({"refresh_token": "rt_new"}),
            Some("rt_old")
        ));
        assert!(!is_cached_refresh_token_rotated(
            &json!({"refresh_token": "rt_old"}),
            Some("rt_old")
        ));
        assert!(is_cached_refresh_token_rotated(
            &json!({"refreshToken": "rt_new"}),
            Some("rt_old")
        ));
        assert!(is_cached_refresh_token_rotated(
            &json!({"tokens": {"refresh_token": "rt_new"}}),
            Some("rt_old")
        ));
        assert!(!is_cached_refresh_token_rotated(
            &json!({"refresh_token": "rt_new"}),
            None
        ));
    }

    #[test]
    fn superseded_seed_hash_detection() {
        assert!(is_cached_oauth_superseded(
            &json!({"seed_hash": "hash_new", "refresh_token": "rt_2"}),
            "hash_old"
        ));
        assert!(!is_cached_oauth_superseded(
            &json!({"seed_hash": "hash_old", "refresh_token": "rt_1"}),
            "hash_old"
        ));
        assert!(!is_cached_oauth_superseded(&Value::Null, "hash_old"));
        assert!(!is_cached_oauth_superseded(&json!({}), "hash_old"));
    }
}
