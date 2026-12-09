//! 内部星型中间表示（Canonical IR）与协议元数据（14-protocol-translation.md §6.1 / §6.2）。
//!
//! Canonical IR 仅存在于 `protocol-hub` 插件内部，不暴露到 WIT ABI。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use zenpie_plugin::PluginError;

/// 支持的 4 种标准推理协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolKind {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
}

impl ProtocolKind {
    /// 全部协议按偏好顺序排列。
    pub const ALL: [Self; 4] = [
        Self::OpenAiChat,
        Self::OpenAiResponses,
        Self::Anthropic,
        Self::Gemini,
    ];

    /// 规范字符串名。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai_chat",
            Self::OpenAiResponses => "openai_responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }

    /// 宽容解析协议别名。
    pub fn parse(raw: &str) -> Result<Self, PluginError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai_chat" | "openai-chat" | "chat_completions" => Ok(Self::OpenAiChat),
            "responses" | "openai_responses" | "openai-responses" => Ok(Self::OpenAiResponses),
            "anthropic" | "anthropic_messages" | "anthropic-messages" | "messages" => {
                Ok(Self::Anthropic)
            }
            "gemini" | "google" | "google_gemini" => Ok(Self::Gemini),
            other => Err(PluginError::invalid_input(format!(
                "unsupported protocol `{other}`"
            ))),
        }
    }

    /// 协议对应的默认上游相对路径。
    pub fn endpoint_path(self, model: &str, stream: bool) -> String {
        match self {
            Self::OpenAiChat => "/v1/chat/completions".into(),
            Self::OpenAiResponses => "/v1/responses".into(),
            Self::Anthropic => "/v1/messages".into(),
            Self::Gemini => {
                let encoded = encode_path_segment(model);
                if stream {
                    format!("/v1beta/models/{encoded}:streamGenerateContent?alt=sse")
                } else {
                    format!("/v1beta/models/{encoded}:generateContent")
                }
            }
        }
    }
}

/// URL 路径段编码（保留 Gemini 模型名常见安全字符）。
fn encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/');
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// 跨协议不对称特性降级策略（14 规范 §6.2 D4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LossyMode {
    BestEffort,
    Strict,
}

impl LossyMode {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some(s) if s.eq_ignore_ascii_case("strict") => Self::Strict,
            _ => Self::BestEffort,
        }
    }
}

/// 有损告警收集器：在 `strict` 模式下立即返回 `invalid-input` 错误，在 `best_effort` 模式下记录去重短码。
#[derive(Debug, Clone)]
pub struct WarningSink {
    mode: LossyMode,
    codes: Vec<String>,
}

impl WarningSink {
    pub fn new(mode: LossyMode) -> Self {
        Self {
            mode,
            codes: Vec::new(),
        }
    }

    pub fn mode(&self) -> LossyMode {
        self.mode
    }

    /// 记录一次跨协议不可无损表达的降级；`strict` 模式下立即失败（映射为 HTTP 400 `unsupported_feature`）。
    pub fn warn_or_reject(&mut self, code: &str, detail: &str) -> Result<(), PluginError> {
        if self.mode == LossyMode::Strict {
            return Err(PluginError::invalid_input(format!(
                "unsupported_feature ({code}): {detail}"
            )));
        }
        self.note(code);
        Ok(())
    }

    /// 仅记录信息性告警（不触发 `strict` 拒绝，如多条 system 指令合并）。
    pub fn note(&mut self, code: &str) {
        if !code.is_empty() && !self.codes.iter().any(|c| c == code) {
            self.codes.push(code.to_string());
        }
    }

    pub fn into_vec(self) -> Vec<String> {
        self.codes
    }
}

/// 单次请求转换透传给响应转换的轻量元数据（`meta`，受宿主 `<= 4 KiB` 限制）。
#[derive(Debug, Clone, Default)]
pub struct RequestMeta {
    pub inbound_model: String,
    pub target_model: String,
    pub stream: bool,
    pub response_id: String,
    /// `tool_call_id -> tool_name`（Gemini `functionResponse` 依赖函数名，必要时可回填）。
    pub tool_names: BTreeMap<String, String>,
}

impl RequestMeta {
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "inbound_model": self.inbound_model,
            "target_model": self.target_model,
            "stream": self.stream,
            "response_id": self.response_id,
        });
        if !self.tool_names.is_empty() {
            obj["tool_names"] = json!(self.tool_names);
        }
        obj
    }

    pub fn from_json(v: &Value, fallback_model: &str, fallback_stream: bool) -> Self {
        let inbound_model = v
            .get("inbound_model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_model)
            .to_string();
        let target_model = v
            .get("target_model")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&inbound_model)
            .to_string();
        let stream = v
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(fallback_stream);
        let response_id = v
            .get("response_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("resp_zenpie")
            .to_string();
        let mut tool_names = BTreeMap::new();
        if let Some(map) = v.get("tool_names").and_then(Value::as_object) {
            for (k, val) in map {
                if let Some(s) = val.as_str() {
                    tool_names.insert(k.clone(), s.to_string());
                }
            }
        }
        Self {
            inbound_model,
            target_model,
            stream,
            response_id,
            tool_names,
        }
    }
}

