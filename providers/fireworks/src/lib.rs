//! `provider-fireworks`：Fireworks AI 与 Fireworks Nexus 模型供应商（`provider` 多例槽位）。
//!
//! 对齐官方 `fireworks` 与 `fireworks-nexus` 预设：
//! - `fireworks`：`https://api.fireworks.ai/inference/v1`（OpenAI Chat / Embeddings + `/models`）
//! - `fireworks-nexus`：`https://api.fireworks.ai/inference/v1` + `/inference/v1/messages`（内置 `auto` 模型）

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key,
    provider::{
        AuthMethodSpec, DEFAULT_ANTHROPIC_VERSION, ProviderDescriptor, auth_headers_for_path,
        bearer_auth_headers,
    },
};

/// 上游主机名。
pub const API_HOST: &str = "api.fireworks.ai";
/// OpenAI 兼容根地址。
pub const API_BASE: &str = "https://api.fireworks.ai/inference/v1";
/// Chat Completions 上游地址。
pub const CHAT_URL: &str = "https://api.fireworks.ai/inference/v1/chat/completions";
/// Responses 上游地址（Fireworks Nexus）。
pub const RESPONSES_URL: &str = "https://api.fireworks.ai/inference/v1/responses";
/// Anthropic Messages 上游地址（Fireworks Nexus）。
pub const MESSAGES_URL: &str = "https://api.fireworks.ai/inference/v1/messages";
/// Embeddings 上游地址。
pub const EMBEDDINGS_URL: &str = "https://api.fireworks.ai/inference/v1/embeddings";
/// 模型列表地址。
pub const MODELS_URL: &str = "https://api.fireworks.ai/inference/v1/models";

/// Fireworks 按量付费协议列表。
pub const PAYG_PROTOCOLS: [&str; 1] = ["openai"];
/// Fireworks Nexus 协议列表。
pub const NEXUS_PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 渠道类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireworksChannel {
    Payg,
    Nexus,
}

impl FireworksChannel {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Payg => "fireworks",
            Self::Nexus => "fireworks-nexus",
        }
    }
}

/// 解析 provider id 到渠道。
pub fn resolve_channel(id: &str) -> Option<FireworksChannel> {
    match id.trim() {
        "fireworks" | "fireworks-ai" => Some(FireworksChannel::Payg),
        "fireworks-nexus" | "nexus" => Some(FireworksChannel::Nexus),
        _ => None,
    }
}

/// 网关路径 → Fireworks 上游 URL。
pub fn upstream_url(channel: FireworksChannel, gateway_path: &str) -> Option<&'static str> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match (channel, path) {
        (_, "/v1/chat/completions") => Some(CHAT_URL),
        (_, EMBEDDINGS_PATH) => Some(EMBEDDINGS_URL),
        (FireworksChannel::Nexus, "/v1/responses") => Some(RESPONSES_URL),
        (FireworksChannel::Nexus, "/v1/messages") => Some(MESSAGES_URL),
        _ => None,
    }
}

/// 组装转发给 Fireworks 的请求头（保留原生 `User-Agent` 及可选 `x-anthropic-api-key` / `x-openai-api-key`）。
pub fn auth_headers(
    channel: FireworksChannel,
    client_headers: &Value,
    api_key: &str,
    gateway_path: &str,
) -> Vec<Value> {
    match channel {
        FireworksChannel::Payg => bearer_auth_headers(client_headers, api_key),
        FireworksChannel::Nexus => auth_headers_for_path(
            client_headers,
            api_key,
            gateway_path,
            DEFAULT_ANTHROPIC_VERSION,
        ),
    }
}

/// 校验 API Key。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "Fireworks AI")
}

/// 解析 Fireworks 按量付费 `/models` 响应。
pub fn parse_payg_models(
    body: &Value,
    allowlist: Option<&[String]>,
) -> Result<Vec<Value>, PluginError> {
    parse_openai_compatible_models(body, &PAYG_PROTOCOLS, API_HOST, false, allowlist)
}

