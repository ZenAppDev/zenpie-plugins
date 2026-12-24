//! 按文字字段缓存替换结果（只在实例内存里）。
//!
//! Agent 每轮都重发整段对话，旧消息原样不变；缓存命中时直接复用上次的替换结果，不再重新扫描。
//! 键是插件密钥对「设置指纹 + 字段原文」的 HMAC；设置指纹（含已知用户名）一变，整个缓存清空。

use std::collections::{BTreeMap, HashMap};

/// 字段内单类命中的缓存明细。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedItem {
    pub kind: &'static str,
    pub original: String,
    pub replacement: String,
    pub display_original: String,
    pub display_replacement: String,
    pub count: u64,
}

impl CachedItem {
    fn size(&self) -> usize {
        64 + self.original.len()
            + self.replacement.len()
            + self.display_original.len()
            + self.display_replacement.len()
    }
}

/// 一个字段的替换结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldResult {
    /// 替换后的文字；`None` 表示没有可替换的内容。
    pub output: Option<String>,
    /// 这个字段用到的「占位符 / 假词 → 原文」。
    pub entries: Vec<(String, String)>,
    /// 各类型替换次数。
    pub counts: Vec<(&'static str, u64)>,
    /// 这个字段命中的明细条目（供替换记录汇总复用）。
    pub items: Vec<CachedItem>,
}

impl FieldResult {
    fn size(&self) -> usize {
        // 键、记账与容器开销按 96 字节估
        96 + self.output.as_ref().map_or(0, String::len)
            + self
                .entries
                .iter()
                .map(|(a, b)| a.len() + b.len() + 48)
                .sum::<usize>()
            + self.counts.len() * 24
            + self.items.iter().map(CachedItem::size).sum::<usize>()
    }
}

/// 最近最少使用淘汰的字段缓存。
#[derive(Debug)]
pub struct FieldCache {
    fingerprint: [u8; 32],
    cap: usize,
    used: usize,
    tick: u64,
    items: HashMap<[u8; 32], (u64, FieldResult)>,
    order: BTreeMap<u64, [u8; 32]>,
}

/// 默认总量上限。
pub const DEFAULT_CAP: usize = 32 << 20;

impl Default for FieldCache {
    fn default() -> Self {
        Self::new(DEFAULT_CAP)
    }
}

impl FieldCache {
    pub fn new(cap: usize) -> Self {
        FieldCache {
            fingerprint: [0; 32],
            cap,
            used: 0,
            tick: 0,
            items: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    /// 设置指纹变了就整体失效。
    pub fn use_fingerprint(&mut self, fp: [u8; 32]) {
        if fp != self.fingerprint {
            self.items.clear();
            self.order.clear();
            self.used = 0;
            self.fingerprint = fp;
        }
    }

    pub fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }

    pub fn contains(&self, k: &[u8; 32]) -> bool {
        self.items.contains_key(k)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.used
    }

    pub fn get(&mut self, k: &[u8; 32]) -> Option<&FieldResult> {
        self.tick += 1;
        let (t, v) = self.items.get_mut(k)?;
        self.order.remove(t);
        *t = self.tick;
        self.order.insert(self.tick, *k);
        Some(v)
    }

    pub fn put(&mut self, k: [u8; 32], v: FieldResult) {
        let size = v.size();
        if size > self.cap {
            return;
        }
        self.tick += 1;
        if let Some((t, old)) = self.items.insert(k, (self.tick, v)) {
            self.order.remove(&t);
            self.used -= old.size();
        }
        self.order.insert(self.tick, k);
        self.used += size;
        while self.used > self.cap {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some((_, old)) = self.items.remove(&oldest) {
                self.used -= old.size();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn val(n: usize) -> FieldResult {
        FieldResult {
            output: Some("x".repeat(n)),
            entries: Vec::new(),
            counts: Vec::new(),
            items: Vec::new(),
        }
    }

    #[test]
    fn evicts_least_recently_used_and_resets_on_new_fingerprint() {
        let one = val(100).size();
        let mut c = FieldCache::new(one * 2);
        c.put([1; 32], val(100));
        c.put([2; 32], val(100));
        assert!(c.get(&[1; 32]).is_some()); // 1 变成最近使用
        c.put([3; 32], val(100));
        assert!(c.get(&[2; 32]).is_none());
        assert!(c.get(&[1; 32]).is_some() && c.get(&[3; 32]).is_some());
        assert_eq!(c.bytes(), one * 2);
        c.put([4; 32], val(one * 3)); // 比上限还大的不收
        assert_eq!(c.len(), 2);
        c.use_fingerprint([9; 32]);
        assert!(c.is_empty() && c.bytes() == 0);
        c.put([1; 32], val(100));
        c.use_fingerprint([9; 32]);
        assert_eq!(c.len(), 1);
    }
}
