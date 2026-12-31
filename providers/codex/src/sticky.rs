//! ChatGPT Codex 账号隔离粘性会话辅助：`X-Codex-Turn-State` 与 Cloudflare / 负载均衡 Cookie 保持。
//!
//! 按 `codex-rs` 行为利用易失存储 `mem.*` 按账号隔离维护：
//! - `X-Codex-Turn-State`：同轮多步工具调用回传给同一账号，降低高负载 `529`；
//! - Cloudflare / LB Cookie（`__oailb`、`__cflb`、`__cf_bm`、`cf_clearance` 等）：仅保留白名单 Cookie，
//!   绝不跨账号混用或透传客户端自身 Cookie。

use serde_json::{Map, Value};
use zenpie_plugins_kit::{b64_decode, header_value, sha256_hex_prefix};

/// `X-Codex-Turn-State` 易失缓存 TTL（2 小时）。
pub const TURN_STATE_TTL_SECS: u64 = 2 * 3_600;
/// Cookie Jar 默认空闲 TTL（6 小时）。
pub const COOKIE_DEFAULT_TTL_SECS: u64 = 6 * 3_600;
/// Cloudflare `__cf_bm` 缺少显式过期属性时的兜底 TTL（30 分钟，对齐 Cloudflare 语义）。
const CF_BM_DEFAULT_TTL_SECS: u64 = 30 * 60;
/// 单账号最多保留的 `turn_state` 条目数，防止易失存储无限增长。
const MAX_TURN_STATE_ENTRIES: usize = 64;

/// Codex 客户端允许缓存的 Cloudflare / 负载均衡 Cookie 名称白名单（对齐 `codex-rs 0.173`）。
const ALLOWED_COOKIE_NAMES: &[&str] = &[
    "__cf_bm",
    "__cflb",
    "__cfruid",
    "__cfseq",
    "__cfwaitingroom",
    "__oailb",
    "_cfuvid",
    "cf_clearance",
    "cf_ob_info",
    "cf_use_ob",
];

/// 计算按账号隔离的稳定短哈希（组合 pool、key_id 与 ChatGPT `account_id`）。
pub fn account_scope_hash(pool: &str, key_id: &str, account_id: Option<&str>) -> String {
    let aid = account_id.map(str::trim).unwrap_or_default();
    sha256_hex_prefix(&format!("{pool}\0{key_id}\0{aid}"))
}

/// 生成账号隔离的 `X-Codex-Turn-State` 易失存储键。
pub fn turn_state_mem_key(scope: &str) -> String {
    format!("mem.codex.turn_state.{scope}")
}

/// 生成账号隔离的 Cloudflare / LB Cookie Jar 易失存储键。
pub fn cookie_jar_mem_key(scope: &str) -> String {
    format!("mem.codex.cookies.{scope}")
}

/// 判断 Cookie 名称是否在 Codex 允许缓存的 Cloudflare / 负载均衡白名单内。
pub fn is_allowed_codex_cookie(name: &str) -> bool {
    let trimmed = name.trim();
    ALLOWED_COOKIE_NAMES.contains(&trimmed) || trimmed.starts_with("cf_chl_")
}

/// 解析后的单条 `Set-Cookie` 更新指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieUpdate {
    pub name: String,
    /// `None` 表示立即删除（如 `Max-Age=0`）。
    pub value: Option<String>,
    /// 过期时间戳（Unix 秒，0 表示无时钟时长期保留至重启）。
    pub expires_at: u64,
}

/// 遍历 WIT 响应头数组中的全部 `Set-Cookie` 头，提取允许缓存的 Cloudflare / LB Cookie 更新。
pub fn extract_allowed_set_cookies(resp_headers: &Value, now_unix_secs: u64) -> Vec<CookieUpdate> {
    let Some(arr) = resp_headers.as_array() else {
        return Vec::new();
    };
    let mut updates = Vec::new();
    for item in arr {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !name.eq_ignore_ascii_case("set-cookie") {
            continue;
        }
        let Some(raw_b64) = item.get("value").and_then(Value::as_str) else {
            continue;
        };
        let Some(raw_bytes) = b64_decode(raw_b64) else {
            continue;
        };
        let Ok(header_str) = String::from_utf8(raw_bytes) else {
            continue;
        };
        if let Some(upd) = parse_single_set_cookie(&header_str, now_unix_secs) {
            updates.push(upd);
        }
    }
    updates
}

