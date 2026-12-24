use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::net::{cas_pack, cas_unpack};
use zenpie_plugins_kit::wasm::settings;
use zenpie_plugins_kit::{action_call, header, header_value, str_of, without_headers};

use crate::{
    FieldCache, Key, PLUGIN_ID, Protocol, RedactStats, ReplacedItem, ReplacementRecord, Restore,
    Settings, Sse, backfill_request_time, build_combined_restore_map, crypto, decode_history,
    describe_with_history, dry_run_text, encode_history, extract_time_label, history,
    merge_history, open_meta, redact_body, reject_invalid_pattern, request_meta,
    restore_json_with_counts,
};

const KEY_STORE: &str = "hmac-key";
const USERS_STORE: &str = "usernames.json";
const HISTORY_STORE: &str = "history.bin";
const GEN_STORE: &str = "mem.redact.gen";
const SEED_STORE: &str = "mem.redact.seed";
const CHUNK: usize = 16 * 1024;
const CAS_MAX_RETRIES: usize = 8;
const RECENT_MAX: usize = 32;
const RECENT_MAX_BYTES: usize = 4 * 1024 * 1024;
const RECENT_TTL_MS: u64 = 30 * 60 * 1000;
const MAX_RESPONSE_BUFFER: usize = 16 * 1024 * 1024;
const SSE_PREFIXES: &[&[u8]] = &[b"data:", b"event:", b":", b"id:", b"retry:"];

struct RecentEntry {
    request_id: String,
    scope: String,
    recorded_ms: Option<u64>,
    bytes: usize,
    map: BTreeMap<String, String>,
}

impl RecentEntry {
    fn measure(request_id: &str, scope: &str, map: &BTreeMap<String, String>) -> usize {
        64 + request_id.len()
            + scope.len()
            + map
                .iter()
                .map(|(k, v)| k.len() + v.len() + 48)
                .sum::<usize>()
    }
}

thread_local! {
    static KEY: Cell<Option<Key>> = const { Cell::new(None) };
    static LOCAL_GEN: Cell<u64> = const { Cell::new(0) };
    static RECENT_BYTES: Cell<usize> = const { Cell::new(0) };
    static RECENT: RefCell<VecDeque<RecentEntry>> = const { RefCell::new(VecDeque::new()) };
    static CACHE: RefCell<FieldCache> = RefCell::new(FieldCache::default());
    static STATS: Cell<RedactStats> = const { Cell::new(RedactStats::new()) };
    static CACHED_SETTINGS: RefCell<Option<(Value, Rc<Settings>)>> = const { RefCell::new(None) };
    static CACHED_HISTORY: RefCell<Option<(Vec<u8>, Vec<ReplacementRecord>)>> =
        const { RefCell::new(None) };
    static CACHED_USERS: RefCell<Option<(Vec<u8>, Vec<String>)>> =
        const { RefCell::new(None) };
}

fn current_settings() -> Rc<Settings> {
    let raw = settings("default");
    CACHED_SETTINGS.with_borrow_mut(|slot| {
        if let Some((prev_raw, parsed)) = slot.as_ref()
            && *prev_raw == raw
        {
            return Rc::clone(parsed);
        }
        let parsed = Rc::new(Settings::parse(&raw));
        *slot = Some((raw, Rc::clone(&parsed)));
        parsed
    })
}

fn read_u64_cas(key: &str) -> (u64, u64) {
    let Ok(Some(raw)) = host::storage_read(key) else {
        return (0, 0);
    };
    let (ver, body) = cas_unpack(&raw);
    let val = body.try_into().map(u64::from_le_bytes).unwrap_or(0);
    (ver, val)
}

fn increment_u64_cas(key: &str) -> u64 {
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, cur) = read_u64_cas(key);
        let next = cur.wrapping_add(1).max(1);
        match host::storage_write(key, &cas_pack(ver, &next.to_le_bytes())) {
            Ok(()) => return next,
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(_) => return next,
        }
    }
    read_u64_cas(key).1
}

fn sync_generation() {
    let (_, generation) = read_u64_cas(GEN_STORE);
    if generation != LOCAL_GEN.get() {
        LOCAL_GEN.set(generation);
        RECENT.with_borrow_mut(VecDeque::clear);
        RECENT_BYTES.set(0);
        CACHED_HISTORY.with_borrow_mut(|slot| *slot = None);
        STATS.set(RedactStats::new());
    }
}

