//! `Slot::Tools` 工具组归一化与存量迁移（纯 Rust，供 `ui-decl#invoke-action("mcp-tool-groups-normalize")` 调用）。

use serde_json::Value;
use zenpie_decl::{Assignment, LoadMode, Targets, assignments_of};
use zenpie_plugins_kit::str_of;

use crate::{TOOL_PREFIX, cat2, cat4, sort_strings_dedup, u_str};

fn sort_keyed_vecs<T>(items: &mut [(String, T)]) {
    for i in 1..items.len() {
        let mut j = i;
        while j > 0 && items[j - 1].0 > items[j].0 {
            items.swap(j - 1, j);
            j -= 1;
        }
    }
}

fn vec_has(items: &[String], target: &str) -> bool {
    items.iter().any(|s| s == target)
}

fn vec_push_uniq(items: &mut Vec<String>, val: String) {
    if !vec_has(items, &val) {
        items.push(val);
    }
}

/// 手写构造 `Assignment` 的规范 JSON，避免引入 `serde::Serialize` 单态化代码膨胀。
pub(crate) fn assignment_to_json(a: &Assignment) -> Value {
    let targets = match &a.targets {
        Targets::Specific { agents } => jobj!(
            "mode": "specific",
            "agents": crate::strs_to_json(agents),
        ),
        _ => jobj!("mode": "global"),
    };
    jobj!(
        "id": a.id.as_str(),
        "label": a.label.as_str(),
        "enabled": a.enabled,
        "targets": targets,
        "load_mode": a.load_mode.as_str(),
    )
}

/// 工具插件停用或卸载时的界面状态后缀（落盘与重新启用时剥离）。
pub const DETACHED_PLUGIN_SUFFIX: &str = "（插件未启用）";

/// 剥离末尾可能残留的「（插件未启用）」临时后缀。
pub fn strip_detached_plugin_suffix(label: &str) -> &str {
    let mut s = label.trim();
    while let Some(stripped) = s.strip_suffix(DETACHED_PLUGIN_SUFFIX) {
        s = stripped.trim();
    }
    s
}

