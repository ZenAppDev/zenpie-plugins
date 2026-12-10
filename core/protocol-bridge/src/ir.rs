//! 内部星型中间表示（Canonical IR）与协议元数据（14-protocol-translation.md §6.1 / §6.2）。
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

impl RequestMeta {
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "inbound_model": self.inbound_model,
            "target_model": self.target_model,
            "stream": self.stream,
            "response_id": self.response_id,
        });
        if !self.responses_tools.is_empty() {
            let mut tools_map = Map::new();
            for (k, shape) in &self.responses_tools {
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
            obj["responses_tools"] = Value::Object(tools_map);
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
        let mut responses_tools = BTreeMap::new();
        if let Some(tm) = v.get("responses_tools").and_then(Value::as_object) {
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

    /// 将 effort 强度映射为 Anthropic / Gemini 2.x 思考预算（对齐 magpie `budgetOf`，区分 `xhigh` 与 `max`）。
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

    /// 将思考预算映射为最接近的 effort 强度（对齐 magpie `effortOfBudget`，区分 `xhigh` 与 `max`）。
    pub fn effort_for_budget(budget: u64) -> &'static str {
        match budget {
            0..=4096 => "low",
            4097..=12_000 => "medium",
            12_001..=24_000 => "high",
            24_001..=30_000 => "xhigh",
            _ => "max",
        }
    }

    /// 获取有效 effort：优先使用显式 `effort`，否则由 `budget_tokens` 推导，缺省 `"medium"`。
    pub fn effective_effort(&self) -> &str {
        if let Some(e) = self.effort.as_deref()
            && !e.is_empty()
        {
            return e;
        }
        if let Some(b) = self.budget_tokens
            && b > 0
        {
            return Self::effort_for_budget(b);
        }
        "medium"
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

/// 规范化 Token 用量（统一口径，对齐 magpie）：
/// - `input_tokens`：**未命中缓存且未写入缓存的净输入 Token**（Anthropic 语义）。
///   总 Prompt Token = `input_tokens + cached_tokens + cache_write_tokens`（见 [`Self::prompt_tokens`]）。
/// - `output_tokens`：**含推理思考在内的总输出 Token**（OpenAI / Anthropic 语义；
///   Gemini 解码时为 `candidatesTokenCount + thoughtsTokenCount`，编码回 Gemini 时相减）。
/// - `cached_tokens`：缓存读取命中 Token（`cached_tokens` / `cache_read_input_tokens` / `cachedContentTokenCount`）。
/// - `cache_write_tokens`：缓存写入 Token（`cache_creation_input_tokens` / `cache_write_tokens`）。
/// - `reasoning_tokens`：推理思考 Token（`reasoning_tokens` / `thoughtsTokenCount`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CanonicalUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub web_search_requests: Option<u64>,
}

impl CanonicalUsage {
    /// 由「总 Prompt 口径」（OpenAI Chat / Responses / Gemini）构造规范化 Usage：
    /// 自动从总 Prompt 中扣除缓存读/写 Token 得到净 `input_tokens`。
    pub fn from_total_prompt(
        total_prompt: u64,
        output_tokens: u64,
        total_tokens: Option<u64>,
        cached_tokens: Option<u64>,
        cache_write_tokens: Option<u64>,
        reasoning_tokens: Option<u64>,
    ) -> Self {
        let cache_r = cached_tokens.unwrap_or(0);
        let cache_w = cache_write_tokens.unwrap_or(0);
        let net_input = total_prompt.saturating_sub(cache_r).saturating_sub(cache_w);
        Self {
            input_tokens: net_input,
            output_tokens,
            total_tokens,
            cached_tokens,
            cache_write_tokens,
            reasoning_tokens,
            web_search_requests: None,
        }
    }

    /// 包含缓存读/写在内的总 Prompt Token（用于 OpenAI / Gemini 编码）。
    pub fn prompt_tokens(self) -> u64 {
        self.input_tokens
            .saturating_add(self.cached_tokens.unwrap_or(0))
            .saturating_add(self.cache_write_tokens.unwrap_or(0))
    }

    /// 总 Token 数（始终不低于 `prompt_tokens() + output_tokens`，防止旧帧 `total_tokens` 滞后）。
    pub fn total(self) -> u64 {
        let computed = self.prompt_tokens().saturating_add(self.output_tokens);
        self.total_tokens
            .map(|t| t.max(computed))
            .unwrap_or(computed)
    }

    pub fn is_empty(self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.total_tokens.is_none()
            && self.cached_tokens.is_none()
            && self.cache_write_tokens.is_none()
            && self.reasoning_tokens.is_none()
            && self.web_search_requests.is_none()
    }

    pub fn merge_from(&mut self, other: CanonicalUsage) {
        let prev_cache = self
            .cached_tokens
            .unwrap_or(0)
            .saturating_add(self.cache_write_tokens.unwrap_or(0));

        if let Some(c) = other.cached_tokens
            && (c > 0 || self.cached_tokens.is_none())
        {
            self.cached_tokens = Some(c);
        }
        if let Some(w) = other.cache_write_tokens
            && (w > 0 || self.cache_write_tokens.is_none())
        {
            self.cache_write_tokens = Some(w);
        }
        if let Some(r) = other.reasoning_tokens
            && (r > 0 || self.reasoning_tokens.is_none())
        {
            self.reasoning_tokens = Some(r);
        }

        let next_cache = self
            .cached_tokens
            .unwrap_or(0)
            .saturating_add(self.cache_write_tokens.unwrap_or(0));

        if other.input_tokens > 0 {
            self.input_tokens = other.input_tokens;
        } else if next_cache > prev_cache {
            // 100% 缓存命中场景：前序帧先报 prompt_tokens（记在 input_tokens），后序帧揭示 cached_tokens，
            // 此时 net input_tokens 为 0，需从旧 input_tokens 中扣除新增缓存部分，避免 prompt_tokens 翻倍。
            self.input_tokens = self.input_tokens.saturating_sub(next_cache - prev_cache);
        }

        if other.output_tokens > 0 {
            self.output_tokens = self.output_tokens.max(other.output_tokens);
        }
        if let Some(t) = other.total_tokens
            && (t > 0 || self.total_tokens.is_none())
        {
            self.total_tokens = Some(t);
        }
        if let Some(ws) = other.web_search_requests
            && ws > 0
        {
            self.web_search_requests =
                Some(self.web_search_requests.map_or(ws, |prev| prev.max(ws)));
        }
    }
}

/// 面向「总 Prompt 口径」流式响应（OpenAI Chat / Gemini）的多帧 Usage 合并器，
/// 防止后续帧只报 `prompt_tokens` 不报 `cached_tokens` 时把缓存重复计入 `input_tokens`，
/// 并支持 Gemini 拆分的 `candidatesTokenCount` / `thoughtsTokenCount` 独立累计。
#[derive(Debug, Clone, Copy, Default)]
pub struct PromptUsageTracker {
    prompt: u64,
    output: u64,
    candidates_output: u64,
    total: Option<u64>,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    reasoning: Option<u64>,
}

impl PromptUsageTracker {
    pub fn fit(
        &mut self,
        total_prompt: u64,
        output_tokens: u64,
        total_tokens: Option<u64>,
        cache_read: Option<u64>,
        cache_write: Option<u64>,
        reasoning_tokens: Option<u64>,
    ) -> CanonicalUsage {
        if total_prompt > 0 {
            self.prompt = self.prompt.max(total_prompt);
        }
        if output_tokens > 0 {
            self.output = self.output.max(output_tokens);
        }
        if let Some(t) = total_tokens
            && (t > 0 || self.total.is_none())
        {
            self.total = Some(t);
        }
        if let Some(c) = cache_read
            && (c > 0 || self.cache_read.is_none())
        {
            self.cache_read = Some(c);
        }
        if let Some(w) = cache_write
            && (w > 0 || self.cache_write.is_none())
        {
            self.cache_write = Some(w);
        }
        if let Some(r) = reasoning_tokens
            && (r > 0 || self.reasoning.is_none())
        {
            self.reasoning = Some(r);
        }
        CanonicalUsage::from_total_prompt(
            self.prompt,
            self.output,
            self.total,
            self.cache_read,
            self.cache_write,
            self.reasoning,
        )
    }

    /// 面向 Gemini 独立拆分字段（`candidatesTokenCount` 与 `thoughtsTokenCount` 互不包含且可能分帧到达）的合并入口。
    pub fn fit_split_output(
        &mut self,
        total_prompt: u64,
        candidates_tokens: u64,
        thoughts_tokens: Option<u64>,
        total_tokens: Option<u64>,
        cache_read: Option<u64>,
    ) -> CanonicalUsage {
        if total_prompt > 0 {
            self.prompt = self.prompt.max(total_prompt);
        }
        if candidates_tokens > 0 {
            self.candidates_output = self.candidates_output.max(candidates_tokens);
        }
        if let Some(r) = thoughts_tokens
            && (r > 0 || self.reasoning.is_none())
        {
            self.reasoning = Some(r);
        }
        self.output = self
            .candidates_output
            .saturating_add(self.reasoning.unwrap_or(0));
        if let Some(t) = total_tokens
            && (t > 0 || self.total.is_none())
        {
            self.total = Some(t);
        }
        if let Some(c) = cache_read
            && (c > 0 || self.cache_read.is_none())
        {
            self.cache_read = Some(c);
        }
        CanonicalUsage::from_total_prompt(
            self.prompt,
            self.output,
            self.total,
            self.cache_read,
            self.cache_write,
            self.reasoning,
        )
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
    ThinkingSignatureDelta {
        protocol: ProtocolKind,
        signature: String,
    },
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
        thought_signature: Option<String>,
    },
    ToolCallArgsDelta {
        index: usize,
        arguments_delta: String,
    },
    ToolCallEnd {
        index: usize,
    },
    WebSearch {
        id: String,
        query: String,
        hits: Vec<CanonicalSearchHit>,
        error_code: Option<String>,
    },
    Citation(CanonicalCitation),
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

/// 增量 JSON 对象/数组完整性追踪器（用于检测流式工具参数是否构成完整 JSON）。
#[derive(Debug, Default, Clone)]
pub struct JsonWholeTracker {
    depth: i32,
    in_str: bool,
    escaped: bool,
    began: bool,
}

impl JsonWholeTracker {
    pub fn feed(&mut self, s: &str) -> bool {
        for b in s.bytes() {
            if self.escaped {
                self.escaped = false;
                continue;
            }
            if self.in_str {
                match b {
                    b'\\' => self.escaped = true,
                    b'"' => self.in_str = false,
                    _ => {}
                }
                continue;
            }
            match b {
                b'"' => {
                    self.in_str = true;
                    if self.depth == 0 {
                        self.began = false;
                    }
                }
                b'{' | b'[' => {
                    self.depth += 1;
                    self.began = true;
                }
                b'}' | b']' => {
                    self.depth -= 1;
                }
                b' ' | b'\t' | b'\n' | b'\r' => {}
                _ if self.depth == 0 => {
                    self.began = false;
                }
                _ => {}
            }
        }
        self.began && self.depth == 0 && !self.in_str
    }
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
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return json!({});
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(Value::Object(m)) => Value::Object(m),
                Ok(other) => json!({ "input": other }),
                Err(_) => json!({ "_raw": s }),
            }
        }
        Value::Null => json!({}),
        other => json!({ "value": other }),
    }
}