fn load_key() -> Result<Option<Key>, PluginError> {
    if let Some(k) = KEY.get() {
        return Ok(Some(k));
    }
    let Some(bytes) = host::storage_read(KEY_STORE)? else {
        return Ok(None);
    };
    let (_, payload) = cas_unpack(&bytes);
    let k: Key = payload
        .try_into()
        .map_err(|_| PluginError::internal("插件存储里的密钥长度不对"))?;
    KEY.set(Some(k));
    Ok(Some(k))
}

fn persist_key_cas(candidate: Key) -> Result<Key, PluginError> {
    match host::storage_write(KEY_STORE, &cas_pack(0, &candidate)) {
        Ok(()) => {
            KEY.set(Some(candidate));
            Ok(candidate)
        }
        Err(e) if e.code == "state-mismatch" => {
            KEY.set(None);
            load_key()?.ok_or_else(|| PluginError::internal("并发写入主密钥后未能读取胜出密钥"))
        }
        Err(e) => Err(e),
    }
}

fn parse_ctx_ms(ctx: &Value) -> Option<u64> {
    ctx.get("timestamp_ms")
        .or_else(|| ctx.get("started_at_ms"))
        .or_else(|| ctx.get("now_ms"))
        .and_then(Value::as_u64)
}

fn prune_recent(now_ms: Option<u64>) {
    let Some(now) = now_ms else {
        return;
    };
    RECENT.with_borrow_mut(|q| {
        let mut total = RECENT_BYTES.get();
        q.retain(|entry| {
            let expired = entry
                .recorded_ms
                .is_some_and(|ts| now.saturating_sub(ts) > RECENT_TTL_MS);
            if expired {
                total = total.saturating_sub(entry.bytes);
            }
            !expired
        });
        RECENT_BYTES.set(total);
    });
}

fn remember(request_id: &str, scope: &str, now_ms: Option<u64>, map: BTreeMap<String, String>) {
    let bytes = RecentEntry::measure(request_id, scope, &map);
    if bytes > RECENT_MAX_BYTES {
        return;
    }
    prune_recent(now_ms);
    RECENT.with_borrow_mut(|q| {
        let mut total = RECENT_BYTES.get();
        if let Some(pos) = q.iter().position(|e| e.request_id == request_id)
            && let Some(old) = q.remove(pos)
        {
            total = total.saturating_sub(old.bytes);
        }
        while q.len() >= RECENT_MAX || total.saturating_add(bytes) > RECENT_MAX_BYTES {
            let Some(old) = q.pop_front() else {
                break;
            };
            total = total.saturating_sub(old.bytes);
        }
        total = total.saturating_add(bytes);
        q.push_back(RecentEntry {
            request_id: request_id.to_string(),
            scope: scope.to_string(),
            recorded_ms: now_ms,
            bytes,
            map,
        });
        RECENT_BYTES.set(total);
    });
}

fn recall(request_id: &str) -> Option<BTreeMap<String, String>> {
    RECENT.with_borrow(|q| {
        q.iter()
            .rev()
            .find(|e| e.request_id == request_id)
            .map(|e| e.map.clone())
    })
}

fn read_users_cas() -> (u64, Vec<String>) {
    let Ok(Some(raw)) = host::storage_read(USERS_STORE) else {
        CACHED_USERS.with_borrow_mut(|slot| *slot = None);
        return (0, Vec::new());
    };
    CACHED_USERS.with_borrow_mut(|slot| {
        let (ver, body) = cas_unpack(&raw);
        if let Some((prev_body, cached)) = slot.as_ref()
            && prev_body.as_slice() == body
        {
            return (ver, cached.clone());
        }
        let users = serde_json::from_slice::<Vec<String>>(body).unwrap_or_default();
        *slot = Some((body.to_vec(), users.clone()));
        (ver, users)
    })
}

fn known_users() -> Vec<String> {
    read_users_cas().1
}

