//! 协议 UI 目录、兼容性说明与可复制调用示例（供 `capabilities()` 与 `ui-decl#invoke-action` 暴露给桌面端消费）。

use std::sync::OnceLock;

use serde_json::{Value, json};

const PROTOCOL_CATALOG_JSON: &str = r#"[{"id":"openai_chat","category":"chat","label":"OpenAI Chat","short_label":"OpenAI Chat","method":"POST","endpoint_path":"/v1/chat/completions","stream_endpoint_path":null,"method_path":"POST /v1/chat/completions","typical_clients":"OpenCode、Zed、通用 OpenAI SDK 与第三方客户端","usage_note":"通用对话接口，支持流式输出、工具调用与图片输入"},{"id":"openai_responses","category":"chat","label":"OpenAI Responses","short_label":"Responses","method":"POST","endpoint_path":"/v1/responses","stream_endpoint_path":null,"method_path":"POST /v1/responses","typical_clients":"Codex CLI、新版 OpenAI Responses SDK","usage_note":"新一代推理与工具事件流接口，可自动互转其他供应商模型"},{"id":"anthropic","category":"chat","label":"Anthropic Claude","short_label":"Claude","method":"POST","endpoint_path":"/v1/messages","stream_endpoint_path":null,"method_path":"POST /v1/messages","typical_clients":"Claude Code、Anthropic 官方 SDK","usage_note":"Claude 原生接口，可直接调用 OpenAI / Gemini 供应商模型"},{"id":"gemini","category":"chat","label":"Google Gemini","short_label":"Gemini","method":"POST","endpoint_path":"/v1beta/models/{model}:generateContent","stream_endpoint_path":"/v1beta/models/{model}:streamGenerateContent","method_path":"POST /v1beta/models/{model}:generateContent","typical_clients":"Gemini SDK（流式用 :streamGenerateContent）","usage_note":"同时兼容 /v1/models 与 publishers 路径别名"},{"id":"embeddings","category":"passthrough","label":"Embeddings","short_label":"Embeddings","method":"POST","endpoint_path":"/v1/embeddings","stream_endpoint_path":null,"method_path":"POST /v1/embeddings","typical_clients":"代码索引、本地知识库检索、OpenAI / Voyage / Jina 向量客户端","usage_note":"按原格式直接转发（保留 input / dimensions 等全部字段，不参与对话格式互转）"},{"id":"rerank","category":"passthrough","label":"Rerank","short_label":"Rerank","method":"POST","endpoint_path":"/v1/rerank","stream_endpoint_path":null,"method_path":"POST /v1/rerank","typical_clients":"检索重排客户端（兼容 Cohere / Jina / Voyage / vLLM 格式）","usage_note":"按原格式直接转发（保留 query / documents / top_n 等全部字段）"},{"id":"systemone","category":"passthrough","label":"SystemOne","short_label":"SystemOne","method":"POST","endpoint_path":"/v1/systemone","stream_endpoint_path":null,"method_path":"POST /v1/systemone","typical_clients":"结构化判定客户端与本机脚本","usage_note":"按原格式直接转发（保留 state / questions 等全部字段）"},{"id":"images","category":"passthrough","label":"Images","short_label":"Images","method":"POST","endpoint_path":"/v1/images/generations","stream_endpoint_path":"/v1/images/edits","method_path":"POST /v1/images/generations","typical_clients":"OpenAI 兼容文生图 / 图生图客户端","usage_note":"按原格式直接转发（支持 /v1/images/generations 与 /v1/images/edits）"},{"id":"videos","category":"passthrough","label":"Videos","short_label":"Videos","method":"POST","endpoint_path":"/v1/videos","stream_endpoint_path":"/v1/videos/generations","method_path":"POST /v1/videos","typical_clients":"视频生成与异步轮询客户端","usage_note":"按原格式直接转发（支持 /v1/videos 与 /v1/videos/generations）"}]"#;

