use serde_json::{Value, json};

use crate::ledger::{TraceRing, UsageLedger, UsageSettings, format_usd, is_mcp_noise_target};

const CONFIG_SCHEMA_JSON: &str = r#"{"title":"用量记录与上下文分析","description":"本地保存请求历史、用途归因、Token 细分与 8 分区上下文占比（绝不保存提示词原文到磁盘）。","module":"default","fields":[{"key":"capture_prompt_preview","label":"在内存中暂存已脱敏上下文预览","description":"开启后可在请求详情中点击具体工具/系统提示词查看已脱敏片段；仅存于进程内存，关闭开关或退出即自动清空。","group":"隐私与预览","kind":{"type":"bool"},"default":true},{"key":"max_preview_entries","label":"内存预览保留条数","description":"内存中最多保留最近多少条请求的上下文预览（1 至 32 条）。","group":"隐私与预览","kind":{"type":"integer","min":1,"max":32},"default":12,"advanced":true},{"key":"max_traces","label":"本地请求历史上限","description":"本地最多保留的请求追踪与上下文构成记录条数（50 至 2000 条）。","group":"本地存储","kind":{"type":"integer","min":50,"max":2000},"default":500},{"key":"retention_days","label":"统计保留天数","description":"本地按小时聚合用量统计的保留天数（1 至 90 天）。","group":"本地存储","kind":{"type":"integer","min":1,"max":90},"default":90,"advanced":true},{"key":"model_prices","label":"自定义模型单价规则","description":"JSON 对象：键为 供应商/模型、*/模型、供应商/* 或裸模型名（支持末尾 * 通配），值为 {\"input\":单价,\"output\":单价,\"cache_read\":缓存读,\"cache_write\":缓存写,\"cache_write_1h\":1小时缓存写}（美元/百万 Token）或 [输入, 输出] 简写。优先于默认兜底单价。","group":"费用估算","kind":{"type":"json_object"},"default":"{}","advanced":true},{"key":"default_input_per_1m","label":"缺省输入单价（美元 / 百万 Token）","description":"当模型目录未提供费率时的默认估算单价，填 0 表示不估算。","group":"费用估算","kind":{"type":"number","min":0.0},"default":0.0,"advanced":true},{"key":"default_output_per_1m","label":"缺省输出单价（美元 / 百万 Token）","description":"当模型目录未提供费率时的默认估算单价，填 0 表示不估算。","group":"费用估算","kind":{"type":"number","min":0.0},"default":0.0,"advanced":true}],"actions":[]}"#;

const ACTIONS_JSON: &str = r#"[{"id":"usage-clear","label":"清空用量与上下文记录","description":"清除本地统计账本、请求历史以及内存中的脱敏预览缓存。","style":"danger","confirm":"确定要清空所有本地用量统计与请求历史吗？清空后无法恢复。"}]"#;

pub fn config_schema() -> Value {
    serde_json::from_str(CONFIG_SCHEMA_JSON).unwrap_or(Value::Null)
}

pub fn actions() -> Value {
    serde_json::from_str(ACTIONS_JSON).unwrap_or(Value::Null)
}

pub fn build_status_view(ledger: &UsageLedger, ring: &TraceRing, cfg: &UsageSettings) -> Value {
    let total_reqs = ledger.effective_total_requests();
    let failed_reqs = ledger.effective_total_failed_requests();
    let mcp_calls = ledger.effective_total_mcp_calls();
    let stored_traces = ring.valid_len();
    let total_tokens = ledger
        .total
        .input_tokens
        .saturating_add(ledger.total.output_tokens);
    let tone = if total_reqs == 0 { "neutral" } else { "ok" };
    let summary = if total_reqs == 0 {
        "暂未记录到任何请求".to_string()
    } else {
        format!(
            "累计 {} 次请求 · {} Token · 账单 {}",
            total_reqs,
            total_tokens,
            format_usd(ledger.total.billed_cost_usd)
        )
    };
    let preview_label = if cfg.capture_prompt_preview {
        format!("已开启（仅内存保留最近 {} 条）", cfg.max_preview_entries)
    } else {
        "已关闭（仅保存名称与 Token 占比）".to_string()
    };

    json!({
        "summary": summary,
        "tone": tone,
        "items": [
            {
                "label": "累计请求（含异常）",
                "value": format!("{total_reqs}（异常 {failed_reqs} · MCP {mcp_calls}）"),
                "tone": "neutral",
                "mono": true
            },
            {
                "label": "已缓存请求明细",
                "value": format!("{stored_traces} / {} 条", cfg.max_traces),
                "tone": "neutral",
                "mono": true
            },
            {
                "label": "Token 累计（输入 / 输出）",
                "value": format!("{} / {}", ledger.total.input_tokens, ledger.total.output_tokens),
                "tone": "neutral",
                "mono": true
            },
            {
                "label": "上下文预览缓存",
                "value": preview_label,
                "tone": "neutral",
                "mono": false
            }
        ],
        "notices": []
    })
}

pub fn build_ui_describe(ledger: &UsageLedger, ring: &TraceRing, cfg: &UsageSettings) -> Value {
    let by_model = ledger.by_model_summary();
    let mut sorted_models: Vec<(&String, &crate::ledger::UsageBucket)> = by_model
        .iter()
        .filter(|(m, b)| {
            let eff_requests = if m.as_str() == "unknown" || is_mcp_noise_target(m) {
                b.requests.saturating_sub(b.mcp_calls)
            } else {
                b.requests
            };
            eff_requests > 0
        })
        .collect();
    sorted_models.sort_by(|a, b| {
        let ta = a.1.input_tokens.saturating_add(a.1.output_tokens);
        let tb = b.1.input_tokens.saturating_add(b.1.output_tokens);
        tb.cmp(&ta).then_with(|| b.1.requests.cmp(&a.1.requests))
    });
    let model_rows: Vec<Vec<String>> = sorted_models
        .into_iter()
        .take(20)
        .map(|(m, b)| {
            let eff_requests = if m == "unknown" || is_mcp_noise_target(m) {
                b.requests.saturating_sub(b.mcp_calls)
            } else {
                b.requests
            };
            let cost_col = if b.list_cost_usd > b.billed_cost_usd + 1e-6 {
                format!(
                    "{} / {}",
                    format_usd(b.billed_cost_usd),
                    format_usd(b.list_cost_usd)
                )
            } else {
                format_usd(b.billed_cost_usd)
            };
            vec![
                m.clone(),
                eff_requests.to_string(),
                b.input_tokens.to_string(),
                b.output_tokens.to_string(),
                cost_col,
            ]
        })
        .collect();

    let mut nodes = Vec::new();
    if !model_rows.is_empty() {
        nodes.push(json!({
            "type": "section",
            "title": "按模型用量统计",
            "children": [
                {
                    "type": "table",
                    "columns": ["模型", "请求数", "输入 Token", "输出 Token", "实付 / 标价"],
                    "rows": model_rows
                }
            ]
        }));
    }

    json!({
        "layout": "form_settings",
        "nodes": nodes,
        "config_schema": config_schema(),
        "actions": actions(),
        "status": build_status_view(ledger, ring, cfg)
    })
}
