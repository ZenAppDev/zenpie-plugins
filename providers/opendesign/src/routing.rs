//! Open Design 推理请求路由、请求头清理、SSE thinking 兼容改写与 KeyPool 健康判定。
//!
//! `amr-link.open-design.ai/v1` 对所有模型同时提供三条协议入口：
//! - OpenAI Chat Completions：`/v1/chat/completions` → `{api_base}/chat/completions`（`Authorization: Bearer`）
//! - OpenAI Responses：`/v1/responses` → `{api_base}/responses`（`Authorization: Bearer`）
//! - Anthropic Messages：`/v1/messages` 与 `/v1/messages/count_tokens` →
//!   `{api_base}/messages` / `{api_base}/messages/count_tokens`（`x-api-key` + `anthropic-version`）
//!
//! 严格遵守原生 `User-Agent` 透传红线：只剥离客户端自带凭据与宿主保留/逐跳头，从不改写或私自注入
//! `User-Agent` 及原生 Agent 请求头（`anthropic-beta`、`openai-beta`、`x-stainless-*` 等）。

use serde_json::{Value, json};
use zenpie_plugins_kit::{header, header_value, without_headers};

/// 网关 OpenAI Chat Completions 入口。
pub const CHAT_PATH: &str = "/v1/chat/completions";
/// 网关 OpenAI Responses 入口。
pub const RESPONSES_PATH: &str = "/v1/responses";
/// 网关 Anthropic Messages 入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关 Anthropic Count Tokens 入口。
pub const MESSAGES_COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";
/// 网关向量嵌入透传入口。
pub const EMBEDDINGS_PATH: &str = zenpie_plugins_kit::EMBEDDINGS_PATH;
/// 网关文档重排透传入口。
pub const RERANK_PATH: &str = zenpie_plugins_kit::RERANK_PATH;
/// 网关 TypeSafe Jev `systemone` 结构化判定透传入口。
pub const SYSTEMONE_PATH: &str = zenpie_plugins_kit::SYSTEMONE_PATH;

/// 客户端未传 `anthropic-version` 时的默认版本。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 不透传给上游的请求头：客户端自带凭据与宿主保留/逐跳头（其余包括 `User-Agent` 一律原样透传）。
/// 不转发给上游的客户端凭据头与宿主保留 / 逐跳头（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 单条 SSE 事件的缓冲上限（2 MiB）：异常流长期不给空行时直接刷出，防止内存无限增长。
const MAX_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;

/// 网关图像生成入口。
pub const IMAGES_GENERATIONS_PATH: &str = "/v1/images/generations";
/// 网关图像编辑入口。
pub const IMAGES_EDITS_PATH: &str = "/v1/images/edits";
/// 网关视频创建入口。
pub const VIDEOS_PATH: &str = "/v1/videos";

/// 已解析的推理与媒体目标端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// `/v1/chat/completions`
    ChatCompletions,
    /// `/v1/responses`
    Responses,
    /// `/v1/messages`
    Messages,
    /// `/v1/messages/count_tokens`
    MessagesCountTokens,
    /// `/v1/embeddings`
    Embeddings,
    /// `/v1/rerank`
    Rerank,
    /// `/v1/systemone`
    SystemOne,
    /// `POST /v1/images/generations`
    ImagesGenerations,
    /// `POST /v1/images/edits`
    ImagesEdits,
    /// `POST /v1/videos`
    VideosCreate,
    /// `GET /v1/videos/{id}`
    VideoStatus(String),
    /// `GET /v1/videos/{id}/content`
    VideoContent(String),
}

fn valid_video_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains("..")
        && !id.contains('#')
        && !id.contains('?')
        && !id.bytes().any(|b| b <= 0x20 || b == 0x7f)
}

impl Endpoint {
    /// 是否使用 Anthropic `x-api-key` + `anthropic-version` 鉴权方式。
    pub const fn is_anthropic_messages(&self) -> bool {
        matches!(self, Self::Messages | Self::MessagesCountTokens)
    }

    /// 判断 HTTP 方法是否允许访问当前端点（视频查询与内容下载为 `GET`，其余均为 `POST`）。
    pub fn is_allowed_method(&self, method: &str) -> bool {
        match self {
            Self::VideoStatus(_) | Self::VideoContent(_) => method.eq_ignore_ascii_case("GET"),
            _ => method.eq_ignore_ascii_case("POST"),
        }
    }

