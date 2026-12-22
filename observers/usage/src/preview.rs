use serde_json::{Value, json};
use zenpie_plugins_kit::{fnv1a_64, str_of};

use crate::calibrate::{ContextPreview, ContextPreviewSection, PromptPiece};
use crate::scrub::scrub_preview_secrets;
use crate::settings::{MAX_PREVIEWS_CAP, PREVIEW_KEY_PREFIX, UsageSettings};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewIndex {
    pub ids: Vec<String>,
}

impl PreviewIndex {
    pub fn from_json(v: &Value) -> Self {
        let ids = v
            .get("ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Self { ids }
    }

    pub fn to_json(&self) -> Value {
        json!({ "ids": self.ids })
    }

    pub fn contains(&self, request_id: &str) -> bool {
        self.ids.iter().any(|id| id == request_id)
    }

    pub fn push(&mut self, request_id: &str, max_entries: usize) -> Vec<String> {
        let cap = max_entries.clamp(1, MAX_PREVIEWS_CAP);
        self.ids.retain(|id| id != request_id);
        self.ids.push(request_id.to_string());
        let mut evicted = Vec::new();
        while self.ids.len() > cap {
            evicted.push(self.ids.remove(0));
        }
        evicted
    }

    pub fn pop_oldest_excluding(&mut self, exclude_id: &str) -> Option<String> {
        let pos = self.ids.iter().position(|id| id != exclude_id)?;
        Some(self.ids.remove(pos))
    }

    pub fn remove(&mut self, request_id: &str) -> bool {
        let before = self.ids.len();
        self.ids.retain(|id| id != request_id);
        self.ids.len() != before
    }
}

pub fn store_preview_with_eviction<W, D, M, E>(
    req_id: &str,
    bytes: &[u8],
    max_entries: usize,
    mut write_entry: W,
    mut delete_entry: D,
    mut mutate_index: M,
) -> bool
where
    W: FnMut(&str, &[u8]) -> Result<(), E>,
    D: FnMut(&str),
    M: FnMut(&mut dyn FnMut(&mut PreviewIndex) -> Vec<String>) -> Result<Vec<String>, E>,
{
    let key = preview_storage_key(req_id);
    let mut wrote = write_entry(&key, bytes).is_ok();
    if !wrote {
        for _ in 0..MAX_PREVIEWS_CAP {
            let evicted =
                mutate_index(&mut |idx| idx.pop_oldest_excluding(req_id).into_iter().collect())
                    .unwrap_or_default();
            if evicted.is_empty() {
                break;
            }
            for old_id in evicted {
                delete_entry(&preview_storage_key(&old_id));
            }
            if write_entry(&key, bytes).is_ok() {
                wrote = true;
                break;
            }
        }
    }
    if wrote {
        if let Ok(evicted) = mutate_index(&mut |idx| idx.push(req_id, max_entries)) {
            for old_id in evicted {
                delete_entry(&preview_storage_key(&old_id));
            }
        }
        true
    } else {
        let _ = mutate_index(&mut |idx| {
            idx.remove(req_id);
            Vec::new()
        });
        delete_entry(&key);
        false
    }
}

pub fn preview_storage_key(request_id: &str) -> String {
    let hash = fnv1a_64(request_id.as_bytes());
    format!("{PREVIEW_KEY_PREFIX}{hash:016x}")
}

pub fn extract_preview_sections(
    payload: &Value,
    cfg: &UsageSettings,
) -> Option<Vec<ContextPreviewSection>> {
    if !cfg.capture_prompt_preview {
        return None;
    }
    let arr = payload.get("preview_sections")?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut sections: Vec<ContextPreviewSection> = arr
        .iter()
        .filter_map(ContextPreviewSection::from_json)
        .collect();
    for sec in &mut sections {
        for pc in &mut sec.pieces {
            if pc.role != "sealed" && !pc.text.is_empty() {
                pc.text = scrub_preview_secrets(&pc.text);
            }
        }
    }
    (!sections.is_empty()).then_some(sections)
}

pub fn build_prompt_text_reply(
    cfg: &UsageSettings,
    preview: Option<&ContextPreview>,
    call: &Value,
) -> Value {
    if !cfg.capture_prompt_preview {
        return json!({
            "available": false,
            "reason": "hidden",
            "pieces": [],
        });
    }
    let Some(preview) = preview else {
        return json!({
            "available": false,
            "reason": "evicted",
            "pieces": [],
        });
    };
    let kind = str_of(call, "kind").trim();
    let item_name = str_of(call, "item_name").trim();
    let tag = str_of(call, "tag").trim();

    let mut matched_sections: Vec<&ContextPreviewSection> = preview
        .sections
        .iter()
        .filter(|sec| {
            let kind_ok = kind.is_empty() || sec.kind == kind;
            let name_ok = item_name.is_empty() || sec.item_name == item_name;
            let tag_ok = tag.is_empty() || sec.tag == tag;
            kind_ok && name_ok && tag_ok
        })
        .collect();
    if matched_sections.is_empty() && !item_name.is_empty() && !tag.is_empty() {
        matched_sections = preview
            .sections
            .iter()
            .filter(|sec| (kind.is_empty() || sec.kind == kind) && sec.item_name == item_name)
            .collect();
    }

    let scrubbed_sections: Vec<ContextPreviewSection> = matched_sections
        .iter()
        .map(|sec| ContextPreviewSection {
            kind: sec.kind.clone(),
            item_name: sec.item_name.clone(),
            tag: sec.tag.clone(),
            pieces: sec
                .pieces
                .iter()
                .map(|p| PromptPiece {
                    role: p.role.clone(),
                    name: p.name.clone(),
                    text: if p.role == "sealed" {
                        p.text.clone()
                    } else {
                        scrub_preview_secrets(&p.text)
                    },
                    size: p.size,
                })
                .collect(),
        })
        .collect();
    let sections_json: Vec<Value> = scrubbed_sections
        .iter()
        .map(ContextPreviewSection::to_json)
        .collect();
    let pieces_json: Vec<Value> = scrubbed_sections
        .iter()
        .flat_map(|s| s.pieces.iter().map(PromptPiece::to_json))
        .collect();
    json!({
        "available": true,
        "request_id": preview.request_id,
        "kind": kind,
        "item_name": item_name,
        "sections": sections_json,
        "pieces": pieces_json,
    })
}