/// 对话角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Tool,
}

/// 图片来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageSource {
    Url(String),
    Base64 { media_type: String, data: String },
}

/// 消息内容块。
#[derive(Debug, Clone, PartialEq)]
pub enum CanonicalPart {
    Text(String),
    Image(ImageSource),
    Thinking {
        text: String,
        signature: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolResult {
        call_id: String,
        name: Option<String>,
        content: String,
        is_error: bool,
    },
}

/// 单条规范化消息。
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalMessage {
    pub role: Role,
    pub parts: Vec<CanonicalPart>,
}

/// 工具声明。
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalTool {
    pub name: String,
    pub description: Option<String>,
    pub parameters: Value,
}

/// 工具选择策略。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalToolChoice {
    Auto,
    None,
    Required,
    Named(String),
}

/// 思考 / 推理预算配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalThinking {
    pub enabled: bool,
    pub budget_tokens: Option<u64>,
    pub effort: Option<String>,
}

/// 结构化输出约束。
#[derive(Debug, Clone, PartialEq)]
pub enum CanonicalResponseFormat {
    Text,
    JsonObject,
    JsonSchema {
        name: String,
        schema: Value,
        strict: Option<bool>,
    },
}

/// 规范化推理请求（Canonical IR）。
#[derive(Debug, Clone, Default)]
pub struct CanonicalRequest {
    pub model: String,
    pub system: Vec<String>,
    pub messages: Vec<CanonicalMessage>,
    pub tools: Vec<CanonicalTool>,
    pub tool_choice: Option<CanonicalToolChoice>,
    pub stream: bool,
    pub max_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u64>,
    pub stop: Vec<String>,
    pub thinking: Option<CanonicalThinking>,
    pub response_format: Option<CanonicalResponseFormat>,
}

impl CanonicalRequest {
    /// 合并多条 system 指令。
    pub fn merged_system(&self, warnings: &mut WarningSink) -> Option<String> {
        if self.system.is_empty() {
            return None;
        }
        if self.system.len() > 1 {
            warnings.note("merged:system_messages");
        }
        Some(self.system.join("\n\n"))
    }
}

/// 规范化结束原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FinishReason {
    #[default]
    Stop,
    Length,
    ToolCalls,
    ContentFilter,
    Other,
}

/// 规范化 Token 用量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CanonicalUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
}

impl CanonicalUsage {
    pub fn total(self) -> u64 {
        self.total_tokens
            .unwrap_or(self.input_tokens.saturating_add(self.output_tokens))
    }

    pub fn is_empty(self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.total_tokens.is_none()
            && self.cached_tokens.is_none()
            && self.reasoning_tokens.is_none()
    }

    pub fn merge_from(&mut self, other: CanonicalUsage) {
        if other.input_tokens > 0 {
            self.input_tokens = other.input_tokens;
        }
        if other.output_tokens > 0 {
            self.output_tokens = other.output_tokens;
        }
        if other.total_tokens.is_some() {
            self.total_tokens = other.total_tokens;
        }
        if other.cached_tokens.is_some() {
            self.cached_tokens = other.cached_tokens;
        }
        if other.reasoning_tokens.is_some() {
            self.reasoning_tokens = other.reasoning_tokens;
        }
    }
}

/// 规范化非流式响应。
#[derive(Debug, Clone, Default)]
pub struct CanonicalResponse {
    pub id: String,
    pub model: String,
    pub parts: Vec<CanonicalPart>,
    pub finish_reason: FinishReason,
    pub usage: CanonicalUsage,
}

/// 规范化流式增量事件（供 4×4 SSE 状态机桥接）。
#[derive(Debug, Clone, PartialEq)]
pub enum CanonicalStreamEvent {
    Start {
        id: Option<String>,
        model: Option<String>,
    },
    TextDelta(String),
    ThinkingDelta(String),
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallArgsDelta {
        index: usize,
        arguments_delta: String,
    },
    ToolCallEnd {
        index: usize,
    },
    Usage(CanonicalUsage),
    Finish {
        reason: FinishReason,
        usage: Option<CanonicalUsage>,
    },
    Error {
        error_type: String,
        message: String,
    },
}

/// 规范化非 2xx 上游错误体。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

/// 辅助函数：把 `arguments` JSON 值或字符串统一编码为 JSON 字符串。
pub fn arguments_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "{}".into(),
        other => other.to_string(),
    }
}

/// 辅助函数：把 `arguments` 字符串或 JSON 对象解析为 JSON 对象。
pub fn parse_arguments_object(v: &Value) -> Value {
    match v {
        Value::Object(_) => v.clone(),
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| {
            if s.trim().is_empty() {
                json!({})
            } else {
                json!({ "_raw": s })
            }
        }),
        Value::Null => json!({}),
        other => json!({ "value": other }),
    }
}

/// 辅助函数：将 `data:<media>;base64,<data>` URL 拆分为 `(media_type, base64_data)`。
pub fn parse_data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let media_type = meta
        .split(';')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("image/png");
    if meta.contains(";base64") {
        Some((media_type.to_string(), data.to_string()))
    } else {
        None
    }
}