    /// 规范 HTTP 方法字符串。
    pub const fn upstream_method(&self) -> &'static str {
        match self {
            Self::VideoStatus(_) | Self::VideoContent(_) => "GET",
            _ => "POST",
        }
    }

    /// 解析网关路径白名单（拒绝未知路径、查询串、片段与路径穿越）。
    pub fn from_gateway_path(gateway_path: &str) -> Option<Self> {
        if gateway_path.contains('#') || gateway_path.contains('?') {
            return None;
        }
        match gateway_path {
            CHAT_PATH => Some(Self::ChatCompletions),
            RESPONSES_PATH => Some(Self::Responses),
            MESSAGES_PATH => Some(Self::Messages),
            MESSAGES_COUNT_TOKENS_PATH => Some(Self::MessagesCountTokens),
            EMBEDDINGS_PATH => Some(Self::Embeddings),
            RERANK_PATH => Some(Self::Rerank),
            SYSTEMONE_PATH => Some(Self::SystemOne),
            IMAGES_GENERATIONS_PATH => Some(Self::ImagesGenerations),
            IMAGES_EDITS_PATH => Some(Self::ImagesEdits),
            VIDEOS_PATH => Some(Self::VideosCreate),
            _ => {
                let rest = gateway_path.strip_prefix("/v1/videos/")?;
                if let Some(id) = rest.strip_suffix("/content") {
                    return valid_video_id(id).then(|| Self::VideoContent(id.to_string()));
                }
                valid_video_id(rest).then(|| Self::VideoStatus(rest.to_string()))
            }
        }
    }

    /// 拼出目标上游完整 URL。
    pub fn upstream_url(&self, api_base: &str) -> String {
        let base = api_base.trim_end_matches('/');
        match self {
            Self::ChatCompletions => format!("{base}/chat/completions"),
            Self::Responses => format!("{base}/responses"),
            Self::Messages => format!("{base}/messages"),
            Self::MessagesCountTokens => format!("{base}/messages/count_tokens"),
            Self::Embeddings => format!("{base}/embeddings"),
            Self::Rerank => format!("{base}/rerank"),
            Self::SystemOne => format!("{base}/systemone"),
            Self::ImagesGenerations => format!("{base}/images/generations"),
            Self::ImagesEdits => format!("{base}/images/edits"),
            Self::VideosCreate => format!("{base}/videos"),
            Self::VideoStatus(id) => format!("{base}/videos/{id}"),
            Self::VideoContent(id) => format!("{base}/videos/{id}/content"),
        }
    }
}

/// 推理与媒体接口允许 `POST` 与 `GET`（具体路径方法合法性由 [`Endpoint::is_allowed_method`] 校验）。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 按端点组装转发给 `amr-link` 的请求头：
/// - 剥离客户端凭据与宿主保留头，原样保留 `User-Agent` 及所有非鉴权原生 Agent 头；
/// - `/v1/messages` 与 `/v1/messages/count_tokens` 使用 `x-api-key`，缺 `anthropic-version` 时补 `2023-06-01`；
/// - `/v1/chat/completions` 与 `/v1/responses` 使用 `Authorization: Bearer`。
pub fn auth_headers(client_headers: &Value, runtime_key: &str, endpoint: Endpoint) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    if endpoint.is_anthropic_messages() {
        headers.push(header("x-api-key", runtime_key));
        if header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", ANTHROPIC_VERSION));
        }
    } else {
        headers.push(header("authorization", &format!("Bearer {runtime_key}")));
    }
    headers
}

/// 判断响应是否为需要走 `plain_thinking_sse` 改写的 Anthropic Messages SSE 流。
pub fn should_rewrite_messages_sse(endpoint: Endpoint, status: u16, headers: &Value) -> bool {
    endpoint == Endpoint::Messages
        && (200..300).contains(&status)
        && header_value(headers, "content-type")
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"))
}

/// 改写 SSE 响应时去掉可能失效的 `content-length` 与 `content-encoding`。
pub fn rewritten_sse_headers(headers: &Value) -> Vec<Value> {
    without_headers(headers, &["content-length", "content-encoding"])
}