fn merge_users_cas(learned: &[String]) -> Result<(), PluginError> {
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, mut stored) = read_users_cas();
        let before_len = stored.len();
        for u in learned {
            if !stored.iter().any(|existing| existing == u) {
                stored.push(u.clone());
            }
        }
        if stored.len() == before_len {
            return Ok(());
        }
        let drop = stored.len().saturating_sub(crate::redact::MAX_KNOWN_USERS);
        stored.drain(..drop);
        let payload = serde_json::to_vec(&stored).unwrap_or_default();
        let packed = cas_pack(ver, &payload);
        match host::storage_write(USERS_STORE, &packed) {
            Ok(()) => {
                CACHED_USERS.with_borrow_mut(|slot| *slot = Some((payload, stored)));
                return Ok(());
            }
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_history_cas(key: &Key) -> (u64, Vec<ReplacementRecord>) {
    let Ok(Some(raw)) = host::storage_read(HISTORY_STORE) else {
        CACHED_HISTORY.with_borrow_mut(|slot| *slot = None);
        return (0, Vec::new());
    };
    CACHED_HISTORY.with_borrow_mut(|slot| {
        let (ver, body) = cas_unpack(&raw);
        if let Some((prev_body, cached)) = slot.as_ref()
            && prev_body.as_slice() == body
        {
            return (ver, cached.clone());
        }
        let decoded = decode_history(key, body);
        *slot = Some((body.to_vec(), decoded.clone()));
        (ver, decoded)
    })
}

fn load_history() -> Vec<ReplacementRecord> {
    sync_generation();
    let Ok(Some(key)) = load_key() else {
        return Vec::new();
    };
    read_history_cas(&key).1
}

fn merge_history_cas(
    key: &Key,
    incoming: &[ReplacedItem],
    request_id: &str,
    scope: &str,
    time_label: Option<&str>,
) -> Result<(), PluginError> {
    if incoming.is_empty() {
        return Ok(());
    }
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, mut stored) = read_history_cas(key);
        merge_history(&mut stored, incoming, request_id, scope, time_label);
        let sealed = encode_history(key, &stored);
        let packed = cas_pack(ver, &sealed);
        match host::storage_write(HISTORY_STORE, &packed) {
            Ok(()) => {
                CACHED_HISTORY.with_borrow_mut(|slot| *slot = Some((sealed, stored)));
                return Ok(());
            }
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn backfill_history_time_cas(
    key: &Key,
    request_id: &str,
    time_label: &str,
) -> Vec<ReplacementRecord> {
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, mut stored) = read_history_cas(key);
        if !backfill_request_time(&mut stored, request_id, time_label) {
            return stored;
        }
        let sealed = encode_history(key, &stored);
        match host::storage_write(HISTORY_STORE, &cas_pack(ver, &sealed)) {
            Ok(()) => {
                CACHED_HISTORY.with_borrow_mut(|slot| *slot = Some((sealed, stored.clone())));
                return stored;
            }
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(_) => return stored,
        }
    }
    read_history_cas(key).1
}

fn pass() -> Value {
    json!({"req": null, "short-circuit": null, "meta": null})
}

