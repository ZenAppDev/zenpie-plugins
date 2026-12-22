//! 请求路由、请求头清理、错误包解析与 KeyPool 健康判定。
//!
//! 路径白名单与凭据剥离策略（按 ZenMux 上游网关规范）：
//! - OpenAI Chat Completions：`/v1/chat/completions` → `https://zenmux.ai/api/v1/chat/completions`
//! - OpenAI Responses：`/v1/responses` → `https://zenmux.ai/api/v1/responses`
//! - Anthropic Messages：`/v1/messages` → `https://zenmux.ai/api/anthropic/v1/messages`
//! - Google Gemini / Vertex AI：
//!   `/v1beta/models/{publisher}/{name}:{generateContent|streamGenerateContent}`（亦接受 `/v1/models/...`
//!   及 `/v1/publishers/{publisher}/models/{name}:{action}`，支持 `%2F` 编码斜杠）
//!   → `https://zenmux.ai/api/vertex-ai/v1/publishers/{publisher}/models/{name}:{action}`
//!   （`streamGenerateContent` 带 `alt=sse` 时原样保留 `?alt=sse`；`key=` 等其它查询参数一律剥离）。

use serde_json::Value;
use zenpie_plugins_kit::{header, header_value, without_headers};

use crate::media::{direct_media_upstream_url_for, parse_media_route};
use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, PRIMARY_DOMAIN,
    RATE_LIMIT_RETRY_MS, RERANK_PATH, RESPONSES_PATH, STRIPPED_HEADERS, SYSTEMONE_PATH,
    anthropic_base_for, api_base_for, gemini_base_for,
};

use crate::slug::ModelSpec;

fn valid_model_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn split_publisher_and_model_with_slug(raw: &str) -> Option<(String, String)> {
    let spec = ModelSpec::parse(raw).ok()?;
    let (publisher, base_name) = spec.base_id.split_once('/')?;
    if !valid_model_segment(publisher) || !valid_model_segment(base_name) {
        return None;
    }
    let name = match spec.provider_slug {
        Some(slug) => format!("{base_name}:{slug}"),
        None => base_name.to_string(),
    };
    Some((publisher.to_string(), name))
}

fn parse_gemini_model_action(rest: &str) -> Option<(String, String, &'static str)> {
    let (raw_model, raw_action) = rest.rsplit_once(':')?;
    let action = match raw_action {
        "generateContent" => "generateContent",
        "streamGenerateContent" => "streamGenerateContent",
        _ => return None,
    };
    let decoded = raw_model.replace("%2F", "/").replace("%2f", "/");
    let (publisher, name) = split_publisher_and_model_with_slug(&decoded)?;
    Some((publisher, name, action))
}

fn parse_vertex_publisher_path(rest: &str) -> Option<(String, String, &'static str)> {
    let (publisher, after_pub) = rest.split_once("/models/")?;
    let (name_raw, raw_action) = after_pub.rsplit_once(':')?;
    let action = match raw_action {
        "generateContent" => "generateContent",
        "streamGenerateContent" => "streamGenerateContent",
        _ => return None,
    };
    let combined = format!("{publisher}/{name_raw}");
    let (pub_ok, name_ok) = split_publisher_and_model_with_slug(&combined)?;
    Some((pub_ok, name_ok, action))
}

/// 查询串里是否显式请求了 `alt=sse`（其它查询参数如 `key=` 一律丢弃，防止客户端凭据泄露）。
fn has_alt_sse(query: Option<&str>) -> bool {
    query.is_some_and(|q| {
        q.split('&')
            .any(|pair| pair.split_once('=') == Some(("alt", "sse")))
    })
}

/// 网关路径（含可选查询串）→ 指定 ZenMux 域名的上游地址。
///
/// 严格按白名单映射，拒绝未知路径、片段（`#`）、路径穿越与无 publisher 前缀的模型名，
/// 确保推理 Key 绝不会被发往非预期端点。
pub fn upstream_url_for(host: &str, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') {
        return None;
    }
    let (path, query) = match gateway_path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (gateway_path, None),
    };
    let api_base = api_base_for(host);
    let anthropic_base = anthropic_base_for(host);
    match path {
        CHAT_PATH if query.is_none() => return Some(format!("{api_base}/chat/completions")),
        RESPONSES_PATH if query.is_none() => return Some(format!("{api_base}/responses")),
        MESSAGES_PATH if query.is_none() => return Some(format!("{anthropic_base}/messages")),
        EMBEDDINGS_PATH if query.is_none() => return Some(format!("{api_base}/embeddings")),
        RERANK_PATH if query.is_none() => return Some(format!("{api_base}/rerank")),
        SYSTEMONE_PATH if query.is_none() => return Some(format!("{api_base}/systemone")),
        _ => {}
    }
    if query.is_none()
        && let Some(route) =
            parse_media_route("POST", path).or_else(|| parse_media_route("GET", path))
    {
        return Some(direct_media_upstream_url_for(host, &route));
    }

    let parsed = if let Some(rest) = path.strip_prefix("/v1beta/models/") {
        parse_gemini_model_action(rest)
    } else if let Some(rest) = path.strip_prefix("/v1/models/") {
        parse_gemini_model_action(rest)
    } else if let Some(rest) = path.strip_prefix("/v1/publishers/") {
        parse_vertex_publisher_path(rest)
    } else {
        None
    };

    let (publisher, name, action) = parsed?;
    let gemini_base = gemini_base_for(host);
    let mut url = format!("{gemini_base}/publishers/{publisher}/models/{name}:{action}");
    if action == "streamGenerateContent" && has_alt_sse(query) {
        url.push_str("?alt=sse");
    }
    Some(url)
}

