//! 上下文预览片段的分级预算与按新到旧（recency-first）裁剪器。
//!
//! 解决旧版“先到先得吃光 256 KiB”导致大体积 `tools` / `system` 与早期轮次饿死最新轮次的缺陷：
//! 1. **解析期有界暂存**：按分区独立暂存且为对话/文件/工具输出保留最新片段，防止超大请求撑爆 Wasm 线性内存；
//! 2. **键对齐展示项**：先生成最终 `<= MAX_PART_ITEMS` 的展示条目，再将超限折叠项统一归入 `earlier` / `other`，
//!    消除无法被点击的死键占用预算；
//! 3. **两阶段水填充分配**：
//!    - 阶段 1 按分区软配额优先保障可见条目（`chat` 优先最新轮次，广度优先覆盖每轮核心片段）；
//!    - 阶段 2 将未用完的预算按 `chat -> results -> files -> system/memory/skills -> tools -> 折叠项` 顺序溢出分配；
//!    - 若条目尚无任何片段且剩余预算足以容纳摘要，则按 UTF-8 字符边界安全截断拟合，避免整条落空。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde_json::{Value, json};

use super::helpers::scrub_preview_secrets;
use super::{PieceAcc, format_truncation_suffix};

/// 单个预览片段最大字符数。
pub(super) const MAX_PREVIEW_PIECE_CHARS: usize = 8_000;
/// 单次请求全部预览片段总字节预算（远低于宿主 1 MiB 易失存储单键上限）。
pub(super) const MAX_TOTAL_PREVIEW_BYTES: usize = 256 * 1024;

/// 拟合截断时要求保留的最小有效正文字节数，避免输出过短无意义片段。
const MIN_FIT_PIECE_TEXT_BYTES: usize = 192;
/// 时序分区（`chat` / `results` / `files`）在解析期允许暂存的最大字节数（约束超大请求下的 Wasm 内存峰值）。
const MAX_STAGED_BYTES_PER_RECENCY_KIND: usize = MAX_TOTAL_PREVIEW_BYTES;
/// 非时序分区（`tools` / `system` / `memory` / `skills`）在解析期允许暂存的最大字节数。
const MAX_STAGED_BYTES_PER_STATIC_KIND: usize = MAX_TOTAL_PREVIEW_BYTES * 2;
/// 单个 `tools` 条目（如大型 MCP 服务组）解析期最多保留的样例工具定义条数，防止单一分组挤占其他工具。
const MAX_STAGED_PIECES_PER_TOOL_ITEM: usize = 8;

/// 阶段 1 分区软配额（总和严格等于 `MAX_TOTAL_PREVIEW_BYTES` = 256 KiB）。
/// 未用完的配额全部自动进入阶段 2 全局溢出池。
const PASS1_SOFT_QUOTAS: &[(&str, usize)] = &[
    ("chat", 112 * 1024),
    ("results", 40 * 1024),
    ("files", 40 * 1024),
    ("system", 24 * 1024),
    ("memory", 16 * 1024),
    ("skills", 8 * 1024),
    ("tools", 16 * 1024),
];

/// 阶段 2 溢出池分发优先级（最新对话与工具结果优先于冗余工具 Schema）。
const SPILLOVER_KIND_ORDER: &[&str] = &[
    "chat", "results", "files", "system", "memory", "skills", "tools",
];

