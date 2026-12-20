//! `router-core` 设置页声明式界面（FormSettings 模板 + `zenpie-decl 1.1` `status` / `actions` 与纯校验动作）。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

use crate::config::{DecisionConfig, effective_global_capacity};
use crate::routing::{aliases, candidate_protocols, routes};
use crate::{is_peer, peer_id_of, str_field};

pub(crate) fn describe_candidate(c: &Value) -> String {
    let model = str_field(c, "model").unwrap_or("—");
    let protos = candidate_protocols(c);
    let suffix = if protos.is_empty() || (!is_peer(c) && protos == ["openai"]) {
        String::new()
    } else {
        format!(" [{}]", protos.join(", "))
    };
    if is_peer(c) {
        return format!(
            "远程服务器 {}/{model}{suffix}",
            peer_id_of(c).unwrap_or("?")
        );
    }
    format!(
        "{}/{}:{model}{suffix}",
        str_field(c, "plugin").unwrap_or("?"),
        str_field(c, "provider").unwrap_or("?")
    )
}

/// 设置页声明（FormSettings 模板 + `zenpie-decl 1.1` `status` 视图）。
pub fn describe(settings: &Value) -> Value {
    describe_with_status(settings, None, 0)
}

/// 带实时熔断与会话亲和指标的声明式界面描述。
pub fn describe_with_status(
    settings: &Value,
    runtime_status: Option<&Value>,
    demoted_candidates: usize,
) -> Value {
    let all_routes = routes(settings);
    let mut decision_groups = 0usize;
    let rows: Vec<Value> = all_routes
        .iter()
        .map(|r| {
            let cands = r
                .get("candidates")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let chain = cands
                .iter()
                .map(describe_candidate)
                .collect::<Vec<_>>()
                .join(" → ");
            let cross_zone = r
                .get("allow_cross_zone_fallback")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || cands.iter().any(|c| {
                    c.get("allow_cross_zone_fallback")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                });
            let (dec_col, aff_col) = match DecisionConfig::from_route(r, settings) {
                Some(cfg) => {
                    decision_groups += 1;
                    let kind_label = cfg.kind.map_or("未配置", |k| k.label());
                    let model_label = if cfg.model.is_empty() {
                        "—"
                    } else {
                        cfg.model.as_str()
                    };
                    (
                        format!("{kind_label} · {model_label}（≤{}ms）", cfg.timeout_ms),
                        format!("滑动 {}s", cfg.affinity_ttl_secs),
                    )
                }
                None => ("未开启".to_string(), "—".to_string()),
            };
            json!([
                r.get("name").and_then(Value::as_str).unwrap_or("—"),
                r.get("strategy")
                    .and_then(Value::as_str)
                    .unwrap_or("failover"),
                if chain.is_empty() {
                    "—".to_string()
                } else {
                    chain
                },
                if cross_zone {
                    "允许"
                } else {
                    "禁止（默认）"
                },
                dec_col,
                aff_col
            ])
        })
        .collect();
    let alias_rows: Vec<Value> = aliases(settings)
        .map(|m| {
            m.iter()
                .map(|(k, v)| json!([k, v.as_str().unwrap_or("—")]))
                .collect()
        })
        .unwrap_or_default();

    let mut open_breakers = Vec::new();
    if let Some(groups) = runtime_status
        .and_then(|s| s.get("groups"))
        .and_then(Value::as_array)
    {
        for g in groups {
            if g.get("breaker_state").and_then(Value::as_str) == Some("open")
                && let Some(name) = g.get("name").and_then(Value::as_str)
            {
                open_breakers.push(name.to_string());
            }
        }
    }
    let affinity_summary = runtime_status
        .and_then(|s| s.get("affinity"))
        .map(|a| {
            let entries = a.get("entries").and_then(Value::as_u64).unwrap_or(0);
            let cap = a.get("capacity").and_then(Value::as_u64).unwrap_or(0);
            let hits = a.get("hits").and_then(Value::as_u64).unwrap_or(0);
            format!("{entries} / {cap} 条会话（命中 {hits} 次）")
        })
        .unwrap_or_else(|| format!("上限 {} 条会话", effective_global_capacity(settings)));

    let mut notices = Vec::new();
    if !open_breakers.is_empty() {
        notices.push(format!(
            "以下模型路线的智能选路因连续异常暂时暂停：{}",
            open_breakers.join("、")
        ));
    }
    if demoted_candidates > 0 {
        notices.push(format!(
            "当前有 {demoted_candidates} 个备用模型因连续失败已自动靠后排序。"
        ));
    }
    let tone = if !open_breakers.is_empty() || demoted_candidates > 0 {
        "warn"
    } else if all_routes.is_empty() {
        "neutral"
    } else {
        "ok"
    };
    let default_route = settings
        .get("default_route")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("—");

    let status_prefix = if !open_breakers.is_empty() || demoted_candidates > 0 {
        "部分路线已自动切换备用"
    } else {
        "运行正常"
    };

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "模型路线", "children": [
                {"type": "table", "columns": ["模型别名", "分配方式", "备用顺序", "切换到远程服务器备用", "智能选路", "连续对话保持"], "rows": rows}
            ]},
            {"type": "section", "title": "模型别名", "children": [
                {"type": "table", "columns": ["别名", "指向"], "rows": alias_rows}
            ]},
            {"type": "key_value", "label": "默认路线", "value": default_route}
        ],
        "status": {
            "summary": format!(
                "{status_prefix} · {} 条路线 · {} 个别名 · {decision_groups} 条已开智能选路",
                all_routes.len(),
                alias_rows.len()
            ),
            "tone": tone,
            "items": [
                {
                    "label": "模型路线 / 别名",
                    "value": format!("{} / {}", all_routes.len(), alias_rows.len()),
                    "tone": if all_routes.is_empty() { "neutral" } else { "ok" },
                    "mono": true
                },
                {
                    "label": "默认路线",
                    "value": default_route,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "暂停中的智能选路",
                    "value": format!("{} / {decision_groups}", open_breakers.len()),
                    "tone": if open_breakers.is_empty() { "ok" } else { "warn" },
                    "mono": true
                },
                {
                    "label": "已保持的连续会话",
                    "value": affinity_summary,
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": notices
        },
        "actions": [
            {
                "id": "edit_route",
                "label": "编辑模型路线",
                "description": "配置模型路线的分配方式、备用候选与远程服务器备用切换。",
                "style": "primary",
                "inputs": [
                    {
                        "key": "name",
                        "label": "模型别名 / 路线名",
                        "kind": { "type": "text" },
                        "required": true,
                        "placeholder": "例如 fast、coding 或 gpt-5"
                    },
                    {
                        "key": "strategy",
                        "label": "分配方式",
                        "kind": {
                            "type": "select",
                            "options": [
                                {
                                    "value": "failover",
                                    "label": "按顺序故障转移",
                                    "description": "优先第一项，异常自动切下一项"
                                },
                                {
                                    "value": "round_robin",
                                    "label": "轮询分摊",
                                    "description": "在多个候选之间轮流分配"
                                },
                                {
                                    "value": "random",
                                    "label": "随机分配",
                                    "description": "从可用候选中随机选取"
                                }
                            ]
                        },
                        "default": "failover",
                        "required": true
                    },
                    {
                        "key": "allow_cross_zone_fallback",
                        "label": "允许切换到远程服务器备用",
                        "kind": { "type": "bool" },
                        "default": false,
                        "description": "仅在显式开启时允许自动切换到远程服务器备用"
                    }
                ]
            },
            {
                "id": "edit_alias",
                "label": "编辑模型别名",
                "description": "将模型别名指向已有路线或具体模型。",
                "style": "default",
                "inputs": [
                    {
                        "key": "alias",
                        "label": "模型别名",
                        "kind": { "type": "text" },
                        "required": true,
                        "placeholder": "例如 default-chat"
                    },
                    {
                        "key": "target",
                        "label": "目标路线或模型",
                        "kind": { "type": "text" },
                        "required": true,
                        "placeholder": "例如 claude-sonnet-4"
                    }
                ]
            },
            {
                "id": "set_default_route",
                "label": "默认路线",
                "description": "设置请求未指定模型时使用的默认路线。",
                "style": "default",
                "inputs": [
                    {
                        "key": "default_route",
                        "label": "默认模型路线",
                        "kind": { "type": "text" },
                        "placeholder": "未指定模型时使用的默认路线"
                    }
                ]
            }
        ]
    })
}

