//! 会话亲和状态机、自适应 `1 / 64` 分片精确 LRU 与乐观 CAS 存储封装。
//!
//! - 默认大容量（`>= 64`）按确定性 FNV-1a 64 位哈希分布到 64 个内存分片键 `mem.aff.00`..`mem.aff.63`；
//! - 仅当配置容量严格小于分片数（`< 64`，如测试容量 32）时退化为单分片 `mem.aff.00` 全局精确 LRU，
//!   防止哈希碰撞提前误淘汰近期会话。

use std::collections::BTreeSet;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

/// 大容量默认分片数。
pub const SHARD_COUNT_LARGE: usize = 64;
/// 宿主 `DirStorage` 乐观 CAS 帧魔数（与 `zenpie-host` 对齐）。
pub const CAS_MAGIC: &[u8; 8] = b"\x00ZPCAS01";
/// 并发冲突最大重试次数。
pub const CAS_MAX_RETRIES: usize = 16;

/// 抽象存储后端：Wasm 目标下委托 `host::storage_*`，原生单测下挂载线程安全 `MemCasBackend`。
pub trait StorageBackend {
    fn read(&self, key: &str) -> Result<Option<Vec<u8>>, PluginError>;
    fn write(&self, key: &str, data: &[u8]) -> Result<(), PluginError>;
    fn delete(&self, key: &str) -> Result<(), PluginError>;
}

/// 纯 `serde_json::Value` 序列化契约（零 `serde_derive` 依赖，保持小体积 Wasm）。
pub trait JsonState: Sized + Default {
    fn from_json(v: &Value) -> Self;
    fn to_json(&self) -> Value;
}

/// 读取带可选 `\x00ZPCAS01` 版本帧的 JSON：返回 `(version, T)`；不存在或损坏时安全自愈为 `(0, T::default())`。
pub fn read_cas_json<S: StorageBackend, T: JsonState>(storage: &S, key: &str) -> (u64, T) {
    let Ok(Some(raw)) = storage.read(key) else {
        return (0, T::default());
    };
    if raw.len() >= 16 && &raw[..8] == CAS_MAGIC {
        let mut ver_bytes = [0u8; 8];
        ver_bytes.copy_from_slice(&raw[8..16]);
        let ver = u64::from_le_bytes(ver_bytes);
        let val = serde_json::from_slice::<Value>(&raw[16..])
            .map(|v| T::from_json(&v))
            .unwrap_or_default();
        (ver, val)
    } else {
        let val = serde_json::from_slice::<Value>(&raw)
            .map(|v| T::from_json(&v))
            .unwrap_or_default();
        (0, val)
    }
}

/// 乐观 CAS 读改写循环：冲突收到 `state-mismatch` 时自动重读重放；闭包内严禁执行网络 IO。
pub fn cas_update_json<S, T, R, F>(storage: &S, key: &str, mut f: F) -> R
where
    S: StorageBackend,
    T: JsonState,
    F: FnMut(&mut T) -> (bool, R),
{
    for attempt in 0..CAS_MAX_RETRIES {
        let (ver, mut state) = read_cas_json::<S, T>(storage, key);
        let (dirty, out) = f(&mut state);
        if !dirty {
            return out;
        }
        let payload = serde_json::to_vec(&state.to_json()).unwrap_or_default();
        let mut framed = Vec::with_capacity(16 + payload.len());
        framed.extend_from_slice(CAS_MAGIC);
        framed.extend_from_slice(&ver.to_le_bytes());
        framed.extend_from_slice(&payload);
        match storage.write(key, &framed) {
            Ok(()) => return out,
            Err(e) if e.code == "state-mismatch" && attempt + 1 < CAS_MAX_RETRIES => continue,
            Err(_) => return out,
        }
    }
    let (_, mut state) = read_cas_json::<S, T>(storage, key);
    f(&mut state).1
}

/// 确定性 64 位 FNV-1a 哈希（跨平台、跨实例 100% 稳定）。
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    zenpie_plugins_kit::fnv1a_64(bytes)
}

/// 仅当配置容量严格小于 64 时退化为单分片精确 LRU；默认 10,000 维持 64 分片。
pub fn active_shard_count(total_capacity: usize) -> usize {
    if total_capacity < SHARD_COUNT_LARGE {
        1
    } else {
        SHARD_COUNT_LARGE
    }
}