type ItemKey = (String, String);
type SectionKey = (&'static str, String, String);
type SequencedPiece = (u64, PieceAcc);

#[derive(Debug, Clone)]
struct StagedPiece {
    seq: u64,
    key: ItemKey,
    piece: PieceAcc,
    est_bytes: usize,
}

/// 单个分区在 `finish()` 折叠完成后的可见条目清单。
pub(super) struct RenderedPartKeys {
    pub(super) visible: Vec<(String, String)>,
    pub(super) folded_key: Option<(String, String)>,
}

/// 解析期有界预览暂存器（仅在 `include_preview == true` 时收集）。
pub(super) struct PreviewCollector {
    enabled: bool,
    next_seq: u64,
    by_kind: BTreeMap<&'static str, VecDeque<StagedPiece>>,
    kind_bytes: BTreeMap<&'static str, usize>,
    tool_item_counts: BTreeMap<(String, String), usize>,
}

impl PreviewCollector {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            next_seq: 0,
            by_kind: BTreeMap::new(),
            kind_bytes: BTreeMap::new(),
            tool_item_counts: BTreeMap::new(),
        }
    }

    pub(super) fn push(
        &mut self,
        kind: &'static str,
        tag: String,
        name: String,
        mut piece: PieceAcc,
    ) {
        if !self.enabled {
            return;
        }
        let key = (tag, name);
        if kind == "tools" {
            let count = self.tool_item_counts.entry(key.clone()).or_insert(0);
            if *count >= MAX_STAGED_PIECES_PER_TOOL_ITEM {
                return;
            }
            *count += 1;
        }

        if piece.role != "sealed" && !piece.text.is_empty() {
            piece.text = scrub_preview_secrets(&piece.text);
        }
        truncate_piece_to_max_chars(&mut piece, MAX_PREVIEW_PIECE_CHARS);
        let est_bytes = piece_bytes(&piece);
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);

        let queue = self.by_kind.entry(kind).or_default();
        let total = self.kind_bytes.entry(kind).or_insert(0);

        if is_recency_kind(kind) {
            // 时序类分区（chat / results / files）：超暂存上限时淘汰最旧片段，确保最新轮次常驻暂存区。
            queue.push_back(StagedPiece {
                seq,
                key,
                piece,
                est_bytes,
            });
            *total = total.saturating_add(est_bytes);
            while *total > MAX_STAGED_BYTES_PER_RECENCY_KIND && queue.len() > 1 {
                if let Some(evicted) = queue.pop_front() {
                    *total = total.saturating_sub(evicted.est_bytes);
                }
            }
        } else if total.saturating_add(est_bytes) <= MAX_STAGED_BYTES_PER_STATIC_KIND
            || queue.is_empty()
        {
            queue.push_back(StagedPiece {
                seq,
                key,
                piece,
                est_bytes,
            });
            *total = total.saturating_add(est_bytes);
        }
    }

    /// 按渲染后的最终条目键与两阶段水填充预算，产出总字节严格 `<= MAX_TOTAL_PREVIEW_BYTES` 的 `preview_sections`。
    pub(super) fn finish(
        mut self,
        rendered_parts: &BTreeMap<&'static str, RenderedPartKeys>,
    ) -> Vec<Value> {
        if !self.enabled || self.by_kind.is_empty() {
            return Vec::new();
        }

        let mut visible_queues: BTreeMap<&'static str, Vec<ItemQueue>> = BTreeMap::new();
        let mut folded_queues: BTreeMap<&'static str, Vec<ItemQueue>> = BTreeMap::new();

        for (&kind, part_keys) in rendered_parts {
            let Some(staged) = self.by_kind.remove(kind) else {
                continue;
            };
            if staged.is_empty() {
                continue;
            }
            let visible_set: BTreeSet<&(String, String)> = part_keys.visible.iter().collect();
            let mut by_item: BTreeMap<(String, String), Vec<(u64, PieceAcc)>> = BTreeMap::new();
            let mut folded_pieces: Vec<(u64, PieceAcc)> = Vec::new();

            for sp in staged {
                if visible_set.contains(&sp.key) {
                    by_item.entry(sp.key).or_default().push((sp.seq, sp.piece));
                } else if part_keys.folded_key.is_some() {
                    folded_pieces.push((sp.seq, sp.piece));
                }
            }

            let ordered = build_visible_item_queues(kind, &part_keys.visible, by_item);
            if !ordered.is_empty() {
                visible_queues.insert(kind, ordered);
            }

            if let Some(folded_key) = &part_keys.folded_key
                && !folded_pieces.is_empty()
            {
                // 折叠项（如 `earlier` / `other`）优先保留其中最新片段，放入阶段 2 末尾按余量填充。
                folded_pieces.reverse();
                folded_queues.insert(
                    kind,
                    vec![ItemQueue {
                        key: folded_key.clone(),
                        pending: VecDeque::from(folded_pieces),
                        selected: Vec::new(),
                    }],
                );
            }
        }

        let mut global_used: usize = 0;

        // 阶段 1：各分区在各自软配额内广度优先选择可见条目，避免 tools/system 饿死最新对话轮次。
        for &(kind, soft_quota) in PASS1_SOFT_QUOTAS {
            let cap = soft_quota.min(MAX_TOTAL_PREVIEW_BYTES.saturating_sub(global_used));
            if cap == 0 {
                break;
            }
            if let Some(queues) = visible_queues.get_mut(kind) {
                let mut rem = cap;
                allocate_breadth_first(queues, &mut rem);
                global_used = global_used.saturating_add(cap - rem);
            }
        }

        // 阶段 2a：未用完的预算优先溢出给可见条目（按 chat -> results -> files -> ... -> tools）。
        let mut spillover = MAX_TOTAL_PREVIEW_BYTES.saturating_sub(global_used);
        if spillover > 0 {
            for &kind in SPILLOVER_KIND_ORDER {
                if spillover == 0 {
                    break;
                }
                if let Some(queues) = visible_queues.get_mut(kind) {
                    allocate_breadth_first(queues, &mut spillover);
                }
            }
        }

        // 阶段 2b：若仍有富余预算，再回填折叠项（`earlier` / `other`），绝不挤占任何可见条目。
        if spillover > 0 {
            for &kind in SPILLOVER_KIND_ORDER {
                if spillover == 0 {
                    break;
                }
                if let Some(queues) = folded_queues.get_mut(kind) {
                    allocate_breadth_first(queues, &mut spillover);
                }
            }
        }

        // 汇总所有选中条目（按稳定字典序输出，且单条目内按原始 `seq` 升序还原阅读顺序）。
        let mut sections: BTreeMap<SectionKey, Vec<SequencedPiece>> = BTreeMap::new();
        for (kind, queues) in visible_queues.into_iter().chain(folded_queues) {
            for q in queues {
                if !q.selected.is_empty() {
                    sections.insert((kind, q.key.0, q.key.1), q.selected);
                }
            }
        }

        sections
            .into_iter()
            .map(|((kind, tag, item_name), mut pcs)| {
                pcs.sort_by_key(|(seq, _)| *seq);
                let pcs_json: Vec<Value> = pcs
                    .into_iter()
                    .map(|(_, pc)| {
                        json!({
                            "role": pc.role,
                            "name": pc.name,
                            "text": pc.text,
                            "size": pc.size,
                        })
                    })
                    .collect();
                json!({
                    "kind": kind,
                    "item_name": item_name,
                    "tag": tag,
                    "pieces": pcs_json,
                })
            })
            .collect()
    }
}

