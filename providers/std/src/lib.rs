//! `provider-std`：标准协议模型供应商（`provider` 多例槽位）。
//!
//! 设置（模块 `default`）`instances` 中每个键是一个 provider id；未配置时内置 `openai` / `anthropic` / `gemini`：
//!
//! ```json
//! {"instances": {
//!   "openai":   {"kind": "openai",    "base_url": "https://api.openai.com"},
//!   "deepseek": {"kind": "openai",    "base_url": "https://api.deepseek.com"},
//!   "claude":   {"kind": "anthropic", "base_url": "https://api.anthropic.com"},
//!   "gemini":   {"kind": "gemini",    "base_url": "https://generativelanguage.googleapis.com/v1beta/openai"}
//! }}
//! ```
//!
//! `gemini` 同时支持两类上游入口：
//! - Gemini 原生协议（网关路径 `/v1beta/models/{model}:generateContent` / `:streamGenerateContent`）：
//!   发往 `{root}/v1beta/models/{model}:{action}[?query]` 并附带 `x-goog-api-key`；
//! - OpenAI 兼容协议（`/v1/chat/completions` 等）：继续走 `.../v1beta/openai/...` + `Authorization: Bearer`。
//!
//! `call` 从宿主 KeyPool（`cred.pool`，缺省为 provider id）领 Key，仅替换鉴权与逐跳头（原生 Agent 的
//! `User-Agent` 及自定义头一律原样透传），**请求体与响应体句柄原样直通**（字节不进 Wasm 内存），并按上游状态码回报 KeyPool：
//! `429` 冷却（遵循 `Retry-After`）、`401/403` 摘除、`5xx` 指数退避。跨源回退由网关负责。
//! 自定义 `base_url` 的主机需要用户在宿主界面授权（`granted-hosts`）。

mod catalog;
pub mod media;
mod ui;
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use serde_json::Value;
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, join_url, without_headers};

pub use catalog::parse_models_response;
pub use media::{
    MediaRoute, build_gemini_image_request, build_gemini_veo_create_request, gemini_api_root,
    gemini_veo_operation_url, gemini_video_download_url, is_allowed_inference_method,
    parse_media_route, translate_gemini_image_response, translate_gemini_veo_create_response,
    translate_gemini_veo_status_response,
};
pub use ui::describe;

/// 不透传给上游的请求头：客户端自带凭据与宿主保留头（其余如 `User-Agent` 一律原样保留）。
/// 不转发给上游的客户端凭据头与宿主保留 / 逐跳头（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 判断路径是否为 Gemini 原生协议入口。
pub fn is_gemini_native_path(path: &str) -> bool {
    path == "/v1beta/models"
        || path.starts_with("/v1beta/models?")
        || path.starts_with("/v1beta/models/")
        || path.starts_with("/v1/models/")
        || path.starts_with("/v1beta/publishers/")
        || path.starts_with("/v1/publishers/")
}

/// 一个已解析的供应商实例。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    /// id。
    pub id: String,
    /// `openai` / `anthropic` / `gemini`。
    pub kind: String,
    /// 基础地址。
    pub base_url: String,
}

