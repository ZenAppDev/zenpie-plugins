use serde_json::{Value, json};

use crate::{
    CHAT_PATH, CN_ALT_HOST, CN_DEFAULT_HOST, CN_KEYS_URL, COUNT_TOKENS_PATH, EMBEDDINGS_PATH,
    GLOBAL_HOST, GLOBAL_KEYS_URL, MESSAGES_PATH, RERANK_PATH, RESPONSES_PATH, RegionMode,
    SYSTEMONE_PATH, Settings,
};

/// 设置页声明（`form_settings` 模板）：展示区域选择、生效主机、KeyPool、端点映射与控制台外链。
pub fn describe(settings_value: &Value) -> Value {
    let parsed = Settings::parse(settings_value);
    let effective = parsed.clone().unwrap_or_default();
    let global_enabled = matches!(effective.region, RegionMode::Both | RegionMode::Global);
    let cn_enabled = matches!(effective.region, RegionMode::Both | RegionMode::China);
    let status_text = |on: bool| if on { "已启用" } else { "已停用" };

    let mut form_children = vec![
        json!({"type": "key_value", "label": "当前区域（region）", "value": effective.region.label()}),
        json!({"type": "key_value", "label": "可选值", "value": "both（同时启用国际站与国内站） / global（仅国际站） / cn（仅国内站）"}),
        json!({"type": "key_value", "label": "国内站主机（cn_host）", "value": format!("{}（可选 {CN_DEFAULT_HOST} 或 {CN_ALT_HOST}）", effective.cn_host)}),
    ];
    if let Err(err) = &parsed {
        form_children.push(json!({
            "type": "key_value",
            "label": "配置校验提示",
            "value": format!("{}（已回退默认配置）", err.message)
        }));
    }

    let endpoint_host = match effective.region {
        RegionMode::Global => GLOBAL_HOST.to_string(),
        RegionMode::China => effective.cn_host.to_string(),
        RegionMode::Both => format!("{GLOBAL_HOST} / {}", effective.cn_host),
    };

    let mut notices = Vec::new();
    let status_tone = if let Err(err) = &parsed {
        notices.push(err.message.clone());
        "warn"
    } else {
        "ok"
    };

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "区域与站点选择（国际站 / 国内站）", "children": [
                {"type": "form", "children": form_children},
                {"type": "table",
                 "columns": ["供应商", "区域", "上游域名", "密钥标识", "状态"],
                 "rows": [
                    ["minimax", "国际站（global）", GLOBAL_HOST, "provider-minimax/minimax", status_text(global_enabled)],
                    ["minimax-cn", "国内站（cn）", effective.cn_host, "provider-minimax/minimax-cn", status_text(cn_enabled)]
                 ]}
            ]},
            {"type": "section", "title": "接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "MiniMax 地址"], "rows": [
                    [CHAT_PATH, "openai", format!("https://{endpoint_host}/v1/chat/completions")],
                    [RESPONSES_PATH, "openai_responses", format!("https://{endpoint_host}/v1/responses")],
                    [MESSAGES_PATH, "anthropic", format!("https://{endpoint_host}/anthropic/v1/messages")],
                    [COUNT_TOKENS_PATH, "anthropic", format!("https://{endpoint_host}/anthropic/v1/messages/count_tokens")],
                    [EMBEDDINGS_PATH, "embeddings", format!("https://{endpoint_host}/v1/embeddings")],
                    [RERANK_PATH, "rerank", format!("https://{endpoint_host}/v1/rerank")],
                    [SYSTEMONE_PATH, "systemone", format!("https://{endpoint_host}/v1/systemone")],
                    ["/v1/images/generations · /edits", "images", format!("https://{endpoint_host}/v1/image_generation")],
                    ["/v1/videos · /{id} · /{id}/content", "videos", format!("https://{endpoint_host}/v1/video_generation")]
                ]}
            ]},
            {"type": "section", "title": "API 密钥与编程套餐额度", "children": [
                {"type": "key_value", "label": "按量付费与编程套餐密钥",
                 "value": "同一站点共用接口地址；按量付费密钥与编程套餐密钥（sk-cp-）均可直接填在该站点的密钥栏中，国际站与国内站密钥互不通用"},
                {"type": "key_value", "label": "套餐额度查询",
                 "value": "直接使用对话密钥查询 /v1/token_plan/remains（无需额外管理密钥）；按量付费密钥不提供套餐窗口"},
                {"type": "link", "label": "MiniMax 国际站 API 密钥控制台（platform.minimax.io）", "url": GLOBAL_KEYS_URL},
                {"type": "link", "label": "MiniMax 国内站 API 密钥控制台（platform.minimaxi.com）", "url": CN_KEYS_URL}
            ]}
        ],
        "config_schema": {
            "title": "MiniMax 站点与密钥配置",
            "description": "选择启用 MiniMax 国际站或国内站，并分别填写对应的 API 密钥。",
            "module": "default",
            "fields": [
                {
                    "key": "region",
                    "label": "服务区域",
                    "group": "区域与站点",
                    "kind": {
                        "type": "select",
                        "options": [
                            { "value": "both", "label": "同时启用（国际站 + 国内站）" },
                            { "value": "global", "label": "仅国际站（api.minimax.io）" },
                            { "value": "cn", "label": "仅国内站（api.minimaxi.com / api.minimax.cn）" }
                        ]
                    },
                    "default": "both"
                },
                {
                    "key": "cn_host",
                    "label": "国内站域名",
                    "group": "区域与站点",
                    "kind": {
                        "type": "select",
                        "options": [
                            { "value": CN_DEFAULT_HOST, "label": CN_DEFAULT_HOST },
                            { "value": CN_ALT_HOST, "label": CN_ALT_HOST }
                        ]
                    },
                    "default": CN_DEFAULT_HOST
                },
                {
                    "key": "global_api_key",
                    "label": "国际站 API 密钥（minimax）",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": "minimax" }
                },
                {
                    "key": "cn_api_key",
                    "label": "国内站 API 密钥（minimax-cn）",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": "minimax-cn" }
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求当前已启用站点的模型列表接口，验证 MiniMax 密钥是否有效。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("{} · 上游 {}", effective.region.label(), endpoint_host),
            "tone": status_tone,
            "items": [
                {
                    "label": "当前区域",
                    "value": effective.region.label(),
                    "tone": status_tone,
                    "mono": false
                },
                {
                    "label": "上游域名",
                    "value": endpoint_host,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "支持格式",
                    "value": "OpenAI · Responses · Anthropic · Embeddings · Rerank · SystemOne · Images · Videos",
                    "tone": "neutral",
                    "mono": false
                }
            ],
            "notices": notices
        }
    })
}