/// 辅助函数：将 `data:<media>;base64,<data>` URL 拆分为 `(media_type, base64_data)`（大小写不敏感，兼容附加参数如 `;charset=utf-8;BASE64`）。
pub fn parse_data_url(url: &str) -> Option<(String, String)> {
    let trimmed = url.trim();
    if trimmed.len() < 5 || !trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        return None;
    }
    let rest = &trimmed[5..];
    let (meta, data) = rest.split_once(',')?;
    let mut parts = meta.split(';');
    let first = parts.next().unwrap_or("").trim();
    let (media_type, first_is_b64) = if first.eq_ignore_ascii_case("base64") {
        ("image/png", true)
    } else {
        (if first.is_empty() { "image/png" } else { first }, false)
    };
    let is_base64 = first_is_b64 || parts.any(|p| p.trim().eq_ignore_ascii_case("base64"));
    if is_base64 {
        Some((media_type.to_string(), data.trim().to_string()))
    } else {
        None
    }
}

/// 按协议规范修正响应 ID 前缀（如 `msg_`、`chatcmpl-`、`resp_`）。
pub fn ensure_id_prefix(id: &str, prefix: &str, fallback: &str) -> String {
    let base = if id.is_empty() { fallback } else { id };
    if base.is_empty() {
        return format!("{prefix}zenpie");
    }
    if base.starts_with(prefix) {
        return base.to_string();
    }
    let stripped = base
        .strip_prefix("chatcmpl-")
        .or_else(|| base.strip_prefix("msg_"))
        .or_else(|| base.strip_prefix("resp_"))
        .or_else(|| base.strip_prefix("zp_"))
        .unwrap_or(base);
    format!("{prefix}{stripped}")
}

