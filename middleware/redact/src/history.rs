use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugins_kit::{
    days_from_civil, format_unix_secs_rfc3339, header_value, parse_unix_timestamp_secs,
};

use crate::crypto::{self, HISTORY_SEAL_DOMAIN, Key};
use crate::kind_label;
use crate::redact::{Redacted, ReplacedItem};

pub const MAX_HISTORY_ITEMS: usize = 64;
pub const MAX_RECORD_ORIGINAL_BYTES: usize = 4096;

const HISTORY_AAD: &str = "history-v1";
const DISPLAY_CELL_MAX_CHARS: usize = 72;
const STORED_DISPLAY_MAX_CHARS: usize = 96;
const LOG_PLACEHOLDER_LIMIT: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacementRecord {
    pub kind: String,
    pub original: String,
    pub replacement: String,
    pub display_original: String,
    pub display_replacement: String,
    pub count: u64,
    pub last_seen: String,
    pub last_request_id: String,
    pub scope: String,
}

impl ReplacementRecord {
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
            "s": self.scope,
        })
    }

    fn from_json(v: &Value) -> Option<Self> {
        let original = v.get("o")?.as_str()?.to_string();
        let replacement = v.get("r")?.as_str()?.to_string();
        if original.is_empty()
            || replacement.is_empty()
            || original.len() > MAX_RECORD_ORIGINAL_BYTES
        {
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
            .map_or_else(
                || truncate_chars(&original, STORED_DISPLAY_MAX_CHARS),
                |s| truncate_chars(s, STORED_DISPLAY_MAX_CHARS),
            );
        let display_replacement = v
            .get("dr")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || truncate_chars(&replacement, STORED_DISPLAY_MAX_CHARS),
                |s| truncate_chars(s, STORED_DISPLAY_MAX_CHARS),
            );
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
        let scope = v
            .get("s")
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
            scope,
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

pub fn encode_history(key: &Key, items: &[ReplacementRecord]) -> Vec<u8> {
    let arr: Vec<Value> = items.iter().map(ReplacementRecord::to_json).collect();
    let plain = serde_json::to_vec(&arr).unwrap_or_default();
    crypto::seal_domain(key, HISTORY_SEAL_DOMAIN, HISTORY_AAD, &plain)
}

pub fn decode_history(key: &Key, sealed: &[u8]) -> Vec<ReplacementRecord> {
    let Some(plain) = crypto::open_domain(key, HISTORY_SEAL_DOMAIN, HISTORY_AAD, sealed) else {
        return Vec::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_slice::<Value>(&plain) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(ReplacementRecord::from_json)
        .collect()
}

pub fn merge_history(
    existing: &mut Vec<ReplacementRecord>,
    incoming: &[ReplacedItem],
    request_id: &str,
    scope: &str,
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
        if item.original.len() > MAX_RECORD_ORIGINAL_BYTES {
            continue;
        }
        let item_disp_orig = truncate_chars(&item.display_original, STORED_DISPLAY_MAX_CHARS);
        let item_disp_rep = truncate_chars(&item.display_replacement, STORED_DISPLAY_MAX_CHARS);
        if let Some(pos) = existing
            .iter()
            .position(|r| r.replacement == item.replacement && r.scope == scope)
        {
            let prev = existing.remove(pos);
            let (disp_orig, disp_rep) = if item.display_original != item.original {
                (item_disp_orig, item_disp_rep)
            } else if prev.display_original != prev.original && prev.original == item.original {
                (prev.display_original, prev.display_replacement)
            } else {
                (item_disp_orig, item_disp_rep)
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
                scope: scope.to_string(),
            });
        } else {
            promoted.push(ReplacementRecord {
                kind: item.kind.to_string(),
                original: item.original.clone(),
                replacement: item.replacement.clone(),
                display_original: item_disp_orig,
                display_replacement: item_disp_rep,
                count: item.count,
                last_seen: stamp.to_string(),
                last_request_id: request_id.to_string(),
                scope: scope.to_string(),
            });
        }
    }
    promoted.append(existing);
    promoted.truncate(MAX_HISTORY_ITEMS);
    *existing = promoted;
}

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

pub fn build_combined_restore_map(
    history: &[ReplacementRecord],
    recent: &[(&str, &BTreeMap<String, String>)],
    scope: &str,
    current: Option<BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for rec in history.iter().rev() {
        if rec.scope == scope {
            out.insert(rec.replacement.clone(), rec.original.clone());
        }
    }
    for (entry_scope, map) in recent {
        if *entry_scope == scope {
            for (k, v) in *map {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    if let Some(cur) = current {
        for (k, v) in cur {
            out.insert(k, v);
        }
    }
    out
}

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
    if rfc.len() == 20 {
        format!("{} {} UTC", &rfc[..10], &rfc[11..19])
    } else {
        rfc
    }
}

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
        .map(|it| it.replacement.clone())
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

pub fn build_restore_event(request_id: &str, restored: u64, miss: u64) -> Value {
    json!({
        "type": "redact.restored",
        "request_id": request_id,
        "restored": restored,
        "unrestored": miss,
    })
}
