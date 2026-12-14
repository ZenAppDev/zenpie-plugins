//! 有界工具回合思考块内存缓存（面向剥离 `extra_content` 或 `reasoning_content` 的 OpenAI Chat 客户端）。
//!
//! - 容量严格受控：最多 128 条记录、总估算体积 `< 128 KiB`（上限 `120 KiB`，单条上限 `32 KiB`），FIFO 淘汰；
//! - 同一热 Wasm 实例在解码包含思考块与 `tool_use` 的 Anthropic 响应/SSE 流时按
//!   `(raw_id, decoded_id, encode_safe_anthropic_id, bound_chat_call_id)` 建立索引；
//! - 下一轮请求编码回 Anthropic 时，若助手工具回合缺失或被客户端裁改了签名思考块，优先还原缓存中的原版思考块。

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::ir::{
    CanonicalPart, ProtocolKind, bound_chat_call_id, decode_safe_anthropic_id,
    encode_safe_anthropic_id, is_foreign_signature_envelope,
};

/// 缓存最大条目数。
pub(super) const MAX_CACHE_ENTRIES: usize = 128;
/// 缓存总字节预算（严格 `< 128 KiB`）。
pub(super) const MAX_CACHE_BYTES: usize = 120 * 1024;
/// 单条记录最大允许字节数（避免极长推理文本挤空整个缓存）。
const MAX_SINGLE_ENTRY_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone)]
struct CachedToolThinking {
    keys: Vec<String>,
    blocks: Vec<CanonicalPart>,
    approx_bytes: usize,
}

#[derive(Debug, Default)]
pub(super) struct ThinkingCache {
    entries: VecDeque<CachedToolThinking>,
    total_bytes: usize,
}

fn is_valid_anth_sig(sig: Option<&str>, proto: Option<ProtocolKind>) -> bool {
    proto == Some(ProtocolKind::Anthropic)
        && sig.is_some_and(|s| !s.is_empty() && !is_foreign_signature_envelope(s))
}

fn estimate_part_bytes(part: &CanonicalPart) -> usize {
    match part {
        CanonicalPart::Thinking {
            text,
            signature,
            sealed,
            ..
        } => {
            let sig_len = signature.as_deref().map_or(0, str::len);
            let sealed_len = sealed.as_ref().map_or(0, |s| s.raw.to_string().len());
            32 + text.len() + sig_len + sealed_len
        }
        _ => 0,
    }
}

fn expand_lookup_keys(raw_ids: &[String]) -> Vec<String> {
    let mut keys = Vec::with_capacity(raw_ids.len() * 3);
    let mut push_unique = |k: String| {
        if !k.is_empty() && !keys.iter().any(|existing| existing == &k) {
            keys.push(k);
        }
    };
    for id in raw_ids {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            continue;
        }
        let decoded = decode_safe_anthropic_id(trimmed);
        let safe = encode_safe_anthropic_id(&decoded);
        let chat_bounded = bound_chat_call_id(&decoded);
        let chat_from_raw = bound_chat_call_id(trimmed);
        push_unique(trimmed.to_string());
        push_unique(decoded);
        push_unique(safe);
        push_unique(chat_bounded);
        push_unique(chat_from_raw);
    }
    keys
}

impl ThinkingCache {
    pub(super) fn insert(&mut self, tool_ids: &[String], parts: &[CanonicalPart]) {
        if tool_ids.is_empty() || parts.is_empty() {
            return;
        }
        let blocks: Vec<CanonicalPart> = parts
            .iter()
            .filter(|p| match p {
                CanonicalPart::Thinking {
                    text,
                    signature,
                    signature_protocol,
                    sealed,
                } => {
                    sealed
                        .as_ref()
                        .is_some_and(|s| s.protocol == ProtocolKind::Anthropic)
                        || is_valid_anth_sig(signature.as_deref(), *signature_protocol)
                        || !text.is_empty()
                }
                _ => false,
            })
            .cloned()
            .collect();
        if blocks.is_empty() {
            return;
        }
        let keys = expand_lookup_keys(tool_ids);
        if keys.is_empty() {
            return;
        }
        let keys_bytes: usize = keys.iter().map(|k| k.len() + 16).sum();
        let blocks_bytes: usize = blocks.iter().map(estimate_part_bytes).sum();
        let approx_bytes = 48 + keys_bytes + blocks_bytes;
        if approx_bytes > MAX_SINGLE_ENTRY_BYTES || approx_bytes > MAX_CACHE_BYTES {
            return;
        }

        // 移除与当前 tool_ids 重叠的旧记录，刷新至队尾
        let mut idx = 0;
        while idx < self.entries.len() {
            let overlaps = self.entries[idx]
                .keys
                .iter()
                .any(|ek| keys.iter().any(|nk| nk == ek));
            if overlaps {
                if let Some(removed) = self.entries.remove(idx) {
                    self.total_bytes = self.total_bytes.saturating_sub(removed.approx_bytes);
                }
            } else {
                idx += 1;
            }
        }

        while self.entries.len() >= MAX_CACHE_ENTRIES
            || self.total_bytes.saturating_add(approx_bytes) > MAX_CACHE_BYTES
        {
            let Some(evicted) = self.entries.pop_front() else {
                self.total_bytes = 0;
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.approx_bytes);
        }

        self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
        self.entries.push_back(CachedToolThinking {
            keys,
            blocks,
            approx_bytes,
        });
    }

    pub(super) fn lookup(
        &self,
        call_ids: &[&str],
        require_signed_or_sealed: bool,
        drop_sealed: bool,
    ) -> Option<Vec<CanonicalPart>> {
        if call_ids.is_empty() {
            return None;
        }
        let owned: Vec<String> = call_ids.iter().map(|s| (*s).to_string()).collect();
        let candidates = expand_lookup_keys(&owned);
        if candidates.is_empty() {
            return None;
        }
        let entry = self
            .entries
            .iter()
            .rev()
            .find(|e| e.keys.iter().any(|ek| candidates.iter().any(|ck| ck == ek)))?;
        let filtered: Vec<CanonicalPart> = entry
            .blocks
            .iter()
            .filter(|p| match p {
                CanonicalPart::Thinking {
                    text,
                    signature,
                    signature_protocol,
                    sealed,
                } => {
                    if let Some(s) = sealed {
                        return !drop_sealed && s.protocol == ProtocolKind::Anthropic;
                    }
                    if is_valid_anth_sig(signature.as_deref(), *signature_protocol) {
                        return true;
                    }
                    !require_signed_or_sealed && !text.is_empty()
                }
                _ => false,
            })
            .cloned()
            .collect();
        (!filtered.is_empty()).then_some(filtered)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

fn global_cache() -> &'static Mutex<ThinkingCache> {
    static CACHE: OnceLock<Mutex<ThinkingCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ThinkingCache::default()))
}

/// 在解码包含思考块与 `tool_use` 的 Anthropic 响应/流结束时记录至有界缓存。
pub(super) fn record_tool_turn_thinking(tool_ids: &[String], parts: &[CanonicalPart]) {
    if tool_ids.is_empty() || parts.is_empty() {
        return;
    }
    let mut guard = global_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard.insert(tool_ids, parts);
}

/// 按助手回合中的 `ToolCall.id` 查找已缓存的 Anthropic 思考块。
pub(super) fn lookup_tool_turn_thinking(
    call_ids: &[&str],
    require_signed_or_sealed: bool,
    drop_sealed: bool,
) -> Option<Vec<CanonicalPart>> {
    let guard = global_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard.lookup(call_ids, require_signed_or_sealed, drop_sealed)
}
