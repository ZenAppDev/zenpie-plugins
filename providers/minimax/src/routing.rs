//! 请求路由、请求头清理、错误包解析与 KeyPool 健康判定。
//!
//! 路径白名单覆盖 MiniMax 官方兼容接口（国际站 `api.minimax.io`、国内站 `api.minimaxi.com` / `api.minimax.cn`）：
//! - OpenAI Chat Completions：`/v1/chat/completions` → `https://{host}/v1/chat/completions`
//! - OpenAI Responses：`/v1/responses` → `https://{host}/v1/responses`
//! - Anthropic Messages：`/v1/messages` → `https://{host}/anthropic/v1/messages`
//! - Anthropic Token 计数：`/v1/messages/count_tokens` → `https://{host}/anthropic/v1/messages/count_tokens`
//!
//! 按量付费 Key 与编程 / Token 套餐 Key（`sk-cp-`）共用同一组接口地址，MiniMax 按 Key 自动计费；
//! 国际站与国内站账号彼此独立，Key 不可混用。

use serde_json::Value;
use zenpie_plugins_kit::{header, header_value, without_headers};

use crate::{
    ANTHROPIC_VERSION, CHAT_PATH, COUNT_TOKENS_PATH, EMBEDDINGS_PATH, MESSAGES_PATH,
    RATE_LIMIT_RETRY_MS, RERANK_PATH, RESPONSES_PATH, STRIPPED_HEADERS, SYSTEMONE_PATH,
};

/// MiniMax `base_resp` 错误码：鉴权失败 / 缺少鉴权头。
pub const CODE_NOT_AUTHORIZED: i64 = 1004;
/// MiniMax `base_resp` 错误码：API Key 无效或与站点不匹配。
pub const CODE_INVALID_API_KEY: i64 = 2049;
/// MiniMax `base_resp` 错误码：限流（RPM / TPM）。
pub const CODE_RATE_LIMIT: i64 = 1002;
/// MiniMax `base_resp` 错误码：余额不足。
pub const CODE_INSUFFICIENT_BALANCE: i64 = 1008;
/// MiniMax `base_resp` 错误码：并发或额度超限。
pub const CODE_TOKEN_LIMIT: i64 = 1039;
/// MiniMax `base_resp` 错误码：套餐请求频率超限。
pub const CODE_PLAN_RATE_LIMIT: i64 = 2045;
/// MiniMax `base_resp` 错误码：套餐额度已用尽。
pub const CODE_USAGE_LIMIT_EXCEEDED: i64 = 2056;
/// MiniMax `base_resp` 错误码：输入内容触发安全审核。
pub const CODE_INPUT_SENSITIVE: i64 = 1026;
/// MiniMax `base_resp` 错误码：输出内容触发安全审核。
pub const CODE_OUTPUT_SENSITIVE: i64 = 1027;

/// 判断路径是否为 Anthropic 兼容接口。
pub use zenpie_plugins_kit::provider::is_anthropic_path;