struct ItemQueue {
    key: (String, String),
    pending: VecDeque<(u64, PieceAcc)>,
    selected: Vec<(u64, PieceAcc)>,
}

fn is_recency_kind(kind: &str) -> bool {
    matches!(kind, "chat" | "results" | "files")
}

/// 按分区策略排定可见条目的优先级与单条目内片段抽取顺序：
/// - `chat`：按轮次号降序（最新轮次优先），单轮内先取首条（用户提问）与末条（最新回复），再补中间片段；
/// - `results` / `files`：按最近出现序号降序（最新工具输出 / 最近读取文件优先），单条目内新到旧；
/// - 其他分区（`system` / `memory` / `skills` / `tools`）：沿用界面展示顺位（Token 降序），单条目内保序。
fn build_visible_item_queues(
    kind: &'static str,
    rendered_visible: &[(String, String)],
    mut by_item: BTreeMap<(String, String), Vec<(u64, PieceAcc)>>,
) -> Vec<ItemQueue> {
    let mut ordered_keys: Vec<(usize, (String, String), u64)> = rendered_visible
        .iter()
        .enumerate()
        .filter_map(|(rank, key)| {
            let pcs = by_item.get(key)?;
            let max_seq = pcs.iter().map(|(seq, _)| *seq).max().unwrap_or(0);
            Some((rank, key.clone(), max_seq))
        })
        .collect();

    match kind {
        "chat" => {
            ordered_keys.sort_by(|a, b| {
                let ta = a.1.1.parse::<u64>().ok();
                let tb = b.1.1.parse::<u64>().ok();
                match (ta, tb) {
                    (Some(x), Some(y)) => y.cmp(&x),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)),
                }
            });
        }
        "results" | "files" => {
            ordered_keys.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        }
        _ => {}
    }

    let mut queues = Vec::with_capacity(ordered_keys.len());
    for (_, key, _) in ordered_keys {
        let Some(pcs) = by_item.remove(&key) else {
            continue;
        };
        let prioritized = prioritize_pieces_for_kind(kind, pcs);
        queues.push(ItemQueue {
            key,
            pending: prioritized,
            selected: Vec::new(),
        });
    }
    queues
}

