//! Moonshot Kimi 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::{Value, json};

use crate::PROVIDERS;

/// 生成设置页声明。
pub fn describe() -> Value {
    let provider_rows: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            let kind = if p.is_coding {
                "Kimi Coding"
            } else {
                "按量付费 PAYG"
            };
            json!([
                p.id,
                p.region,
                kind,
                p.openai_base,
                p.anthropic_base,
                format!("provider-kimi/{}", p.id)
            ])
        })
        .collect();

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Moonshot Kimi 渠道与站点", "children": [
                {"type": "table",
                 "columns": ["供应商", "区域", "计费类型", "OpenAI 根地址", "Anthropic 根地址", "密钥标识"],
                 "rows": provider_rows},
                {"type": "link", "label": "Moonshot 国内控制台（platform.moonshot.cn）", "url": "https://platform.moonshot.cn"},
                {"type": "link", "label": "Moonshot 国际控制台（platform.moonshot.ai）", "url": "https://platform.moonshot.ai"}
            ]}
        ],
        "config_schema": {
            "title": "Moonshot Kimi 密钥与模型配置",
            "description": "分别配置 Kimi Coding Plan 与 Moonshot 开放平台按量付费密钥。",
            "module": "default",
            "fields": [
                {
                    "key": "code_cn_api_key",
                    "label": "Kimi Coding 国内密钥（kimi-code-cn）",
                    "group": "Kimi Coding Plan",
                    "kind": { "type": "secret", "pool": "kimi-code-cn" }
                },
                {
                    "key": "code_global_api_key",
                    "label": "Kimi Coding 国际密钥（kimi-code-global）",
                    "group": "Kimi Coding Plan",
                    "kind": { "type": "secret", "pool": "kimi-code-global" }
                },
                {
                    "key": "payg_cn_api_key",
                    "label": "Moonshot 国内密钥（kimi-cn）",
                    "group": "Moonshot 开放平台（PAYG）",
                    "kind": { "type": "secret", "pool": "kimi-cn" }
                },
                {
                    "key": "payg_global_api_key",
                    "label": "Moonshot 国际密钥（kimi-global）",
                    "group": "Moonshot 开放平台（PAYG）",
                    "kind": { "type": "secret", "pool": "kimi-global" }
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
                "description": "请求当前渠道的模型列表接口，验证 Kimi 密钥是否可用。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Moonshot Kimi 已就绪 · Coding Plan 与开放平台四渠道",
            "tone": "ok",
            "items": [
                {
                    "label": "Coding 域名",
                    "value": "api.kimi.com / api.kimi.ai",
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "开放平台域名",
                    "value": "api.moonshot.cn / api.moonshot.ai",
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "支持格式",
                    "value": "OpenAI · Anthropic",
                    "tone": "neutral",
                    "mono": false
                }
            ],
            "notices": []
        }
    })
}
