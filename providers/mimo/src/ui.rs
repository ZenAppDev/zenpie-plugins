//! 小米 MiMo 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::{Value, json};

use crate::{
    CHAT_PATH, COUNT_TOKENS_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, PROVIDERS, RESPONSES_PATH,
};

/// 生成设置页声明。
pub fn describe() -> Value {
    let provider_rows: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            let kind = if p.is_plan {
                "Token Plan（tp-/ttp-）"
            } else {
                "按量付费 PAYG（sk-）"
            };
            json!([
                p.id,
                p.region,
                kind,
                p.host,
                format!("provider-mimo/{}", p.id)
            ])
        })
        .collect();

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "小米 MiMo 渠道与站点", "children": [
                {"type": "table",
                 "columns": ["供应商", "区域", "计费类型", "上游主机", "密钥标识"],
                 "rows": provider_rows}
            ]},
            {"type": "section", "title": "接口与协议映射", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "MiMo 上游路径"], "rows": [
                    [CHAT_PATH, "openai", "/v1/chat/completions"],
                    [RESPONSES_PATH, "openai_responses", "/v1/responses"],
                    [MESSAGES_PATH, "anthropic", "/anthropic/v1/messages"],
                    [COUNT_TOKENS_PATH, "anthropic", "/anthropic/v1/messages/count_tokens"],
                    [EMBEDDINGS_PATH, "embeddings（仅 mimo）", "/v1/embeddings"]
                ]},
                {"type": "key_value", "label": "密钥前缀校验",
                 "value": "Token Plan（mimo-plan-*）使用 tp-/ttp- 密钥；按量付费（mimo）使用 sk- 密钥，放错池会自动拦截避免误扣费"},
                {"type": "link", "label": "Xiaomi MiMo 开放平台控制台", "url": "https://platform.xiaomimimo.com"}
            ]}
        ],
        "config_schema": {
            "title": "Xiaomi MiMo 密钥与模型配置",
            "description": "按区域和计费方式分别填入 Token Plan（tp-/ttp-）或按量付费（sk-）密钥。",
            "module": "default",
            "fields": [
                {
                    "key": "plan_cn_api_key",
                    "label": "Token Plan 中国区密钥（mimo-plan-cn）",
                    "group": "Token Plan 密钥",
                    "kind": { "type": "secret", "pool": "mimo-plan-cn" },
                    "placeholder": "tp-... / ttp-..."
                },
                {
                    "key": "plan_sgp_api_key",
                    "label": "Token Plan 新加坡区密钥（mimo-plan-sgp）",
                    "group": "Token Plan 密钥",
                    "kind": { "type": "secret", "pool": "mimo-plan-sgp" },
                    "placeholder": "tp-... / ttp-..."
                },
                {
                    "key": "plan_ams_api_key",
                    "label": "Token Plan 阿姆斯特丹区密钥（mimo-plan-ams）",
                    "group": "Token Plan 密钥",
                    "kind": { "type": "secret", "pool": "mimo-plan-ams" },
                    "placeholder": "tp-... / ttp-..."
                },
                {
                    "key": "payg_api_key",
                    "label": "按量付费密钥（mimo）",
                    "group": "按量付费密钥",
                    "kind": { "type": "secret", "pool": "mimo" },
                    "placeholder": "sk-..."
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
                "description": "验证指定 MiMo 渠道的 API 密钥与模型目录可用性。",
                "style": "default"
            },
            {
                "id": "query_daily_usage",
                "label": "查询每日用量",
                "description": "请求小米 MiMo 平台每日用量与账单接口，汇总 Token 消耗和费用。",
                "style": "default",
                "inputs": [
                    {
                        "key": "start_date",
                        "label": "开始日期",
                        "kind": { "type": "text" },
                        "placeholder": "YYYY-MM-DD（可选）"
                    },
                    {
                        "key": "end_date",
                        "label": "结束日期",
                        "kind": { "type": "text" },
                        "placeholder": "YYYY-MM-DD（可选）"
                    }
                ]
            }
        ],
        "status": {
            "summary": "Xiaomi MiMo 已就绪 · 3 个 Token Plan 区域 + 按量付费",
            "tone": "ok",
            "items": [
                {
                    "label": "支持格式",
                    "value": "OpenAI · Responses · Anthropic",
                    "tone": "neutral",
                    "mono": false
                },
                {
                    "label": "Token Plan 区域",
                    "value": "CN · SGP · AMS",
                    "tone": "ok",
                    "mono": false
                },
                {
                    "label": "按量付费主机",
                    "value": "api.xiaomimimo.com",
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