const ANTHROPIC_ID_MARK: &str = "zp_";

fn is_safe_anthropic_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// 将任意来源的 `tool_call_id` 编码为符合 Anthropic `^[A-Za-z0-9_-]{1,64}$` 约束的安全 ID：
/// - 已合法且不以 `zp_` 开头、长度 `<= 64` 时原样透传；
/// - 含特殊字符或以 `zp_` 开头时尝试 `zp_` + URL-safe Base64 无状态可逆编码；
/// - 若原 ID 或 Base64 转义后长度超过 64 字符，确定性回退至 64 字符哈希截断，防止突破 64 字符上限触发 400。
pub fn encode_safe_anthropic_id(id: &str) -> String {
    if id.is_empty() {
        return "toolu_0".into();
    }
    if is_safe_anthropic_id(id) && !id.starts_with(ANTHROPIC_ID_MARK) {
        if id.len() <= 64 {
            return id.to_string();
        }
        return bound_call_id_max(id, 64);
    }
    let b64 = zenpie_plugins_kit::b64_encode(id.as_bytes())
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string();
    let encoded = format!("{ANTHROPIC_ID_MARK}{b64}");
    if encoded.len() <= 64 {
        return encoded;
    }
    let mut bounded = hash_call_id(id, 64);
    if let Some(rest) = bounded.strip_prefix(ANTHROPIC_ID_MARK) {
        bounded = format!("z__{rest}");
    }
    bounded
}

