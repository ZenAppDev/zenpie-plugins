//! 最近脱敏替换记录持久化（本机主密钥 AES-256-GCM-SIV 密封）、跨轮次还原兜底表构造与声明式明细表格。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{
    days_from_civil, format_unix_secs_rfc3339, header_value, parse_unix_timestamp_secs,
};

use crate::crypto::{self, Key};
use crate::kind_label;
use crate::redact::{Redacted, ReplacedItem};

/// 插件存储中最多保留的最近唯一替换条目数（同时兼作跨轮次/跨实例还原词典）。
pub const MAX_HISTORY_ITEMS: usize = 64;

const HISTORY_SEAL_DOMAIN: &str = "history-v1";
const DISPLAY_CELL_MAX_CHARS: usize = 72;
const LOG_PLACEHOLDER_LIMIT: usize = 8;

/// 一条聚合后的脱敏替换记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacementRecord {
    /// 识别类型键（如 `"username"`、`"secret"`）。
    pub kind: String,
    /// 原始敏感片段（用于还原映射，不截断）。
    pub original: String,
    /// 脱敏后的占位符或假词（用于还原映射，不截断）。
    pub replacement: String,
    /// 带即时路径上下文的展示原文（如 `"user/admin"`）。
    pub display_original: String,
    /// 带即时路径上下文的展示替换值（如 `"user/xadfas"`）。
    pub display_replacement: String,
    /// 累计替换次数。
    pub count: u64,
    /// 最近一次命中时间标签。
    pub last_seen: String,
    /// 最近一次命中的 `request_id`（用于在 `on-response` 拿到上游 `Date` 头时回填时间）。
    pub last_request_id: String,
}

impl ReplacementRecord {
    /// 格式化表格中的 `原始内容 → 脱敏替换值` 展示列。
    pub fn format_pair(&self) -> String {
        format!(
            "{} → {}",
            truncate_chars(&self.display_original, DISPLAY_CELL_MAX_CHARS),
            truncate_chars(&self.display_replacement, DISPLAY_CELL_MAX_CHARS)
        )
    }

    fn to_json(&self) -> Value {
        json!({
            "k": self.kind,
            "o": self.original,
            "r": self.replacement,
            "do": self.display_original,
            "dr": self.display_replacement,
            "c": self.count,
            "t": self.last_seen,
            "id": self.last_request_id,
        })
    }

    fn from_json(v: &Value) -> Option<Self> {
        let original = v.get("o")?.as_str()?.to_string();
        let replacement = v.get("r")?.as_str()?.to_string();
        if original.is_empty() || replacement.is_empty() {
            return None;
        }
        let kind = v
            .get("k")
            .and_then(Value::as_str)
            .unwrap_or("custom")
            .to_string();
        let display_original = v
            .get("do")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| original.clone(), str::to_string);
        let display_replacement = v
            .get("dr")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| replacement.clone(), str::to_string);
        let count = v.get("c").and_then(Value::as_u64).unwrap_or(1).max(1);
        let last_seen = v
            .get("t")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("刚刚")
            .to_string();
        let last_request_id = v
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Some(Self {
            kind,
            original,
            replacement,
            display_original,
            display_replacement,
            count,
            last_seen,
            last_request_id,
        })
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            return out;
        }
        out.push(if matches!(ch, '\n' | '\r') { ' ' } else { ch });
    }
    out
}

/// 密封替换历史列表（写入插件存储前以本机主密钥做 AES-256-GCM-SIV 加密，避免明文落盘）。
pub fn encode_history(key: &Key, items: &[ReplacementRecord]) -> Vec<u8> {
    let arr: Vec<Value> = items.iter().map(ReplacementRecord::to_json).collect();
    let plain = serde_json::to_vec(&arr).unwrap_or_default();
    crypto::seal(key, HISTORY_SEAL_DOMAIN, &plain)
}

