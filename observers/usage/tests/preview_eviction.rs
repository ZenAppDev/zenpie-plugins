//! 易失内存预览写入与配额触顶自动淘汰（FIFO）回归测试。

use std::cell::RefCell;
use std::collections::BTreeMap;

use observer_usage::{PreviewIndex, preview_storage_key, store_preview_with_eviction};

struct MockVolatileStore {
    cap_bytes: usize,
    max_value_bytes: usize,
    entries: RefCell<BTreeMap<String, Vec<u8>>>,
    index: PreviewIndex,
}

impl MockVolatileStore {
    fn new(cap_bytes: usize, max_value_bytes: usize) -> Self {
        Self {
            cap_bytes,
            max_value_bytes,
            entries: RefCell::new(BTreeMap::new()),
            index: PreviewIndex::default(),
        }
    }

    fn total_bytes(&self) -> usize {
        self.entries.borrow().values().map(Vec::len).sum()
    }

    fn contains_key(&self, req_id: &str) -> bool {
        self.entries
            .borrow()
            .contains_key(&preview_storage_key(req_id))
    }

    fn store(&mut self, req_id: &str, bytes: &[u8], max_entries: usize) -> bool {
        let cap = self.cap_bytes;
        let max_val = self.max_value_bytes;
        let entries = &self.entries;
        let index = &mut self.index;
        store_preview_with_eviction(
            req_id,
            bytes,
            max_entries,
            |k, data| {
                if data.len() > max_val {
                    return Err("value_too_large");
                }
                let mut map = entries.borrow_mut();
                let old_len = map.get(k).map_or(0, Vec::len);
                let cur_total: usize = map.values().map(Vec::len).sum();
                let next_total = cur_total.saturating_sub(old_len).saturating_add(data.len());
                if next_total > cap {
                    return Err("quota_exceeded");
                }
                map.insert(k.to_string(), data.to_vec());
                Ok(())
            },
            |k| {
                entries.borrow_mut().remove(k);
            },
            |mutate| Ok(mutate(index)),
        )
    }
}

#[test]
fn quota_pressure_evicts_oldest_previews_so_newest_request_succeeds() {
    // 总容量仅能容纳 2 条 100 字节预览，但 max_entries 允许 10 条：
    // 写入第 3 条时必须主动淘汰最旧的 req_1，确保最新的 req_3 写入成功。
    let mut store = MockVolatileStore::new(220, 150);
    let payload = vec![b'a'; 100];

    assert!(store.store("req_1", &payload, 10));
    assert!(store.store("req_2", &payload, 10));
    assert!(store.store("req_3", &payload, 10));

    assert!(!store.index.contains("req_1"));
    assert!(store.index.contains("req_2"));
    assert!(store.index.contains("req_3"));
    assert!(!store.contains_key("req_1"));
    assert!(store.contains_key("req_2"));
    assert!(store.contains_key("req_3"));
    assert!(store.total_bytes() <= 220);
}

#[test]
fn write_failure_never_poisons_preview_index_with_phantom_entry() {
    let mut store = MockVolatileStore::new(500, 128);
    let ok_payload = vec![b'x'; 64];
    let huge_payload = vec![b'y'; 256]; // 超单键上限 128 字节

    assert!(store.store("req_ok", &ok_payload, 5));
    // 尝试用超限数据覆写新请求：写入失败后不得在索引中登记虚假 `has_preview`
    assert!(!store.store("req_huge", &huge_payload, 5));
    assert!(!store.index.contains("req_huge"));
    assert!(!store.contains_key("req_huge"));
}