/// 还原由 [`encode_safe_anthropic_id`] 编码的原始 `tool_call_id`；非本编码器生成或已回退哈希截断的 ID 原样返回。
pub fn decode_safe_anthropic_id(id: &str) -> String {
    let Some(rest) = id.strip_prefix(ANTHROPIC_ID_MARK) else {
        return id.to_string();
    };
    if !is_safe_anthropic_id(rest) || rest.len() % 4 == 1 {
        return id.to_string();
    }
    let mut std_b64 = rest.replace('-', "+").replace('_', "/");
    while !std_b64.len().is_multiple_of(4) {
        std_b64.push('=');
    }
    let Some(raw) = zenpie_plugins_kit::b64_decode(&std_b64) else {
        return id.to_string();
    };
    let Ok(decoded) = String::from_utf8(raw) else {
        return id.to_string();
    };
    if decoded.is_empty() || encode_safe_anthropic_id(&decoded) != id {
        return id.to_string();
    }
    decoded
}

/// 确定性截断超过 64 字符的 `tool_call_id`（Responses / Anthropic 上限），保证调用与结果映射一致。
pub fn bound_call_id(id: &str) -> String {
    bound_call_id_max(id, 64)
}

/// 确定性截断超过 `max_len` 字符的 `tool_call_id`（OpenAI Chat 上限 40，Responses 上限 64）。
pub fn bound_call_id_max(id: &str, max_len: usize) -> String {
    if id.len() <= max_len {
        return id.to_string();
    }
    hash_call_id(id, max_len)
}

/// 将任意 ID 清洗为 `[A-Za-z0-9_-]` 字符集并附带 64-bit FNV-1a 摘要，总长度不超过 `max_len`。
fn hash_call_id(id: &str, max_len: usize) -> String {
    // 64-bit FNV-1a 确定性摘要（纯 Rust 零外部依赖）
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in id.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    if max_len <= 17 {
        let hex = format!("{hash:016x}");
        return hex[..max_len.min(hex.len())].to_string();
    }
    let keep = max_len - 17; // prefix + "_" + 16 hex = max_len
    let prefix: String = id
        .chars()
        .take(keep)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{prefix}_{hash:016x}")
}

/// 依次尝试多个候选键，返回首个非 `null` 且非空的字符串值（避免 `.get(a).or_else(|| .get(b))` 遇 `null` 短路）。
pub fn get_non_empty_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(s) = obj.get(*key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s);
        }
    }
    None
}

