use serde_json::{Value, json};

use crate::{
    CHAT_PATH, DEFAULT_API_BASE, DEFAULT_CONTROL_BASE, EMBEDDINGS_PATH, MESSAGES_COUNT_TOKENS_PATH,
    MESSAGES_PATH, PROVIDER_ID, RERANK_PATH, RESPONSES_PATH, SYSTEMONE_PATH,
};

/// 声明式设置页（`form_settings` 1.0 视图 + `zenpie-decl 1.1` `config_schema`/`actions`/`status`）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "登录方式与密钥（分组 provider-opendesign/opendesign）", "children": [
                {"type": "table",
                 "columns": ["方式", "凭据说明", "可用能力"],
                 "rows": [
                    ["浏览器设备码登录", "通过设备授权获取对话与账号凭据（加密保存）", "对话、模型列表、Design Plan 额度与重置卡统计"],
                    ["API 密钥", "直接填写 sk-amr-… 密钥", "对话、模型列表（不支持查询套餐额度）"]
                 ]}
            ]},
            {"type": "section", "title": "接口与上游地址", "children": [
                {"type": "table",
                 "columns": ["网关路径", "格式", "鉴权请求头", "Open Design 地址"],
                 "rows": [
                    [CHAT_PATH, "openai", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/chat/completions")],
                    [RESPONSES_PATH, "openai_responses", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/responses")],
                    [MESSAGES_PATH, "anthropic", "x-api-key", format!("{DEFAULT_API_BASE}/messages")],
                    [MESSAGES_COUNT_TOKENS_PATH, "anthropic", "x-api-key", format!("{DEFAULT_API_BASE}/messages/count_tokens")],
                    [EMBEDDINGS_PATH, "embeddings", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/embeddings")],
                    [RERANK_PATH, "rerank", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/rerank")],
                    [SYSTEMONE_PATH, "systemone", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/systemone")],
                    ["/v1/images/* · /v1/videos/*", "images / videos", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/images|videos")]
                 ]}
            ]},
            {"type": "section", "title": "账号服务与可选设置", "children": [
                {"type": "key_value", "label": "账号服务地址", "value": DEFAULT_CONTROL_BASE},
                {"type": "key_value", "label": "可选配置", "value": "可在下方设置中自定义设备名称（默认 zenpie）及模型白名单"}
            ]}
        ],
        "config_schema": {
            "title": "Open Design Cloud 设置",
            "description": "管理 API 密钥或账号登录凭据，以及可选的设备名称和模型白名单。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Open Design 凭据 / API 密钥",
                    "description": "粘贴 sk-amr-... API 密钥，或通过浏览器设备码登录。",
                    "group": "密钥与登录",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-amr-..."
                },
                {
                    "key": "device_host",
                    "label": "授权设备名称",
                    "description": "浏览器设备码登录时向 Open Design 展示的设备名称。",
                    "group": "可选设置",
                    "kind": { "type": "text" },
                    "default": "zenpie",
                    "placeholder": "zenpie"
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
                    "key": "api_base",
                    "label": "对话接口地址",
                    "description": "可选：覆盖默认模型面接口地址（amr-link）。",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_API_BASE,
                    "advanced": true
                },
                {
                    "key": "control_base",
                    "label": "账号服务地址",
                    "description": "可选：覆盖默认控制面接口地址（amr-api）。",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_CONTROL_BASE,
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用当前已保存的凭据获取 Open Design 可用模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Open Design Cloud 已就绪 · 支持 OpenAI / Responses / Anthropic / 透传与媒体生成",
            "tone": "ok",
            "items": [
                {
                    "label": "对话接口地址",
                    "value": DEFAULT_API_BASE,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "账号服务地址",
                    "value": DEFAULT_CONTROL_BASE,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "登录方式",
                    "value": "设备码登录 · API 密钥",
                    "tone": "ok",
                    "mono": false
                }
            ],
            "notices": []
        }
    })
}
