//! 自定义模型接口的配置解析、协议归一化与通用示例模板。
//!
//! 本插件**严禁**在空设置下自动创建 OpenAI / Anthropic / Gemini 官方实例：
//! 仅当用户通过多实例 `instances` 或顶层快捷表单 `api_base` / `base_url` 明确配置后，
//! 才输出对应的自定义模型供应商实例。

use serde_json::{Value, json};
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::provider::{
    non_empty_str, normalize_http_base_url, parse_simple_allowlist,
};

/// 快捷接入表单生成的默认实例标识（也是默认 KeyPool 名称）。
pub const DEFAULT_QUICK_PROVIDER_ID: &str = "custom";
/// 快捷接入表单的默认展示名称。
pub const DEFAULT_QUICK_LABEL: &str = "自定义接口";

/// 四种受支持的上游协议模式：`(wire_id, display_label)`。
pub const SUPPORTED_PROTOCOLS: &[(&str, &str)] = &[
    ("openai", "OpenAI Chat"),
    ("openai_responses", "OpenAI Responses"),
    ("anthropic", "Anthropic Messages"),
    ("gemini", "Google Gemini"),
];

/// 上游鉴权头注入策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthMode {
    /// 按路径与协议自动选择 `x-goog-api-key`、`x-api-key` + `anthropic-version` 或 `Bearer`。
    #[default]
    Auto,
    /// 强制使用 `Authorization: Bearer <key>`。
    Bearer,
    /// 强制使用 `x-api-key: <key>`。
    XApiKey,
    /// 强制使用 `x-goog-api-key: <key>`。
    XGoogApiKey,
    /// 显式免密：不向 KeyPool 领 Key，也不注入任何鉴权头。
    None,
}

impl AuthMode {
    /// 从配置字段解析鉴权模式，无法识别或缺失时回退为 `AuthMode::Auto`。
    pub fn parse(raw: Option<&Value>) -> Self {
        let Some(text) = raw.and_then(Value::as_str) else {
            return Self::Auto;
        };
        match text.trim().to_ascii_lowercase().as_str() {
            "bearer" | "authorization" => Self::Bearer,
            "x-api-key" | "x_api_key" | "api-key" | "apikey" | "anthropic" => Self::XApiKey,
            "x-goog-api-key" | "x_goog_api_key" | "goog-api-key" | "gemini" => Self::XGoogApiKey,
            "none" | "no_auth" | "no-auth" | "disabled" => Self::None,
            _ => Self::Auto,
        }
    }

    /// 规范字符串标识。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Bearer => "bearer",
            Self::XApiKey => "x-api-key",
            Self::XGoogApiKey => "x-goog-api-key",
            Self::None => "none",
        }
    }
}

/// 一个已解析的自定义模型供应商实例。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomInstance {
    /// 实例标识（同时作为缺省 KeyPool 名称）。
    pub id: String,
    /// 界面展示名。
    pub label: String,
    /// 主协议类型：`openai` / `openai_responses` / `anthropic` / `gemini`。
    pub kind: String,
    /// 对外声明的协议列表（供网关路由按协议过滤）。
    pub protocols: Vec<String>,
    /// 规范化后的基础地址（已去掉尾部 `/`）。
    pub base_url: String,
    /// 鉴权头注入模式。
    pub auth_mode: AuthMode,
    /// 可选模型白名单（`None` 表示保留上游返回的所有模型）。
    pub models: Option<Vec<String>>,
}

/// 通用第三方中转与局域网自托管示例模板（全部 `builtin: false`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomTemplate {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: &'static str,
    pub protocols: &'static [&'static str],
    pub base_url: &'static str,
    pub builtin: bool,
}

