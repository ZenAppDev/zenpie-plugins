use serde_json::{Map, Value};
use zenpie_plugins_kit::str_of;

const UPSTREAM_RATIO: f64 = 2.0;
const UPSTREAM_MIN_DELTA: u64 = 1_024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextItem {
    pub name: String,
    pub tag: String,
    pub n: u32,
    pub tokens: u64,
}

impl ContextItem {
    pub fn from_json(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        Some(Self {
            name: str_of(v, "name").to_string(),
            tag: str_of(v, "tag").to_string(),
            n: v.get("n")
                .and_then(Value::as_u64)
                .map(|x| x.min(u64::from(u32::MAX)) as u32)
                .unwrap_or(0),
            tokens: v.get("tokens").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(4);
        obj.insert("name".into(), Value::String(self.name.clone()));
        if !self.tag.is_empty() {
            obj.insert("tag".into(), Value::String(self.tag.clone()));
        }
        if self.n != 0 {
            obj.insert("n".into(), Value::from(self.n));
        }
        obj.insert("tokens".into(), Value::from(self.tokens));
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextPart {
    pub kind: String,
    pub tokens: u64,
    pub items: Vec<ContextItem>,
}

impl ContextPart {
    pub fn from_json(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let items = v
            .get("items")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(ContextItem::from_json).collect())
            .unwrap_or_default();
        Some(Self {
            kind: str_of(v, "kind").to_string(),
            tokens: v.get("tokens").and_then(Value::as_u64).unwrap_or(0),
            items,
        })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(3);
        obj.insert("kind".into(), Value::String(self.kind.clone()));
        obj.insert("tokens".into(), Value::from(self.tokens));
        if !self.items.is_empty() {
            obj.insert(
                "items".into(),
                Value::Array(self.items.iter().map(ContextItem::to_json).collect()),
            );
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextBreakdown {
    pub window: Option<u64>,
    pub tokens: u64,
    pub counted: bool,
    pub held: bool,
    pub turns: u32,
    pub parts: Vec<ContextPart>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptPiece {
    pub role: String,
    pub name: String,
    pub text: String,
    pub size: u64,
}

impl PromptPiece {
    pub fn from_json(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        Some(Self {
            role: str_of(v, "role").to_string(),
            name: str_of(v, "name").to_string(),
            text: str_of(v, "text").to_string(),
            size: v.get("size").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(4);
        if !self.role.is_empty() {
            obj.insert("role".into(), Value::String(self.role.clone()));
        }
        if !self.name.is_empty() {
            obj.insert("name".into(), Value::String(self.name.clone()));
        }
        if !self.text.is_empty() {
            obj.insert("text".into(), Value::String(self.text.clone()));
        }
        if self.size != 0 {
            obj.insert("size".into(), Value::from(self.size));
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextPreviewSection {
    pub kind: String,
    pub item_name: String,
    pub tag: String,
    pub pieces: Vec<PromptPiece>,
}

impl ContextPreviewSection {
    pub fn from_json(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let pieces = v
            .get("pieces")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(PromptPiece::from_json).collect())
            .unwrap_or_default();
        Some(Self {
            kind: str_of(v, "kind").to_string(),
            item_name: str_of(v, "item_name").to_string(),
            tag: str_of(v, "tag").to_string(),
            pieces,
        })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(4);
        obj.insert("kind".into(), Value::String(self.kind.clone()));
        obj.insert("item_name".into(), Value::String(self.item_name.clone()));
        if !self.tag.is_empty() {
            obj.insert("tag".into(), Value::String(self.tag.clone()));
        }
        obj.insert(
            "pieces".into(),
            Value::Array(self.pieces.iter().map(PromptPiece::to_json).collect()),
        );
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextPreview {
    pub request_id: String,
    pub sections: Vec<ContextPreviewSection>,
}

impl ContextPreview {
    pub fn from_json(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let sections = v
            .get("sections")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(ContextPreviewSection::from_json)
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            request_id: str_of(v, "request_id").to_string(),
            sections,
        })
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(2);
        obj.insert("request_id".into(), Value::String(self.request_id.clone()));
        obj.insert(
            "sections".into(),
            Value::Array(
                self.sections
                    .iter()
                    .map(ContextPreviewSection::to_json)
                    .collect(),
            ),
        );
        Value::Object(obj)
    }
}

impl ContextBreakdown {
    pub fn from_value(v: &Value) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let parts = v
            .get("parts")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(ContextPart::from_json).collect())
            .unwrap_or_default();
        let parsed = Self {
            window: v.get("window").and_then(Value::as_u64),
            tokens: v.get("tokens").and_then(Value::as_u64).unwrap_or(0),
            counted: v.get("counted").and_then(Value::as_bool).unwrap_or(false),
            held: v.get("held").and_then(Value::as_bool).unwrap_or(false),
            turns: v
                .get("turns")
                .and_then(Value::as_u64)
                .map(|x| x.min(u64::from(u32::MAX)) as u32)
                .unwrap_or(0),
            parts,
        };
        if parsed.tokens == 0 && parsed.parts.is_empty() {
            return None;
        }
        Some(parsed)
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::with_capacity(6);
        if let Some(w) = self.window {
            obj.insert("window".into(), Value::from(w));
        }
        obj.insert("tokens".into(), Value::from(self.tokens));
        if self.counted {
            obj.insert("counted".into(), Value::Bool(true));
        }
        if self.held {
            obj.insert("held".into(), Value::Bool(true));
        }
        if self.turns != 0 {
            obj.insert("turns".into(), Value::from(self.turns));
        }
        obj.insert(
            "parts".into(),
            Value::Array(self.parts.iter().map(ContextPart::to_json).collect()),
        );
        Value::Object(obj)
    }

    pub fn upstream_tokens(&self) -> u64 {
        self.parts
            .iter()
            .find(|p| p.kind == "upstream")
            .map_or(0, |p| p.tokens)
    }

    pub fn calibrate(&mut self, counted_input: Option<u64>, model_window: Option<u64>) {
        if let Some(win) = model_window.filter(|&w| w > 0) {
            self.window = Some(win);
        }
        let Some(counted) = counted_input.filter(|&c| c > 0) else {
            return;
        };
        if self.counted {
            return;
        }
        if self.try_add_upstream(counted) || self.scale_to(counted) {
            self.counted = true;
        }
    }

    fn try_add_upstream(&mut self, counted: u64) -> bool {
        if self.held || self.tokens == 0 || self.upstream_tokens() > 0 {
            return false;
        }
        let delta = counted.saturating_sub(self.tokens);
        if (counted as f64) < UPSTREAM_RATIO * (self.tokens as f64) || delta < UPSTREAM_MIN_DELTA {
            return false;
        }
        self.parts.push(ContextPart {
            kind: "upstream".to_string(),
            tokens: delta,
            items: Vec::new(),
        });
        self.tokens = counted;
        true
    }

    fn scale_to(&mut self, counted: u64) -> bool {
        let est = self.tokens;
        if est == 0 {
            return false;
        }
        let part_weights: Vec<u64> = self.parts.iter().map(|p| p.tokens).collect();
        let scaled_parts = distribute_hamilton(&part_weights, counted);
        for (part, new_tokens) in self.parts.iter_mut().zip(scaled_parts) {
            part.tokens = new_tokens;
            if !part.items.is_empty() {
                let item_weights: Vec<u64> = part.items.iter().map(|i| i.tokens).collect();
                let scaled_items = distribute_hamilton(&item_weights, new_tokens);
                for (item, it_tokens) in part.items.iter_mut().zip(scaled_items) {
                    item.tokens = it_tokens;
                }
            }
        }
        self.tokens = counted;
        true
    }

    pub fn summary_only(&self) -> Self {
        Self {
            window: self.window,
            tokens: self.tokens,
            counted: self.counted,
            held: self.held,
            turns: self.turns,
            parts: self
                .parts
                .iter()
                .map(|p| ContextPart {
                    kind: p.kind.clone(),
                    tokens: p.tokens,
                    items: Vec::new(),
                })
                .collect(),
        }
    }
}

fn distribute_hamilton(weights: &[u64], target: u64) -> Vec<u64> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }
    if target == 0 {
        return vec![0; n];
    }
    let total: u128 = weights.iter().map(|&w| u128::from(w)).sum();
    if total == 0 {
        let base = target / (n as u64);
        let rem = (target % (n as u64)) as usize;
        let mut out = vec![base; n];
        for slot in out.iter_mut().take(rem) {
            *slot += 1;
        }
        return out;
    }
    let target128 = u128::from(target);
    let mut floors = Vec::with_capacity(n);
    let mut remainders = Vec::with_capacity(n);
    let mut sum_floors = 0u64;
    for &w in weights {
        let num = u128::from(w) * target128;
        let q = (num / total) as u64;
        let r = num % total;
        floors.push(q);
        remainders.push(r);
        sum_floors += q;
    }
    let leftover = (target - sum_floors) as usize;
    if leftover > 0 {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| {
            remainders[b]
                .cmp(&remainders[a])
                .then_with(|| weights[b].cmp(&weights[a]))
                .then_with(|| a.cmp(&b))
        });
        for &idx in order.iter().take(leftover) {
            floors[idx] += 1;
        }
    }
    floors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_breakdown(system: u64, tools: u64, chat: u64) -> ContextBreakdown {
        ContextBreakdown {
            window: None,
            tokens: system + tools + chat,
            counted: false,
            held: false,
            turns: 2,
            parts: vec![
                ContextPart {
                    kind: "system".into(),
                    tokens: system,
                    items: vec![ContextItem {
                        name: "prompt".into(),
                        tag: String::new(),
                        n: 0,
                        tokens: system,
                    }],
                },
                ContextPart {
                    kind: "tools".into(),
                    tokens: tools,
                    items: vec![
                        ContextItem {
                            name: "github".into(),
                            tag: "mcp".into(),
                            n: 5,
                            tokens: tools * 2 / 3,
                        },
                        ContextItem {
                            name: "Read".into(),
                            tag: String::new(),
                            n: 0,
                            tokens: tools - tools * 2 / 3,
                        },
                    ],
                },
                ContextPart {
                    kind: "chat".into(),
                    tokens: chat,
                    items: vec![ContextItem {
                        name: "1".into(),
                        tag: "turn".into(),
                        n: 0,
                        tokens: chat,
                    }],
                },
            ],
        }
    }

    #[test]
    fn calibrate_scales_linearly_and_preserves_exact_sum() {
        let mut bd = sample_breakdown(1_000, 3_000, 6_000);
        bd.calibrate(Some(11_111), Some(200_000));
        assert!(bd.counted);
        assert_eq!(bd.window, Some(200_000));
        assert_eq!(bd.tokens, 11_111);
        assert_eq!(bd.upstream_tokens(), 0);
        let sum: u64 = bd.parts.iter().map(|p| p.tokens).sum();
        assert_eq!(sum, 11_111);
    }

    #[test]
    fn calibrate_attributes_large_excess_to_upstream_part() {
        let mut bd = sample_breakdown(400, 600, 500);
        bd.calibrate(Some(11_300), Some(200_000));
        assert!(bd.counted);
        assert_eq!(bd.tokens, 11_300);
        assert_eq!(bd.upstream_tokens(), 9_800);
        assert_eq!(bd.parts[0].tokens, 400);
        assert_eq!(bd.parts[1].tokens, 600);
        assert_eq!(bd.parts[2].tokens, 500);
    }

    #[test]
    fn calibrate_does_not_split_upstream_when_held_is_true() {
        let mut bd = sample_breakdown(400, 600, 500);
        bd.held = true;
        bd.calibrate(Some(11_300), Some(200_000));
        assert!(bd.counted);
        assert_eq!(bd.upstream_tokens(), 0);
        let sum: u64 = bd.parts.iter().map(|p| p.tokens).sum();
        assert_eq!(sum, 11_300);
    }

    #[test]
    fn calibrate_hamilton_exact_sum_on_half_tie_downscale() {
        let mut bd = ContextBreakdown {
            window: None,
            tokens: 4,
            counted: false,
            held: false,
            turns: 1,
            parts: ["system", "tools", "chat", "files"]
                .into_iter()
                .map(|kind| ContextPart {
                    kind: kind.into(),
                    tokens: 1,
                    items: vec![
                        ContextItem {
                            name: "a".into(),
                            tag: String::new(),
                            n: 0,
                            tokens: 1,
                        },
                        ContextItem {
                            name: "b".into(),
                            tag: String::new(),
                            n: 0,
                            tokens: 1,
                        },
                    ],
                })
                .collect(),
        };
        bd.calibrate(Some(2), Some(8_192));
        assert!(bd.counted);
        assert_eq!(bd.tokens, 2);
        let part_sum: u64 = bd.parts.iter().map(|p| p.tokens).sum();
        assert_eq!(part_sum, 2);
        assert_eq!(
            bd.parts.iter().map(|p| p.tokens).collect::<Vec<_>>(),
            vec![1, 1, 0, 0]
        );
        for part in &bd.parts {
            let item_sum: u64 = part.items.iter().map(|i| i.tokens).sum();
            assert_eq!(item_sum, part.tokens);
        }
    }

    #[test]
    fn distribute_hamilton_invariant_across_small_edge_cases() {
        for (weights, target) in [
            (vec![1, 1, 1, 1], 2),
            (vec![1, 1, 1, 1, 1, 1], 3),
            (vec![1, 1, 1], 2),
            (vec![3, 3, 3, 3], 5),
            (vec![10, 0, 20], 5),
            (vec![0, 0, 0], 4),
            (vec![5, 5], 0),
        ] {
            let out = distribute_hamilton(&weights, target);
            assert_eq!(out.len(), weights.len());
            assert_eq!(out.iter().sum::<u64>(), target);
        }
    }
}
