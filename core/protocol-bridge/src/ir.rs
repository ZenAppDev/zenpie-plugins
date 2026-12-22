//! 内部星型中间表示（Canonical IR）与协议元数据（12-protocol-translation.md §6.1 / §6.2）。
//!
//! Canonical IR 仅存在于 `protocol-bridge` 插件内部，不暴露到 WIT ABI。

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use zenpie_plugin::PluginError;

pub use crate::web_search::{
    CanonicalCitation, CanonicalSearchHit, CanonicalUserLocation, CanonicalWebSearch, LineCiter,
    STANDIN_SEARCH_TOOL_FALLBACK_NAME, STANDIN_SEARCH_TOOL_NAME, SYNTHETIC_SEARCH_ID_PREFIX,
    WebSearchMode, WebSearchQuirks,
};

mod helpers;
mod response;

pub use helpers::*;
pub use response::*;

/// 工具调用被中断未获得结果时的合成说明文本。
pub const INTERRUPTED_TOOL_NOTE: &str =
    "[The result of this tool call is unavailable: the turn was interrupted.]";

/// Gemini 3+ 对非 Gemini 来源工具调用的官方跳过签名校验标记。
pub const GEMINI_SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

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
            "openai" | "openai_chat" | "openai-chat" | "chat_completions" | "chat" => {
                Ok(Self::OpenAiChat)
            }
            "responses" | "openai_responses" | "openai-responses" => Ok(Self::OpenAiResponses),
            "anthropic" | "claude" | "anthropic_messages" | "anthropic-messages" | "messages" => {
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
                // 避免模型名已带 `models/` 前缀时拼出 `/v1beta/models/models/...`
                let bare = model.trim().strip_prefix("models/").unwrap_or(model.trim());
                let encoded = encode_path_segment(bare);
                if stream {
                    format!("/v1beta/models/{encoded}:streamGenerateContent?alt=sse")
                } else {
                    format!("/v1beta/models/{encoded}:generateContent")
                }
            }
        }
    }
}

/// 从调用上下文读取并解析 `from_protocol` / `to_protocol`。
pub(crate) fn protocols_from_ctx(ctx: &Value) -> Result<(ProtocolKind, ProtocolKind), PluginError> {
    let from = ProtocolKind::parse(
        ctx.get("from_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    let to = ProtocolKind::parse(
        ctx.get("to_protocol")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )?;
    Ok((from, to))
}

/// URL 路径段编码（严格编码 `/`，保留 Gemini 模型名常见安全字符）。
fn encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let safe = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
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

/// OpenAI Responses 入站工具原始形态（供响应侧精确还原 `custom_tool_call` 与 `namespace`）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResponsesToolShape {
    /// 是否为 Responses `"type": "custom"` 自由文本/语法工具（如 Codex `apply_patch`）。
    pub is_custom: bool,
    /// 拍平前所属的 `"namespace"` 名称。
    pub namespace: Option<String>,
    /// 拍平前的短工具名（无 `namespace` 时与 IR `name` 一致）。
    pub raw_name: String,
}

/// 单次请求转换透传给响应转换的轻量元数据（`meta`，受宿主 `<= 64 KiB` 限制）。
#[derive(Debug, Clone, Default)]
pub struct RequestMeta {
    pub inbound_model: String,
    pub target_model: String,
    pub stream: bool,
    pub response_id: String,
    /// OpenAI Responses 入站特殊工具形态映射（key 为 IR 工具名）。
    pub responses_tools: BTreeMap<String, ResponsesToolShape>,
    /// 当 `web_search_mode == "emulate"` 注入替身函数工具时记录替身工具名。
    pub emulated_search_tool: Option<String>,
    /// 供宿主模拟循环读取的入站 WebSearch 配置（`max_uses` / `allowed_domains` / `blocked_domains`）。
    pub emulated_search_config: Option<CanonicalWebSearch>,
}

pub(crate) fn encode_responses_tools_map(
    responses_tools: &BTreeMap<String, ResponsesToolShape>,
) -> Value {
    let mut tools_map = Map::new();
    for (k, shape) in responses_tools {
        let mut s = Map::new();
        if shape.is_custom {
            s.insert("custom".into(), json!(true));
        }
        if let Some(ns) = &shape.namespace {
            s.insert("namespace".into(), json!(ns));
        }
        s.insert("raw_name".into(), json!(shape.raw_name));
        tools_map.insert(k.clone(), Value::Object(s));
    }
    Value::Object(tools_map)
}

