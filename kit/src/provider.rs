//! 多模型供应商插件共用的纯函数：路径判定、鉴权请求头组装、KeyPool 回报、
//! 模型白名单解析、目录字段归一化与 API Key 鉴权描述符构造。

use serde_json::Value;
use zenpie_plugin::PluginError;

use crate::{STRIPPED_HEADERS, header, header_value, without_headers};

/// 网关 Anthropic Messages 对话入口。
pub const MESSAGES_PATH: &str = "/v1/messages";
/// 网关 Anthropic Token 计数入口。
pub const COUNT_TOKENS_PATH: &str = "/v1/messages/count_tokens";
/// 默认上游 `anthropic-version` 请求头。
pub const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";

/// 推理接口是否仅允许 `POST`。
pub fn is_post_only(method: &str) -> bool {
    method.eq_ignore_ascii_case("POST")
}

/// 判断给定 HTTP 方法是否允许访问指定网关路径。
///
/// - `/v1/videos/*`（状态轮询与视频流下载）仅允许 `GET`；
/// - `/v1/images/generations`、`/v1/images/edits`、`/v1/videos` 仅允许 `POST`；
/// - 其余路径允许 `POST` 或 `GET`。
pub fn is_allowed_inference_method(method: &str, gateway_path: &str) -> bool {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path.starts_with("/v1/videos/") {
        return method.eq_ignore_ascii_case("GET");
    }
    if matches!(
        path,
        "/v1/images/generations" | "/v1/images/edits" | "/v1/videos"
    ) {
        return method.eq_ignore_ascii_case("POST");
    }
    method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("GET")
}

/// 判断网关路径是否属于 Anthropic 兼容接口（`/v1/messages` 或 `/v1/messages/count_tokens`）。
pub fn is_anthropic_path(gateway_path: &str) -> bool {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    matches!(path, MESSAGES_PATH | COUNT_TOKENS_PATH)
}

/// 判断路径是否为 Google Gemini 原生协议入口。
pub fn is_gemini_native_path(path: &str) -> bool {
    path == "/v1beta/models"
        || path.starts_with("/v1beta/models?")
        || path.starts_with("/v1beta/models/")
        || path.starts_with("/v1/models/")
        || path.starts_with("/v1beta/publishers/")
        || path.starts_with("/v1/publishers/")
}

/// 取 Gemini 原生根地址（剥离尾部 `/` 以及 `/v1beta/openai`、`/v1beta` 或 `/v1`）。
pub fn gemini_api_root(base_url: &str) -> &str {
    let trimmed = base_url.trim().trim_end_matches('/');
    trimmed
        .strip_suffix("/v1beta/openai")
        .or_else(|| trimmed.strip_suffix("/v1beta"))
        .or_else(|| trimmed.strip_suffix("/v1"))
        .unwrap_or(trimmed)
}

/// 检查 URL 是否指向本机回环地址（`localhost`、`127.0.0.1` 或 `::1`），供自定义接口展示 SSRF 告警。
pub fn is_loopback_url(url: &str) -> bool {
    let host = crate::catalog::url_host_lower(url);
    host == "localhost" || host == "127.0.0.1" || host == "::1"
}

/// 校验并规范化 `http://` / `https://` 基础地址，去掉尾部斜杠。
pub fn normalize_http_base_url(raw: &str, label: &str) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(PluginError::invalid_input(format!(
            "{label} 必须以 http:// 或 https:// 开头"
        )));
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(PluginError::invalid_input(format!(
            "{label} 包含非法空白或控制字符"
        )));
    }
    if crate::catalog::url_host_lower(trimmed).is_empty() {
        return Err(PluginError::invalid_input(format!(
            "{label} 缺少有效主机地址"
        )));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// 组装 Bearer 鉴权转发头：剥离客户端凭据与逐跳头（保留 `User-Agent` 等业务头）并写入 `Authorization: Bearer <key>`。
pub fn bearer_auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("authorization", &format!("Bearer {api_key}")));
    headers
}

/// 组装 Anthropic 鉴权转发头：剥离客户端凭据与逐跳头，写入 `x-api-key` 并在缺失时补全 `anthropic-version`。
pub fn anthropic_auth_headers(
    client_headers: &Value,
    api_key: &str,
    anthropic_version: &str,
) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("x-api-key", api_key));
    if header_value(client_headers, "anthropic-version").is_none() {
        headers.push(header("anthropic-version", anthropic_version));
    }
    headers
}

/// 组装 Google Gemini 原生协议鉴权转发头：剥离客户端凭据与逐跳头并写入 `x-goog-api-key`。
pub fn gemini_native_auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("x-goog-api-key", api_key));
    headers
}

/// 按网关路径组装双协议转发头：Anthropic 路径写 `x-api-key` + 默认 `anthropic-version`，其余写 `Bearer`。
pub fn auth_headers_for_path(
    client_headers: &Value,
    api_key: &str,
    gateway_path: &str,
    anthropic_version: &str,
) -> Vec<Value> {
    if is_anthropic_path(gateway_path) {
        anthropic_auth_headers(client_headers, api_key, anthropic_version)
    } else {
        bearer_auth_headers(client_headers, api_key)
    }
}

/// 上游状态码 → KeyPool 回报 `(outcome, retry_after_ms)`，在 429 缺少 `Retry-After` 时使用给定默认退避毫秒数。
pub fn key_outcome_with_default_retry(
    status: u16,
    retry_after_ms: Option<u64>,
    default_429_ms: u64,
) -> (&'static str, Option<u64>) {
    match status {
        401 | 403 => ("unauthorized", None),
        402 => ("quota-exhausted", retry_after_ms),
        429 => (
            "rate-limited",
            Some(retry_after_ms.unwrap_or(default_429_ms)),
        ),
        500..=599 => ("transient-error", None),
        _ => ("ok", None),
    }
}

/// 读取对象中指定键的非空裁剪字符串。
pub fn non_empty_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 读取正整数 `u64` 字段，缺失或 `0` 时返回 `fallback`。
pub fn positive_u64(value: Option<&Value>, fallback: u64) -> u64 {
    value
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(fallback)
}

/// 校验非空且仅含可见 ASCII 字符的模型 ID。
pub fn is_valid_model_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic())
}

/// 归一化模型 `reasoning_efforts` 列表（小写去重并忽略空白项）。
pub fn normalize_efforts(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let norm = raw.trim().to_ascii_lowercase();
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

/// 将静态 `supported_apis` 切片映射为插件目录规范对话协议列表。
pub fn protocols_for_apis(apis: &[&str]) -> Vec<&'static str> {
    let mut out = Vec::new();
    if apis.contains(&"chat.completions") {
        out.push("openai");
    }
    if apis.contains(&"responses") {
        out.push("openai_responses");
    }
    if apis.contains(&"messages") {
        out.push("anthropic");
    }
    out
}

/// 宽容解析设置里的 `models` 白名单数组（非数组或空数组返回 `None`，表示不过滤）。
pub fn parse_simple_allowlist(settings_val: &Value) -> Option<Vec<String>> {
    let arr = settings_val.get("models").and_then(Value::as_array)?;
    let list: Vec<String> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}