/// Fireworks Nexus 内置 `auto` 模型（1M 上下文、131K 输出、支持图像）。
pub fn nexus_models(allowlist: Option<&[String]>) -> Vec<Value> {
    if let Some(allow) = allowlist
        && !allow.iter().any(|m| m.trim() == "auto")
    {
        return Vec::new();
    }
    vec![json!({
        "id": "auto",
        "name": "Nexus Auto",
        "object": "model",
        "owned_by": "fireworks-nexus",
        "protocols": NEXUS_PROTOCOLS,
        "supported_apis": ["chat.completions", "responses", "messages"],
        "limit": { "context": 1_048_575, "output": 131_072 },
        "capabilities": {
            "reasoning": true,
            "tool_call": true,
            "supports_images": true,
            "attachment": true,
            "input": { "text": true, "image": true },
            "output": { "text": true }
        }
    })]
}

/// `list-providers` 载荷。
pub fn providers_payload() -> Value {
    let auth = [AuthMethodSpec::api_key()];
    Value::Array(vec![
        ProviderDescriptor::new(
            "fireworks",
            "Fireworks AI",
            "fireworks",
            &PAYG_PROTOCOLS,
            &["api_key"],
            false,
        )
        .brand_label("Fireworks AI")
        .short_label("Fireworks")
        .aggregator(true)
        .aliases(&["fireworks-ai"])
        .plan("payg", "按量付费")
        .default_base_url(API_BASE)
        .key_prefixes(&["fw_"])
        .console_url("https://app.fireworks.ai/settings/users/api-keys")
        .auth_methods(&auth)
        .into_value(),
        ProviderDescriptor::new(
            "fireworks-nexus",
            "Fireworks Nexus",
            "fireworks",
            &NEXUS_PROTOCOLS,
            &["api_key"],
            false,
        )
        .brand_label("Fireworks Nexus")
        .short_label("Nexus")
        .aggregator(true)
        .plan("nexus", "Nexus 套餐")
        .default_base_url(API_BASE)
        .console_url("https://nexus.fireworks.ai/settings/api-keys")
        .auth_methods(&auth)
        .into_value(),
    ])
}