pub fn on_request(args: Value) -> Option<Value> {
    result((|| {
        sync_generation();
        let (ctx, req) = (&args["ctx"], &args["req"]);
        if str_of(ctx, "surface") != "inference" {
            return Ok(pass());
        }
        let proto = ctx
            .get("protocol")
            .and_then(Value::as_str)
            .and_then(Protocol::parse)
            .or_else(|| Protocol::of(str_of(req, "url")));
        let (Some(proto), Some(handle)) = (proto, req["body"].as_u64()) else {
            return Ok(pass());
        };
        let request_id = str_of(ctx, "request_id");
        let scope = str_of(ctx, "agent_id");
        let now_ms = parse_ctx_ms(ctx);
        let cfg = current_settings();
        if let Some(e) = cfg.pattern_error() {
            host::log(
                3,
                &format!(
                    "request_id={request_id} custom_patterns 第 {} 条无效，请求已拒绝",
                    e.index
                ),
            );
            let (status, body) = reject_invalid_pattern(&e);
            let body = host::body_from_bytes(body.to_string().as_bytes());
            return Ok(json!({
                "req": null,
                "short-circuit": {
                    "status": status,
                    "headers": [header("content-type", "application/json")],
                    "body": body,
                },
                "meta": null,
            }));
        }
        if !cfg.any_enabled() {
            return Ok(pass());
        }
        let raw = host::body_read_all(handle as u32)?;
        let existing_key = load_key()?;
        let mut key = match existing_key {
            Some(k) => k,
            None => {
                let seed = increment_u64_cas(SEED_STORE).to_le_bytes();
                let ctx_bytes = serde_json::to_vec(ctx).unwrap_or_default();
                let cfg_material = cfg.fingerprint_material();
                crypto::derive_master_from_parts(&[
                    request_id.as_bytes(),
                    &raw,
                    &ctx_bytes,
                    cfg_material.as_bytes(),
                    &seed,
                ])
            }
        };
        let mut users = if cfg.on(crate::Kind::Username) {
            known_users()
        } else {
            Vec::new()
        };
        let before = users.clone();
        let out = CACHE.with_borrow_mut(|c| redact_body(proto, &raw, &key, &cfg, &mut users, c));
        if users != before {
            merge_users_cas(&users)?;
        }
        let Some(mut r) = out else {
            return Ok(pass());
        };
        if existing_key.is_none() {
            let winner = persist_key_cas(key)?;
            if winner != key {
                key = winner;
                let mut rerun_users = users.clone();
                let Some(rerun) = CACHE
                    .with_borrow_mut(|c| redact_body(proto, &raw, &key, &cfg, &mut rerun_users, c))
                else {
                    return Ok(pass());
                };
                r = rerun;
            }
        }
        let mut st = STATS.get();
        st.record(&r.counts);
        STATS.set(st);

        let time_label = extract_time_label(ctx, &req["headers"]);
        let _ = merge_history_cas(&key, &r.items, request_id, scope, time_label.as_deref());
        let (log_msg, event) = history::build_redact_summary(request_id, &r);
        host::log(2, &log_msg);
        host::emit("default", &event);

        let (meta, sealed) = request_meta(&key, request_id, &r);
        if !sealed {
            remember(request_id, scope, now_ms, r.map);
        }
        let body = host::body_from_bytes(&r.body);
        Ok(json!({
            "req": {"method": req["method"], "url": req["url"], "body": body},
            "short-circuit": null,
            "meta": meta,
        }))
    })())
}

fn is_explicitly_binary_content_type(ctype: &str) -> bool {
    let main = ctype.split(';').next().unwrap_or_default().trim();
    matches!(
        main.split('/').next().unwrap_or_default(),
        "image" | "audio" | "video" | "font"
    ) || matches!(
        main,
        "application/pdf" | "application/zip" | "application/gzip" | "application/wasm"
    )
}

fn looks_like_sse(trimmed: &[u8]) -> bool {
    SSE_PREFIXES.iter().any(|p| trimmed.starts_with(p))
}

fn could_be_sse(trimmed: &[u8]) -> bool {
    trimmed.is_empty() || SSE_PREFIXES.iter().any(|p| p.starts_with(trimmed))
}

fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