fn parse_http_month(mon: &str) -> Option<u32> {
    match mon {
        s if s.eq_ignore_ascii_case("jan") => Some(1),
        s if s.eq_ignore_ascii_case("feb") => Some(2),
        s if s.eq_ignore_ascii_case("mar") => Some(3),
        s if s.eq_ignore_ascii_case("apr") => Some(4),
        s if s.eq_ignore_ascii_case("may") => Some(5),
        s if s.eq_ignore_ascii_case("jun") => Some(6),
        s if s.eq_ignore_ascii_case("jul") => Some(7),
        s if s.eq_ignore_ascii_case("aug") => Some(8),
        s if s.eq_ignore_ascii_case("sep") => Some(9),
        s if s.eq_ignore_ascii_case("oct") => Some(10),
        s if s.eq_ignore_ascii_case("nov") => Some(11),
        s if s.eq_ignore_ascii_case("dec") => Some(12),
        _ => None,
    }
}

/// 纯整数解析 RFC 7231 / IMF-fixdate HTTP `Expires`（如 `Thu, 31 Dec 2026 19:21:20 GMT`）为 Unix 秒。
fn parse_http_expires(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let after_day = trimmed
        .split_once(',')
        .map_or(trimmed, |(_, rest)| rest.trim());
    let mut parts = after_day.split_whitespace();
    let day_str = parts.next()?;
    let (day, month, year, time_str) = if let Some(m) = parse_http_month(day_str) {
        // 兼容 asctime: `Sun Nov 6 08:49:37 1994`
        let d: u32 = parts.next()?.parse().ok()?;
        let t = parts.next()?;
        let y: i64 = parts.next()?.parse().ok()?;
        (d, m, y, t)
    } else if day_str.contains('-') {
        // 兼容 RFC 850: `Sunday, 06-Nov-94 08:49:37 GMT`
        let mut dm = day_str.split('-');
        let d: u32 = dm.next()?.parse().ok()?;
        let m = parse_http_month(dm.next()?)?;
        let y_raw: i64 = dm.next()?.parse().ok()?;
        let y = if y_raw < 100 { 2000 + y_raw } else { y_raw };
        let t = parts.next()?;
        (d, m, y, t)
    } else {
        // 标准 IMF-fixdate: `31 Dec 2026 19:21:20 GMT`
        let d: u32 = day_str.parse().ok()?;
        let m = parse_http_month(parts.next()?)?;
        let y: i64 = parts.next()?.parse().ok()?;
        let t = parts.next()?;
        (d, m, y, t)
    };
    if !(1..=31).contains(&day) || !(1970..=9999).contains(&year) {
        return None;
    }
    let mut hms = time_str.split(':');
    let hour: u64 = hms.next()?.parse().ok()?;
    let min: u64 = hms.next()?.parse().ok()?;
    let sec: u64 = hms.next()?.parse().ok()?;
    if hms.next().is_some() || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Howard Hinnant `days_from_civil`
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let mp = u64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * mp + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + min * 60 + sec.min(59))
}