/// 计算 `session_key` 归属的分片下标与存储键名（`mem.aff.00`..`mem.aff.63`）。
pub fn shard_for_session(session_key: &str, total_capacity: usize) -> (usize, String) {
    let n = active_shard_count(total_capacity);
    let idx = if n == 1 {
        0
    } else {
        (fnv1a_64(session_key.as_bytes()) as usize) % n
    };
    (idx, format!("mem.aff.{idx:02}"))
}

/// 第 `shard_idx` 号分片的精确容量上限，所有分片上限之和严格等于 `total_capacity`。
pub fn shard_capacity(total_capacity: usize, shard_idx: usize) -> usize {
    let n = active_shard_count(total_capacity);
    let base = total_capacity / n;
    let rem = total_capacity % n;
    base + usize::from(shard_idx < rem)
}

/// 单条会话亲和记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AffinityRecord {
    pub session_key: String,
    pub route_group: String,
    pub candidate_id: String,
    pub candidate_key: String,
    pub first_user_hash: String,
    pub last_used_ms: u64,
    pub expires_at_ms: u64,
    pub seq: u64,
}

impl AffinityRecord {
    fn from_json(v: &Value) -> Option<Self> {
        let session_key = v.get("s")?.as_str()?.to_string();
        if session_key.is_empty() {
            return None;
        }
        Some(Self {
            session_key,
            route_group: v
                .get("g")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            candidate_id: v
                .get("i")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            candidate_key: v
                .get("k")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            first_user_hash: v
                .get("h")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            last_used_ms: v.get("u").and_then(Value::as_u64).unwrap_or(0),
            expires_at_ms: v.get("e").and_then(Value::as_u64).unwrap_or(0),
            seq: v.get("q").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "s": self.session_key,
            "g": self.route_group,
            "i": self.candidate_id,
            "k": self.candidate_key,
            "h": self.first_user_hash,
            "u": self.last_used_ms,
            "e": self.expires_at_ms,
            "q": self.seq,
        })
    }
}

/// 单个亲和分片（含内嵌统计计数，避免全局热点键争用）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AffinityShard {
    pub next_seq: u64,
    pub hits: u64,
    pub created: u64,
    pub broken: u64,
    pub entries: Vec<AffinityRecord>,
}

impl JsonState for AffinityShard {
    fn from_json(v: &Value) -> Self {
        let entries = v
            .get("entries")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(AffinityRecord::from_json).collect())
            .unwrap_or_default();
        Self {
            next_seq: v.get("next_seq").and_then(Value::as_u64).unwrap_or(0),
            hits: v.get("hits").and_then(Value::as_u64).unwrap_or(0),
            created: v.get("created").and_then(Value::as_u64).unwrap_or(0),
            broken: v.get("broken").and_then(Value::as_u64).unwrap_or(0),
            entries,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "next_seq": self.next_seq,
            "hits": self.hits,
            "created": self.created,
            "broken": self.broken,
            "entries": self.entries.iter().map(AffinityRecord::to_json).collect::<Vec<_>>(),
        })
    }
}

/// 聚合后的全局亲和统计快照（对应 `GET /api/v1/router/status` 的 `affinity`）。
#[derive(Debug, Clone, PartialEq)]
pub struct AffinitySummary {
    pub entries: usize,
    pub capacity: usize,
    pub hits: u64,
    pub created: u64,
    pub broken: u64,
    pub hit_rate: f64,
}

impl AffinitySummary {
    pub fn to_json(&self) -> Value {
        json!({
            "entries": self.entries,
            "capacity": self.capacity,
            "hits": self.hits,
            "created": self.created,
            "broken": self.broken,
            "hit_rate": self.hit_rate,
        })
    }
}

/// 写入亲和记录的结果（区分正常新建/覆盖与并发首写者胜出收敛）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindOutcome {
    BoundNew,
    AdoptedExisting {
        candidate_id: String,
        candidate_key: String,
    },
}

/// 绑定参数。
pub struct BindParams<'a> {
    pub session_key: &'a str,
    pub route_group: &'a str,
    pub candidate_id: &'a str,
    pub candidate_key: &'a str,
    pub first_user_hash: &'a str,
    pub total_capacity: usize,
    pub now_ms: u64,
    pub ttl_ms: u64,
    pub was_broken: bool,
    pub eligible_healthy_keys: &'a BTreeSet<String>,
}

/// 只读查找当前有效（未过期）的亲和记录。
pub fn lookup<S: StorageBackend>(
    storage: &S,
    session_key: &str,
    total_capacity: usize,
    now_ms: u64,
) -> Option<AffinityRecord> {
    if session_key.is_empty() {
        return None;
    }
    let (_, key) = shard_for_session(session_key, total_capacity);
    let (_, shard) = read_cas_json::<S, AffinityShard>(storage, &key);
    shard
        .entries
        .into_iter()
        .find(|e| e.session_key == session_key && e.expires_at_ms > now_ms)
}