impl Instance {
    /// 支持的全部对外协议（路由按它过滤候选）。
    pub fn protocols(&self) -> &'static [&'static str] {
        match self.kind.as_str() {
            "anthropic" => &["anthropic"],
            "gemini" => &["gemini", "openai"],
            _ => &["openai"],
        }
    }

    /// 主对外协议。
    pub fn protocol(&self) -> &'static str {
        self.protocols()[0]
    }

    /// 网关路径对应的上游地址：
    /// - `gemini` 接到 `/v1beta/models/...`（原生协议）时，去掉 `base_url` 尾部可能带的 `/v1beta/openai` 后直拼；
    /// - `gemini` 接到 `/v1/...`（OpenAI 兼容）且 `base_url` 指向 `/v1beta/openai` 时，去掉 `/v1` 前缀。
    pub fn upstream_url(&self, path: &str) -> String {
        if self.kind == "gemini" {
            let trimmed = self.base_url.trim_end_matches('/');
            if is_gemini_native_path(path) {
                let root = trimmed
                    .strip_suffix("/v1beta/openai")
                    .or_else(|| trimmed.strip_suffix("/v1beta"))
                    .or_else(|| trimmed.strip_suffix("/v1"))
                    .unwrap_or(trimmed);
                return join_url(root, path);
            }
            if trimmed.ends_with("/v1beta/openai") {
                return join_url(trimmed, path.strip_prefix("/v1").unwrap_or(path));
            }
        }
        join_url(&self.base_url, path)
    }

    /// 按网关路径组装鉴权与协议头（清掉客户端凭据与保留头，原样保留 `User-Agent` 等原生 Agent 头）。
    pub fn auth_headers_for_path(
        &self,
        client_headers: &Value,
        secret: &str,
        path: &str,
    ) -> Vec<Value> {
        let mut h = without_headers(client_headers, STRIPPED_HEADERS);
        match (self.kind.as_str(), is_gemini_native_path(path)) {
            ("anthropic", _) => {
                h.push(header("x-api-key", secret));
                if zenpie_plugins_kit::header_value(client_headers, "anthropic-version").is_none() {
                    h.push(header("anthropic-version", "2023-06-01"));
                }
            }
            ("gemini", true) => {
                h.push(header("x-goog-api-key", secret));
            }
            _ => h.push(header("authorization", &format!("Bearer {secret}"))),
        }
        h
    }

    /// 鉴权与协议头（兼容 OpenAI / Anthropic 默认路径）。
    pub fn auth_headers(&self, client_headers: &Value, secret: &str) -> Vec<Value> {
        self.auth_headers_for_path(client_headers, secret, "")
    }

    /// 供 `provider.models` 调用的上游模型列表入口及对应鉴权路径。
    ///
    /// - `gemini` 使用 OpenAI 兼容基址（`.../v1beta/openai`）时走 `/v1/models`（映射到 `.../v1beta/openai/models` + Bearer）；
    /// - `gemini` 使用原生基址（如 `https://generativelanguage.googleapis.com`）时走 `/v1beta/models` + `x-goog-api-key`；
    /// - `openai` / `anthropic` 等标准供应商走 `/v1/models`。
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
}

fn builtin(id: &str) -> Option<Instance> {
    let (kind, base) = match id {
        "openai" => ("openai", "https://api.openai.com"),
        "anthropic" => ("anthropic", "https://api.anthropic.com"),
        "gemini" => (
            "gemini",
            "https://generativelanguage.googleapis.com/v1beta/openai",
        ),
        _ => return None,
    };
    Some(Instance {
        id: id.into(),
        kind: kind.into(),
        base_url: base.into(),
    })
}

/// 列出实例（纯函数）。
pub fn instances(settings: &Value) -> Vec<Instance> {
    match settings.get("instances").and_then(Value::as_object) {
        Some(map) if !map.is_empty() => map
            .iter()
            .map(|(id, v)| {
                let kind = v
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("openai")
                    .to_string();
                let base_url = v
                    .get("base_url")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| builtin(&kind).map(|b| b.base_url))
                    .unwrap_or_default();
                Instance {
                    id: id.clone(),
                    kind,
                    base_url,
                }
            })
            .collect(),
        _ => ["openai", "anthropic", "gemini"]
            .iter()
            .filter_map(|id| builtin(id))
            .collect(),
    }
}

/// 按 id 查实例（纯函数）。
pub fn instance(settings: &Value, id: &str) -> Result<Instance, PluginError> {
    instances(settings)
        .into_iter()
        .find(|i| i.id == id)
        .ok_or_else(|| PluginError::invalid_input(format!("未知 provider `{id}`")))
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", api_key_only);
zenpie_plugin::export!("provider", "finish", api_key_only);
zenpie_plugin::export!("provider", "refresh", api_key_only);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", api_key_only);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn api_key_only(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "标准供应商仅支持通过 API 密钥接入，请在设置页中配置密钥",
    )))
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, list_providers, models, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn models(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn call(_: Value) -> Option<Value> {
    None
}
#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    None
}