/// 推理与模型接口状态码 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// - `401` / `403`：运行时 Key 无效或被吊销，立即摘除；
/// - `402`：Design Plan 额度或钱包余额耗尽，上报 `quota-exhausted` 冷却让池里下一把 Key / 下一个账号接手；
/// - `429`：瞬时限流，上报 `rate-limited` + `Retry-After`（宿主仅记录指标，不拉黑 Key）；
/// - `5xx`：上游暂时性故障（`transient-error`，不拉黑 Key）；
/// - 其余（`2xx`、`400`、`404`、`422` 等）：与 Key 本身健康无关，回报 `ok`。
pub fn key_outcome(status: u16, retry_after_ms: Option<u64>) -> (&'static str, Option<u64>) {
    match status {
        401 | 403 => ("unauthorized", None),
        402 => ("quota-exhausted", retry_after_ms),
        429 => ("rate-limited", retry_after_ms),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}

/// 增量式 Anthropic Messages SSE 改写器（对应 Magpie `plainThinkingSse`，plugins#1607）。
///
/// `amr-link` 在 Anthropic `/v1/messages` 流式思考轮里会以 `{"type":"redacted_thinking","thinking":"","signature":"","data":"..."}`
/// 开块，随后继续往该块推送 `thinking_delta` 和 `signature_delta`，导致 Claude Code 判定为非法流并主动断开（499）。
///
/// 本改写器仅重命名同时携带 `type == "redacted_thinking"` 且 `thinking` 为字符串的 `content_block_start`
/// （将其改为 `{"type":"thinking","thinking":"","signature":""}`），保留所有后续 `thinking_delta` / `signature_delta`；
/// 真正的 Anthropic 加密 `redacted_thinking`（只有 `data` 字段，不含 `thinking`）以及其余一切事件均**逐字节原样透传**，
/// 同时完整保留 CRLF / LF 换行风格。
#[derive(Debug, Default)]
pub struct ThinkingSseRewriter {
    pending: Vec<u8>,
}

impl ThinkingSseRewriter {
    /// 新建增量改写器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一块原始上游字节，返回可立即写往下游管道的完整事件字节。
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        self.drain(&mut out);
        if self.pending.len() > MAX_SSE_EVENT_BYTES {
            out.extend_from_slice(&self.pending);
            self.pending.clear();
        }
        out
    }

    /// 流结束时刷出剩余尾部字节。
    pub fn finish(mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.drain(&mut out);
        if !self.pending.is_empty() {
            let tail = std::mem::take(&mut self.pending);
            emit_event(&tail, b"", &mut out);
        }
        out
    }

    fn drain(&mut self, out: &mut Vec<u8>) {
        loop {
            let lf = find_subslice(&self.pending, b"\n\n");
            let crlf = find_subslice(&self.pending, b"\r\n\r\n");
            let next = match (crlf, lf) {
                (Some(c), Some(l)) if c < l => Some((c, &b"\r\n\r\n"[..])),
                (Some(c), None) => Some((c, &b"\r\n\r\n"[..])),
                (_, Some(l)) => Some((l, &b"\n\n"[..])),
                (None, None) => None,
            };
            let Some((at, sep)) = next else {
                break;
            };
            let block: Vec<u8> = self.pending.drain(..at).collect();
            self.pending.drain(..sep.len());
            emit_event(&block, sep, out);
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn emit_event(block: &[u8], sep: &[u8], out: &mut Vec<u8>) {
    // 快路径：绝大多数 SSE 事件不包含 redacted_thinking，零 JSON 解析、逐字节直出
    if find_subslice(block, b"redacted_thinking").is_none()
        || find_subslice(block, b"content_block_start").is_none()
    {
        out.extend_from_slice(block);
        out.extend_from_slice(sep);
        return;
    }
    let Ok(text) = std::str::from_utf8(block) else {
        out.extend_from_slice(block);
        out.extend_from_slice(sep);
        return;
    };
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    let Some(idx) = lines.iter().position(|l| l.starts_with("data:")) else {
        out.extend_from_slice(block);
        out.extend_from_slice(sep);
        return;
    };
    let line = &lines[idx];
    let has_cr = line.ends_with('\r');
    let payload = line
        .strip_prefix("data:")
        .unwrap_or_default()
        .strip_prefix(' ')
        .unwrap_or_else(|| line.strip_prefix("data:").unwrap_or_default())
        .trim_end_matches('\r');
    let Ok(mut ev) = serde_json::from_str::<Value>(payload) else {
        out.extend_from_slice(block);
        out.extend_from_slice(sep);
        return;
    };
    let is_amr_redacted = ev.get("type").and_then(Value::as_str) == Some("content_block_start")
        && ev.pointer("/content_block/type").and_then(Value::as_str) == Some("redacted_thinking")
        && ev
            .pointer("/content_block/thinking")
            .and_then(Value::as_str)
            .is_some();
    if !is_amr_redacted {
        out.extend_from_slice(block);
        out.extend_from_slice(sep);
        return;
    }
    ev["content_block"] = json!({"type": "thinking", "thinking": "", "signature": ""});
    let serialized = serde_json::to_string(&ev).unwrap_or_default();
    lines[idx] = if has_cr {
        format!("data: {serialized}\r")
    } else {
        format!("data: {serialized}")
    };
    out.extend_from_slice(lines.join("\n").as_bytes());
    out.extend_from_slice(sep);
}
