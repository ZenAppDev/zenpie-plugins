//! Volcengine Ark 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::{Value, json};

use crate::PROVIDERS;

/// 生成设置页声明。
pub fn describe() -> Value {
    let provider_rows: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            json!([
                p.id,
                p.protocols().join(" / "),
                p.openai_base,
                p.anthropic_base.unwrap_or("—"),
                format!("provider-volcengine/{}", p.id)
            ])
        })
        .collect();

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "火山方舟 Volcengine Ark 渠道", "children": [
                {"type": "table",
                 "columns": ["供应商", "支持协议", "OpenAI / Responses 根地址", "Anthropic 根地址", "密钥标识"],
                 "rows": provider_rows},
                {"type": "key_value", "label": "原生联网搜索",
                 "value": "所有对话模型在 OpenAI Responses 协议下支持原生联网搜索（quirks: ark_minimal_tool）"},
                {"type": "link", "label": "火山方舟控制台（console.volcengine.com/ark）", "url": "https://console.volcengine.com/ark"}
            ]}
        ],
        "config_schema": {
            "title": "Volcengine Ark 密钥与模型配置",
            "description": "分别配置 Coding Plan、Agent Plan 与按量付费的方舟 API 密钥。",
            "module": "default",
            "fields": [
                {
                    "key": "coding_api_key",
                    "label": "Coding Plan 密钥（volcengine-coding）",
                    "group": "套餐密钥",
                    "kind": { "type": "secret", "pool": "volcengine-coding" }
                },
                {
                    "key": "agent_api_key",
                    "label": "Agent Plan 密钥（volcengine-agent）",
                    "group": "套餐密钥",
                    "kind": { "type": "secret", "pool": "volcengine-agent" }
                },
                {
                    "key": "payg_api_key",
                    "label": "按量付费密钥（volcengine）",
                    "group": "按量付费密钥",
                    "kind": { "type": "secret", "pool": "volcengine" }
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空则展示全部可用模型）。",
                    "group": "可选设置",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求当前渠道的模型列表接口，验证火山方舟密钥是否可用。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Volcengine Ark 已就绪 · Coding / Agent Plan 与按量付费",
            "tone": "ok",
            "items": [
                {
                    "label": "上游域名",
                    "value": "ark.cn-beijing.volces.com",
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "支持格式",
                    "value": "OpenAI · Responses · Anthropic · Embeddings · Images (Seedream) · Videos (Seedance)",
                    "tone": "neutral",
                    "mono": false
                },
                {
                    "label": "联网搜索",
                    "value": "openai_responses (ark_minimal_tool)",
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
