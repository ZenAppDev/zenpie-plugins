//! AWS Kiro 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::{Value, json};

use crate::{DEFAULT_REGION, DEFAULT_START_URL, PROVIDER_ID, Settings};

/// 生成设置页声明。
pub fn describe(raw_settings: &Value) -> Value {
    let s = Settings::from_value(raw_settings);
    let runtime = s.resolved_runtime_base(&s.region);
    let management = s.resolved_management_base(&s.region);
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "key_value", "label": "认证方式", "value": "AWS Builder ID / IAM Identity Center 设备码、Kiro 社交令牌 JSON 或 ksk_ API Key"},
            {"type": "key_value", "label": "凭据保存", "value": format!("加密保存在本机密钥库（provider-kiro/{PROVIDER_ID}）")},
            {"type": "key_value", "label": "上游协议", "value": "AWS EventStream -> 标准 Anthropic Messages（/v1/messages）"}
        ],
        "config_schema": {
            "title": "Kiro (AWS) 设置",
            "description": "使用 AWS Builder ID / IAM Identity Center 登录，或填入 ksk_ API Key / 本机 kiro-auth-token.json，自动发现可用模型并查询积分额度。",
            "module": "default",
            "fields": [
                {
                    "key": "kiro_credential",
                    "label": "Kiro 登录凭据 / API Key",
                    "description": "完成设备码登录后自动写入；也可直接粘贴 ksk_ API Key 或 ~/.aws/sso/cache/kiro-auth-token.json 内容。",
                    "group": "账号登录",
                    "kind": { "type": "secret", "pool": PROVIDER_ID }
                },
                {
                    "key": "region",
                    "label": "AWS 区域",
                    "description": "选择 Kiro 服务区域（默认 us-east-1，欧洲账号选择 eu-central-1）。",
                    "group": "基础设置",
                    "kind": {
                        "type": "select",
                        "options": [
                            {"value": "us-east-1", "label": "美国东部 (us-east-1)"},
                            {"value": "eu-central-1", "label": "欧洲法兰克福 (eu-central-1)"}
                        ]
                    },
                    "default": DEFAULT_REGION
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅暴露列表中的模型（留空则暴露账号全部可用模型）。",
                    "group": "可选设置",
                    "kind": { "type": "string_list" },
                    "advanced": true
                },
                {
                    "key": "start_url",
                    "label": "OIDC Start URL",
                    "description": "默认使用 AWS Builder ID 地址；企业 IAM Identity Center 账号请改为组织门户 URL。",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_START_URL,
                    "advanced": true
                },
                {
                    "key": "profile_arn",
                    "label": "Profile ARN（可选）",
                    "description": "通常自动发现或使用 Builder ID 固定 ARN，企业多 Profile 账号可显式覆盖。",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "advanced": true
                },
                {
                    "key": "runtime_base",
                    "label": "Runtime 覆写地址（可选）",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "advanced": true
                },
                {
                    "key": "management_base",
                    "label": "Management 覆写地址（可选）",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用当前 Kiro 凭据拉取可用模型目录。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Kiro (AWS) 已就绪 · 当前区域 {}", s.region),
            "tone": "ok",
            "items": [
                {
                    "label": "Runtime 地址",
                    "value": runtime,
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "Management 地址",
                    "value": management,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "密钥标识",
                    "value": format!("provider-kiro/{PROVIDER_ID}"),
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