fn parse_single_set_cookie(raw: &str, now_unix_secs: u64) -> Option<CookieUpdate> {
    let mut parts = raw.split(';');
    let first = parts.next()?.trim();
    let (cookie_name, cookie_val) = first.split_once('=')?;
    let cookie_name = cookie_name.trim();
    if !is_allowed_codex_cookie(cookie_name) {
        return None;
    }
    let cookie_val = cookie_val.trim();
    let mut max_age: Option<i64> = None;
    let mut expires_epoch: Option<u64> = None;
    for attr in parts {
        let attr = attr.trim();
        if let Some((k, v)) = attr.split_once('=') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("max-age")
                && let Ok(n) = v.trim().parse::<i64>()
            {
                max_age = Some(n);
            } else if key.eq_ignore_ascii_case("expires")
                && let Some(ts) = parse_http_expires(v)
            {
                expires_epoch = Some(ts);
            }
        }
    }
    if max_age.is_some_and(|n| n <= 0) || cookie_val.is_empty() {
        return Some(CookieUpdate {
            name: cookie_name.to_string(),
            value: None,
            expires_at: 0,
        });
    }
    let expires_at = if let Some(n) = max_age.filter(|&n| n > 0) {
        if now_unix_secs > 0 {
            now_unix_secs.saturating_add(n as u64)
        } else {
            0
        }
    } else if let Some(exp) = expires_epoch {
        if now_unix_secs > 0 && exp <= now_unix_secs {
            return Some(CookieUpdate {
                name: cookie_name.to_string(),
                value: None,
                expires_at: 0,
            });
        }
        exp
    } else if now_unix_secs > 0 {
        let fallback_ttl = if cookie_name == "__cf_bm" {
            CF_BM_DEFAULT_TTL_SECS
        } else {
            COOKIE_DEFAULT_TTL_SECS
        };
        now_unix_secs.saturating_add(fallback_ttl)
    } else {
        0
    };
    Some(CookieUpdate {
        name: cookie_name.to_string(),
        value: Some(cookie_val.to_string()),
        expires_at,
    })
}

