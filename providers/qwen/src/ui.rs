//! Alibaba Qwen 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::{Value, json};

use crate::PROVIDERS;

/// 生成设置页声明。
pub fn describe() -> Value {
    let provider_rows: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            let mut extras = Vec::new();
            if p.supports_embeddings {
                extras.push("Embeddings");
            }
            if p.supports_rerank {
                extras.push("Rerank");
            }
            if p.supports_systemone {
                extras.push("SystemOne");
            }
            let extra_str = if extras.is_empty() {
                "对话".to_string()
            } else {
                format!("对话 + {}", extras.join(" / "))
            };
            json!([
                p.id,
                p.region,
                p.host,
                extra_str,
                format!("provider-qwen/{}", p.id)
            ])
        })
        .collect();

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Alibaba Qwen / 百炼渠道", "children": [
                {"type": "table",
                 "columns": ["供应商", "区域", "上游域名", "支持能力", "密钥标识"],
                 "rows": provider_rows},
                {"type": "link", "label": "阿里云百炼控制台（bailian.console.aliyun.com）", "url": "https://bailian.console.aliyun.com"},
                {"type": "link", "label": "Alibaba Cloud Model Studio（modelstudio.console.alibabacloud.com）", "url": "https://modelstudio.console.alibabacloud.com"}
            ]}
        ],
        "config_schema": {
            "title": "Alibaba Qwen 密钥与模型配置",
            "description": "分别配置 DashScope 按量付费与各 Token Plan 套餐渠道的 API 密钥。",
            "module": "default",
            "fields": [
                {
                    "key": "qwen_cn_api_key",
                    "label": "国内百炼按量付费密钥（qwen-cn）",
                    "group": "按量付费（DashScope）",
                    "kind": { "type": "secret", "pool": "qwen-cn" }
                },
                {
                    "key": "qwen_global_api_key",
                    "label": "国际百炼按量付费密钥（qwen-global）",
                    "group": "按量付费（DashScope）",
                    "kind": { "type": "secret", "pool": "qwen-global" }
                },
                {
                    "key": "bailian_plan_api_key",
                    "label": "百炼 Token Plan 密钥（bailian-token-plan）",
                    "group": "Token Plan 套餐",
                    "kind": { "type": "secret", "pool": "bailian-token-plan" }
                },
                {
                    "key": "qwen_plan_api_key",
                    "label": "Qwen Token Plan 密钥（qwen-token-plan）",
                    "group": "Token Plan 套餐",
                    "kind": { "type": "secret", "pool": "qwen-token-plan" }
                },
                {
                    "key": "alibaba_plan_api_key",
                    "label": "Alibaba Token Plan 密钥（alibaba-token-plan）",
                    "group": "Token Plan 套餐",
                    "kind": { "type": "secret", "pool": "alibaba-token-plan" }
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
                "description": "请求当前渠道的模型列表接口，验证 Qwen 密钥是否可用。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Alibaba Qwen 已就绪 · 5 个按量与 Token Plan 渠道",
            "tone": "ok",
            "items": [
                {
                    "label": "按量主机",
                    "value": "dashscope.aliyuncs.com / dashscope-intl.aliyuncs.com",
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "支持格式",
                    "value": "OpenAI · Anthropic · Embeddings · Rerank · SystemOne · Images (Wan/Qwen-Image) · Videos (Wan)",
                    "tone": "neutral",
                    "mono": false
                }
            ],
            "notices": []
        }
    })
}
