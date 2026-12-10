use serde_json::{Value, json};

use crate::{
    CHAT_PATH, DEFAULT_API_BASE, DEFAULT_CONTROL_BASE, MESSAGES_COUNT_TOKENS_PATH, MESSAGES_PATH,
    PROVIDER_ID, RESPONSES_PATH,
};

/// 声明式设置页（`form_settings` 1.0 视图 + `zenpie-decl 1.1` `config_schema`/`actions`/`status`）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "登录方式与凭据（KeyPool `provider-opendesign/opendesign`）", "children": [
                {"type": "table",
                 "columns": ["方式", "凭据内容", "可用能力"],
                 "rows": [
                    ["OAuth 设备码登录", "经 authorize / finish 获取 runtime_key + control_key（加密存池）", "推理、模型列表、Design Plan 额度与重置卡统计"],
                    ["API Key", "sk-amr-… 直接加入 KeyPool", "推理、模型列表（控制面不接受 API Key，无法查套餐额度）"]
                 ]}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table",
                 "columns": ["网关路径", "协议", "鉴权头", "Open Design 上游"],
                 "rows": [
                    [CHAT_PATH, "openai", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/chat/completions")],
                    [RESPONSES_PATH, "openai_responses", "Authorization: Bearer", format!("{DEFAULT_API_BASE}/responses")],
                    [MESSAGES_PATH, "anthropic", "x-api-key", format!("{DEFAULT_API_BASE}/messages")],
                    [MESSAGES_COUNT_TOKENS_PATH, "anthropic", "x-api-key", format!("{DEFAULT_API_BASE}/messages/count_tokens")]
                 ]}
            ]},
            {"type": "section", "title": "控制面与可选设置", "children": [
                {"type": "key_value", "label": "控制面地址", "value": DEFAULT_CONTROL_BASE},
                {"type": "key_value", "label": "设备名设置", "value": "模块 default 可配置 device_host（默认 zenpie）与可选模型白名单 models"}
            ]}
        ],
        "config_schema": {
            "title": "Open Design Cloud Settings",
            "description": "Manage API Key / OAuth credentials and optional device host or model allowlist.",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Open Design Credential / API Key",
                    "description": "Paste an `sk-amr-...` API Key or sign in via OAuth device flow.",
                    "group": "Credentials",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "sk-amr-..."
                },
                {
                    "key": "device_host",
                    "label": "OAuth Device Label",
                    "description": "Device hostname reported during OAuth device-code authorization.",
                    "group": "Options",
                    "kind": { "type": "text" },
                    "default": "zenpie",
                    "placeholder": "zenpie"
                },
                {
                    "key": "models",
                    "label": "Model Allowlist",
                    "description": "Optional list of model IDs to expose (empty exposes all available models).",
                    "group": "Options",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Fetch available Open Design models using the configured KeyPool credential.",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Open Design Cloud ready · OpenAI / Responses / Anthropic",
            "tone": "ok",
            "items": [
                {
                    "label": "Inference Base",
                    "value": DEFAULT_API_BASE,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Control Plane",
                    "value": DEFAULT_CONTROL_BASE,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Auth Modes",
                    "value": "device_code · api_key",
                    "tone": "ok",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