/// 将新收到的允许 Cookie 合并进账号易失 Cookie Jar，顺带清理已过期条目（直接复用 `serde_json::Map` 有序存储，零额外排序单态化）。
pub fn merge_cookie_jar(existing: &Value, updates: &[CookieUpdate], now_unix_secs: u64) -> Value {
    let mut out = Map::new();
    if let Some(obj) = existing.as_object() {
        for (k, v) in obj {
            if !is_allowed_codex_cookie(k) {
                continue;
            }
            let exp = v.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
            if now_unix_secs > 0 && exp > 0 && exp <= now_unix_secs {
                continue;
            }
            if v.get("value")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    for upd in updates {
        match upd.value.as_deref().filter(|s| !s.is_empty()) {
            Some(val) => {
                let mut item = Map::new();
                item.insert("value".into(), Value::String(val.to_string()));
                item.insert("expires_at".into(), Value::from(upd.expires_at));
                out.insert(upd.name.clone(), Value::Object(item));
            }
            None => {
                out.remove(&upd.name);
            }
        }
    }
    Value::Object(out)
}

/// 从账号易失 Cookie Jar 渲染未过期的 `Cookie` 请求头值（`serde_json::Map` 迭代天然按键升序）。
pub fn render_cookie_header(jar: &Value, now_unix_secs: u64) -> Option<String> {
    let obj = jar.as_object()?;
    let mut out = String::new();
    for (name, entry) in obj {
        if !is_allowed_codex_cookie(name) {
            continue;
        }
        let exp = entry.get("expires_at").and_then(Value::as_u64).unwrap_or(0);
        if now_unix_secs > 0 && exp > 0 && exp <= now_unix_secs {
            continue;
        }
        if let Some(val) = entry
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !out.is_empty() {
                out.push_str("; ");
            }
            out.push_str(name);
            out.push('=');
            out.push_str(val);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn non_empty_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 从请求头（`x-codex-turn-metadata` / `session-id` / `thread-id`）与请求体 `client_metadata` 提取同轮标识 `thread\0turn`。
pub fn extract_turn_key(
    req_headers: &Value,
    req_body: &Value,
    prompt_cache_key: Option<&str>,
) -> Option<String> {
    let cm = req_body.get("client_metadata").and_then(Value::as_object);
    let hdr_meta = header_value(req_headers, "x-codex-turn-metadata")
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let hdr_meta_obj = hdr_meta.as_ref().and_then(Value::as_object);

    let turn = cm
        .and_then(|m| {
            non_empty_str(m.get("turn_id")).or_else(|| non_empty_str(m.get("x-codex-turn-id")))
        })
        .or_else(|| hdr_meta_obj.and_then(|m| non_empty_str(m.get("turn_id"))))
        .map(str::to_string)?;

    let thread = cm
        .and_then(|m| {
            non_empty_str(m.get("thread_id"))
                .or_else(|| non_empty_str(m.get("session_id")))
                .or_else(|| non_empty_str(m.get("conversation_id")))
        })
        .or_else(|| hdr_meta_obj.and_then(|m| non_empty_str(m.get("thread_id"))))
        .map(str::to_string)
        .or_else(|| {
            header_value(req_headers, "session-id")
                .or_else(|| header_value(req_headers, "thread-id"))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            prompt_cache_key
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default();

    Some(format!("{thread}\0{turn}"))
}

fn is_fresh_entry(at: u64, now_unix_secs: u64) -> bool {
    now_unix_secs == 0 || at == 0 || now_unix_secs.saturating_sub(at) <= TURN_STATE_TTL_SECS
}

/// 解析应发送给当前账号的 `X-Codex-Turn-State`：
/// - 若客户端传入了 `x-codex-turn-state`，仅当其确实由本账号签发且未过期时才放行；
/// - 否则按 `turn_key` 查询本账号已记录且未过期的 turn state。
pub fn resolve_turn_state(
    store: &Value,
    client_turn_state: Option<&str>,
    turn_key: Option<&str>,
    now_unix_secs: u64,
) -> Option<String> {
    if let Some(client_state) = client_turn_state.map(str::trim).filter(|s| !s.is_empty())
        && let Some(at) = store
            .get("by_state")
            .and_then(|m| m.get(client_state))
            .and_then(Value::as_u64)
        && is_fresh_entry(at, now_unix_secs)
    {
        return Some(client_state.to_string());
    }
    let key = turn_key.map(str::trim).filter(|s| !s.is_empty())?;
    let entry = store.get("by_turn")?.get(key)?;
    let state = non_empty_str(entry.get("state"))?;
    let at = entry.get("at").and_then(Value::as_u64).unwrap_or(0);
    is_fresh_entry(at, now_unix_secs).then(|| state.to_string())
}

fn trim_oldest_map(map: &mut Map<String, Value>, max_len: usize) {
    while map.len() > max_len {
        let mut oldest_key: Option<String> = None;
        let mut oldest_at = u64::MAX;
        for (k, v) in map.iter() {
            let at = v
                .as_u64()
                .or_else(|| v.get("at").and_then(Value::as_u64))
                .unwrap_or(0);
            if oldest_key.is_none() || at < oldest_at {
                oldest_at = at;
                oldest_key = Some(k.clone());
            }
        }
        if let Some(k) = oldest_key {
            map.remove(&k);
        } else {
            break;
        }
    }
}

/// 将本账号响应头返回的 `X-Codex-Turn-State` 写入易失存储，并按 TTL 与条目上限裁剪。
pub fn record_turn_state(
    existing: &Value,
    turn_key: Option<&str>,
    state: &str,
    now_unix_secs: u64,
) -> Value {
    let state = state.trim();
    let mut by_state = Map::new();
    let mut by_turn = Map::new();

    if let Some(obj) = existing.get("by_state").and_then(Value::as_object) {
        for (k, v) in obj {
            let at = v.as_u64().unwrap_or(0);
            if is_fresh_entry(at, now_unix_secs) {
                by_state.insert(k.clone(), Value::from(at));
            }
        }
    }
    if let Some(obj) = existing.get("by_turn").and_then(Value::as_object) {
        for (k, v) in obj {
            let at = v.get("at").and_then(Value::as_u64).unwrap_or(0);
            if non_empty_str(v.get("state")).is_some() && is_fresh_entry(at, now_unix_secs) {
                by_turn.insert(k.clone(), v.clone());
            }
        }
    }

    if !state.is_empty() {
        by_state.insert(state.to_string(), Value::from(now_unix_secs));
        if let Some(key) = turn_key.map(str::trim).filter(|s| !s.is_empty()) {
            let mut item = Map::new();
            item.insert("state".into(), Value::String(state.to_string()));
            item.insert("at".into(), Value::from(now_unix_secs));
            by_turn.insert(key.to_string(), Value::Object(item));
        }
    }

    trim_oldest_map(&mut by_state, MAX_TURN_STATE_ENTRIES);
    trim_oldest_map(&mut by_turn, MAX_TURN_STATE_ENTRIES);

    let mut root = Map::new();
    root.insert("by_state".into(), Value::Object(by_state));
    root.insert("by_turn".into(), Value::Object(by_turn));
    Value::Object(root)
}
