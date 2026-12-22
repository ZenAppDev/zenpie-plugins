use super::{CanonicalCitation, CanonicalPart, CanonicalSearchHit, ProtocolKind};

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

/// 规范化 Token 用量（统一网关口径）：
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
            self.cached_tokens = Some(self.cached_tokens.map_or(c, |prev| prev.max(c)));
        }
        if let Some(w) = other.cache_write_tokens
            && (w > 0 || self.cache_write_tokens.is_none())
        {
            self.cache_write_tokens = Some(self.cache_write_tokens.map_or(w, |prev| prev.max(w)));
        }
        if let Some(r) = other.reasoning_tokens
            && (r > 0 || self.reasoning_tokens.is_none())
        {
            self.reasoning_tokens = Some(self.reasoning_tokens.map_or(r, |prev| prev.max(r)));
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

    pub fn to_json(self) -> serde_json::Value {
        serde_json::json!({
            "input": self.input_tokens,
            "output": self.output_tokens,
            "total": self.total_tokens,
            "cached": self.cached_tokens,
            "cache_write": self.cache_write_tokens,
            "reasoning": self.reasoning_tokens,
            "ws": self.web_search_requests,
        })
    }

    pub fn from_json(v: &serde_json::Value) -> Self {
        Self {
            input_tokens: v
                .get("input")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            output_tokens: v
                .get("output")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            total_tokens: v.get("total").and_then(serde_json::Value::as_u64),
            cached_tokens: v.get("cached").and_then(serde_json::Value::as_u64),
            cache_write_tokens: v.get("cache_write").and_then(serde_json::Value::as_u64),
            reasoning_tokens: v.get("reasoning").and_then(serde_json::Value::as_u64),
            web_search_requests: v.get("ws").and_then(serde_json::Value::as_u64),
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
            self.cache_read = Some(self.cache_read.map_or(c, |prev| prev.max(c)));
        }
        if let Some(w) = cache_write
            && (w > 0 || self.cache_write.is_none())
        {
            self.cache_write = Some(self.cache_write.map_or(w, |prev| prev.max(w)));
        }
        if let Some(r) = reasoning_tokens
            && (r > 0 || self.reasoning.is_none())
        {
            self.reasoning = Some(self.reasoning.map_or(r, |prev| prev.max(r)));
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
    RedactedThinking {
        protocol: ProtocolKind,
        raw: serde_json::Value,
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