/// 网关路径（含可选查询串）→ 默认主域名（`zenmux.ai`）ZenMux 上游地址。
pub fn upstream_url(gateway_path: &str) -> Option<String> {
    upstream_url_for(PRIMARY_DOMAIN, gateway_path)
}

/// 推理与媒体接口允许 `POST` 与 `GET`（`GET` 仅放行 `/v1/videos/{id}` 与 `/v1/videos/{id}/content`）。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 转发给上游的请求头：去掉客户端自带凭据与宿主保留头，再挂上 ZenMux 的 Bearer Key。
///
/// Messages 请求缺 `anthropic-version` 时补上；Gemini/Vertex 请求同样使用 `Authorization: Bearer`
/// 并剥离 `x-goog-api-key`；网关 Key 绝不会透传上游。
pub fn auth_headers(client_headers: &Value, key: &str, gateway_path: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    let path_only = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path_only == MESSAGES_PATH && header_value(client_headers, "anthropic-version").is_none() {
        headers.push(header("anthropic-version", ANTHROPIC_VERSION));
    }
    headers.push(header("authorization", &format!("Bearer {key}")));
    headers
}

/// 上游错误体里的 `error.type`；支持对象信封或 Vertex 单元素数组信封，非 JSON 或缺字段时为 `None`。
pub fn error_type(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let root = match &v {
        Value::Array(items) => items.first()?,
        other => other,
    };
    root.get("error")?.get("type")?.as_str().map(str::to_string)
}

/// ZenMux 推理与模型接口状态 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// 按 ZenMux 错误码表：
/// - `429 rate_limit`：瞬时限流，上报 `rate-limited` + `Retry-After`（缺省 [`RATE_LIMIT_RETRY_MS`]），
///   宿主仅记录指标，不拉黑 Key（若响应体确认为额度耗尽则由网关触发冷却）；
/// - `402`（`quote_exceeded` 订阅额度用完、`reject_no_credit` / `insufficient_credit` 余额不足）：
///   上报 `quota-exhausted` 进入冷却让池里下一把 Key 接手，退避交给宿主；
/// - `403 access_denied`：Key 无效或被吊销，立即摘除。同为 `403` 的 `safety_check_failed` 只是内容被
///   安全策略拦截，与 Key 无关，所以必须看 `error.type`；看不出类型时不惩罚 Key（宁可多试一次，也不误摘）；
/// - `401` 凭证失效、`5xx` 暂时性错误（`transient-error`，不拉黑 Key）；
/// - 其余（`400`、`404 model_not_available`、`422`）是请求本身的问题，Key 照常视为健康。
pub fn key_outcome(
    status: u16,
    error_type: Option<&str>,
    retry_after_ms: Option<u64>,
) -> (&'static str, Option<u64>) {
    match status {
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
        ),
        402 => ("quota-exhausted", retry_after_ms),
        401 => ("unauthorized", None),
        403 if error_type == Some("access_denied") => ("unauthorized", None),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}

/// ZenMux 管理接口（`/api/v1/management/*`）状态 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// 管理接口没有内容安全审查（`safety_check_failed`），且错误信封为 `{success: false, message}`
/// 而非 `{error: {type}}`：
/// - `401` / `403`：管理 Key 无效或无权访问，立即摘除；
/// - `422`：管理接口限流，保留 `Retry-After`（仅记录指标，不拉黑管理 Key）；
/// - `429`：限流，保留 `Retry-After`（缺省 [`RATE_LIMIT_RETRY_MS`]）；
/// - `5xx`：上游暂时性故障。
pub fn management_key_outcome(
    status: u16,
    retry_after_ms: Option<u64>,
) -> (&'static str, Option<u64>) {
    match status {
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
        ),
        422 => ("rate-limited", retry_after_ms),
        401 | 403 => ("unauthorized", None),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}
