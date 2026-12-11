//! StepFun 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::{Value, json};

use crate::PROVIDERS;

/// 生成设置页声明。
pub fn describe() -> Value {
    let provider_rows: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            let kind = if p.is_plan {
                "Step Plan"
            } else {
                "按量付费 PAYG"
            };
            json!([
                p.id,
                p.region,
                kind,
                p.openai_base,
                p.anthropic_base,
                format!("provider-stepfun/{}", p.id)
            ])
        })
        .collect();

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "阶跃星辰 StepFun 渠道与站点", "children": [
                {"type": "table",
                 "columns": ["供应商", "区域", "计费类型", "OpenAI 根地址", "Anthropic 根地址", "密钥标识"],
                 "rows": provider_rows},
                {"type": "link", "label": "StepFun 国内站控制台（platform.stepfun.com）", "url": "https://platform.stepfun.com"},
                {"type": "link", "label": "StepFun 国际站控制台（platform.stepfun.ai）", "url": "https://platform.stepfun.ai"}
            ]}
        ],
        "config_schema": {
            "title": "StepFun 密钥与模型配置",
            "description": "分别填写国内站（.com）与国际站（.ai）的 Step Plan 或按量付费 API 密钥。",
            "module": "default",
            "fields": [
                {
                    "key": "plan_cn_api_key",
                    "label": "国内 Step Plan 密钥（stepfun-plan-cn）",
                    "group": "国内站（api.stepfun.com）",
                    "kind": { "type": "secret", "pool": "stepfun-plan-cn" }
                },
                {
                    "key": "payg_cn_api_key",
                    "label": "国内按量付费密钥（stepfun-cn）",
                    "group": "国内站（api.stepfun.com）",
                    "kind": { "type": "secret", "pool": "stepfun-cn" }
                },
                {
                    "key": "plan_global_api_key",
                    "label": "国际 Step Plan 密钥（stepfun-plan-global）",
                    "group": "国际站（api.stepfun.ai）",
                    "kind": { "type": "secret", "pool": "stepfun-plan-global" }
                },
                {
                    "key": "payg_global_api_key",
                    "label": "国际按量付费密钥（stepfun-global）",
                    "group": "国际站（api.stepfun.ai）",
                    "kind": { "type": "secret", "pool": "stepfun-global" }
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
                "description": "请求当前渠道的模型列表接口，验证 StepFun 密钥是否可用。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "StepFun 已就绪 · 国内站与国际站 Step Plan / PAYG",
            "tone": "ok",
            "items": [
                {
                    "label": "国内站域名",
                    "value": "api.stepfun.com",
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "国际站域名",
                    "value": "api.stepfun.ai",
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