pub(crate) fn decode_responses_tools_map(
    v: Option<&Value>,
) -> BTreeMap<String, ResponsesToolShape> {
    let mut responses_tools = BTreeMap::new();
    if let Some(tm) = v.and_then(Value::as_object) {
        for (k, sv) in tm {
            let is_custom = sv.get("custom").and_then(Value::as_bool).unwrap_or(false);
            let namespace = sv
                .get("namespace")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let raw_name = sv
                .get("raw_name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(k.as_str())
                .to_string();
            responses_tools.insert(
                k.clone(),
                ResponsesToolShape {
                    is_custom,
                    namespace,
                    raw_name,
                },
            );
        }
    }
    responses_tools
}

impl RequestMeta {
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "inbound_model": self.inbound_model,
            "target_model": self.target_model,
            "stream": self.stream,
            "response_id": self.response_id,
        });
        if !self.responses_tools.is_empty() {
            obj["responses_tools"] = encode_responses_tools_map(&self.responses_tools);
        }
        if let Some(tool) = &self.emulated_search_tool {
            obj["emulated_search_tool"] = json!(tool);
        }
        if let Some(cfg) = &self.emulated_search_config {
            obj["emulated_search_config"] = cfg.to_meta_json();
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
        let responses_tools = decode_responses_tools_map(v.get("responses_tools"));
        let emulated_search_tool = v
            .get("emulated_search_tool")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let emulated_search_config = v
            .get("emulated_search_config")
            .and_then(CanonicalWebSearch::from_meta_json);
        Self {
            inbound_model,
            target_model,
            stream,
            response_id,
            responses_tools,
            emulated_search_tool,
            emulated_search_config,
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

impl ImageSource {
    /// 转 `data:` URL；`Url` 直接借用，避免多余分配。
    pub fn to_data_url(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Url(u) => std::borrow::Cow::Borrowed(u),
            Self::Base64 { media_type, data } => {
                std::borrow::Cow::Owned(format!("data:{media_type};base64,{data}"))
            }
        }
    }

    /// 转 Markdown 图片语法（Base64 内联为 data URL）。
    pub fn to_markdown(&self) -> String {
        match self {
            Self::Url(u) => format!("![image]({u})"),
            Self::Base64 { media_type, data } => {
                format!("![image](data:{media_type};base64,{data})")
            }
        }
    }
}

/// 非图片附件来源（PDF / 音频 / 视频 / 通用文件）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileSource {
    Base64 {
        media_type: String,
        data: String,
        filename: Option<String>,
    },
    Url {
        media_type: Option<String>,
        url: String,
        filename: Option<String>,
    },
}

impl FileSource {
    /// 目标协议无法原生承载该文件时的文本占位说明。
    pub fn attachment_text(&self) -> String {
        match self {
            Self::Base64 { media_type, .. } => format!("[attachment {media_type}]"),
            Self::Url {
                media_type, url, ..
            } => {
                let mt = media_type.as_deref().unwrap_or("application/octet-stream");
                format!("[attachment {mt}: {url}]")
            }
        }
    }
}

/// 协议原生加密/封存的思考块（仅回传给同一协议时原样还原）。
#[derive(Debug, Clone, PartialEq)]
pub struct SealedThinking {
    pub protocol: ProtocolKind,
    pub raw: Value,
}

/// 消息内容块。
#[derive(Debug, Clone, PartialEq)]
pub enum CanonicalPart {
    Text(String),
    Image(ImageSource),
    File(FileSource),
    Thinking {
        text: String,
        signature: Option<String>,
        /// 签名来源协议（仅回传给同协议时透传，避免把 Gemini `thoughtSignature` 当 Anthropic 签名发出触发 400）。
        signature_protocol: Option<ProtocolKind>,
        sealed: Option<SealedThinking>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
        thought_signature: Option<String>,
    },
    ToolResult {
        call_id: String,
        name: Option<String>,
        content: String,
        images: Vec<ImageSource>,
        is_error: bool,
    },
    WebSearch {
        id: String,
        query: String,
        hits: Vec<CanonicalSearchHit>,
        error_code: Option<String>,
    },
    Citation(CanonicalCitation),
}