fn clean_identifier(raw: Option<&str>, field_label: &str) -> Result<String, PluginError> {
    let trimmed = raw.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        return Err(PluginError::invalid_input(format!("{field_label}不能为空")));
    }
    if trimmed.len() > 128 {
        return Err(PluginError::invalid_input(format!(
            "{field_label}长度不能超过 128 个字符"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(PluginError::invalid_input(format!(
            "{field_label}不能包含控制字符"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_route_action(input: &Value) -> Result<Value, PluginError> {
    let name = clean_identifier(input.get("name").and_then(Value::as_str), "路线名")?;
    let raw_strategy = input
        .get("strategy")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("failover")
        .to_ascii_lowercase();
    let strategy = match raw_strategy.as_str() {
        "failover" | "round_robin" | "random" => raw_strategy,
        other => {
            return Err(PluginError::invalid_input(format!(
                "不支持的分配方式 `{other}`（可选：failover、round_robin、random）"
            )));
        }
    };
    let allow_cross_zone_fallback = match input.get("allow_cross_zone_fallback") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err(PluginError::invalid_input(
                "allow_cross_zone_fallback 必须是布尔值",
            ));
        }
    };
    let candidates = input
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or_else(|| PluginError::invalid_input("请至少添加一个候选模型"))?;
    if candidates.is_empty() {
        return Err(PluginError::invalid_input("请至少添加一个候选模型"));
    }
    let original_name = input
        .get("original_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(existing) = input.get("existing_names").and_then(Value::as_array) {
        let duplicate = existing
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .any(|existing_name| existing_name == name && original_name != Some(existing_name));
        if duplicate {
            return Err(PluginError::invalid_input(format!(
                "模型路线 `{name}` 已存在，请更换名称"
            )));
        }
    }
    Ok(json!({
        "name": name,
        "strategy": strategy,
        "allow_cross_zone_fallback": allow_cross_zone_fallback,
    }))
}

fn validate_alias_action(input: &Value) -> Result<Value, PluginError> {
    let alias = clean_identifier(input.get("alias").and_then(Value::as_str), "模型别名")?;
    let target = clean_identifier(
        input.get("target").and_then(Value::as_str),
        "目标路线或模型",
    )?;
    if alias == target {
        return Err(PluginError::invalid_input("模型别名不能指向自身"));
    }

    let mut graph: BTreeMap<String, String> = BTreeMap::new();
    if let Some(existing) = input.get("existing_aliases").and_then(Value::as_object) {
        for (k, v) in existing {
            let k_trim = k.trim();
            if let Some(v_str) = v.as_str().map(str::trim)
                && !k_trim.is_empty()
                && !v_str.is_empty()
            {
                graph.insert(k_trim.to_string(), v_str.to_string());
            }
        }
    }
    graph.insert(alias.clone(), target.clone());

    let mut visited = BTreeSet::new();
    visited.insert(alias.as_str());
    let mut cursor = target.as_str();
    while let Some(next) = graph.get(cursor).map(String::as_str) {
        if !visited.insert(cursor) || next == alias.as_str() {
            return Err(PluginError::invalid_input(format!(
                "模型别名 `{alias}` → `{target}` 存在循环指向"
            )));
        }
        cursor = next;
    }

    Ok(json!({
        "alias": alias,
        "target": target,
    }))
}

/// 分发 `ui-decl::invoke-action` 纯校验动作（兼容 `{"call": {...}}` 包装与直传格式）。
pub fn invoke_action(args: &Value) -> Result<Value, PluginError> {
    let call = args.get("call").filter(|v| v.is_object()).unwrap_or(args);
    let action = call
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let input = call
        .get("input")
        .or_else(|| call.get("inputs"))
        .unwrap_or(call);
    match action {
        "validate_route" => validate_route_action(input),
        "validate_alias" => validate_alias_action(input),
        _ => Err(PluginError::unsupported(format!(
            "router-core 不支持界面动作 `{action}`"
        ))),
    }
}
