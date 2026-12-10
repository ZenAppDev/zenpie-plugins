use serde_json::{Value, json};

use crate::{
    BUILDER, CHAT_PATH, CHAT_URL, EMBEDDINGS_PATH, EMBEDDINGS_URL, GEMINI_BASE,
    MANAGEMENT_CONSOLE_URL, MANAGEMENT_KEY_PREFIXES, MANAGEMENT_POOL, MESSAGES_PATH, MESSAGES_URL,
    PAYG, PAYG_CONSOLE_URL, RERANK_PATH, RERANK_URL, RESPONSES_PATH, RESPONSES_URL,
    SUBSCRIPTION_CONSOLE_URL, SYSTEMONE_PATH, SYSTEMONE_URL,
};

/// 设置页声明（`form_settings` 1.0 视图 + `zenpie-decl 1.1` 增量 `config_schema`）：
/// 凭据一律在宿主的 KeyPool 加密管理，不落明文到插件设置。
pub fn describe() -> Value {
    let key_pool = |id: &str| format!("provider-zenmux/{id}");
    let mgmt_prefixes = MANAGEMENT_KEY_PREFIXES.join(" / ");
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "计费方式与 KeyPool", "children": [
                {"type": "table",
                 "columns": ["Provider", "计费方式", "推理 Key 前缀", "KeyPool"],
                 "rows": [
                    [BUILDER.id, "Builder Plan（订阅额度，按 Flows 计）", BUILDER.key_prefixes.join(" / "), key_pool(BUILDER.id)],
                    [PAYG.id, "Pay As You Go（按 token 计费）", PAYG.key_prefixes.join(" / "), key_pool(PAYG.id)]
                 ]}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "ZenMux 上游"], "rows": [
                    [CHAT_PATH, "openai", CHAT_URL],
                    [RESPONSES_PATH, "openai_responses", RESPONSES_URL],
                    [MESSAGES_PATH, "anthropic", MESSAGES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL],
                    [RERANK_PATH, "rerank", RERANK_URL],
                    [SYSTEMONE_PATH, "systemone", SYSTEMONE_URL],
                    ["/v1beta/models/{vendor}/{model}:{action}", "gemini", format!("{GEMINI_BASE}/publishers/{{vendor}}/models/{{model}}:{{action}}")]
                ]}
            ]},
            {"type": "section", "title": "额度查询（可选）", "children": [
                {"type": "key_value", "label": "管理 Key（Management API Key）",
                 "value": format!("{mgmt_prefixes} 开头，加进 KeyPool {}；仅用于查询订阅额度与 PAYG 余额，不参与推理调用", key_pool(MANAGEMENT_POOL))},
                {"type": "link", "label": "ZenMux Management API Key 控制台", "url": MANAGEMENT_CONSOLE_URL},
                {"type": "link", "label": "ZenMux Builder Plan 控制台", "url": SUBSCRIPTION_CONSOLE_URL},
                {"type": "link", "label": "ZenMux Pay As You Go 控制台", "url": PAYG_CONSOLE_URL}
            ]}
        ],
        "config_schema": {
            "title": "ZenMux 凭据与额度配置",
            "description": "推理 Key 按计费方式隔离，Management Key 仅用于查询订阅额度与 PAYG 余额，不参与推理调用。",
            "module": "default",
            "fields": [
                {
                    "key": "builder_api_key",
                    "label": "Builder Plan API Key",
                    "description": format!("订阅制推理密钥（{} 开头），按 Flows 计费。", BUILDER.key_prefixes.join(" 或 ")),
                    "group": "推理凭据（按计费隔离）",
                    "kind": { "type": "secret", "pool": BUILDER.id },
                    "required": false,
                    "placeholder": "sk-ss-v1-..."
                },
                {
                    "key": "payg_api_key",
                    "label": "Pay As You Go API Key",
                    "description": format!("按量付费推理密钥（{} 开头），按 token 计费。", PAYG.key_prefixes.join(" 或 ")),
                    "group": "推理凭据（按计费隔离）",
                    "kind": { "type": "secret", "pool": PAYG.id },
                    "required": false,
                    "placeholder": "sk-ai-v1-..."
                },
                {
                    "key": "management_key",
                    "label": "Management Key（用量/配额查询）",
                    "description": format!(
                        "ZenMux 独立管理密钥（{} 开头），仅用于查询 Builder 订阅额度与 PAYG 余额，不参与推理调用；不配置不影响推理。",
                        MANAGEMENT_KEY_PREFIXES.join(" 或 ")
                    ),
                    "group": "用量与配额（可选）",
                    "kind": { "type": "secret", "pool": MANAGEMENT_POOL },
                    "required": false,
                    "placeholder": "sk-mg-v1-..."
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Verify ZenMux API credentials by querying `/api/v1/models`.",
                "style": "default"
            }
        ],
        "status": {
            "summary": "ZenMux Builder & PAYG ready · 4 chat + 3 passthrough protocols",
            "tone": "ok",
            "items": [
                {
                    "label": "Plans / KeyPools",
                    "value": format!("{}, {}", BUILDER.id, PAYG.id),
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "Quota Pool (Optional)",
                    "value": MANAGEMENT_POOL,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Protocols",
                    "value": "openai · responses · anthropic · gemini · embeddings · rerank · systemone",
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