pub fn on_response(args: Value) -> Option<Value> {
    let (ctx, resp) = (&args["ctx"], &args["resp"]);
    let passthrough = || result(Ok(resp.clone()));
    if str_of(ctx, "surface") != "inference" {
        return passthrough();
    }
    let status = resp["status"].as_u64().unwrap_or(0);
    if !(200..300).contains(&status) {
        return passthrough();
    }
    let meta = &ctx["middleware_meta"][PLUGIN_ID];
    if meta.is_null()
        && let Some(proto_val) = ctx.get("protocol")
    {
        match proto_val.as_str() {
            Some(p) if Protocol::parse(p).is_some() => {}
            _ => return passthrough(),
        }
    }
    let headers = &resp["headers"];
    let ctype = header_value(headers, "content-type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let encoded = header_value(headers, "content-encoding")
        .map(|e| e.trim().to_ascii_lowercase())
        .is_some_and(|e| !e.is_empty() && e != "identity");
    if encoded || is_explicitly_binary_content_type(&ctype) {
        return passthrough();
    }

    sync_generation();
    let request_id = str_of(ctx, "request_id");
    let scope = str_of(ctx, "agent_id");
    let now_ms = parse_ctx_ms(ctx);
    prune_recent(now_ms);
    let key = load_key().ok().flatten();
    let history_records = match (
        !meta.is_null(),
        key.as_ref(),
        extract_time_label(ctx, headers),
    ) {
        (true, Some(k), Some(ts)) => backfill_history_time_cas(k, request_id, &ts),
        (_, Some(k), _) => read_history_cas(k).1,
        _ => Vec::new(),
    };

    let current_map = (!meta.is_null())
        .then(|| {
            key.as_ref()
                .and_then(|k| open_meta(k, request_id, meta))
                .or_else(|| recall(request_id))
        })
        .flatten();
    let combined = RECENT.with_borrow(|q| {
        let refs: Vec<(&str, &BTreeMap<String, String>)> =
            q.iter().map(|e| (e.scope.as_str(), &e.map)).collect();
        build_combined_restore_map(&history_records, &refs, scope, current_map)
    });
    if combined.is_empty() {
        if !meta.is_null() {
            host::log(
                3,
                &format!("request_id={request_id} 取不到本次请求的还原映射，响应原样透传"),
            );
        }
        return passthrough();
    }

    let explicit_sse = ctype.contains("text/event-stream");
    let expect_json = ctype.contains("json");
    let r = Restore::new(combined);
    let upstream = resp["body"].as_u64().unwrap_or(0) as u32;
    let (reader, writer) = host::body_new_pipe();
    host::early_return(&json!({"ok": {
        "status": status,
        "headers": without_headers(headers, &["content-length"]),
        "body": reader,
    }}));
    let outcome = pump_response(&r, explicit_sse, expect_json, upstream, writer);
    host::body_drop(upstream);
    match outcome {
        Ok((restored, miss)) => {
            if restored > 0 || miss > 0 {
                host::emit(
                    "default",
                    &history::build_restore_event(request_id, restored, miss),
                );
            }
            if restored > 0 {
                host::log(
                    2,
                    &format!("request_id={request_id} 响应已还原 {restored} 处脱敏内容"),
                );
            }
            if miss > 0 {
                host::log(
                    3,
                    &format!("request_id={request_id} 有 {miss} 处占位符未能还原，已原样透传"),
                );
            }
            host::body_finish(writer, None);
        }
        Err(e) => host::body_finish(writer, Some(&e)),
    }
    None
}

fn pump_response(
    r: &Restore,
    explicit_sse: bool,
    expect_json: bool,
    upstream: u32,
    writer: u32,
) -> Result<(u64, u64), PluginError> {
    if explicit_sse {
        return pump_sse(r, None, upstream, writer);
    }
    let mut buf = vec![0u8; CHUNK];
    let mut prefix = Vec::new();
    while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
        if n == 0 {
            continue;
        }
        prefix.extend_from_slice(&buf[..n]);
        if prefix.len() < 3 && b"\xEF\xBB\xBF".starts_with(&prefix) {
            continue;
        }
        let after_bom = strip_utf8_bom(&prefix);
        let trimmed_start = after_bom
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(after_bom.len());
        let trimmed = &after_bom[trimmed_start..];
        if looks_like_sse(trimmed) || !could_be_sse(trimmed) || prefix.len() >= 64 {
            break;
        }
    }
    if prefix.is_empty() {
        return Ok((0, 0));
    }
    let after_bom = strip_utf8_bom(&prefix);
    let trimmed = match after_bom.iter().position(|b| !b.is_ascii_whitespace()) {
        Some(pos) => &after_bom[pos..],
        None => &[],
    };
    if looks_like_sse(trimmed) {
        return pump_sse(r, Some(after_bom), upstream, writer);
    }
    if expect_json || trimmed.starts_with(b"{") || trimmed.starts_with(b"[") {
        let mut overflowed = prefix.len() > MAX_RESPONSE_BUFFER;
        if !overflowed {
            while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
                if n == 0 {
                    continue;
                }
                if prefix.len().saturating_add(n) > MAX_RESPONSE_BUFFER {
                    host::body_write_chunk(writer, &prefix)?;
                    host::body_write_chunk(writer, &buf[..n])?;
                    prefix.clear();
                    overflowed = true;
                    break;
                }
                prefix.extend_from_slice(&buf[..n]);
            }
        } else {
            host::body_write_chunk(writer, &prefix)?;
            prefix.clear();
        }
        if overflowed {
            while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
                if n > 0 {
                    host::body_write_chunk(writer, &buf[..n])?;
                }
            }
            return Ok((0, 0));
        }
        let json_bytes = strip_utf8_bom(&prefix);
        let mut restored = 0;
        let mut miss = 0;
        let out =
            restore_json_with_counts(r, json_bytes, &mut restored, &mut miss).unwrap_or(prefix);
        host::body_write_chunk(writer, &out)?;
        return Ok((restored, miss));
    }
    host::body_write_chunk(writer, &prefix)?;
    while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
        if n > 0 {
            host::body_write_chunk(writer, &buf[..n])?;
        }
    }
    Ok((0, 0))
}