/// 推理与媒体接口允许 `POST` 与 `GET`（具体路径方法合法性由路由表校验）。
pub fn is_allowed_inference_method(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 网关路径 → MiniMax 指定站点主机的上游地址。
///
/// 严格按白名单映射，拒绝片段（`#`）、未知查询参数与非推理路径，避免把 Key 发往非预期地址。
pub fn upstream_url(host: &str, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    let suffix = match gateway_path {
        CHAT_PATH => "/v1/chat/completions",
        RESPONSES_PATH => "/v1/responses",
        MESSAGES_PATH => "/anthropic/v1/messages",
        COUNT_TOKENS_PATH => "/anthropic/v1/messages/count_tokens",
        EMBEDDINGS_PATH => "/v1/embeddings",
        RERANK_PATH => "/v1/rerank",
        SYSTEMONE_PATH => "/v1/systemone",
        _ => return None,
    };
    Some(format!("https://{host}{suffix}"))
}

/// 转发给 MiniMax 上游的请求头：
/// - 仅剥离客户端自带凭据与宿主保留 / 逐跳头（[`STRIPPED_HEADERS`]）；
/// - 客户端自带的 `User-Agent` 及 `anthropic-beta`、`openai-beta`、`x-stainless-*` 等原生 Agent 头原样透传，
///   插件绝不改写或私自注入 `User-Agent`；
/// - 统一挂 `Authorization: Bearer <key>`（MiniMax OpenAI 兼容与 Anthropic 兼容端点均原生支持 Bearer，
///   且避免同时带 `x-api-key` 与 `Authorization` 引发 `1004` 冲突）；
/// - Anthropic 路径缺 `anthropic-version` 时补 `2023-06-01`。
pub fn auth_headers(client_headers: &Value, key: &str, gateway_path: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    if is_anthropic_path(gateway_path)
        && header_value(client_headers, "anthropic-version").is_none()
    {
        headers.push(header("anthropic-version", ANTHROPIC_VERSION));
    }
    headers.push(header("authorization", &format!("Bearer {key}")));
    headers
}

/// 从已解析 JSON 值提取 MiniMax `base_resp` 非零错误：`(status_code, status_msg)`。
pub fn base_resp_error_val(v: &Value) -> Option<(i64, String)> {
    let base = v.get("base_resp")?;
    let code = base.get("status_code")?.as_i64()?;
    if code == 0 {
        return None;
    }
    let msg = base
        .get("status_msg")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    Some((code, msg))
}

/// 解析 MiniMax 响应体里的 `base_resp` 非零错误：`(status_code, status_msg)`。
pub fn base_resp_error(body: &[u8]) -> Option<(i64, String)> {
    let v: Value = serde_json::from_slice(body).ok()?;
    base_resp_error_val(&v)
}

/// 从已解析 JSON 值提取 OpenAI / Anthropic 风格错误体里的 `error.type`。
pub fn error_type_val(v: &Value) -> Option<String> {
    v.get("error")?
        .get("type")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 解析 OpenAI / Anthropic 风格错误体里的 `error.type`（以及可能内嵌在消息中的 MiniMax 错误码）。
pub fn error_type(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    error_type_val(&v)
}

/// 判断错误码或类型是否代表凭据无效 / 站点不匹配。
pub fn is_auth_error(base_code: Option<i64>, err_type: Option<&str>) -> bool {
    matches!(base_code, Some(CODE_NOT_AUTHORIZED | CODE_INVALID_API_KEY))
        || matches!(
            err_type,
            Some(
                "authorized_error" | "authentication_error" | "permission_error" | "access_denied"
            )
        )
}

/// 判断错误码或类型是否明确代表余额不足或套餐额度已用尽（触发 Key 冷却与切换）。
pub fn is_quota_exhausted_error(base_code: Option<i64>, err_type: Option<&str>) -> bool {
    matches!(
        base_code,
        Some(CODE_INSUFFICIENT_BALANCE | CODE_USAGE_LIMIT_EXCEEDED)
    ) || matches!(err_type, Some("insufficient_balance_error"))
}

/// 判断错误码或类型是否代表瞬时限流（RPM / TPM / 并发频率限制）。
pub fn is_rate_limit_error(base_code: Option<i64>, err_type: Option<&str>) -> bool {
    matches!(
        base_code,
        Some(CODE_RATE_LIMIT | CODE_TOKEN_LIMIT | CODE_PLAN_RATE_LIMIT)
    ) || matches!(err_type, Some("rate_limit_error" | "rate_limit"))
}

/// 判断错误码或类型是否代表限流、余额不足或套餐额度用尽。
pub fn is_rate_or_quota_error(base_code: Option<i64>, err_type: Option<&str>) -> bool {
    is_quota_exhausted_error(base_code, err_type) || is_rate_limit_error(base_code, err_type)
}

/// 判断错误码或类型是否属于内容安全拦截（与 Key 健康无关）。
pub fn is_safety_error(base_code: Option<i64>, err_type: Option<&str>) -> bool {
    matches!(
        base_code,
        Some(CODE_INPUT_SENSITIVE | CODE_OUTPUT_SENSITIVE)
    ) || matches!(err_type, Some("safety_check_failed"))
}

/// 推理与模型列表接口状态 → KeyPool 回报 `(outcome, retry_after_ms)`。
///
/// - `401`：Key 无效或放错国际 / 国内站点，立即摘除；
/// - `402` 或确认余额/套餐耗尽（`1008` / `2056` / `insufficient_balance_error`）：
///   上报 `quota-exhausted` 冷却让池内下一把 Key 接手；
/// - 瞬态 `429` 或限流错误码（`1002` / `1039` / `2045` / `rate_limit*`）：
///   上报 `rate-limited`（宿主不拉黑 Key，由网关检查响应体或重试）；
/// - `403`：识别到鉴权错误（`1004` / `2049` / `authorized_error` / `authentication_error` /
///   `permission_error` / `access_denied`）时摘除；识别到余额/套餐耗尽或限流时按上述规则回报；
///   安全审核（`1026` / `1027` / `safety_check_failed`）或看不出原因时不误摘 Key；
/// - `5xx`：上游暂时性故障（`transient-error`，宿主不拉黑 Key）；
/// - `2xx`（仅在已读取完整 JSON 体的元数据接口检查 `base_resp`）：按 MiniMax 错误码判定；
///   推理 `call` 对 `2xx` 保持零拷贝句柄直通，不读响应体，直接报 `ok`。
pub fn key_outcome(
    status: u16,
    base_code: Option<i64>,
    err_type: Option<&str>,
    retry_after_ms: Option<u64>,
) -> (&'static str, Option<u64>) {
    match status {
        401 => ("unauthorized", None),
        402 => ("quota-exhausted", retry_after_ms),
        429 if is_quota_exhausted_error(base_code, err_type) => ("quota-exhausted", retry_after_ms),
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
        ),
        403 => {
            if is_safety_error(base_code, err_type) {
                ("ok", None)
            } else if is_auth_error(base_code, err_type) {
                ("unauthorized", None)
            } else if is_quota_exhausted_error(base_code, err_type) {
                ("quota-exhausted", retry_after_ms)
            } else if is_rate_limit_error(base_code, err_type) {
                ("rate-limited", retry_after_ms)
            } else {
                ("ok", None)
            }
        }
        500..=599 => ("transient-error", None),
        200..=299 => {
            if is_auth_error(base_code, err_type) {
                ("unauthorized", None)
            } else if is_quota_exhausted_error(base_code, err_type) {
                ("quota-exhausted", retry_after_ms)
            } else if is_rate_limit_error(base_code, err_type) {
                (
                    "rate-limited",
                    Some(retry_after_ms.unwrap_or(RATE_LIMIT_RETRY_MS)),
                )
            } else {
                ("ok", None)
            }
        }
        _ => ("ok", None),
    }
}