const SNIPPETS_TEMPLATE_JSON: &str = r##"[
  {
    "protocol_id": "openai_chat",
    "label": "OpenAI Chat",
    "short_label": "OpenAI Chat",
    "curl": "# OpenAI Chat（可直接调用 Claude / Gemini 等不同格式模型）\ncurl {base_url}/v1/chat/completions \\\n  -H \"Authorization: Bearer YOUR_ZENPIE_API_KEY\" \\\n  -H \"Content-Type: application/json\" \\\n  -d '{\n    \"model\": \"YOUR_ENABLED_MODEL\",\n    \"stream\": true,\n    \"messages\": [{\"role\": \"user\", \"content\": \"你好\"}]\n  }'",
    "python_sdk": "from openai import OpenAI\n\nclient = OpenAI(\n    base_url=\"{base_url}/v1\",\n    api_key=\"YOUR_ZENPIE_API_KEY\",\n)\nresp = client.chat.completions.create(\n    model=\"YOUR_ENABLED_MODEL\",\n    messages=[{\"role\": \"user\", \"content\": \"你好\"}],\n)"
  },
  {
    "protocol_id": "openai_responses",
    "label": "OpenAI Responses",
    "short_label": "Responses",
    "curl": "# OpenAI Responses（Codex CLI / 新版 SDK，不同格式自动转换）\ncurl {base_url}/v1/responses \\\n  -H \"Authorization: Bearer YOUR_ZENPIE_API_KEY\" \\\n  -H \"Content-Type: application/json\" \\\n  -d '{\n    \"model\": \"YOUR_ENABLED_MODEL\",\n    \"stream\": true,\n    \"input\": \"你好\"\n  }'",
    "python_sdk": "from openai import OpenAI\n\nclient = OpenAI(\n    base_url=\"{base_url}/v1\",\n    api_key=\"YOUR_ZENPIE_API_KEY\",\n)\nresp = client.responses.create(\n    model=\"YOUR_ENABLED_MODEL\",\n    input=\"你好\",\n)"
  },
  {
    "protocol_id": "anthropic",
    "label": "Anthropic Claude",
    "short_label": "Claude",
    "curl": "# Anthropic Claude（Claude Code，可直接调用 OpenAI / Gemini 模型）\ncurl {base_url}/v1/messages \\\n  -H \"x-api-key: YOUR_ZENPIE_API_KEY\" \\\n  -H \"anthropic-version: 2023-06-01\" \\\n  -H \"Content-Type: application/json\" \\\n  -d '{\n    \"model\": \"YOUR_ENABLED_MODEL\",\n    \"max_tokens\": 1024,\n    \"stream\": true,\n    \"messages\": [{\"role\": \"user\", \"content\": \"你好\"}]\n  }'",
    "python_sdk": "from anthropic import Anthropic\n\nclient = Anthropic(\n    base_url=\"{base_url}\",\n    api_key=\"YOUR_ZENPIE_API_KEY\",\n)\nmsg = client.messages.create(\n    model=\"YOUR_ENABLED_MODEL\",\n    max_tokens=1024,\n    messages=[{\"role\": \"user\", \"content\": \"你好\"}],\n)"
  },
  {
    "protocol_id": "gemini",
    "label": "Google Gemini",
    "short_label": "Gemini",
    "curl": "# Google Gemini（流式请改用 :streamGenerateContent?alt=sse）\ncurl \"{base_url}/v1beta/models/YOUR_ENABLED_MODEL:generateContent\" \\\n  -H \"x-goog-api-key: YOUR_ZENPIE_API_KEY\" \\\n  -H \"Content-Type: application/json\" \\\n  -d '{\n    \"contents\": [{\n      \"role\": \"user\",\n      \"parts\": [{\"text\": \"你好\"}]\n    }]\n  }'",
    "python_sdk": "from google import genai\nfrom google.genai import types\n\nclient = genai.Client(\n    api_key=\"YOUR_ZENPIE_API_KEY\",\n    http_options=types.HttpOptions(base_url=\"{base_url}\"),\n)\nresp = client.models.generate_content(\n    model=\"YOUR_ENABLED_MODEL\",\n    contents=\"你好\",\n)"
  }
]"##;

/// 规范化网关推理解析根地址，供示例模板替换 `{base_url}`。
pub fn normalize_base_url(raw: Option<&str>) -> String {
    let trimmed = raw.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        return "http://127.0.0.1:3625".into();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.trim_end_matches('/').to_string()
    } else {
        format!("http://{}", trimmed.trim_end_matches('/'))
    }
}

fn parsed_protocol_catalog() -> &'static Value {
    static CATALOG: OnceLock<Value> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(PROTOCOL_CATALOG_JSON).unwrap_or(Value::Null))
}

fn parsed_snippets_template() -> &'static Value {
    static SNIPPETS: OnceLock<Value> = OnceLock::new();
    SNIPPETS.get_or_init(|| serde_json::from_str(SNIPPETS_TEMPLATE_JSON).unwrap_or(Value::Null))
}

/// 返回协议目录条目列表（含 `chat` 与 `passthrough` 端点描述，供桌面端替代硬编码协议表）。
#[inline(never)]
pub fn protocol_catalog_items(base_url: Option<&str>) -> Value {
    let mut items = parsed_protocol_catalog().clone();
    if let Some(base) = base_url.map(|b| normalize_base_url(Some(b)))
        && let Some(arr) = items.as_array_mut()
    {
        for item in arr {
            if let Some(ep) = item
                .get("endpoint_path")
                .and_then(Value::as_str)
                .map(str::to_string)
            {
                item["full_url"] = json!(format!("{base}{ep}"));
            }
        }
    }
    items
}

/// 返回按 `{base_url}`（缺省保留占位符或使用规范根地址）渲染的 `curl` / Python SDK 示例集合。
#[inline(never)]
pub fn protocol_snippets_items(base_url: Option<&str>) -> Value {
    let mut items = parsed_snippets_template().clone();
    if let Some(raw) = base_url {
        let base = normalize_base_url(Some(raw));
        if let Some(arr) = items.as_array_mut() {
            for item in arr {
                for key in ["curl", "python_sdk"] {
                    if let Some(s) = item.get(key).and_then(Value::as_str) {
                        item[key] = Value::String(s.replace("{base_url}", &base));
                    }
                }
            }
        }
    }
    items
}

/// 组装 `ui-decl#invoke-action` 的 `protocol-catalog` 响应载荷。
#[inline(never)]
pub fn protocol_catalog_action_response(base_url: Option<&str>, pairs: Value) -> Value {
    let base = normalize_base_url(base_url);
    json!({
        "base_url": base,
        "protocols": protocol_catalog_items(Some(&base)),
        "pairs": pairs,
        "supports_strict": true,
        "matrix_summary": "4 种对话格式 · 12 个方向实时互转",
        "matrix_note": "说明：格式相同的模型始终优先直接转发；仅当 AI 工具请求格式与供应商接口不一致时，才自动转换请求与流式响应。",
        "strict_note": "尽量兼容会自动忽略目标格式不支持的专属参数（如 cache_control、logprobs、seed）以保证正常回复；严格校验则直接返回 400 错误。",
    })
}

/// 组装 `ui-decl#invoke-action` 的 `protocol-snippets` 响应载荷。
#[inline(never)]
pub fn protocol_snippets_action_response(base_url: Option<&str>) -> Value {
    let base = normalize_base_url(base_url);
    json!({
        "base_url": base,
        "snippets": protocol_snippets_items(Some(&base)),
    })
}