/// 单条规范化消息。
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalMessage {
    pub role: Role,
    pub parts: Vec<CanonicalPart>,
}

/// 合并连续的同角色 `Assistant` 或 `User` 消息（`Role::Tool` 保持独立，由各编码器按协议要求聚合）。
///
/// 特别用于 OpenAI Responses API 将同一助手回合拆分为 `reasoning` / `message` / `function_call`
/// 多条 item 的场景，防止转到 OpenAI Chat / Gemini 时出现连续多个 `assistant` / `model` 回合。
pub fn merge_consecutive_turns(messages: Vec<CanonicalMessage>) -> Vec<CanonicalMessage> {
    let mut out: Vec<CanonicalMessage> = Vec::with_capacity(messages.len());
    for msg in messages {
        if msg.parts.is_empty() {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.role == msg.role
            && matches!(msg.role, Role::Assistant | Role::User)
        {
            last.parts.extend(msg.parts);
            continue;
        }
        out.push(msg);
    }
    out
}

/// 工具声明。
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalTool {
    pub name: String,
    pub description: Option<String>,
    pub parameters: Value,
    pub strict: Option<bool>,
    pub responses_shape: Option<ResponsesToolShape>,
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

impl CanonicalThinking {
    /// 规范化跨协议 reasoning effort 名称（`none` 代表显式关闭，不归为强度等级）。
    pub fn normalize_effort(raw: &str) -> Option<String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "minimal" => Some("minimal".into()),
            "low" => Some("low".into()),
            "medium" => Some("medium".into()),
            "high" => Some("high".into()),
            "xhigh" => Some("xhigh".into()),
            "max" | "ultra" => Some("max".into()),
            _ => None,
        }
    }

    /// 将 effort 强度映射为 Anthropic / Gemini 2.x 思考预算（区分 `xhigh` 与 `max`）。
    pub fn budget_for_effort(effort: &str) -> u64 {
        match effort.trim().to_ascii_lowercase().as_str() {
            "minimal" => 1024,
            "low" => 4096,
            "medium" => 10_000,
            "high" => 24_000,
            "xhigh" => 28_000,
            "max" | "ultra" => 32_000,
            _ => 10_000,
        }
    }

    /// 将思考预算映射为最接近的 effort 强度（区分 `xhigh` 与 `max`）。
    pub fn effort_for_budget(budget: u64) -> &'static str {
        match budget {
            0..=4096 => "low",
            4097..=12_000 => "medium",
            12_001..=24_000 => "high",
            24_001..=30_000 => "xhigh",
            _ => "max",
        }
    }

    /// 获取请求实际指定的 effort：优先显式 `effort`，否则由 `budget_tokens` 推导；均缺省时返回 `None`（交由上游按厂商默认档处理）。
    pub fn explicit_effort(&self) -> Option<&str> {
        if let Some(e) = self.effort.as_deref()
            && !e.is_empty()
        {
            return Some(e);
        }
        self.budget_tokens
            .filter(|&b| b > 0)
            .map(Self::effort_for_budget)
    }

    /// 获取有效 effort：同 [`Self::explicit_effort`]，均缺省时取 `"medium"`。
    pub fn effective_effort(&self) -> &str {
        self.explicit_effort().unwrap_or("medium")
    }

    /// 获取有效思考预算：优先使用显式 `budget_tokens`，否则由 `effort` 推导。
    pub fn effective_budget(&self) -> u64 {
        if let Some(b) = self.budget_tokens
            && b > 0
        {
            return b;
        }
        Self::budget_for_effort(self.effort.as_deref().unwrap_or("medium"))
    }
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
    pub parallel_tool_calls: Option<bool>,
    pub stream: bool,
    pub max_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u64>,
    pub stop: Vec<String>,
    pub thinking: Option<CanonicalThinking>,
    pub response_format: Option<CanonicalResponseFormat>,
    pub web_search: Option<CanonicalWebSearch>,
    pub web_search_quirks: WebSearchQuirks,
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
