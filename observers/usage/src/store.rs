//! 明细兼作去重索引。两个对象必须在同一次 CAS 提交，避免明细已写入但账本失败后重试被去重。
use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::net::{cas_pack, cas_unpack};

use crate::{TRACES_STORAGE_KEY, TraceRing, USAGE_STORAGE_KEY, UsageLedger};

// 宿主单键上限 2 MiB。
const MAX_VALUE: usize = 2 << 20;
const RETRIES: usize = 8;

#[derive(Default)]
pub(crate) struct History {
    pub ledger: UsageLedger,
    pub ring: TraceRing,
    migrated: bool,
}

fn decode(bytes: &[u8]) -> Result<Value, PluginError> {
    serde_json::from_slice(bytes).map_err(|_| PluginError::internal("用量记录解析失败"))
}

impl History {
    pub fn record(
        &mut self,
        tr: &crate::UsageTraceRecord,
        cfg: &crate::UsageSettings,
        patch: bool,
    ) {
        let (inserted, delta, merged) = if patch {
            let (_, delta, merged) = self.ring.merge_existing_merged(tr.clone());
            (false, delta, merged)
        } else {
            self.ring
                .upsert_with_delta_merged(tr.clone(), cfg.max_traces)
        };
        if inserted {
            self.ledger.record(tr, cfg.retention_days);
        } else if !delta.is_zero() {
            self.ledger
                .apply_merge_delta(merged.as_ref().unwrap_or(tr), &delta);
        }
    }

    pub fn load(
        read: impl Fn(&str) -> Result<Option<Vec<u8>>, PluginError>,
    ) -> Result<(u64, Self), PluginError> {
        let raw = read(USAGE_STORAGE_KEY)?;
        let (version, data) = raw.as_deref().map(cas_unpack).unwrap_or_default();
        let value = if raw.is_some() {
            decode(data)?
        } else {
            Value::Null
        };
        let mut ledger = UsageLedger::from_json(&value);
        // 首次写入前兼容分开的旧明细。已迁移的空数组同样是权威结果。
        let (ring, migrated) = if value.get("items").is_some() {
            (TraceRing::from_json(&value), false)
        } else if let Some(old) = read(TRACES_STORAGE_KEY)? {
            (TraceRing::from_json(&decode(cas_unpack(&old).1)?), true)
        } else {
            (TraceRing::default(), false)
        };
        if migrated && ledger.hours.is_empty() && ledger.total.requests == 0 {
            for tr in &ring.items {
                ledger.record(tr, crate::MAX_RETENTION_DAYS);
            }
        }
        Ok((
            version,
            Self {
                ledger,
                ring,
                migrated,
            },
        ))
    }

    fn encode(&self) -> Result<Vec<u8>, PluginError> {
        let mut state = self.ledger.storage_json();
        state["items"] = self.ring.to_json()["items"].take();
        let encode = |v: &Value| {
            serde_json::to_vec(v).map_err(|_| PluginError::internal("用量记录编码失败"))
        };
        let bytes = encode(&state)?;
        if bytes.len() <= MAX_VALUE {
            return Ok(bytes);
        }

        // 只在超限时计算待淘汰记录的实际字节数，避免每删一批就重编码整个账本。
        // 先缩短明细窗口，再从最早的小时开始淘汰。累计总数和最新一笔必须同时保存。
        let mut excess = bytes.len() - MAX_VALUE;
        drop(bytes);
        if let Some(items) = state["items"].as_array_mut() {
            let mut remove = 0;
            for item in items.iter().take(items.len().saturating_sub(1)) {
                excess = excess.saturating_sub(encode(item)?.len() + 1);
                remove += 1;
                if excess == 0 {
                    break;
                }
            }
            items.drain(..remove);
        }
        if let Some(hours) = state["hours"].as_object_mut() {
            for hour in self.ledger.hours.keys().take(hours.len().saturating_sub(1)) {
                if excess == 0 {
                    break;
                }
                let key = hour.to_string();
                if let Some(value) = hours.remove(&key) {
                    // 小时键只含数字，另计引号、冒号和逗号。
                    excess = excess.saturating_sub(encode(&value)?.len() + key.len() + 4);
                }
            }
        }
        let bytes = encode(&state)?;
        if bytes.len() > MAX_VALUE {
            return Err(PluginError::internal("单条用量记录超过存储上限"));
        }
        Ok(bytes)
    }

    pub fn update(
        read: impl Fn(&str) -> Result<Option<Vec<u8>>, PluginError>,
        mut write: impl FnMut(&str, &[u8]) -> Result<(), PluginError>,
        mutate: impl Fn(&mut Self),
    ) -> Result<bool, PluginError> {
        for _ in 0..RETRIES {
            let (version, mut state) = Self::load(&read)?;
            mutate(&mut state);
            let bytes = state.encode()?;
            match write(USAGE_STORAGE_KEY, &cas_pack(version, &bytes)) {
                Err(e) if e.code == "state-mismatch" => continue,
                result => return result.map(|()| state.migrated),
            }
        }
        Err(PluginError::internal("用量记录并发写入冲突次数过多"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{UsageSettings, UsageTraceRecord};
    use std::cell::RefCell;

    #[test]
    fn failed_write_can_retry_without_losing_or_duplicating_the_event() {
        let cfg = UsageSettings::default();
        let tr = UsageTraceRecord {
            request_id: "one".into(),
            kind: "inference".into(),
            started_at_ms: 123456789,
            ..Default::default()
        };
        let saved = RefCell::new(None);
        let read = |key: &str| {
            Ok(if key == USAGE_STORAGE_KEY {
                saved.borrow().clone()
            } else {
                None
            })
        };
        let record = |h: &mut History| h.record(&tr, &cfg, false);
        assert!(
            History::update(read, |_, _| Err(PluginError::internal("写入失败")), record).is_err()
        );
        for _ in 0..2 {
            History::update(
                read,
                |key, bytes| {
                    assert_eq!(key, USAGE_STORAGE_KEY);
                    saved.replace(Some(bytes.to_vec()));
                    Ok(())
                },
                record,
            )
            .unwrap();
        }
        let (_, h) = History::load(read).unwrap();
        assert_eq!(h.ledger.total.requests, 1);
        assert_eq!(h.ring.items.len(), 1);
    }

    #[test]
    fn full_month_exceeding_single_key_limit_keeps_every_hour_and_recent_traces() {
        let mut h = History::default();
        let cfg = UsageSettings::default();
        for hour in 1..=720 {
            for model in 0..6 {
                let tr = UsageTraceRecord {
                    request_id: format!("req-{hour}-{model}"),
                    kind: "inference".into(),
                    model: Some(format!("model-{model}")),
                    started_at_ms: hour * 3_600_000,
                    input_tokens: Some(100),
                    output_tokens: Some(25),
                    ..Default::default()
                };
                h.record(&tr, &cfg, false);
            }
        }
        assert!(serde_json::to_vec(&h.ledger.to_json()).unwrap().len() > MAX_VALUE);
        let encoded = h.encode().unwrap();
        assert!(encoded.len() <= MAX_VALUE);
        let (_, restored) = History::load(|key| {
            assert_eq!(key, USAGE_STORAGE_KEY);
            Ok(Some(encoded.clone()))
        })
        .unwrap();
        assert_eq!(restored.ledger, h.ledger);
        assert_eq!(restored.ledger.hours.len(), 720);
        assert_eq!(restored.ledger.total.requests, 4320);
        assert_eq!(restored.ring.items.len(), cfg.max_traces);
        assert!(decode(b"invalid").is_err());
    }
}