/// 亲和命中续期：原子刷新 `last_used_ms`、`expires_at_ms`、`seq` 并递增 `hits`。
pub fn touch_hit<S: StorageBackend>(
    storage: &S,
    session_key: &str,
    expected_candidate_key: &str,
    total_capacity: usize,
    now_ms: u64,
    ttl_ms: u64,
) -> bool {
    if session_key.is_empty() {
        return false;
    }
    let (_, key) = shard_for_session(session_key, total_capacity);
    cas_update_json::<S, AffinityShard, _, _>(storage, &key, |shard| {
        shard.entries.retain(|e| e.expires_at_ms > now_ms);
        let Some(rec) = shard
            .entries
            .iter_mut()
            .find(|e| e.session_key == session_key && e.candidate_key == expected_candidate_key)
        else {
            return (false, false);
        };
        shard.next_seq = shard.next_seq.wrapping_add(1);
        rec.last_used_ms = rec.last_used_ms.max(now_ms);
        rec.expires_at_ms = rec.last_used_ms.saturating_add(ttl_ms);
        rec.seq = shard.next_seq;
        shard.hits = shard.hits.saturating_add(1);
        (true, true)
    })
}

fn upsert_into_shard(shard: &mut AffinityShard, cap: usize, now_ms: u64, record: AffinityRecord) {
    shard.entries.retain(|e| e.expires_at_ms > now_ms);
    if cap == 0 {
        return;
    }
    if let Some(pos) = shard
        .entries
        .iter()
        .position(|e| e.session_key == record.session_key)
    {
        shard.entries[pos] = record;
        return;
    }
    while shard.entries.len() >= cap {
        if let Some((victim_idx, _)) = shard
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| (e.last_used_ms, e.seq))
        {
            shard.entries.swap_remove(victim_idx);
        } else {
            break;
        }
    }
    shard.entries.push(record);
}

/// 决策或单候选选路完成后写入亲和记录（含 R2 首写者胜出收敛与精确全序 LRU 淘汰）。
pub fn bind_after_decision<S: StorageBackend>(storage: &S, p: &BindParams<'_>) -> BindOutcome {
    if p.session_key.is_empty() {
        return BindOutcome::BoundNew;
    }
    let (shard_idx, key) = shard_for_session(p.session_key, p.total_capacity);
    let cap = shard_capacity(p.total_capacity, shard_idx);
    cas_update_json::<S, AffinityShard, _, _>(storage, &key, |shard| {
        shard.entries.retain(|e| e.expires_at_ms > p.now_ms);
        if !p.was_broken
            && let Some(existing) = shard
                .entries
                .iter_mut()
                .find(|e| e.session_key == p.session_key && e.route_group == p.route_group)
            && p.eligible_healthy_keys.contains(&existing.candidate_key)
            && (existing.first_user_hash.is_empty()
                || existing.first_user_hash == p.first_user_hash)
        {
            shard.next_seq = shard.next_seq.wrapping_add(1);
            existing.last_used_ms = existing.last_used_ms.max(p.now_ms);
            existing.expires_at_ms = existing.last_used_ms.saturating_add(p.ttl_ms);
            existing.seq = shard.next_seq;
            let cid = existing.candidate_id.clone();
            let ckey = existing.candidate_key.clone();
            return (
                true,
                BindOutcome::AdoptedExisting {
                    candidate_id: cid,
                    candidate_key: ckey,
                },
            );
        }
        shard.next_seq = shard.next_seq.wrapping_add(1);
        let seq = shard.next_seq;
        let rec = AffinityRecord {
            session_key: p.session_key.to_string(),
            route_group: p.route_group.to_string(),
            candidate_id: p.candidate_id.to_string(),
            candidate_key: p.candidate_key.to_string(),
            first_user_hash: p.first_user_hash.to_string(),
            last_used_ms: p.now_ms,
            expires_at_ms: p.now_ms.saturating_add(p.ttl_ms),
            seq,
        };
        upsert_into_shard(shard, cap, p.now_ms, rec);
        if p.was_broken {
            shard.broken = shard.broken.saturating_add(1);
        } else {
            shard.created = shard.created.saturating_add(1);
        }
        (true, BindOutcome::BoundNew)
    })
}