/// 提取 `tool:*` 分配 ID 所属的工具插件 ID（兼容 `tool:<plugin_id>` 与 `tool:<plugin_id>::<tool>`）。
pub fn tool_plugin_id(assignment_id: &str) -> Option<&str> {
    let rest = assignment_id.trim().strip_prefix(TOOL_PREFIX)?;
    rest.split("::")
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_legacy_single_tool_label(label: &str) -> bool {
    matches!(
        strip_detached_plugin_suffix(label)
            .to_ascii_lowercase()
            .as_str(),
        "" | "web search"
            | "web_search"
            | "fetch"
            | "web fetch"
            | "web_fetch"
            | "fetch web page"
            | "fetch_web_page"
            | "generate image"
            | "generate_image"
            | "generate video"
            | "generate_video"
            | "generation result"
            | "generation_result"
    )
}

#[derive(Debug, Clone)]
struct ReflectedToolMeta {
    plugin_id: String,
    plugin_name: String,
    name: String,
    title: Option<String>,
    description: String,
}

impl ReflectedToolMeta {
    fn from_json(v: &Value) -> Option<Self> {
        let raw_pid = str_of(v, "plugin_id").trim();
        let tool_id = str_of(v, "tool_id").trim();
        let plugin_id = if !raw_pid.is_empty() {
            raw_pid.to_string()
        } else {
            tool_plugin_id(tool_id)?.to_string()
        };
        let name = str_of(v, "name").trim().to_string();
        if plugin_id.is_empty() || name.is_empty() {
            return None;
        }
        Some(Self {
            plugin_id,
            plugin_name: str_of(v, "plugin_name").trim().to_string(),
            name,
            title: v
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            description: str_of(v, "description").trim().to_string(),
        })
    }
}

fn friendly_single_tool_name(tool: &ReflectedToolMeta) -> String {
    match tool.name.trim() {
        "web_search" => "实时网页搜索".to_string(),
        "fetch" => "网页正文抓取".to_string(),
        "generate_image" => "AI 图像生成".to_string(),
        "generate_video" => "AI 视频生成".to_string(),
        "generation_result" => "生成结果查询".to_string(),
        other => tool
            .title
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(other)
            .to_string(),
    }
}

fn friendly_tool_plugin_label(
    plugin_id: &str,
    plugin_name: &str,
    tools: &[&ReflectedToolMeta],
) -> String {
    let has_search = tools.iter().any(|t| t.name == "web_search");
    let has_fetch = tools.iter().any(|t| t.name == "fetch");
    if has_search && has_fetch {
        return "联网搜索与网页抓取".to_string();
    }
    let cleaned = strip_detached_plugin_suffix(plugin_name);
    if !cleaned.is_empty() && cleaned != plugin_id && !is_legacy_single_tool_label(cleaned) {
        return cleaned.to_string();
    }
    let has_image = tools.iter().any(|t| t.name == "generate_image");
    let has_video = tools.iter().any(|t| t.name == "generate_video");
    if has_image && has_video {
        return "图像与视频生成".to_string();
    }
    if let [single] = tools {
        return friendly_single_tool_name(single);
    }
    if !cleaned.is_empty() && !is_legacy_single_tool_label(cleaned) {
        return cleaned.to_string();
    }
    plugin_id
        .strip_prefix("tools-")
        .unwrap_or(plugin_id)
        .to_string()
}

fn reflected_tool_summary(tools: &[&ReflectedToolMeta]) -> String {
    if tools.is_empty() {
        return "所属扩展工具插件当前未启用，可在右侧详情中打开插件配置或移除旧条目".to_string();
    }
    let has_search = tools.iter().any(|t| t.name == "web_search");
    let has_fetch = tools.iter().any(|t| t.name == "fetch");
    if has_search && has_fetch {
        return "包含实时网页搜索与网页正文抓取两项能力，一次开关同步生效".to_string();
    }
    let has_image = tools.iter().any(|t| t.name == "generate_image");
    let has_video = tools.iter().any(|t| t.name == "generate_video");
    if has_image && has_video {
        return "包含 AI 图像生成、AI 视频生成与异步结果查询，一次分配同步生效".to_string();
    }
    match tools {
        [single] => {
            if !single.description.is_empty() {
                single.description.clone()
            } else if !single.plugin_name.is_empty() {
                single.plugin_name.clone()
            } else {
                friendly_single_tool_name(single)
            }
        }
        many => {
            let names: Vec<String> = many.iter().map(|t| friendly_single_tool_name(t)).collect();
            cat4(
                "包含 ",
                &names.join("、"),
                " 等 ",
                &cat2(&u_str(many.len()), " 项能力，一次分配同步生效"),
            )
        }
    }
}

fn canonical_agent_id(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("agent-")
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

fn legacy_bare_names_for_tools(tools: &[&ReflectedToolMeta]) -> Vec<String> {
    let mut names = Vec::new();
    for t in tools {
        vec_push_uniq(&mut names, t.name.clone());
        if t.name == "fetch" {
            vec_push_uniq(&mut names, "web_fetch".to_string());
        }
    }
    names
}

fn merge_tool_assignments(
    canonical_id: &str,
    default_label: &str,
    candidates: &[&Assignment],
    prefer_unified_label: bool,
) -> Assignment {
    if candidates.is_empty() {
        return Assignment {
            id: canonical_id.to_string(),
            label: default_label.to_string(),
            enabled: false,
            targets: Targets::Global,
            load_mode: LoadMode::Static,
        };
    }

    let per_tool_prefix = cat2(canonical_id, "::");
    let per_tool_candidates: Vec<&Assignment> = candidates
        .iter()
        .copied()
        .filter(|a| a.id.starts_with(&per_tool_prefix))
        .collect();
    let exact = candidates.iter().copied().find(|a| a.id == canonical_id);

    if per_tool_candidates.is_empty()
        && let Some(exact) = exact
    {
        let cleaned = strip_detached_plugin_suffix(&exact.label);
        let label = if cleaned.is_empty()
            || (prefer_unified_label && is_legacy_single_tool_label(cleaned))
        {
            default_label.to_string()
        } else {
            cleaned.to_string()
        };
        return Assignment {
            id: canonical_id.to_string(),
            label,
            ..exact.clone()
        };
    }

    let effective_pool: Vec<&Assignment> = if !per_tool_candidates.is_empty() {
        per_tool_candidates
    } else {
        candidates.to_vec()
    };

    let enabled = effective_pool.iter().any(|a| a.enabled);
    let active_iter: Vec<&Assignment> = if enabled {
        effective_pool
            .iter()
            .copied()
            .filter(|a| a.enabled)
            .collect()
    } else {
        effective_pool
    };

    let targets = if active_iter
        .iter()
        .any(|a| matches!(a.targets, Targets::Global))
    {
        Targets::Global
    } else {
        let mut union_agents = Vec::new();
        for a in &active_iter {
            if let Targets::Specific { agents } = &a.targets {
                for agent in agents {
                    let norm = canonical_agent_id(agent);
                    if !norm.is_empty() {
                        vec_push_uniq(&mut union_agents, norm);
                    }
                }
            }
        }
        sort_strings_dedup(&mut union_agents);
        Targets::Specific {
            agents: union_agents,
        }
    };

    let load_mode = if active_iter.iter().any(|a| a.load_mode == LoadMode::Dynamic) {
        LoadMode::Dynamic
    } else {
        LoadMode::Static
    };

    let label = if prefer_unified_label {
        default_label.to_string()
    } else {
        exact
            .map(|a| strip_detached_plugin_suffix(&a.label))
            .filter(|s| !s.is_empty() && !is_legacy_single_tool_label(s))
            .map(str::to_string)
            .or_else(|| {
                active_iter.iter().find_map(|a| {
                    let t = strip_detached_plugin_suffix(&a.label);
                    (!t.is_empty() && !is_legacy_single_tool_label(t)).then(|| t.to_string())
                })
            })
            .unwrap_or_else(|| default_label.to_string())
    };

    Assignment {
        id: canonical_id.to_string(),
        label,
        enabled,
        targets,
        load_mode,
    }
}

struct GroupSpec<'a> {
    canonical_id: String,
    plugin_id: &'a str,
    default_label: &'a str,
    summary: String,
    detached: bool,
}

#[inline(never)]
fn push_group_entry(
    groups: &mut Vec<Value>,
    group_assignments: &mut Vec<Value>,
    spec: GroupSpec<'_>,
    candidates: &[&Assignment],
    legacy_ids: Vec<Value>,
) {
    let merged = merge_tool_assignments(
        &spec.canonical_id,
        spec.default_label,
        candidates,
        !spec.detached,
    );
    let display_label = if spec.detached && !merged.label.contains(DETACHED_PLUGIN_SUFFIX) {
        cat2(&merged.label, DETACHED_PLUGIN_SUFFIX)
    } else if spec.detached {
        merged.label.clone()
    } else {
        spec.default_label.to_string()
    };
    let merged_json = assignment_to_json(&merged);
    group_assignments.push(merged_json.clone());
    groups.push(jobj!(
        "id": spec.canonical_id,
        "plugin_id": spec.plugin_id,
        "label": display_label,
        "summary": spec.summary,
        "detached": spec.detached,
        "assignment": merged_json,
        "legacy_ids": legacy_ids,
    ));
}

/// `ui-decl#invoke-action("mcp-tool-groups-normalize")` 实现：
/// 将 `Slot::Tools` 插件工具及存量 `tool:<pid>::<name>` / 裸工具名（如 `web_search`、`fetch`）
/// 统一归并为插件级 `tool:<plugin_id>` 分组并清理已剥离的展示后缀。
pub fn tool_groups_normalize_action(call: &Value) -> Value {
    let settings = call.get("settings").unwrap_or(&Value::Null);
    let mut assigned = assignments_of(settings);
    let tools: Vec<ReflectedToolMeta> = call
        .get("reflected_tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(ReflectedToolMeta::from_json)
                .collect()
        })
        .unwrap_or_default();

    let mut by_plugin: Vec<(String, Vec<&ReflectedToolMeta>)> = Vec::new();
    for t in &tools {
        if let Some((_, list)) = by_plugin.iter_mut().find(|(k, _)| k == &t.plugin_id) {
            list.push(t);
        } else {
            by_plugin.push((t.plugin_id.clone(), vec![t]));
        }
    }
    sort_keyed_vecs(&mut by_plugin);

    // 处理可选 upsert（保存插件级分配时清理陈旧 per-tool 与裸工具名记录）
    if let Some(raw_upsert) = call.get("upsert").filter(|v| v.is_object())
        && let Ok(mut up) = serde_json::from_value::<Assignment>(raw_upsert.clone())
    {
        up.label = strip_detached_plugin_suffix(&up.label).to_string();
        if let Some(pid) = tool_plugin_id(&up.id).map(str::to_string) {
            let canonical_id = cat2(TOOL_PREFIX, &pid);
            let per_tool_prefix = cat2(&canonical_id, "::");
            let bare_legacy: Vec<String> = by_plugin
                .iter()
                .find(|(k, _)| k == &pid)
                .map(|(_, list)| legacy_bare_names_for_tools(list))
                .unwrap_or_default();
            let extra_legacy: Vec<String> = call
                .get("legacy_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let keep_exact_per_tool = up.id.starts_with(&per_tool_prefix);
            assigned.retain(|a| {
                a.id != up.id
                    && (keep_exact_per_tool
                        || (a.id != canonical_id
                            && !a.id.starts_with(&per_tool_prefix)
                            && !vec_has(&bare_legacy, &a.id)
                            && !vec_has(&extra_legacy, &a.id)))
            });
            assigned.push(up);
        } else {
            assigned.retain(|a| a.id != up.id);
            assigned.push(up);
        }
    }

    let mut groups = Vec::new();
    let mut group_assignments = Vec::new();
    let mut consumed_ids = Vec::new();
    for (pid, plugin_tools) in &by_plugin {
        let canonical_id = cat2(TOOL_PREFIX, pid);
        let per_tool_prefix = cat2(&canonical_id, "::");
        let bare_names = legacy_bare_names_for_tools(plugin_tools);
        let plugin_name = plugin_tools
            .iter()
            .find(|t| !t.plugin_name.is_empty())
            .map_or("", |t| t.plugin_name.as_str());
        let label = friendly_tool_plugin_label(pid, plugin_name, plugin_tools);
        let summary = reflected_tool_summary(plugin_tools);

        let mut candidates: Vec<&Assignment> = Vec::new();
        let mut legacy_ids = Vec::new();
        for a in &assigned {
            if a.id == canonical_id {
                candidates.push(a);
                vec_push_uniq(&mut consumed_ids, a.id.clone());
            } else if a.id.starts_with(&per_tool_prefix) || vec_has(&bare_names, &a.id) {
                candidates.push(a);
                legacy_ids.push(Value::String(a.id.clone()));
                vec_push_uniq(&mut consumed_ids, a.id.clone());
            }
        }
        push_group_entry(
            &mut groups,
            &mut group_assignments,
            GroupSpec {
                canonical_id,
                plugin_id: pid.as_str(),
                default_label: &label,
                summary,
                detached: false,
            },
            &candidates,
            legacy_ids,
        );
    }

    // 停用或卸载后仍留在 settings 里的 tool:* 记录
    let mut detached_by_pid: Vec<(String, Vec<&Assignment>)> = Vec::new();
    for a in &assigned {
        if vec_has(&consumed_ids, &a.id) {
            continue;
        }
        if let Some(pid) = tool_plugin_id(&a.id) {
            if let Some((_, list)) = detached_by_pid.iter_mut().find(|(k, _)| k == pid) {
                list.push(a);
            } else {
                detached_by_pid.push((pid.to_string(), vec![a]));
            }
        }
    }
    sort_keyed_vecs(&mut detached_by_pid);
    for (pid, cands) in detached_by_pid {
        let canonical_id = cat2(TOOL_PREFIX, &pid);
        let fallback_label = pid.strip_prefix("tools-").unwrap_or(&pid).to_string();
        let legacy_ids: Vec<Value> = cands
            .iter()
            .filter(|a| a.id != canonical_id)
            .map(|a| Value::String(a.id.clone()))
            .collect();
        push_group_entry(
            &mut groups,
            &mut group_assignments,
            GroupSpec {
                canonical_id,
                plugin_id: &pid,
                default_label: &fallback_label,
                summary: reflected_tool_summary(&[]),
                detached: true,
            },
            &cands,
            legacy_ids,
        );
    }

    // 构造归一后的完整 assignments 列表
    let mut normalized = Vec::new();
    for a in &assigned {
        if tool_plugin_id(&a.id).is_none() && !vec_has(&consumed_ids, &a.id) {
            let mut clean = a.clone();
            clean.label = strip_detached_plugin_suffix(&clean.label).to_string();
            normalized.push(assignment_to_json(&clean));
        }
    }
    normalized.extend(group_assignments);

    jobj!(
        "groups": groups,
        "normalized_assignments": normalized,
    )
}