fn pump_sse(
    r: &Restore,
    first_chunk: Option<&[u8]>,
    upstream: u32,
    writer: u32,
) -> Result<(u64, u64), PluginError> {
    let mut sse = Sse::new(r);
    let mut out = Vec::new();
    let mut bom_checked = first_chunk.is_some();
    let mut bom_buf = Vec::new();
    if let Some(first) = first_chunk {
        sse.push(first, &mut out);
        if !out.is_empty() {
            host::body_write_chunk(writer, &out)?;
            out.clear();
        }
    }
    let mut buf = vec![0u8; CHUNK];
    while let Some(n) = host::body_read_chunk(upstream, &mut buf)? {
        if n == 0 {
            continue;
        }
        if !bom_checked {
            bom_buf.extend_from_slice(&buf[..n]);
            if bom_buf.len() < 3 && b"\xEF\xBB\xBF".starts_with(&bom_buf) {
                continue;
            }
            bom_checked = true;
            let first = std::mem::take(&mut bom_buf);
            sse.push(strip_utf8_bom(&first), &mut out);
        } else {
            sse.push(&buf[..n], &mut out);
        }
        if !out.is_empty() {
            host::body_write_chunk(writer, &out)?;
            out.clear();
        }
    }
    if !bom_checked && !bom_buf.is_empty() {
        sse.push(strip_utf8_bom(&bom_buf), &mut out);
    }
    sse.finish(&mut out);
    if !out.is_empty() {
        host::body_write_chunk(writer, &out)?;
    }
    Ok((sse.restored(), sse.miss()))
}

pub fn ui_describe(_: Value) -> Option<Value> {
    let cfg = current_settings();
    let history = load_history();
    result(Ok(describe_with_history(
        &cfg,
        known_users().len(),
        STATS.get(),
        &history,
    )))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let (call, action) = action_call(&args);
    result((|| match action {
        "test_redact" => {
            let sample = call
                .get("inputs")
                .and_then(|v| v.get("sample_text"))
                .or_else(|| call.get("sample_text"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if sample.trim().is_empty() {
                return Err(PluginError::invalid_input("请输入需要测试的文本"));
            }
            let cfg = current_settings();
            let key = match load_key()? {
                Some(k) => k,
                None => crypto::derive_master("dry-run", sample.as_bytes()),
            };
            Ok(dry_run_text(sample, &key, &cfg, &known_users()))
        }
        "clear_history" | "clear_replacements" => {
            let _ = host::storage_delete(HISTORY_STORE);
            let next_gen = increment_u64_cas(GEN_STORE);
            LOCAL_GEN.set(next_gen);
            CACHED_HISTORY.with_borrow_mut(|slot| *slot = None);
            RECENT.with_borrow_mut(VecDeque::clear);
            RECENT_BYTES.set(0);
            STATS.set(RedactStats::new());
            Ok(json!({
                "ok": true,
                "message": "已清空最近脱敏替换记录。",
            }))
        }
        "clear_known_users" => {
            let _ = host::storage_delete(USERS_STORE);
            CACHED_USERS.with_borrow_mut(|slot| *slot = None);
            Ok(json!({
                "ok": true,
                "message": "已清除本地记录的用户名。",
            }))
        }
        other => Err(PluginError::unsupported(format!(
            "隐私脱敏插件不支持此操作 `{other}`"
        ))),
    })())
}