/// 解封替换历史列表；密钥不匹配或内容损坏时安全返回空列表。
pub fn decode_history(key: &Key, sealed: &[u8]) -> Vec<ReplacementRecord> {
    let Some(plain) = crypto::open(key, HISTORY_SEAL_DOMAIN, sealed) else {
        return Vec::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_slice::<Value>(&plain) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(ReplacementRecord::from_json)
        .collect()
}

/// 将单次请求命中的替换条目合并进历史列表（最新命中的排在最前，上限 [`MAX_HISTORY_ITEMS`]）。
pub fn merge_history(
    existing: &mut Vec<ReplacementRecord>,
    incoming: &[ReplacedItem],
    request_id: &str,
    time_label: Option<&str>,
) {
    if incoming.is_empty() {
        return;
    }
    let stamp = time_label
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("刚刚");
    let mut promoted = Vec::with_capacity(incoming.len());
    for item in incoming {
        if let Some(pos) = existing
            .iter()
            .position(|r| r.replacement == item.replacement)
        {
            let prev = existing.remove(pos);
            let (disp_orig, disp_rep) = if item.display_original != item.original {
                (
                    item.display_original.clone(),
                    item.display_replacement.clone(),
                )
            } else if prev.display_original != prev.original && prev.original == item.original {
                (prev.display_original, prev.display_replacement)
            } else {
                (
                    item.display_original.clone(),
                    item.display_replacement.clone(),
                )
            };
            promoted.push(ReplacementRecord {
                kind: item.kind.to_string(),
                original: item.original.clone(),
                replacement: item.replacement.clone(),
                display_original: disp_orig,
                display_replacement: disp_rep,
                count: prev.count.saturating_add(item.count),
                last_seen: stamp.to_string(),
                last_request_id: request_id.to_string(),
            });
        } else {
            promoted.push(ReplacementRecord {
                kind: item.kind.to_string(),
                original: item.original.clone(),
                replacement: item.replacement.clone(),
                display_original: item.display_original.clone(),
                display_replacement: item.display_replacement.clone(),
                count: item.count,
                last_seen: stamp.to_string(),
                last_request_id: request_id.to_string(),
            });
        }
    }
    promoted.append(existing);
    promoted.truncate(MAX_HISTORY_ITEMS);
    *existing = promoted;
}

/// 在 `on-response` 拿到上游 `Date` 头时，为当次请求刚写入且尚无时间戳（`"刚刚"`）的记录补齐精确时间。
pub fn backfill_request_time(
    records: &mut [ReplacementRecord],
    request_id: &str,
    time_label: &str,
) -> bool {
    if request_id.is_empty() || time_label.trim().is_empty() {
        return false;
    }
    let mut updated = false;
    for rec in records {
        if rec.last_request_id == request_id && rec.last_seen == "刚刚" {
            rec.last_seen = time_label.to_string();
            updated = true;
        }
    }
    updated
}

/// 合并「历史替换记录 + 实例内存大映射队列 + 当次请求 `meta`」生成完整还原对照表。
///
/// 优先级：当次请求 `current` > 实例近期请求队列 `recent` > 持久化历史 `history`。
/// 即使当次请求 `meta` 缺失（如多轮对话第二轮未再携带原文，或 Responses `previous_response_id` 续聊），
/// 也能把模型回显的历史占位符与假词（如 `user/xadfas` → `user/admin`）可靠还原。
pub fn build_combined_restore_map(
    history: &[ReplacementRecord],
    recent: &[(String, BTreeMap<String, String>)],
    current: Option<BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for rec in history.iter().rev() {
        out.insert(rec.replacement.clone(), rec.original.clone());
    }
    for (_, map) in recent {
        for (k, v) in map {
            out.insert(k.clone(), v.clone());
        }
    }
    if let Some(cur) = current {
        for (k, v) in cur {
            out.insert(k, v);
        }
    }
    out
}

/// 从 `ctx`（`timestamp_ms` / `started_at_ms`）或 HTTP `Date` 头提取 Wasm 安全的可读时间（不调用 `SystemTime::now`）。
pub fn extract_time_label(ctx: &Value, headers: &Value) -> Option<String> {
    if let Some(secs) = parse_unix_timestamp_secs(
        ctx.get("timestamp_ms")
            .or_else(|| ctx.get("started_at_ms"))
            .or_else(|| ctx.get("now_ms")),
    ) {
        return Some(format_utc_secs(secs));
    }
    header_value(headers, "date").and_then(|d| parse_http_date_utc(&d))
}

fn format_utc_secs(secs: i64) -> String {
    let rfc = format_unix_secs_rfc3339(secs);
    // `YYYY-MM-DDTHH:MM:SSZ` -> `YYYY-MM-DD HH:MM:SS UTC`
    if rfc.len() == 20 {
        format!("{} {} UTC", &rfc[..10], &rfc[11..19])
    } else {
        rfc
    }
}

/// 解析 RFC 7231 HTTP `Date` 头（如 `Mon, 14 Dec 2026 07:24:37 GMT`）。
pub fn parse_http_date_utc(raw: &str) -> Option<String> {
    let body = raw
        .trim()
        .split_once(',')
        .map_or(raw.trim(), |(_, rest)| rest.trim());
    let mut parts = body.split_whitespace();
    let day: i64 = parts.next()?.parse().ok()?;
    let mon = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let mut hms = parts.next()?.split(':');
    let hh: i64 = hms.next()?.parse().ok()?;
    let mm: i64 = hms.next()?.parse().ok()?;
    let ss: i64 = hms.next()?.parse().ok()?;
    if !(1..=31).contains(&day)
        || !(1970..=9999).contains(&year)
        || !(0..=23).contains(&hh)
        || !(0..=59).contains(&mm)
        || !(0..=59).contains(&ss)
    {
        return None;
    }
    let secs = days_from_civil(year, mon, day) * 86_400 + hh * 3_600 + mm * 60 + ss;
    Some(format_utc_secs(secs))
}

/// 构造 `ui-decl#describe` 中的「最近脱敏替换明细」分组节点。
pub fn history_section_node(history: &[ReplacementRecord]) -> Value {
    let rows: Vec<Vec<String>> = history
        .iter()
        .map(|rec| {
            vec![
                kind_label(&rec.kind).to_string(),
                rec.format_pair(),
                rec.count.to_string(),
                rec.last_seen.clone(),
            ]
        })
        .collect();
    let mut children = Vec::with_capacity(2);
    if rows.is_empty() {
        children.push(json!({
            "type": "key_value",
            "label": "当前状态",
            "value": "暂无替换记录；对话请求触发脱敏后将在此列出最近替换对照"
        }));
    }
    children.push(json!({
        "type": "table",
        "columns": ["类别", "原始内容 → 脱敏替换值", "次数", "最近时间"],
        "rows": rows,
    }));
    json!({
        "type": "section",
        "title": "最近脱敏替换明细",
        "children": children,
    })
}

/// 构造不含任何原始敏感值的请求脱敏摘要日志与事件载荷。
pub fn build_redact_summary(request_id: &str, r: &Redacted) -> (String, Value) {
    let total: u64 = r.counts.values().copied().sum();
    let breakdown = r
        .counts
        .iter()
        .map(|(k, n)| format!("{} {n}", kind_label(k)))
        .collect::<Vec<_>>()
        .join("、");
    let placeholders: Vec<String> = r
        .items
        .iter()
        .take(LOG_PLACEHOLDER_LIMIT)
        .map(|it| it.display_replacement.clone())
        .collect();
    let suffix = if r.items.len() > LOG_PLACEHOLDER_LIMIT {
        format!(" 等 {} 项", r.items.len())
    } else {
        String::new()
    };
    let log_msg = format!(
        "request_id={request_id} 请求已脱敏 {total} 处（{breakdown}），替换值=[{}]{suffix}",
        placeholders.join(", ")
    );
    let event = json!({
        "type": "redact.applied",
        "request_id": request_id,
        "total_replaced": total,
        "unique_items": r.items.len(),
        "replaced": r.counts,
        "replacements": placeholders,
    });
    (log_msg, event)
}

/// 构造不含任何原始敏感值的响应还原摘要事件载荷。
pub fn build_restore_event(request_id: &str, restored: u64, miss: u64) -> Value {
    json!({
        "type": "redact.restored",
        "request_id": request_id,
        "restored": restored,
        "unrestored": miss,
    })
}