/// 同 [`get_non_empty_str`]，接受任意 `&Value`。
pub fn get_non_empty_str_val<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let obj = v.as_object()?;
    get_non_empty_str(obj, keys)
}

/// 依次尝试多个候选键，返回首个合法 `u64`（避免 JSON `null` 短路）。
pub fn get_u64_any(v: &Value, keys: &[&str]) -> Option<u64> {
    let obj = v.as_object()?;
    for key in keys {
        if let Some(n) = obj.get(*key).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

/// 依次尝试多个候选键，返回首个合法 `i64`（避免 JSON `null` 短路）。
pub fn get_i64_any(v: &Value, keys: &[&str]) -> Option<i64> {
    let obj = v.as_object()?;
    for key in keys {
        if let Some(n) = obj.get(*key).and_then(Value::as_i64) {
            return Some(n);
        }
    }
    None
}

/// 在根 JSON Schema 内解析本地 `$ref`（支持 RFC 6901 JSON Pointer 含数组下标及 `$defs`/`definitions` 兜底）。
pub fn resolve_local_ref<'a>(
    ref_str: &str,
    root: &'a Value,
    defs: Option<&'a Map<String, Value>>,
) -> Option<&'a Value> {
    if ref_str == "#" {
        return Some(root);
    }
    if let Some(rest) = ref_str.strip_prefix("#/") {
        let mut cur = root;
        let mut ok = true;
        for seg in rest.split('/') {
            let unescaped = seg.replace("~1", "/").replace("~0", "~");
            match cur {
                Value::Object(m) => {
                    if let Some(next) = m.get(&unescaped) {
                        cur = next;
                    } else {
                        ok = false;
                        break;
                    }
                }
                Value::Array(arr) => {
                    if let Ok(idx) = unescaped.parse::<usize>()
                        && let Some(next) = arr.get(idx)
                    {
                        cur = next;
                    } else {
                        ok = false;
                        break;
                    }
                }
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Some(cur);
        }
    }
    let tail = ref_str.rsplit('/').next().unwrap_or(ref_str);
    if let Some(d) = defs
        && let Some(v) = d.get(tail)
    {
        return Some(v);
    }
    for key in ["$defs", "definitions"] {
        if let Some(v) = root
            .get(key)
            .and_then(Value::as_object)
            .and_then(|m| m.get(tail))
        {
            return Some(v);
        }
    }
    None
}

fn resolve_branch_object<'a>(
    branch: &'a Value,
    root: &'a Value,
    depth: usize,
) -> Option<&'a Map<String, Value>> {
    if depth > 8 {
        return None;
    }
    let m = branch.as_object()?;
    if let Some(ref_str) = m.get("$ref").and_then(Value::as_str)
        && let Some(target) = resolve_local_ref(ref_str, root, None)
    {
        return resolve_branch_object(target, root, depth + 1);
    }
    Some(m)
}

fn extract_string_literals(schema: &Value) -> Option<Vec<String>> {
    let obj = schema.as_object()?;
    if let Some(c) = obj.get("const").and_then(Value::as_str) {
        return Some(vec![c.to_string()]);
    }
    if let Some(arr) = obj.get("enum").and_then(Value::as_array)
        && !arr.is_empty()
        && arr.iter().all(Value::is_string)
    {
        return Some(
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        );
    }
    None
}

fn merge_union_property(props: &mut Map<String, Value>, pk: &str, pv: &Value) {
    let Some(existing) = props.get_mut(pk) else {
        props.insert(pk.to_string(), pv.clone());
        return;
    };
    match (
        extract_string_literals(existing),
        extract_string_literals(pv),
    ) {
        (Some(mut lits), Some(more)) => {
            for item in more {
                if !lits.contains(&item) {
                    lits.push(item);
                }
            }
            if let Some(obj) = existing.as_object_mut() {
                obj.remove("const");
                obj.insert("type".into(), json!("string"));
                obj.insert("enum".into(), json!(lits));
            }
        }
        (Some(_), None) => {
            // 一支为枚举/常量、另一支为无约束 string，展宽为无约束 string
            if pv.get("type").and_then(Value::as_str) == Some("string")
                && let Some(obj) = existing.as_object_mut()
            {
                obj.remove("const");
                obj.remove("enum");
                obj.insert("type".into(), json!("string"));
            }
        }
        _ => {}
    }
}

