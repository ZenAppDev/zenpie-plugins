use serde_json::{Value, json};

use crate::instances;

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
    json!({
        "layout": "master_detail",
        "nodes": [
            {"type": "table", "columns": ["Provider", "协议", "地址"], "rows": rows}
        ],
        "config_schema": {
            "title": "Standard Model Providers",
            "description": "Configure built-in OpenAI / Anthropic / Gemini API Keys or add custom OpenAI/Anthropic/Gemini-compatible endpoints (including local LAN/vLLM).",
            "module": "default",
            "fields": [
                {
                    "key": "openai_api_key",
                    "label": "OpenAI API Key",
                    "group": "Built-in Credentials",
                    "kind": { "type": "secret", "pool": "openai" },
                    "placeholder": "sk-..."
                },
                {
                    "key": "anthropic_api_key",
                    "label": "Anthropic API Key",
                    "group": "Built-in Credentials",
                    "kind": { "type": "secret", "pool": "anthropic" },
                    "placeholder": "sk-ant-..."
                },
                {
                    "key": "gemini_api_key",
                    "label": "Google Gemini API Key",
                    "group": "Built-in Credentials",
                    "kind": { "type": "secret", "pool": "gemini" },
                    "placeholder": "AIza..."
                },
                {
                    "key": "instances",
                    "label": "Custom Provider Instances",
                    "description": "JSON object mapping custom provider IDs to {\"kind\": \"openai\"|\"anthropic\"|\"gemini\", \"base_url\": \"...\"}.",
                    "group": "Custom Endpoints",
                    "kind": { "type": "json_object" },
                    "advanced": true
                },
                {
                    "key": "granted_hosts",
                    "label": "Allowed Custom Hosts",
                    "description": "Grant outbound HTTP/HTTPS access for custom endpoints.",
                    "group": "Custom Endpoints",
                    "kind": { "type": "allow_hosts" }
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Provider Connection",
                "description": "Query `/models` on a configured provider instance (defaults to `openai`).",
                "style": "default",
                "inputs": [
                    {
                        "key": "provider_id",
                        "label": "Provider ID",
                        "kind": { "type": "text" },
                        "default": "openai",
                        "placeholder": "openai"
                    }
                ]
            }
        ],
        "status": {
            "summary": format!("{} provider instances ({} custom)", list.len(), custom_count),
            "tone": "ok",
            "items": [
                {
                    "label": "Active Instances",
                    "value": list.iter().map(|i| i.id.as_str()).collect::<Vec<_>>().join(", "),
                    "tone": "ok",
                    "mono": true
                },
                {
                    "label": "Custom Instances",
                    "value": custom_count.to_string(),
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "Private Network",
                    "value": "Allowed (RFC1918 / localhost)",
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": []
        }
    })
}
