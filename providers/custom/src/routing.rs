//! 自定义模型接口的 URL 智能拼接、协议鉴权头组装与模型目录解析。

use serde_json::Value;
use zenpie_plugin::PluginError;
use zenpie_plugins_kit::{
    STRIPPED_HEADERS,
    catalog::{parse_gemini_native_models, parse_openai_compatible_models, url_host_lower},
    header, header_value, join_url,
    provider::{
        DEFAULT_ANTHROPIC_VERSION, gemini_api_root, is_anthropic_path, is_gemini_native_path,
        is_safe_gateway_path, is_valid_gemini_gateway_path,
    },
    without_headers,
};

use crate::config::{AuthMode, CustomInstance};

/// 从路径剥离前导 `/v1`（仅匹配 `/v1`、`/v1/...` 或 `/v1?...`，避免误伤 `/v1beta` 等前缀）。
fn strip_leading_v1(path: &str) -> Option<&str> {
    if path == "/v1" {
        Some("")
    } else if let Some(rest) = path.strip_prefix("/v1/") {
        Some(rest)
    } else {
        path.strip_prefix("/v1?").map(|_| &path[3..])
    }
}

/// 判断路径是否明确属于 OpenAI Chat / Responses 端点（用于多协议中转的 `auto` 鉴权消歧）。
fn is_openai_endpoint_path(path: &str) -> bool {
    let bare = path.split('?').next().unwrap_or(path);
    matches!(
        bare,
        "/v1/chat/completions"
            | "/v1/responses"
            | "/v1/embeddings"
            | "/v1/images/generations"
            | "/v1/images/edits"
            | "/v1/videos"
    ) || bare.starts_with("/v1/videos/")
}

impl CustomInstance {
    /// 计算网关路径对应的上游完整 URL：
    /// - Gemini 原生路径（`/v1beta/models/...` 等）：剥离 `base_url` 尾部 `/v1beta/openai`、`/v1beta`、`/v1` 后直拼；
    /// - `base_url` 以 `/v1beta/openai` 结尾且路径为 `/v1/...`：剥离路径前导 `/v1` 后拼接；
    /// - 通用路径若 `base_url` 已以 `/v1` 结尾且路径以 `/v1/` 开头：自动防 `/v1/v1` 重复拼接。
    pub fn upstream_url(&self, path: &str) -> Option<String> {
        if !is_safe_gateway_path(path) {
            return None;
        }
        let trimmed = self.base_url.trim_end_matches('/');
        if is_gemini_native_path(path) {
            if !is_valid_gemini_gateway_path(path) {
                return None;
            }
            let root = gemini_api_root(trimmed);
            return Some(join_url(root, path));
        }
        if trimmed.ends_with("/v1beta/openai") {
            return Some(match strip_leading_v1(path) {
                Some("") => trimmed.to_string(),
                Some(rest) if rest.starts_with('?') => format!("{trimmed}{rest}"),
                Some(rest) => join_url(trimmed, rest),
                None => join_url(trimmed, path),
            });
        }
        if trimmed.ends_with("/v1")
            && let Some(rest) = strip_leading_v1(path)
        {
            return Some(if rest.is_empty() {
                trimmed.to_string()
            } else if rest.starts_with('?') {
                format!("{trimmed}{rest}")
            } else {
                join_url(trimmed, rest)
            });
        }
        Some(join_url(trimmed, path))
    }

    pub fn gemini_media_auth_header(&self, secret: Option<&str>) -> Option<(&'static str, String)> {
        let key = secret.map(str::trim).filter(|s| !s.is_empty())?;
        match self.auth_mode {
            AuthMode::None => None,
            AuthMode::Bearer => Some(("authorization", format!("Bearer {key}"))),
            AuthMode::XApiKey => Some(("x-api-key", key.to_string())),
            AuthMode::XGoogApiKey | AuthMode::Auto => Some(("x-goog-api-key", key.to_string())),
        }
    }

    /// 供 `provider.models` 调用的上游模型列表路径：
    /// - `kind == "gemini"` 且基址不以 `/v1beta/openai` 结尾时走 `/v1beta/models`；
    /// - 其余走 `/v1/models`（由 [`Self::upstream_url`] 自动避免 `/v1/v1/models`）。
    pub fn models_request_path(&self) -> &'static str {
        if self.kind == "gemini"
            && !self
                .base_url
                .trim_end_matches('/')
                .ends_with("/v1beta/openai")
        {
            "/v1beta/models"
        } else {
            "/v1/models"
        }
    }

    /// 按网关路径与 `auth_mode` 组装上游转发头。
    ///
    /// - 始终剥离 [`STRIPPED_HEADERS`] 中的客户端凭据与逐跳头，原样透传 `User-Agent` 等业务头；
    /// - `secret` 为 `None` 或 `auth_mode == AuthMode::None` 时以零认证方式直连局域网服务；
    /// - 命中 Anthropic 路径或主协议为 `anthropic`（且非明确 OpenAI 端点）时，若缺失 `anthropic-version` 则补齐默认版本。
    pub fn auth_headers_for_path(
        &self,
        client_headers: &Value,
        secret: Option<&str>,
        path: &str,
    ) -> Vec<Value> {
        let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
        let gemini_native = is_gemini_native_path(path);
        let anthropic_ctx = is_anthropic_path(path)
            || (self.kind == "anthropic" && !is_openai_endpoint_path(path) && !gemini_native);

        if anthropic_ctx && header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", DEFAULT_ANTHROPIC_VERSION));
        }

        let Some(key) = secret.map(str::trim).filter(|s| !s.is_empty()) else {
            return headers;
        };

        match self.auth_mode {
            AuthMode::None => {}
            AuthMode::Bearer => {
                headers.push(header("authorization", &format!("Bearer {key}")));
            }
            AuthMode::XApiKey => {
                headers.push(header("x-api-key", key));
            }
            AuthMode::XGoogApiKey => {
                headers.push(header("x-goog-api-key", key));
            }
            AuthMode::Auto => {
                if gemini_native {
                    headers.push(header("x-goog-api-key", key));
                } else if anthropic_ctx {
                    headers.push(header("x-api-key", key));
                } else {
                    headers.push(header("authorization", &format!("Bearer {key}")));
                }
            }
        }
        headers
    }

    /// 解析上游模型目录响应（自动识别 Gemini 原生 `models[]` 与 OpenAI 兼容 `data[]`/数组）。
    pub fn parse_models_response(&self, body: &Value) -> Result<Vec<Value>, PluginError> {
        let default_protocols: Vec<&str> = self.protocols.iter().map(String::as_str).collect();
        let host = url_host_lower(&self.base_url);
        let allowlist = self.models.as_deref();
        if body.get("models").and_then(Value::as_array).is_some()
            && body.get("data").and_then(Value::as_array).is_none()
        {
            parse_gemini_native_models(body, &default_protocols, &host, allowlist)
        } else {
            parse_openai_compatible_models(
                body,
                &default_protocols,
                &host,
                self.kind == "gemini",
                allowlist,
            )
        }
    }
}