/// 通用自建、本地推理与中转服务参考模板（不包含 OpenAI / Anthropic / Gemini 官方内置项）。
pub const TEMPLATES: &[CustomTemplate] = &[
    CustomTemplate {
        id: "lmstudio",
        label: "LM Studio (本地)",
        kind: "openai",
        protocols: &["openai"],
        base_url: "http://localhost:1234/v1",
        builtin: false,
    },
    CustomTemplate {
        id: "llamacpp",
        label: "llama.cpp (llama-server)",
        kind: "openai",
        protocols: &["openai", "anthropic"],
        base_url: "http://localhost:9931/v1",
        builtin: false,
    },
    CustomTemplate {
        id: "gpustack",
        label: "GPUStack",
        kind: "openai",
        protocols: &["openai"],
        base_url: "http://localhost/v1",
        builtin: false,
    },
    CustomTemplate {
        id: "mlx-serve",
        label: "MLX-Serve (Apple Silicon)",
        kind: "openai",
        protocols: &["openai", "openai_responses", "anthropic"],
        base_url: "http://localhost:11234/v1",
        builtin: false,
    },
    CustomTemplate {
        id: "omlx",
        label: "oMLX (Apple Silicon)",
        kind: "openai",
        protocols: &["openai", "openai_responses", "anthropic"],
        base_url: "http://localhost:8000/v1",
        builtin: false,
    },
    CustomTemplate {
        id: "vllm-lan",
        label: "vLLM (局域网)",
        kind: "openai",
        protocols: &["openai"],
        base_url: "http://192.168.1.50:8000/v1",
        builtin: false,
    },
    CustomTemplate {
        id: "ollama-lan",
        label: "Ollama (局域网)",
        kind: "openai",
        protocols: &["openai"],
        base_url: "http://192.168.1.50:11434/v1",
        builtin: false,
    },
    CustomTemplate {
        id: "new-api",
        label: "New API / One API 中转",
        kind: "openai",
        protocols: &["openai", "openai_responses", "anthropic", "gemini"],
        base_url: "https://relay.example.com/v1",
        builtin: false,
    },
    CustomTemplate {
        id: "litellm",
        label: "LiteLLM Proxy",
        kind: "openai_responses",
        protocols: &["openai", "openai_responses", "anthropic", "gemini"],
        base_url: "http://192.168.1.50:4000/v1",
        builtin: false,
    },
];

/// 将协议别名归一化为 4 种受支持的协议 ID 之一。
pub fn normalize_protocol(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "openai" | "openai_chat" | "openai-chat" | "chat" | "chat.completions" => Some("openai"),
        "openai_responses" | "openai-responses" | "responses" => Some("openai_responses"),
        "anthropic" | "claude" | "messages" | "anthropic_messages" | "anthropic-messages" => {
            Some("anthropic")
        }
        "gemini" | "google" | "google_gemini" | "google-gemini" => Some("gemini"),
        _ => None,
    }
}

/// 校验并归一化供应商 ID slug（小写字母、数字、`-`、`_`，长度 1..=63，须以字母或数字开头）。
pub fn normalize_provider_id(raw: &str) -> Option<String> {
    let slug = raw.trim().to_ascii_lowercase();
    if slug.is_empty() || slug.len() > 63 {
        return None;
    }
    let bytes = slug.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return None;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some(slug)
}

fn parse_explicit_protocols(v: &Value) -> Vec<String> {
    let Some(arr) = v.get("protocols").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().filter_map(Value::as_str) {
        if let Some(norm) = normalize_protocol(item)
            && !out.iter().any(|existing| existing == norm)
        {
            out.push(norm.to_string());
        }
    }
    out
}

fn derive_protocols(id: &str, kind: &str, base_url: &str, explicit: Vec<String>) -> Vec<String> {
    if !explicit.is_empty() {
        return explicit;
    }
    if let Some(tmpl) = TEMPLATES
        .iter()
        .find(|t| t.id.eq_ignore_ascii_case(id) && t.kind == kind)
    {
        return tmpl.protocols.iter().map(|s| (*s).to_string()).collect();
    }
    match kind {
        "openai_responses" => vec!["openai_responses".to_string()],
        "anthropic" => vec!["anthropic".to_string()],
        "gemini" => {
            if base_url.trim_end_matches('/').ends_with("/v1beta/openai") {
                vec!["gemini".to_string(), "openai".to_string()]
            } else {
                vec!["gemini".to_string()]
            }
        }
        _ => vec!["openai".to_string()],
    }
}

