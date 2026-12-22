//! GLM 推理路由、请求头清理（严格保留客户端原生 `User-Agent`）、
//! 智谱/Z.ai HTTP 200 拒绝信封解包（`zhipu_envelope.go`）与 KeyPool 健康判定。

use serde_json::{Value, json};
use zenpie_plugins_kit::{header, header_value, without_headers};

use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, ProviderSpec,
    RATE_LIMIT_RETRY_MS, RERANK_PATH, RESPONSES_PATH, STRIPPED_HEADERS, SYSTEMONE_PATH,
};

/// 网关路径 → GLM / Z.ai 上游完整地址。
///
/// - Coding Plan：
///   - `/v1/chat/completions` → `https://{api_host}/api/coding/paas/v4/chat/completions`
///   - `/v1/responses` → `https://{api_host}/api/v1/responses`
///   - `/v1/messages` → `https://{api_host}/api/anthropic/v1/messages`
/// - Pay As You Go：
///   - `/v1/chat/completions` → `https://{api_host}/api/paas/v4/chat/completions`
///   - `/v1/messages` → `https://{api_host}/api/anthropic/v1/messages`
///   - `/v1/responses` 不支持（PAYG 仅提供 Chat Completions 与 Anthropic Messages）
pub fn upstream_url(spec: &ProviderSpec, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('?') || gateway_path.contains('#') {
        return None;
    }
    match gateway_path {
        CHAT_PATH => Some(format!("{}/chat/completions", spec.openai_base())),
        RESPONSES_PATH => spec
            .responses_base()
            .map(|base| format!("{base}/responses")),
        MESSAGES_PATH => Some(format!("{}/v1/messages", spec.anthropic_base())),
        EMBEDDINGS_PATH => Some(format!("{}/embeddings", spec.openai_base())),
        RERANK_PATH => Some(format!("{}/rerank", spec.openai_base())),
        SYSTEMONE_PATH => Some(format!("{}/systemone", spec.openai_base())),
        _ => None,
    }
}

/// 推理请求仅允许 `POST`。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST")
}

/// 构造转发给上游的请求头：
/// - 仅剥离客户端凭据头与宿主保留/逐跳头；
/// - 原样保留客户端 `User-Agent` 及 `anthropic-beta`、`openai-beta`、`x-stainless-*` 等原生 Agent 头，
///   从不改写或私自注入 `User-Agent`；
/// - OpenAI 接口挂 `Authorization: Bearer <key>`；
/// - Anthropic `/v1/messages` 接口同时挂 `x-api-key` 与 `Authorization: Bearer`（兼容智谱与 Z.ai），
///   缺 `anthropic-version` 时补 `2023-06-01`。
pub fn auth_headers(client_headers: &Value, key: &str, gateway_path: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    if gateway_path == MESSAGES_PATH {
        if header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", ANTHROPIC_VERSION));
        }
        headers.push(header("x-api-key", key));
    }
    headers.push(header("authorization", &format!("Bearer {key}")));
    headers
}

/// 智谱/Z.ai 业务拒绝信封（`{"code": 1000, "msg": "...", "success": false}`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZhipuEnvelope {
    /// 业务错误码（如 `1000`、`1113`、`1302`）；缺失时为 `0`。
    pub code: i64,
    /// 错误说明。
    pub msg: String,
}

/// 解析智谱/Z.ai 在 HTTP 200 响应体中返回的业务拒绝信封。
pub fn parse_zhipu_envelope(body: &[u8]) -> Option<ZhipuEnvelope> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let obj = v.as_object()?;
    if obj.get("success") != Some(&Value::Bool(false)) {
        return None;
    }
    let code = match obj.get("code") {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    };
    let msg = obj
        .get("msg")
        .or_else(|| obj.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if code == 0 && msg.is_empty() {
        return None;
    }
    Some(ZhipuEnvelope { code, msg })
}

pub fn known_zhipu_code_status(code: i64) -> Option<u16> {
    match code {
        1000..=1005 => Some(401),
        1113 | 1302..=1399 => Some(429),
        1220 => Some(403),
        1210..=1229 | 1261 | 1301 => Some(400),
        _ => None,
    }
}

pub fn zhipu_code_status(code: i64) -> u16 {
    known_zhipu_code_status(code).unwrap_or(502)
}

pub fn map_biz_http_status(http_status: u16, biz_code: Option<i64>) -> u16 {
    if let Some(code) = biz_code {
        if let Some(mapped) = known_zhipu_code_status(code) {
            return mapped;
        }
        if http_status < 400 {
            return 502;
        }
    }
    http_status
}

/// 智谱业务错误码是否表示 Key 本身无效/过期（`1000..=1005`）。
pub fn is_zhipu_key_refused(code: i64) -> bool {
    (1000..=1005).contains(&code)
}

/// 把智谱拒绝信封转为标准 OpenAI 风格的错误体 JSON。
pub fn zhipu_error_body(env: &ZhipuEnvelope) -> Vec<u8> {
    let msg = if env.msg.is_empty() {
        "request failed"
    } else {
        env.msg.as_str()
    };
    let mut err = serde_json::Map::new();
    err.insert("message".into(), json!(msg));
    if env.code != 0 {
        err.insert("code".into(), json!(env.code.to_string()));
    }
    serde_json::to_vec(&json!({ "error": Value::Object(err) })).unwrap_or_default()
}

pub fn extract_error_code_from_value(v: &Value) -> Option<i64> {
    let parse = |val: Option<&Value>| -> Option<i64> {
        match val? {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    };
    parse(v.pointer("/error/code"))
        .or_else(|| parse(v.pointer("/error/type")))
        .or_else(|| parse(v.get("code")))
}

pub fn extract_error_code(body: &[u8]) -> Option<i64> {
    let v: Value = serde_json::from_slice(body).ok()?;
    extract_error_code_from_value(&v)
}

/// 响应头是否满足智谱 HTTP 200 JSON 信封检查条件（非 SSE 且未压缩的 JSON 响应）。
pub fn should_inspect_responses_200(headers: &Value) -> bool {
    let ct = header_value(headers, "content-type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !ct.contains("json") || ct.contains("event-stream") {
        return false;
    }
    header_value(headers, "content-encoding").is_none_or(|v| v.trim().is_empty())
}

/// 上游 HTTP 状态与可选业务错误码 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// - `401` / `403` / `1000..=1005` / `1220`：凭据无效，立即摘除（`unauthorized`）；
/// - `402` 或 `1113`（余额或资源包不足）：明确配额/余额耗尽，上报 `quota-exhausted` 触发冷却与切 Key；
/// - `429` / `1302..=1399`（瞬时限流）：上报 `rate-limited`（宿主仅记录指标，不拉黑 Key）；
/// - `5xx`：上游暂时性故障（`transient-error`，宿主不拉黑 Key）；
/// - 其余 `2xx` / `4xx`（`400`、`404` 等请求本身问题）：Key 保持健康（`ok`）。
pub fn key_outcome(
    status: u16,
    business_code: Option<i64>,
    retry_after_ms: Option<u64>,
) -> (&'static str, Option<u64>) {
    if let Some(code) = business_code {
        if is_zhipu_key_refused(code) || code == 1220 {
            return ("unauthorized", None);
        }
        if code == 1113 {
            return ("quota-exhausted", retry_after_ms);
        }
        if (1302..=1399).contains(&code) {
            return (
                "rate-limited",
                Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
            );
        }
    }
    match status {
        401 | 403 => ("unauthorized", None),
        402 => ("quota-exhausted", retry_after_ms),
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
        ),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}
