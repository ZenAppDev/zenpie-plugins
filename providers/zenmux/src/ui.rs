use serde_json::{Value, json};

use crate::{
    BUILDER, CHAT_PATH, EMBEDDINGS_PATH, EndpointDomain, FALLBACK_DOMAIN, IMAGES_GENERATIONS_PATH,
    MANAGEMENT_CONSOLE_URL, MANAGEMENT_KEY_PREFIXES, MANAGEMENT_POOL, MESSAGES_PATH, PAYG,
    PAYG_CONSOLE_URL, PRIMARY_DOMAIN, RERANK_PATH, RESPONSES_PATH, SUBSCRIPTION_CONSOLE_URL,
    SYSTEMONE_PATH, VIDEOS_PATH, anthropic_base_for, api_base_for, gemini_base_for,
};

/// 设置页声明（默认设置，供无参单测使用）。
pub fn describe() -> Value {
    describe_with_settings(&Value::Null)
}

/// 按当前设置生成设置页声明（`form_settings` 1.0 视图 + `zenpie-decl 1.1` `config_schema`）：
/// 凭据一律在宿主的 KeyPool 加密管理，不落明文到插件设置。
pub fn describe_with_settings(raw_settings: &Value) -> Value {
    let domain = EndpointDomain::parse(raw_settings);
    let host = domain.display_host();
    let api_base = api_base_for(host);
    let anthropic_base = anthropic_base_for(host);
    let gemini_base = gemini_base_for(host);
    let domain_summary = match domain {
        EndpointDomain::Auto => format!("自动优选（{PRIMARY_DOMAIN} → {FALLBACK_DOMAIN}）"),
        EndpointDomain::Primary => format!("主域名（{PRIMARY_DOMAIN}）"),
        EndpointDomain::Fallback => format!("备用域名（{FALLBACK_DOMAIN}）"),
    };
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
            {"type": "section", "title": "接口与上游地址（支持 zenmux.ai / zenmux.dev 双域名）", "children": [
                {"type": "key_value", "label": "当前域名策略", "value": domain_summary},
                {"type": "table", "columns": ["网关路径", "格式", "ZenMux 地址"], "rows": [
                    [CHAT_PATH, "openai", format!("{api_base}/chat/completions")],
                    [RESPONSES_PATH, "openai_responses", format!("{api_base}/responses")],
                    [MESSAGES_PATH, "anthropic", format!("{anthropic_base}/messages")],
                    [EMBEDDINGS_PATH, "embeddings", format!("{api_base}/embeddings")],
                    [RERANK_PATH, "rerank", format!("{api_base}/rerank")],
                    [SYSTEMONE_PATH, "systemone", format!("{api_base}/systemone")],
                    [IMAGES_GENERATIONS_PATH, "images", format!("{api_base}/images/generations（Gemini 多模态自动转 Vertex）")],
                    [VIDEOS_PATH, "videos", format!("{api_base}/videos")],
                    ["/v1beta/models/{vendor}/{model}:{action}", "gemini", format!("{gemini_base}/publishers/{{vendor}}/models/{{model}}:{{action}}")]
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
            "description": "对话密钥按计费方式分别管理，管理密钥仅用于查询订阅额度与按量余额；支持 zenmux.ai 与 zenmux.dev 双域名自动容灾切换，多供应商模型自动提供 :供应商Slug 变体，默认走原厂路由。",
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
                },
                {
                    "key": "endpoint_domain",
                    "label": "接口域名",
                    "description": "部分网络环境无法直连 zenmux.ai 时，可选择备用域名 zenmux.dev 或保持自动优选。",
                    "group": "网络与域名",
                    "kind": {
                        "type": "select",
                        "options": [
                            { "value": "auto", "label": "自动优选（zenmux.ai 不通自动切换 zenmux.dev）" },
                            { "value": PRIMARY_DOMAIN, "label": "主域名（zenmux.ai）" },
                            { "value": FALLBACK_DOMAIN, "label": "备用域名（zenmux.dev）" }
                        ]
                    },
                    "default": "auto",
                    "required": false
                },
                {
                    "key": "custom_models",
                    "label": "手动添加的模型（可选）",
                    "description": "每行一个模型 ID，支持 vendor/model 或 vendor/model:供应商Slug；留空或未指定 Slug 时默认按原厂路由。详情接口提供供应商列表时会自动生成 :Slug 变体。",
                    "group": "模型与供应商",
                    "kind": { "type": "multiline_text" },
                    "required": false,
                    "placeholder": "anthropic/claude-sonnet-4.5:amazon-bedrock"
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求 /api/v1/models 验证 ZenMux 密钥与当前域名连通性。",
                "style": "default"
            },
            {
                "id": "test_model",
                "label": "测试模型与供应商",
                "description": "检查手动输入的模型 ID 及可选供应商 Slug 是否在 ZenMux 目录中（不消耗推理额度）；Slug 留空表示默认原厂路由。",
                "style": "default",
                "inputs": [
                    {
                        "key": "model_id",
                        "label": "模型 ID",
                        "description": "格式：vendor/model，或 vendor/model:供应商Slug",
                        "kind": { "type": "text" },
                        "required": true,
                        "placeholder": "anthropic/claude-sonnet-4.5"
                    },
                    {
                        "key": "provider_slug",
                        "label": "供应商 Slug（可选）",
                        "description": "留空使用原厂默认路由；填写后固定到该供应商",
                        "kind": { "type": "text" },
                        "placeholder": "amazon-bedrock"
                    }
                ]
            }
        ],
        "status": {
            "summary": "ZenMux 已就绪 · 支持订阅、按量计费与双域名自动切换",
            "tone": "ok",
            "items": [
                {
                    "label": "域名策略",
                    "value": domain_summary,
                    "tone": "ok",
                    "mono": false
                },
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
                    "label": "供应商路由",
                    "value": "默认原厂（多供应商模型自动提供 :Slug 变体，可手动添加模型）",
                    "tone": "neutral",
                    "mono": false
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
