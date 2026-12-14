//! 上下文窗口构成模型与供应商实测 Token 线性校准（参考 `yetone/magpie` 算法）。
//!
//! - 持久化结构 [`ContextBreakdown`] 仅保存分区类型、条目名称/标签、归并计数与 Token 数，
//!   绝不包含任何提示词原文。
//! - 原文预览 [`ContextPreview`] 仅在用户显式开启且经宿主脱敏后，存放于 `mem.*` 易失内存键。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 上下文 8 大标准分区（展示顺序与主界面一致）。
pub const PART_ORDER: &[&str] = &[
    "system", "tools", "skills", "memory", "files", "results", "chat", "upstream",
];

/// 上游追加判定倍率阈值：实测输入达到估算 2.0 倍且差值 >= 1024 时视为上游额外注入。
const UPSTREAM_RATIO: f64 = 2.0;
/// 上游追加判定最小差值（Token）。
const UPSTREAM_MIN_DELTA: u64 = 1_024;
/// 每个分区最多保留的独立条目数（超出部分折叠为 `other` / `earlier`）。
pub const MAX_PART_ITEMS: usize = 24;

/// 单个上下文分区内的细粒度条目（如某个工具、MCP 服务组、指令文件、读取文件或对话轮次）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    /// 条目名称（工具名、MCP 服务名、文件路径或轮次号）。
    pub name: String,
    /// 语义标签（`mcp` / `read` / `shell` / `result` / `user` / `project` / `local` / `memory` / `skills` / `reminder` / `image` / `turn` / `turns` / `more`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tag: String,
    /// 归并计数（如 MCP 服务包含的工具数、同名工具返回次数或折叠的早期轮次数；`0` 或 `1` 时省略）。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub n: u32,
    /// 该条目占用的 Token 数（响应完成后按供应商实测值校准）。
    pub tokens: u64,
}

/// 上下文窗口的一个分区（8 类之一）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPart {
    /// 分区标识（`system` / `tools` / `skills` / `memory` / `files` / `results` / `chat` / `upstream`）。
    pub kind: String,
    /// 分区总 Token 数。
    pub tokens: u64,
    /// 按占用降序排列的细粒度条目（`chat` 按轮次升序）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ContextItem>,
}

/// 单次推理请求的上下文窗口构成快照（仅含元数据与 Token 占比，无原文）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBreakdown {
    /// 目标模型上下文窗口大小（未知时为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    /// 当前总输入 Token（未校准前为估算值，校准后等于供应商实测总输入 Token）。
    pub tokens: u64,
    /// 是否已使用供应商实测用量完成校准。
    #[serde(default, skip_serializing_if = "is_false")]
    pub counted: bool,
    /// 请求是否引用了服务端持久化历史（如 Responses `previous_response_id`）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub held: bool,
    /// 用户有效对话轮次数。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub turns: u32,
    /// 8 大分区明细。
    #[serde(default)]
    pub parts: Vec<ContextPart>,
}

/// 内存易失预览中的单个文本片段（已脱敏）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptPiece {
    /// 片段角色（`system` / `user` / `assistant` / `thinking` / `call` / `result` / `tool` / `image` / `sealed`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// 关联工具名（可选）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// 已脱敏且长度受限的文本内容。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// 密封块或被截断内容的原始字节数。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub size: u64,
}

/// 内存易失预览中的一个条目的片段集合。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPreviewSection {
    /// 所属分区（`system` / `tools` / `skills` / `memory` / `files` / `results` / `chat`）。
    pub kind: String,
    /// 条目名（与 [`ContextItem::name`] 对应）。
    pub item_name: String,
    /// 条目标签（与 [`ContextItem::tag`] 对应）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tag: String,
    /// 组成该条目的已脱敏片段。
    #[serde(default)]
    pub pieces: Vec<PromptPiece>,
}

/// 单条请求在 `mem.preview.<request_id>` 中保存的易失预览集合。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPreview {
    pub request_id: String,
    #[serde(default)]
    pub sections: Vec<ContextPreviewSection>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

impl ContextBreakdown {
    /// 从事件载荷 JSON 解析上下文构成；空值或非法结构返回 `None`。
    pub fn from_value(v: &Value) -> Option<Self> {
        if v.is_null() {
            return None;
        }
        let parsed: Self = serde_json::from_value(v.clone()).ok()?;
        if parsed.tokens == 0 && parsed.parts.is_empty() {
            return None;
        }
        Some(parsed)
    }

    /// 返回当前记录中已归属到 `upstream` 分区的 Token 数。
    pub fn upstream_tokens(&self) -> u64 {
        self.parts
            .iter()
            .find(|p| p.kind == "upstream")
            .map_or(0, |p| p.tokens)
    }

    /// 使用供应商实测总输入 Token 与模型上下文窗口校准各分区和条目。
    ///
    /// - 若未 `held`、当前尚未含 `upstream`、且 `counted >= 2.0 * est` 并且 `counted - est >= 1024`，
    ///   保留请求体估算的各分区大小，将多出的部分单独记入 `upstream` 分区；
    /// - 否则通过最大余数法（Hamilton）将各分区和条目按比例缩放至 `counted`，
    ///   严格保证各分区之和等于 `counted` 且每个分区下条目之和等于该分区大小。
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
}

/// Hamilton 最大余数法：按 `weights` 比例把 `target` 精确分配为整数，严格保证总和等于 `target`。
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

impl ContextBreakdown {
    /// 生成列表页使用的精简上下文摘要（仅保留分区汇总，省略细粒度 `items`）。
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
        let mut bd = sample_breakdown(400, 600, 500); // est = 1500
        // 11_300 >= 2.0 * 1500 && delta 9800 >= 1024 -> upstream part added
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