/// 确保工具参数 JSON Schema 的根节点是 `type: "object"`，并把顶层 `oneOf` / `anyOf` / `allOf`（含 `$ref` 分支）
/// 折叠进对象属性（OpenAI / Anthropic / Gemini 均拒绝顶层无 `type: "object"`、`"properties": null` 或顶层含 union 的工具参数）。
pub fn ensure_object_root_schema(schema: &Value) -> Value {
    let Some(raw_obj) = schema.as_object() else {
        return json!({"type": "object", "properties": {}});
    };
    let obj = if let Some(ref_str) = raw_obj.get("$ref").and_then(Value::as_str)
        && let Some(resolved) = resolve_local_ref(ref_str, schema, None).and_then(Value::as_object)
    {
        resolved
    } else {
        raw_obj
    };
    let has_root_union =
        obj.contains_key("oneOf") || obj.contains_key("anyOf") || obj.contains_key("allOf");
    let is_object = obj.get("type").and_then(Value::as_str) == Some("object");
    if is_object && !has_root_union && !raw_obj.contains_key("$ref") {
        let mut cloned = obj.clone();
        if !cloned.get("properties").is_some_and(Value::is_object) {
            cloned.insert("properties".into(), json!({}));
        }
        // 仅移除非数组形态的 required（如 null）；保留显式 `required: []` 以兼容 OpenAI strict: true 零参工具
        if cloned.get("required").is_some_and(|r| !r.is_array()) {
            cloned.remove("required");
        }
        return Value::Object(cloned);
    }

    let had_required_array = obj.get("required").and_then(Value::as_array).is_some();
    let mut out = Map::new();
    for (k, v) in obj {
        if !matches!(k.as_str(), "oneOf" | "anyOf" | "allOf" | "$ref") {
            out.insert(k.clone(), v.clone());
        }
    }
    // 保留外层 $defs / definitions 以便嵌套属性 $ref 继续有效
    for key in ["$defs", "definitions"] {
        if !out.contains_key(key)
            && let Some(d) = raw_obj.get(key)
        {
            out.insert(key.into(), d.clone());
        }
    }

    let mut props = out
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut required: Vec<String> = out
        .get("required")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    // allOf：展开 $ref 并合并全部属性与 required
    if let Some(all) = obj.get("allOf").and_then(Value::as_array) {
        for branch in all {
            if let Some(bm) = resolve_branch_object(branch, schema, 0) {
                if let Some(bp) = bm.get("properties").and_then(Value::as_object) {
                    for (pk, pv) in bp {
                        props.entry(pk.clone()).or_insert_with(|| pv.clone());
                    }
                }
                if let Some(br) = bm.get("required").and_then(Value::as_array) {
                    for r in br.iter().filter_map(Value::as_str) {
                        if !required.iter().any(|x| x == r) {
                            required.push(r.to_string());
                        }
                    }
                }
            }
        }
    }

    // oneOf / anyOf：展开 $ref 并合并各分支属性（判别字段合并 enum），仅取所有非 null 分支的交集作为公共 required
    for union_key in ["oneOf", "anyOf"] {
        if let Some(branches) = obj.get(union_key).and_then(Value::as_array) {
            let mut common_req: Option<Vec<String>> = None;
            for branch in branches {
                let Some(bm) = resolve_branch_object(branch, schema, 0) else {
                    continue;
                };
                if bm.get("type").and_then(Value::as_str) == Some("null") {
                    continue;
                }
                if let Some(bp) = bm.get("properties").and_then(Value::as_object) {
                    for (pk, pv) in bp {
                        merge_union_property(&mut props, pk, pv);
                    }
                }
                let br: Vec<String> = bm
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                common_req = Some(match common_req {
                    None => br,
                    Some(prev) => prev.into_iter().filter(|x| br.contains(x)).collect(),
                });
            }
            if let Some(cr) = common_req {
                for r in cr {
                    if !required.iter().any(|x| x == &r) {
                        required.push(r);
                    }
                }
            }
        }
    }

    out.insert("type".into(), json!("object"));
    out.insert("properties".into(), Value::Object(props));
    if required.is_empty() && !had_required_array {
        out.remove("required");
    } else {
        out.insert("required".into(), json!(required));
    }
    Value::Object(out)
}
