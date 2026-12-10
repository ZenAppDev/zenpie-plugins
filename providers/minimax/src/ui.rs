use serde_json::{Value, json};

use crate::{
    CHAT_PATH, CN_ALT_HOST, CN_DEFAULT_HOST, CN_KEYS_URL, COUNT_TOKENS_PATH, GLOBAL_HOST,
    GLOBAL_KEYS_URL, MESSAGES_PATH, RESPONSES_PATH, RegionMode, Settings,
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
            {"type": "section", "title": "区域与端点选择（国际站 / 国内站）", "children": [
                {"type": "form", "children": form_children},
                {"type": "table",
                 "columns": ["Provider", "区域", "上游主机", "缺省 KeyPool", "状态"],
                 "rows": [
                    ["minimax", "国际站（global）", GLOBAL_HOST, "provider-minimax/minimax", status_text(global_enabled)],
                    ["minimax-cn", "国内站（cn）", effective.cn_host, "provider-minimax/minimax-cn", status_text(cn_enabled)]
                 ]}
            ]},
            {"type": "section", "title": "网关入口与上游", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "MiniMax 上游"], "rows": [
                    [CHAT_PATH, "openai", format!("https://{endpoint_host}/v1/chat/completions")],
                    [RESPONSES_PATH, "openai_responses", format!("https://{endpoint_host}/v1/responses")],
                    [MESSAGES_PATH, "anthropic", format!("https://{endpoint_host}/anthropic/v1/messages")],
                    [COUNT_TOKENS_PATH, "anthropic", format!("https://{endpoint_host}/anthropic/v1/messages/count_tokens")]
                ]}
            ]},
            {"type": "section", "title": "API Key 与编程套餐额度", "children": [
                {"type": "key_value", "label": "按量付费 & 编程套餐 Key",
                 "value": "同一站点共用接口地址；按量付费 Key 与编程套餐 Key（sk-cp-）均可直接放入该站点 KeyPool，国际站与国内站 Key 互不通用"},
                {"type": "key_value", "label": "套餐额度查询（quota）",
                 "value": "使用池内推理 Key 直接查询 /v1/token_plan/remains（无需额外管理 Key）；按量付费 Key 不提供窗口视图"},
                {"type": "link", "label": "MiniMax 国际站 API Key 控制台（platform.minimax.io）", "url": GLOBAL_KEYS_URL},
                {"type": "link", "label": "MiniMax 国内站 API Key 控制台（platform.minimaxi.com）", "url": CN_KEYS_URL}
            ]}
        ],
        "config_schema": {
            "title": "MiniMax Region & Credentials",
            "description": "Configure MiniMax Global / China regional endpoints and isolated KeyPools.",
            "module": "default",
            "fields": [
                {
                    "key": "region",
                    "label": "Region",
                    "group": "Region & Host",
                    "kind": {
                        "type": "select",
                        "options": [
                            { "value": "both", "label": "Both (Global + China)" },
                            { "value": "global", "label": "Global (api.minimax.io)" },
                            { "value": "cn", "label": "China (api.minimaxi.com / api.minimax.cn)" }
                        ]
                    },
                    "default": "both"
                },
                {
                    "key": "cn_host",
                    "label": "China Site Host",
                    "group": "Region & Host",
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
                    "label": "Global API Key (`minimax`)",
                    "group": "Credentials",
                    "kind": { "type": "secret", "pool": "minimax" }
                },
                {
                    "key": "cn_api_key",
                    "label": "China API Key (`minimax-cn`)",
                    "group": "Credentials",
                    "kind": { "type": "secret", "pool": "minimax-cn" }
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Verify MiniMax API credentials against the active regional endpoint.",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Region {} · upstream {}", effective.region.as_str(), endpoint_host),
            "tone": status_tone,
            "items": [
                {
                    "label": "Region",
                    "value": effective.region.as_str(),
                    "tone": status_tone,
                    "mono": true
                },
                {
                    "label": "Upstream Host(s)",
                    "value": endpoint_host,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Protocols",
                    "value": "openai · openai_responses · anthropic",
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": notices
        }
    })
}