fn parse_instance_entry(id: String, v: &Value, default_label: &str) -> Option<CustomInstance> {
    let raw_url = non_empty_str(v, "base_url").or_else(|| non_empty_str(v, "api_base"))?;
    let base_url = normalize_http_base_url(raw_url, &id).ok()?;
    let explicit_protocols = parse_explicit_protocols(v);
    let raw_kind = non_empty_str(v, "kind").or_else(|| non_empty_str(v, "protocol"));
    let kind = raw_kind
        .and_then(normalize_protocol)
        .map(str::to_string)
        .or_else(|| explicit_protocols.first().cloned())
        .unwrap_or_else(|| "openai".to_string());
    let protocols = derive_protocols(&id, &kind, &base_url, explicit_protocols);
    let label = non_empty_str(v, "label")
        .unwrap_or(default_label)
        .to_string();
    let auth_mode = AuthMode::parse(v.get("auth_mode"));
    let models = parse_simple_allowlist(v);
    Some(CustomInstance {
        id,
        label,
        kind,
        protocols,
        base_url,
        auth_mode,
        models,
    })
}

/// 从顶层设置解析快捷接入实例的 `provider_id`（合法 slug 归一化，缺失或非法时回退为 `"custom"`）。
pub fn quick_provider_id(settings: &Value) -> String {
    settings
        .get("provider_id")
        .and_then(Value::as_str)
        .and_then(normalize_provider_id)
        .unwrap_or_else(|| DEFAULT_QUICK_PROVIDER_ID.to_string())
}

/// 解析全部已配置的自定义实例（纯函数）。
///
/// 支持双模式配置：
/// 1. **多实例 `instances` 对象**：兼容桌面端 `+ 自定义接口` 弹窗与手写 JSON；
/// 2. **顶层快捷表单**（`api_base` / `base_url`）：零 JSON 直配单个自定义端点，若与 `instances` 同名则以 `instances` 为准。
///
/// 当设置为空 `{}` 时返回空 `Vec`，绝不自动生成 OpenAI / Anthropic / Gemini 实例。
pub fn instances(settings: &Value) -> Vec<CustomInstance> {
    let mut out = Vec::new();

    if let Some(map) = settings.get("instances").and_then(Value::as_object) {
        for (raw_id, entry) in map {
            let Some(id) = normalize_provider_id(raw_id) else {
                continue;
            };
            if out
                .iter()
                .any(|existing: &CustomInstance| existing.id == id)
            {
                continue;
            }
            let default_label = raw_id.trim();
            if let Some(inst) = parse_instance_entry(id, entry, default_label) {
                out.push(inst);
            }
        }
    }

    let quick_id = quick_provider_id(settings);
    if !out.iter().any(|inst| inst.id == quick_id)
        && let Some(inst) = parse_instance_entry(quick_id, settings, DEFAULT_QUICK_LABEL)
    {
        out.push(inst);
    }

    out
}

/// 按 ID 查找单个自定义实例（纯函数）。
pub fn instance(settings: &Value, id: &str) -> Result<CustomInstance, PluginError> {
    let target = normalize_provider_id(id).unwrap_or_else(|| id.trim().to_ascii_lowercase());
    instances(settings)
        .into_iter()
        .find(|i| i.id == target)
        .ok_or_else(|| PluginError::invalid_input(format!("未知自定义模型接口 `{id}`")))
}

/// 将单条示例模板序列化为 JSON。
pub fn template_to_json(t: &CustomTemplate) -> Value {
    json!({
        "id": t.id,
        "label": t.label,
        "kind": t.kind,
        "protocols": t.protocols,
        "base_url": t.base_url,
        "builtin": t.builtin,
    })
}

/// 构造 `ui-decl#invoke-action` 的 `list_presets` 返回载荷。
///
/// 关键约束：`builtins` 始终为 `[]`，避免桌面端自动灌入 OpenAI / Anthropic / Gemini 官方预设。
pub fn list_presets_payload() -> Value {
    let templates: Vec<Value> = TEMPLATES.iter().map(template_to_json).collect();
    let protocols: Vec<Value> = SUPPORTED_PROTOCOLS
        .iter()
        .map(|(id, label)| json!({ "id": id, "label": label }))
        .collect();
    let rows: Vec<Vec<String>> = TEMPLATES
        .iter()
        .map(|t| {
            vec![
                t.id.to_string(),
                t.label.to_string(),
                t.kind.to_string(),
                t.protocols.join(", "),
                t.base_url.to_string(),
            ]
        })
        .collect();
    json!({
        "ok": true,
        "builtins": [],
        "templates": templates,
        "presets": templates,
        "protocols": protocols,
        "decl": {
            "type": "section",
            "title": "自定义接口通用模板",
            "children": [{
                "type": "table",
                "columns": ["ID", "名称", "默认协议", "支持协议", "示例地址"],
                "rows": rows,
            }]
        }
    })
}