/// 故障切换原地改绑的参数。
pub struct RebindParams<'a> {
    pub session_key: &'a str,
    pub route_group: &'a str,
    pub candidate_id: &'a str,
    pub candidate_key: &'a str,
    pub first_user_hash: &'a str,
    pub total_capacity: usize,
    pub now_ms: u64,
    pub ttl_ms: u64,
}

/// 故障切换接管成功后原地改绑到新目标（不回切旧目标，不重复计 `broken`/`hits`）。
pub fn rebind_on_failover<S: StorageBackend>(storage: &S, p: &RebindParams<'_>) {
    if p.session_key.is_empty() {
        return;
    }
    let (shard_idx, key) = shard_for_session(p.session_key, p.total_capacity);
    let cap = shard_capacity(p.total_capacity, shard_idx);
    cas_update_json::<S, AffinityShard, _, _>(storage, &key, |shard| {
        shard.entries.retain(|e| e.expires_at_ms > p.now_ms);
        let prev = shard
            .entries
            .iter()
            .find(|e| e.session_key == p.session_key);
        let eff_now = prev.map_or(p.now_ms, |e| e.last_used_ms.max(p.now_ms));
        let kept_hash = if p.first_user_hash.is_empty() {
            prev.map_or_else(String::new, |e| e.first_user_hash.clone())
        } else {
            p.first_user_hash.to_string()
        };
        shard.next_seq = shard.next_seq.wrapping_add(1);
        let seq = shard.next_seq;
        let rec = AffinityRecord {
            session_key: p.session_key.to_string(),
            route_group: p.route_group.to_string(),
            candidate_id: p.candidate_id.to_string(),
            candidate_key: p.candidate_key.to_string(),
            first_user_hash: kept_hash,
            last_used_ms: eff_now,
            expires_at_ms: eff_now.saturating_add(p.ttl_ms),
            seq,
        };
        upsert_into_shard(shard, cap, p.now_ms, rec);
        (true, ())
    });
}

/// 全候选失败或流式中途上游断流时清除旧亲和（带 R4 条件核对，防迟到 `on-outcome` 误删已重绑的新目标）。
pub fn clear_on_failure<S: StorageBackend>(
    storage: &S,
    session_key: &str,
    failed_candidate_key: Option<&str>,
    total_capacity: usize,
    now_ms: u64,
) {
    if session_key.is_empty() {
        return;
    }
    let (_, key) = shard_for_session(session_key, total_capacity);
    cas_update_json::<S, AffinityShard, _, _>(storage, &key, |shard| {
        let Some(pos) = shard
            .entries
            .iter()
            .position(|e| e.session_key == session_key)
        else {
            return (false, ());
        };
        let rec = &shard.entries[pos];
        if rec.last_used_ms > now_ms {
            return (false, ());
        }
        if let Some(failed_key) = failed_candidate_key
            && !failed_key.is_empty()
            && rec.candidate_key != failed_key
        {
            return (false, ());
        }
        shard.entries.swap_remove(pos);
        (true, ())
    });
}

/// 聚合所有亲和分片的只读快照（供 `op == "status"` 与 `GET /api/v1/router/status`）。
pub fn summarize_all_shards<S: StorageBackend>(
    storage: &S,
    reported_capacity: usize,
    now_ms: u64,
) -> AffinitySummary {
    let mut entries = 0usize;
    let mut hits = 0u64;
    let mut created = 0u64;
    let mut broken = 0u64;
    for idx in 0..SHARD_COUNT_LARGE {
        let key = format!("mem.aff.{idx:02}");
        let Ok(Some(raw)) = storage.read(&key) else {
            continue;
        };
        let payload = if raw.len() >= 16 && &raw[..8] == CAS_MAGIC {
            &raw[16..]
        } else {
            &raw[..]
        };
        let shard = serde_json::from_slice::<Value>(payload)
            .map(|v| AffinityShard::from_json(&v))
            .unwrap_or_default();
        entries += shard
            .entries
            .iter()
            .filter(|e| e.expires_at_ms > now_ms)
            .count();
        hits = hits.saturating_add(shard.hits);
        created = created.saturating_add(shard.created);
        broken = broken.saturating_add(shard.broken);
    }
    let total = hits.saturating_add(created).saturating_add(broken);
    let hit_rate = if total == 0 {
        0.0
    } else {
        (hits as f64) / (total as f64)
    };
    AffinitySummary {
        entries,
        capacity: reported_capacity,
        hits,
        created,
        broken,
        hit_rate,
    }
}