fn prioritize_pieces_for_kind(
    kind: &'static str,
    mut pcs: Vec<(u64, PieceAcc)>,
) -> VecDeque<(u64, PieceAcc)> {
    match kind {
        "chat" if pcs.len() > 2 => {
            // 单轮对话：先保首条（用户提问）与末条（模型最终回复），再由新到旧补充中间思考与工具调用。
            let mut out = VecDeque::with_capacity(pcs.len());
            let first = pcs.remove(0);
            out.push_back(first);
            if let Some(last) = pcs.pop() {
                out.push_back(last);
            }
            for item in pcs.into_iter().rev() {
                out.push_back(item);
            }
            out
        }
        "results" | "files" => {
            pcs.reverse();
            VecDeque::from(pcs)
        }
        _ => VecDeque::from(pcs),
    }
}

/// 广度优先多轮分配：每轮按优先级为每个可见条目各分配 1 个片段，防止单个大条目耗尽整类预算；
/// 若某条目尚无任何片段且剩余预算足以容纳摘要，则安全截断拟合，避免整条落空。
fn allocate_breadth_first(queues: &mut [ItemQueue], remaining: &mut usize) {
    loop {
        if *remaining == 0 {
            break;
        }
        let mut progress = false;
        for q in queues.iter_mut() {
            let Some((seq, mut pc)) = q.pending.pop_front() else {
                continue;
            };
            let need = piece_bytes(&pc);
            if need <= *remaining {
                *remaining -= need;
                q.selected.push((seq, pc));
                progress = true;
            } else if q.selected.is_empty() && fit_truncate_piece(&mut pc, *remaining) {
                let fitted = piece_bytes(&pc);
                *remaining = remaining.saturating_sub(fitted);
                q.selected.push((seq, pc));
                progress = true;
            } else {
                // 当前片段超出剩余预算：放回队头留给阶段 2（若有更多预算），本轮继续尝试后续更小条目。
                q.pending.push_front((seq, pc));
            }
        }
        if !progress {
            break;
        }
    }
}

pub(super) fn piece_bytes(pc: &PieceAcc) -> usize {
    pc.text.len() + pc.name.len() + pc.role.len() + 32
}

fn truncate_piece_to_max_chars(pc: &mut PieceAcc, max_chars: usize) {
    if pc.role == "sealed" {
        return;
    }
    if pc.text.chars().count() > max_chars {
        let total_bytes = pc.size.max(pc.text.len() as u64);
        let cut = pc
            .text
            .char_indices()
            .nth(max_chars)
            .map_or(pc.text.len(), |(idx, _)| idx);
        let suffix = format_truncation_suffix(total_bytes);
        pc.text.truncate(cut);
        pc.text.push_str(&suffix);
        pc.size = total_bytes;
    }
}

/// 将过大的非密封片段按 UTF-8 字符边界安全裁短到 `max_bytes` 以内（含元信息与截断后缀）。
fn fit_truncate_piece(pc: &mut PieceAcc, max_bytes: usize) -> bool {
    if pc.role == "sealed" || pc.text.is_empty() {
        return false;
    }
    let total_bytes = pc.size.max(pc.text.len() as u64);
    let suffix = format_truncation_suffix(total_bytes);
    let overhead = pc.name.len() + pc.role.len() + 32 + suffix.len();
    let Some(avail_text_bytes) = max_bytes.checked_sub(overhead) else {
        return false;
    };
    if avail_text_bytes < MIN_FIT_PIECE_TEXT_BYTES {
        return false;
    }
    // 若先前已经过字符上限截断，先剥离旧后缀再重新截断，避免叠写两次截断提示。
    let base_len = pc.text.rfind("\n…[已截断，原长 ").unwrap_or(pc.text.len());
    let limit = avail_text_bytes.min(base_len);
    let mut cut = limit;
    while cut > 0 && !pc.text.is_char_boundary(cut) {
        cut -= 1;
    }
    if cut == 0 {
        return false;
    }
    pc.text.truncate(cut);
    pc.text.push_str(&suffix);
    pc.size = total_bytes;
    piece_bytes(pc) <= max_bytes
}
