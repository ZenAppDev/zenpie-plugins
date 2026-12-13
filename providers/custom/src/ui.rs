//! `provider-custom` 声明式设置页与状态视图（MasterDetail 1.0 + `zenpie-decl 1.1`）。

use serde_json::{Value, json};
use zenpie_plugins_kit::provider::is_loopback_url;

use crate::config::{
    DEFAULT_QUICK_PROVIDER_ID, SUPPORTED_PROTOCOLS, TEMPLATES, instances, quick_provider_id,
    template_to_json,
};

fn protocol_select_options() -> Vec<Value> {
    SUPPORTED_PROTOCOLS
        .iter()
        .map(|(value, label)| json!({ "value": value, "label": label }))
        .collect()
}

fn auth_mode_select_options() -> Vec<Value> {
    vec![
        json!({ "value": "auto", "label": "自动识别 (auto)" }),
        json!({ "value": "bearer", "label": "Authorization: Bearer" }),
        json!({ "value": "x-api-key", "label": "Anthropic (x-api-key)" }),
        json!({ "value": "x-goog-api-key", "label": "Gemini (x-goog-api-key)" }),
        json!({ "value": "none", "label": "免密直连 (none)" }),
    ]
}

/// 生成 `ui-decl#describe` / `ui-decl#render-view` 载荷。
pub fn describe(settings: &Value) -> Value {
    let list = instances(settings);
    let loopback_ids: Vec<&str> = list
        .iter()
        .filter(|i| is_loopback_url(&i.base_url))
        .map(|i| i.id.as_str())
        .collect();

    let nodes = if list.is_empty() {
        json!([
            {
                "type": "section",
                "title": "尚未配置自定义模型接口",
                "children": [
                    {
                        "type": "key_value",
                        "label": "快捷接入",
                        "value": "在下方填写接口地址（api_base）、选择协议模式并放行对应域名即可启用。"
                    },
                    {
                        "type": "key_value",
                        "label": "多实例接入",
                        "value": "如需同时接入多个中转站或内网服务，可在高级选项的 instances JSON 中配置多个实例。"
                    },
                    {
                        "type": "key_value",
                        "label": "免密局域网",
                        "value": "RFC1918 / ULA 局域网服务（如 vLLM、Ollama）可留空 API 密钥；请填局域网 IP 而非 localhost / 127.0.0.1。"
                    }
                ]
            }
        ])
    } else {
        let rows: Vec<Vec<String>> = list
            .iter()
            .map(|i| {
                vec![
                    i.id.clone(),
                    i.label.clone(),
                    i.protocols.join(", "),
                    i.auth_mode.as_str().to_string(),
                    i.base_url.clone(),
                ]
            })
            .collect();
        json!([
            {
                "type": "table",
                "columns": ["ID", "名称", "协议", "鉴权模式", "接口地址"],
                "rows": rows
            }
        ])
    };

    let (status_tone, status_summary, notices) = if !loopback_ids.is_empty() {
        let joined = loopback_ids.join(", ");
        (
            "warn",
            format!(
                "已配置 {} 个自定义接口（{} 指向回环地址，请求会被宿主 SSRF 防护拦截）",
                list.len(),
                joined
            ),
            vec![format!(
                "检测到实例 [{joined}] 使用了 localhost / 127.0.0.1 / ::1：宿主 SSRF 防护始终拦截回环地址，请改用宿主机局域网 IP（如 http://192.168.x.x:8000/v1）并在允许访问的自定义域名中授权该 IP。"
            )],
        )
    } else if list.is_empty() {
        (
            "neutral",
            "尚未配置自定义模型接口（不会自动创建 OpenAI / Anthropic / Gemini）".to_string(),
            Vec::new(),
        )
    } else {
        (
            "ok",
            format!("已配置 {} 个自定义模型接口", list.len()),
            Vec::new(),
        )
    };

    let active_ids = if list.is_empty() {
        "无".to_string()
    } else {
        list.iter()
            .map(|i| i.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let preset_items: Vec<Value> = TEMPLATES.iter().map(template_to_json).collect();
    let proto_options = protocol_select_options();
    let quick_pool = quick_provider_id(settings);

    json!({
        "layout": "master_detail",
        "nodes": nodes,
        "presets": preset_items,
        "config_schema": {
            "title": "自定义模型接口",
            "description": "接入第三方中转站或局域网自建模型服务，自由选择 OpenAI Chat / Responses、Anthropic Messages 或 Google Gemini 协议，默认不预置官方供应商。",
            "module": "default",
            "fields": [
                {
                    "key": "api_base",
                    "label": "接口地址 (API Base)",
                    "description": "第三方中转站或局域网服务的根地址（支持 http:// 或 https://，自动防 /v1/v1 重复拼接）。",
                    "group": "快捷接入",
                    "kind": { "type": "text" },
                    "placeholder": "https://api.example.com/v1"
                },
                {
                    "key": "protocol",
                    "label": "协议模式",
                    "description": "选择自定义接口默认使用的上游协议。",
                    "group": "快捷接入",
                    "kind": { "type": "select", "options": proto_options },
                    "default": "openai"
                },
                {
                    "key": "api_key",
                    "label": "API 密钥",
                    "description": "存入快捷实例对应的加密 KeyPool（局域网免密服务可留空）。",
                    "group": "快捷接入",
                    "kind": { "type": "secret", "pool": quick_pool },
                    "placeholder": "sk-..."
                },
                {
                    "key": "granted_hosts",
                    "label": "允许访问的自定义域名",
                    "description": "按最小权限原则，本插件不预放行任何外部主机；请在此放行自定义接口的域名或局域网 IP。",
                    "group": "快捷接入",
                    "kind": { "type": "allow_hosts" }
                },
                {
                    "key": "provider_id",
                    "label": "快捷实例标识",
                    "description": "快捷表单生成的 provider ID（同时作为默认 KeyPool 名），仅允许小写字母、数字、- 与 _。",
                    "group": "高级选项",
                    "kind": { "type": "text" },
                    "default": DEFAULT_QUICK_PROVIDER_ID,
                    "placeholder": DEFAULT_QUICK_PROVIDER_ID,
                    "advanced": true
                },
                {
                    "key": "label",
                    "label": "显示名称",
                    "description": "快捷实例在界面中的展示名称。",
                    "group": "高级选项",
                    "kind": { "type": "text" },
                    "placeholder": "自定义接口",
                    "advanced": true
                },
                {
                    "key": "protocols",
                    "label": "多协议组合",
                    "description": "当同一中转站同时兼容多种协议时可多选；留空则按协议模式自动推导。",
                    "group": "高级选项",
                    "kind": { "type": "multi_select", "options": proto_options },
                    "advanced": true
                },
                {
                    "key": "auth_mode",
                    "label": "鉴权头模式",
                    "description": "默认 auto 按协议与路径自动选择鉴权头；也可显式指定 Bearer / x-api-key / x-goog-api-key 或 none。",
                    "group": "高级选项",
                    "kind": { "type": "select", "options": auth_mode_select_options() },
                    "default": "auto",
                    "advanced": true
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅暴露白名单中的模型 ID；留空则保留上游模型接口返回的全部模型。",
                    "group": "高级选项",
                    "kind": { "type": "string_list" },
                    "advanced": true
                },
                {
                    "key": "instances",
                    "label": "多实例 JSON 配置",
                    "description": "同时接入多个自定义接口时使用，按实例 ID 填写 base_url/api_base、kind/protocol、protocols、label、auth_mode、models。",
                    "group": "高级选项",
                    "kind": { "type": "json_object" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "list_presets",
                "label": "查看通用模板",
                "description": "返回自建与中转服务示例模板（vLLM、Ollama、New API、LiteLLM）及 4 种可选协议列表（不含内置官方供应商）。",
                "style": "default",
                "inputs": []
            },
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "请求指定自定义实例的模型列表接口验证连通性（provider_id 留空时默认测试首个已配置实例）。",
                "style": "default",
                "inputs": [
                    {
                        "key": "provider_id",
                        "label": "实例标识（可选）",
                        "kind": { "type": "text" },
                        "placeholder": "留空则测试首个已配置实例"
                    }
                ]
            }
        ],
        "status": {
            "summary": status_summary,
            "tone": status_tone,
            "items": [
                {
                    "label": "已配置实例数",
                    "value": list.len().to_string(),
                    "tone": if list.is_empty() { "neutral" } else { "ok" },
                    "mono": true
                },
                {
                    "label": "已启用实例",
                    "value": active_ids,
                    "tone": if list.is_empty() { "neutral" } else { "ok" },
                    "mono": true
                },
                {
                    "label": "局域网访问",
                    "value": if loopback_ids.is_empty() {
                        "已允许（支持 RFC1918 / ULA，拦截回环地址）"
                    } else {
                        "存在回环地址配置，请改用局域网 IP"
                    },
                    "tone": if loopback_ids.is_empty() { "neutral" } else { "warn" },
                    "mono": false
                }
            ],
            "notices": notices
        }
    })
}
