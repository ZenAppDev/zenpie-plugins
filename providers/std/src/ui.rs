use serde_json::{Value, json};

use crate::{BUILTIN_PRESETS, instances, preset_to_json};

/// 设置页声明（MasterDetail 1.0 视图 + `zenpie-decl 1.1` `config_schema`/`actions`/`status`）。
pub fn describe(settings: &Value) -> Value {
    let list = instances(settings);
    let rows: Vec<Value> = list
        .iter()
        .map(|i| json!([i.id, i.kind, i.base_url]))
        .collect();
    let custom_count = list
        .iter()
        .filter(|i| !matches!(i.id.as_str(), "openai" | "anthropic" | "gemini"))
        .count();
    let preset_items: Vec<Value> = BUILTIN_PRESETS.iter().map(preset_to_json).collect();
    json!({
        "layout": "master_detail",
        "nodes": [
            {"type": "table", "columns": ["供应商", "格式", "接口地址"], "rows": rows}
        ],
        "presets": preset_items,
        "config_schema": {
            "title": "标准模型供应商",
            "description": "配置内置的 OpenAI / Anthropic / Gemini 密钥，或添加自定义兼容接口（如局域网内的 vLLM 服务）。",
            "module": "default",
            "fields": [
                {
                    "key": "openai_api_key",
                    "label": "OpenAI API 密钥",
                    "group": "内置密钥",
                    "kind": { "type": "secret", "pool": "openai" },
                    "placeholder": "sk-..."
                },
                {
                    "key": "anthropic_api_key",
                    "label": "Anthropic API 密钥",
                    "group": "内置密钥",
                    "kind": { "type": "secret", "pool": "anthropic" },
                    "placeholder": "sk-ant-..."
                },
                {
                    "key": "gemini_api_key",
                    "label": "Google Gemini API 密钥",
                    "group": "内置密钥",
                    "kind": { "type": "secret", "pool": "gemini" },
                    "placeholder": "AIza..."
                },
                {
                    "key": "instances",
                    "label": "自定义模型服务",
                    "description": "JSON 对象，按服务名称填写 {\"kind\": \"openai\"|\"anthropic\"|\"gemini\", \"base_url\": \"...\"}。",
                    "group": "自定义服务",
                    "kind": { "type": "json_object" },
                    "advanced": true
                },
                {
                    "key": "granted_hosts",
                    "label": "允许访问的自定义域名",
                    "description": "放行自定义模型服务所在的域名或内网地址。",
                    "group": "自定义服务",
                    "kind": { "type": "allow_hosts" }
                }
            ]
        },
        "actions": [
            {
                "id": "list_presets",
                "label": "预设模板列表",
                "description": "返回内置供应商与常用兼容接口预设模板（OpenAI / Anthropic / Gemini / DeepSeek / OpenRouter / SiliconFlow / Ollama）。",
                "style": "default",
                "inputs": []
            },
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求指定供应商的 /models 接口以验证连通性（默认测试 openai）。",
                "style": "default",
                "inputs": [
                    {
                        "key": "provider_id",
                        "label": "供应商标识",
                        "kind": { "type": "text" },
                        "default": "openai",
                        "placeholder": "openai"
                    }
                ]
            }
        ],
        "status": {
            "summary": format!("共 {} 个供应商实例（{} 个自定义）", list.len(), custom_count),
            "tone": "ok",
            "items": [
                {
                    "label": "已启用实例",
                    "value": list.iter().map(|i| i.id.as_str()).collect::<Vec<_>>().join(", "),
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "自定义实例数",
                    "value": custom_count.to_string(),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "局域网访问",
                    "value": "已允许（支持内网兼容接口）",
                    "tone": "neutral",
                    "mono": false
                }
            ],
            "notices": []
        }
    })
}
