//! `ui-decl#describe` 声明式设置页。

use serde_json::{Value, json};

use crate::{
    CHAT_PATH, CONSOLE_URL, Channel, DEFAULT_USER_AGENT, EMBEDDINGS_PATH, GO_PROVIDER_ID,
    MESSAGES_PATH, PAYG_PROVIDER_ID, RESPONSES_PATH, SYSTEMONE_PATH,
};

pub fn describe(settings_value: &Value) -> Value {
    let cfg_err = crate::catalog::parse_allowlist(settings_value, Channel::Go).err();
    let mut notices = Vec::new();
    if let Some(e) = &cfg_err {
        notices.push(e.message.clone());
    }
    notices.push("OpenCode 官方将免费模型限定给官方客户端使用（其他客户端返回 403），因此默认模型目录只列出 Go 与 PAYG 付费模型。".into());
    notices.push(
        "PAYG 渠道没有公开余额查询接口，余额不足时上游返回 HTTP 402，请在 Console 网页充值。"
            .into(),
    );

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "OpenCode 渠道", "children": [
                {"type": "table",
                 "columns": ["Provider ID", "计费方式", "推理根地址", "额度查询"],
                 "rows": [
                    [GO_PROVIDER_ID, "Go 订阅（subscription）", Channel::Go.inference_root(), "支持（/go/v1/usage）"],
                    [PAYG_PROVIDER_ID, "按量付费（PAYG）", Channel::Payg.inference_root(), "不支持（网页 Billing 查看）"]
                 ]}
            ]},
            {"type": "section", "title": "接口映射与身份请求头", "children": [
                {"type": "table", "columns": ["网关路径", "上游路径规则"], "rows": [
                    [CHAT_PATH, "{root}/v1/chat/completions"],
                    [RESPONSES_PATH, "{root}/v1/responses"],
                    [MESSAGES_PATH, "{root}/v1/messages"],
                    ["/v1/messages/count_tokens", "{inference}/anthropic/v1/messages/count_tokens"],
                    [EMBEDDINGS_PATH, "{inference}/openai/v1/embeddings"],
                    [SYSTEMONE_PATH, "{root}/v1/systemone"],
                    ["/v1beta/models/{model}:generateContent", "{inference}/google/v1beta/models/{model}:generateContent"]
                ]},
                {"type": "key_value", "label": "默认 User-Agent", "value": DEFAULT_USER_AGENT},
                {"type": "key_value", "label": "身份与会话头规则", "value": "遵循官方第三方客户端规范：透传客户端自有 UA（通用 HTTP 库 UA 替换为 zenpie-opencode/<版本>），保留原生会话头并补 x-opencode-session，不伪造官方客户端指纹"}
            ]},
            {"type": "section", "title": "登录与密钥", "children": [
                {"type": "key_value", "label": "认证方式", "value": "OpenCode Console 个人 API 密钥（oc_sk_...）或 OpenCode 账号设备码 OAuth 登录"},
                {"type": "link", "label": "打开 OpenCode Console", "url": CONSOLE_URL}
            ]}
        ],
        "config_schema": {
            "title": "OpenCode Go / Zen 配置",
            "description": "两个渠道可分别配置密钥与模型白名单；留空密钥栏时可通过上方 OAuth 登录或密钥池添加。",
            "module": "default",
            "fields": [
                {
                    "key": "go_api_key",
                    "label": "OpenCode Go API 密钥（opencode-go）",
                    "group": "密钥",
                    "kind": { "type": "secret", "pool": GO_PROVIDER_ID }
                },
                {
                    "key": "payg_api_key",
                    "label": "OpenCode PAYG API 密钥（opencode）",
                    "group": "密钥",
                    "kind": { "type": "secret", "pool": PAYG_PROVIDER_ID }
                },
                {
                    "key": "user_agent",
                    "label": "自定义 User-Agent（可选）",
                    "description": "默认 zenpie-opencode/<版本>；客户端自带真实业务 UA（如 Codex、Pi 等）时原样透传。",
                    "group": "身份与请求头",
                    "kind": { "type": "text" }
                },
                {
                    "key": "include_free",
                    "label": "包含免费模型（官方限制第三方 403）",
                    "description": "官方将免费模型限定给官方 OpenCode 客户端使用；开启后会把免费模型加入目录，但第三方调用仍可能被 403 拒绝。",
                    "group": "模型过滤",
                    "kind": { "type": "bool" },
                    "default": false
                },
                {
                    "key": "models",
                    "label": "模型白名单（可选）",
                    "description": "只保留列出的模型 ID；留空则同步全部对话与推理模型。",
                    "group": "模型过滤",
                    "kind": { "type": "string_list" }
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求模型列表接口，验证已配置的 OpenCode 密钥或登录态。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "OpenCode Go（订阅）与 OpenCode PAYG（按量付费）双渠道",
            "tone": if cfg_err.is_some() { "warn" } else { "ok" },
            "items": [
                {"label": "Go 推理入口", "value": Channel::Go.inference_root(), "tone": "neutral", "mono": true},
                {"label": "PAYG 推理入口", "value": Channel::Payg.inference_root(), "tone": "neutral", "mono": true},
                {"label": "支持协议", "value": "Chat · Responses · Anthropic Messages · Gemini · Embeddings · SystemOne", "tone": "neutral", "mono": false}
            ],
            "notices": notices
        }
    })
}
