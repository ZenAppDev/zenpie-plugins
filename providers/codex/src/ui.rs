//! ChatGPT Codex 声明式设置页（`zenpie-decl 1.1`）。

use serde_json::{Value, json};

use crate::{
    DEFAULT_AUTH_BASE, DEFAULT_CLIENT_ID, DEFAULT_CLIENT_VERSION, DEFAULT_CODEX_BASE, PROVIDER_ID,
    Settings,
};

/// 生成设置页声明。
pub fn describe(raw_settings: &Value) -> Value {
    let s = Settings::from_value(raw_settings);
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "key_value", "label": "登录方式", "value": "ChatGPT 设备码登录 / 浏览器 PKCE 登录"},
            {"type": "key_value", "label": "凭据保存", "value": format!("加密保存在本机密钥库（provider-codex/{PROVIDER_ID}）")},
            {"type": "key_value", "label": "上游协议", "value": "OpenAI Responses（/v1/responses，支持协议桥自动互转）"}
        ],
        "config_schema": {
            "title": "ChatGPT Codex 设置",
            "description": "使用 ChatGPT 订阅账号进行 OAuth 登录，自动刷新令牌并同步可用模型与配额。",
            "module": "default",
            "fields": [
                {
                    "key": "codex_token",
                    "label": "ChatGPT Codex 登录凭据",
                    "description": "完成 OAuth 登录后自动加密保存在本机密钥库中（也支持粘贴 Codex CLI auth.json）。",
                    "group": "账号登录",
                    "kind": { "type": "secret", "pool": PROVIDER_ID }
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空则展示账号全部可用模型）。",
                    "group": "可选设置",
                    "kind": { "type": "string_list" },
                    "advanced": true
                },
                {
                    "key": "client_id",
                    "label": "OAuth Client ID",
                    "description": "默认使用官方公开 Codex Client ID，通常无需修改。",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_CLIENT_ID,
                    "advanced": true
                },
                {
                    "key": "auth_base",
                    "label": "OpenAI Auth 地址",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_AUTH_BASE,
                    "advanced": true
                },
                {
                    "key": "codex_base",
                    "label": "Codex 后端接口地址",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_CODEX_BASE,
                    "advanced": true
                },
                {
                    "key": "client_version",
                    "label": "模型目录 client_version",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_CLIENT_VERSION,
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用当前 ChatGPT OAuth 凭据获取可用 Codex 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "ChatGPT Codex 已就绪 · 支持设备码与浏览器 PKCE 登录",
            "tone": "ok",
            "items": [
                {
                    "label": "Codex 后端地址",
                    "value": s.codex_base,
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "OAuth 服务地址",
                    "value": s.auth_base,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "密钥标识",
                    "value": format!("provider-codex/{PROVIDER_ID}"),
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