/// 声明式设置页（`zenpie-decl 1.1`）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Fireworks 接口与上游地址", "children": [
                {"type": "table", "columns": ["渠道", "网关路径", "上游地址"], "rows": [
                    ["fireworks", "/v1/chat/completions", CHAT_URL],
                    ["fireworks-nexus", "/v1/responses", RESPONSES_URL],
                    ["fireworks-nexus", "/v1/messages", MESSAGES_URL]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Fireworks AI 密钥与选项",
            "description": "配置 Fireworks 按量付费或 Fireworks Nexus API 密钥（独立密钥池，加密保存）。",
            "module": "default",
            "fields": [
                {
                    "key": "api_key",
                    "label": "Fireworks AI API 密钥",
                    "description": "用于 fireworks（按量付费推理端点）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": "fireworks" },
                    "placeholder": "fw_..."
                },
                {
                    "key": "nexus_api_key",
                    "label": "Fireworks Nexus 密钥",
                    "description": "用于 fireworks-nexus（Pro / Team / Enterprise，内置 auto 路由）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": "fireworks-nexus" },
                    "placeholder": "fw_..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型。",
                    "group": "可选设置",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "校验已保存密钥并拉取 Fireworks 模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "Fireworks AI 已就绪 · 支持按量付费与 Fireworks Nexus",
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true },
                { "label": "渠道", "value": "fireworks · fireworks-nexus", "tone": "neutral", "mono": true }
            ],
            "notices": []
        }
    })
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(providers_payload()))
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "Fireworks AI 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "Fireworks AI 暂不提供统一余额查询接口",
);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugins_kit::{
        key_outcome,
        provider::parse_simple_allowlist,
        str_of,
        wasm::{
            ForwardCall, KeyedJsonReq, acquire_valid_key, bearer_json_headers, drop_req_body,
            fetch_json_with_keypool, forward_inference_call, pool_of as kit_pool_of,
            run_test_connection, settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn channel_of(args: &Value) -> Result<FireworksChannel, PluginError> {
        let id = str_of(args, "provider-id");
        resolve_channel(id).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-fireworks 没有 `{id}` 这个 provider（可选：fireworks / fireworks-nexus）"
            ))
        })
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let channel = channel_of(&args)?;
            let pool = kit_pool_of(&args, channel.id());
            let allowlist = parse_simple_allowlist(&settings("default"));
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;
            if channel == FireworksChannel::Nexus {
                return Ok(Value::Array(nexus_models(allowlist.as_deref())));
            }
            let v = fetch_json_with_keypool(KeyedJsonReq {
                method: "GET",
                url: MODELS_URL,
                headers: bearer_json_headers(&key),
                body: None,
                timeout_ms: METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: "获取 Fireworks 模型列表失败",
            })?;
            Ok(Value::Array(parse_payg_models(&v, allowlist.as_deref())?))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let channel = match channel_of(&args) {
                Ok(c) => c,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-fireworks 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(channel, gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-fireworks ({}) 不支持推理路径 `{gateway_path}`",
                    channel.id()
                )));
            };
            let pool = kit_pool_of(&args, channel.id());
            let (key_id, key) = match acquire_valid_key(&pool, check_key) {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            forward_inference_call(
                ForwardCall {
                    req,
                    method: "POST",
                    url,
                    headers: auth_headers(channel, &req["headers"], &key, gateway_path),
                    pool: &pool,
                    key_id: Some(&key_id),
                    default_timeout_ms: CALL_TIMEOUT_MS,
                },
                key_outcome,
            )
        })())
    }

    fn probe_connection(pid: &str) -> Option<Value> {
        let args = json!({ "provider-id": pid, "cred": {} });
        let Ok(channel) = channel_of(&args) else {
            return models(args);
        };
        if channel == FireworksChannel::Payg {
            return models(args);
        }
        result((|| {
            let pool = kit_pool_of(&args, channel.id());
            let allowlist = parse_simple_allowlist(&settings("default"));
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;
            let probe_body = json!({
                "model": "auto",
                "messages": [{"role": "user", "content": "ping"}],
                "max_tokens": 1
            });
            let _ = fetch_json_with_keypool(KeyedJsonReq {
                method: "POST",
                url: CHAT_URL,
                headers: bearer_json_headers(&key),
                body: Some(&probe_body),
                timeout_ms: METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: "探测 Fireworks Nexus 连接失败",
            })?;
            Ok(Value::Array(nexus_models(allowlist.as_deref())))
        })())
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        run_test_connection(
            &args,
            &["fireworks", "fireworks-nexus"],
            "provider-fireworks 不支持该操作",
            probe_connection,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };

    #[test]
    fn channels_routing_models_and_ui_decl_validate() {
        assert_eq!(resolve_channel("fireworks"), Some(FireworksChannel::Payg));
        assert_eq!(
            resolve_channel("fireworks-nexus"),
            Some(FireworksChannel::Nexus)
        );
        assert_eq!(
            upstream_url(FireworksChannel::Payg, "/v1/chat/completions"),
            Some(CHAT_URL)
        );
        assert_eq!(upstream_url(FireworksChannel::Payg, "/v1/responses"), None);
        assert_eq!(
            upstream_url(FireworksChannel::Nexus, "/v1/responses"),
            Some(RESPONSES_URL)
        );
        assert_eq!(
            upstream_url(FireworksChannel::Nexus, "/v1/messages"),
            Some(MESSAGES_URL)
        );

        let nexus = nexus_models(None);
        assert_eq!(nexus.len(), 1);
        assert_eq!(nexus[0]["id"], "auto");
        assert_eq!(nexus[0]["limit"]["context"], 1_048_575);

        let payg = parse_payg_models(
            &json!({"data": [{"id": "accounts/fireworks/models/deepseek-v3"}]}),
            None,
        )
        .expect("payg models");
        assert_eq!(payg.len(), 1);
        assert_eq!(payg[0]["protocols"], json!(["openai"]));

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
