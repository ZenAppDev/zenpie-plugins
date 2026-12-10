//! `router-core` 设置页声明式界面（FormSettings 模板 + `zenpie-decl 1.1` `status` 视图）。

use serde_json::{Value, json};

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
                .cloned()
                .unwrap_or_default();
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
        .iter()
        .map(|(k, v)| json!([k, v.as_str().unwrap_or("—")]))
        .collect();

    let mut open_breakers = Vec::new();
    if let Some(groups) = runtime_status
        .and_then(|s| s.get("groups"))
        .and_then(Value::as_array)
    {
        for g in groups {
            if g.get("breaker_state").and_then(Value::as_str) == Some("open")
                && let Some(name) = g.get("route").and_then(Value::as_str)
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
        "部分路线降级中"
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
        }
    })
}
