use serde_json::{Value, json};

use crate::{
    API_BASE, BUILDER, CHAT_PATH, CHAT_URL, EMBEDDINGS_PATH, EMBEDDINGS_URL, GEMINI_BASE,
    IMAGES_GENERATIONS_PATH, MANAGEMENT_CONSOLE_URL, MANAGEMENT_KEY_PREFIXES, MANAGEMENT_POOL,
    MESSAGES_PATH, MESSAGES_URL, PAYG, PAYG_CONSOLE_URL, RERANK_PATH, RERANK_URL, RESPONSES_PATH,
    RESPONSES_URL, SUBSCRIPTION_CONSOLE_URL, SYSTEMONE_PATH, SYSTEMONE_URL, VIDEOS_PATH,
};

/// 设置页声明（`form_settings` 1.0 视图 + `zenpie-decl 1.1` 增量 `config_schema`）：
/// 凭据一律在宿主的 KeyPool 加密管理，不落明文到插件设置。
pub fn describe() -> Value {
    let key_pool = |id: &str| format!("provider-zenmux/{id}");
    let mgmt_prefixes = MANAGEMENT_KEY_PREFIXES.join(" / ");
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "计费方式与密钥标识", "children": [
                {"type": "table",
                 "columns": ["供应商", "计费方式", "密钥前缀", "密钥标识"],
                 "rows": [
                    [BUILDER.id, "Builder Plan（订阅额度，按 Flows 计）", BUILDER.key_prefixes.join(" / "), key_pool(BUILDER.id)],
                    [PAYG.id, "Pay As You Go（按 Token 计费）", PAYG.key_prefixes.join(" / "), key_pool(PAYG.id)]
                 ]}
            ]},
            {"type": "section", "title": "接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "ZenMux 地址"], "rows": [
                    [CHAT_PATH, "openai", CHAT_URL],
                    [RESPONSES_PATH, "openai_responses", RESPONSES_URL],
                    [MESSAGES_PATH, "anthropic", MESSAGES_URL],
                    [EMBEDDINGS_PATH, "embeddings", EMBEDDINGS_URL],
                    [RERANK_PATH, "rerank", RERANK_URL],
                    [SYSTEMONE_PATH, "systemone", SYSTEMONE_URL],
                    [IMAGES_GENERATIONS_PATH, "images", format!("{API_BASE}/images/generations（Gemini 多模态自动转 Vertex）")],
                    [VIDEOS_PATH, "videos", format!("{API_BASE}/videos")],
                    ["/v1beta/models/{vendor}/{model}:{action}", "gemini", format!("{GEMINI_BASE}/publishers/{{vendor}}/models/{{model}}:{{action}}")]
                ]}
            ]},
            {"type": "section", "title": "额度查询（可选）", "children": [
                {"type": "key_value", "label": "管理密钥（Management API Key）",
                 "value": format!("{mgmt_prefixes} 开头，保存在密钥分组 {} 中；仅用于查询订阅额度与按量余额，不参与对话请求", key_pool(MANAGEMENT_POOL))},
                {"type": "link", "label": "ZenMux Management API Key 控制台", "url": MANAGEMENT_CONSOLE_URL},
                {"type": "link", "label": "ZenMux Builder Plan 控制台", "url": SUBSCRIPTION_CONSOLE_URL},
                {"type": "link", "label": "ZenMux Pay As You Go 控制台", "url": PAYG_CONSOLE_URL}
            ]}
        ],
        "config_schema": {
            "title": "ZenMux 密钥与额度配置",
            "description": "对话密钥按计费方式分别管理，管理密钥仅用于查询订阅额度与按量余额，不参与对话请求。",
            "module": "default",
            "fields": [
                {
                    "key": "builder_api_key",
                    "label": "Builder Plan API 密钥",
                    "description": format!("订阅制对话密钥（{} 开头），按 Flows 计费。", BUILDER.key_prefixes.join(" 或 ")),
                    "group": "对话密钥（按计费区分）",
                    "kind": { "type": "secret", "pool": BUILDER.id },
                    "required": false,
                    "placeholder": "sk-ss-v1-..."
                },
                {
                    "key": "payg_api_key",
                    "label": "Pay As You Go API 密钥",
                    "description": format!("按量付费对话密钥（{} 开头），按 Token 计费。", PAYG.key_prefixes.join(" 或 ")),
                    "group": "对话密钥（按计费区分）",
                    "kind": { "type": "secret", "pool": PAYG.id },
                    "required": false,
                    "placeholder": "sk-ai-v1-..."
                },
                {
                    "key": "management_key",
                    "label": "管理密钥（查询额度与余额）",
                    "description": format!(
                        "ZenMux 独立管理密钥（{} 开头），仅用于查询 Builder 订阅额度与按量余额，不参与对话请求；不配置不影响正常对话。",
                        MANAGEMENT_KEY_PREFIXES.join(" 或 ")
                    ),
                    "group": "额度查询（可选）",
                    "kind": { "type": "secret", "pool": MANAGEMENT_POOL },
                    "required": false,
                    "placeholder": "sk-mg-v1-..."
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求 /api/v1/models 验证 ZenMux 密钥是否可用。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "ZenMux 已就绪 · 支持订阅与按量计费",
            "tone": "ok",
            "items": [
                {
                    "label": "计费通道",
                    "value": format!("{}, {}", BUILDER.id, PAYG.id),
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "额度查询密钥（可选）",
                    "value": MANAGEMENT_POOL,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "支持格式",
                    "value": "OpenAI · Responses · Anthropic · Gemini · Images · Videos · Embeddings · Rerank · SystemOne",
                    "tone": "neutral",
                    "mono": false
                }
            ],
            "notices": []
        }
    })
}
