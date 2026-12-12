//! Moonshot Kimi 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::{Value, json};

use crate::{DEFAULT_OAUTH_CLIENT_ID, PROVIDERS};

/// 生成设置页声明。
pub fn describe() -> Value {
    let provider_rows: Vec<Value> = PROVIDERS
        .iter()
        .map(|p| {
            let kind = if p.is_coding {
                "Kimi Coding（OAuth / API Key）"
            } else {
                "按量付费 PAYG（API Key）"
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
                 "columns": ["供应商", "区域", "计费与登录方式", "OpenAI 根地址", "Anthropic 根地址", "密钥标识"],
                 "rows": provider_rows},
                {"type": "link", "label": "Kimi Code 控制台（kimi.com/code）", "url": "https://www.kimi.com/code"},
                {"type": "link", "label": "Moonshot 国内控制台（platform.moonshot.cn）", "url": "https://platform.moonshot.cn"},
                {"type": "link", "label": "Moonshot 国际控制台（platform.moonshot.ai）", "url": "https://platform.moonshot.ai"}
            ]}
        ],
        "config_schema": {
            "title": "Moonshot Kimi 密钥与 OAuth 配置",
            "description": "Kimi Coding Plan（国内 / 国际站）支持浏览器设备码 OAuth 登录或直接填写 API 密钥；Moonshot 开放平台支持按量付费 API 密钥。",
            "module": "default",
            "fields": [
                {
                    "key": "code_cn_api_key",
                    "label": "Kimi Coding 国内凭据（kimi-code-cn）",
                    "description": "支持 OAuth 设备码登录自动保存，或手动填入 Kimi Coding API 密钥。",
                    "group": "Kimi Coding Plan",
                    "kind": { "type": "secret", "pool": "kimi-code-cn" }
                },
                {
                    "key": "code_global_api_key",
                    "label": "Kimi Coding 国际凭据（kimi-code-global）",
                    "description": "支持 OAuth 设备码登录自动保存，或手动填入 Kimi Coding API 密钥。",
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
                },
                {
                    "key": "oauth_host",
                    "label": "自定义 OAuth 主机地址",
                    "description": "留空时国内站默认 https://auth.kimi.com，国际站默认 https://auth.kimi.ai。",
                    "group": "高级 OAuth 设置",
                    "kind": { "type": "text" },
                    "placeholder": "https://auth.kimi.com",
                    "advanced": true
                },
                {
                    "key": "oauth_client_id",
                    "label": "OAuth Client ID",
                    "description": "默认使用 Kimi Code CLI 官方公开 Client ID，通常无需修改。",
                    "group": "高级 OAuth 设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_OAUTH_CLIENT_ID,
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求当前渠道的模型列表接口，验证 Kimi 密钥或 OAuth 凭据是否可用。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Moonshot Kimi 已就绪 · Coding Plan（OAuth / API Key）与开放平台四渠道",
            "tone": "ok",
            "items": [
                {
                    "label": "Coding 登录方式",
                    "value": "OAuth 设备码登录 · API Key",
                    "tone": "ok",
                    "mono": false
                },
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
