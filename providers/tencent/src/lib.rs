//! `provider-tencent`：腾讯云 TokenHub 模型供应商（`provider` 多例槽位）。
//!
//! 对齐官方 `tencent-cloud` 预设，支持四个独立渠道与 KeyPool：
//! - `tencent-plan`：国内 Token Plan（个人/企业，`tokenhub.tencentmaas.com/plan/v3` + `/plan/anthropic`）
//! - `tencent-cn`：国内按量付费（`tokenhub.tencentmaas.com/v1` + 根路径 Anthropic）
//! - `tencent-intl`：国际按量付费（`tokenhub-intl.tencentmaas.com/v1` + 根路径 Anthropic）
//! - `tencent-enterprise-intl`：国际企业套餐（`tokenhub-intl.tencentmaas.com/plan/v3` + `/plan/anthropic`）

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key,
    provider::{
        AuthMethodSpec, DEFAULT_ANTHROPIC_VERSION, ProviderDescriptor,
        bearer_plus_anthropic_auth_headers,
    },
};

/// 支持协议列表。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 国内 Token Plan 回退模型清单。
pub const CN_PLAN_MODELS: &[&str] = &[
    "tc-code-latest",
    "auto",
    "hy4",
    "hy4-flash",
    "hy3",
    "glm-5.4",
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5.3-flashx",
    "glm-5.2",
    "kimi-k3.1-pro",
    "kimi-k3.1-pro-highspeed",
    "kimi-k3",
    "kimi-k2.7-code",
    "kimi-k2.7-code-highspeed",
    "kimi-k2.6",
    "deepseek-v4.1-flash-1017",
    "deepseek-v4.1-flash",
    "deepseek-v4-pro",
    "deepseek-v4-pro-0813",
    "deepseek-v4-pro-202606",
    "minimax-m3.1-flash",
    "minimax-m3",
    "mimo-v2.6-pro",
    "mimo-v2.6-flash",
];

/// 国际企业套餐回退模型清单。
pub const INTL_ENTERPRISE_MODELS: &[&str] = &[
    "auto",
    "hy4",
    "hy4-flash",
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5.3-flashx",
    "glm-5.2",
    "kimi-k3.1-pro",
    "kimi-k3.1-pro-highspeed",
    "kimi-k3",
    "kimi-k2.7-code",
    "kimi-k2.7-code-highspeed",
    "deepseek-v4.1-flash-1017",
    "deepseek-v4.1-flash",
    "deepseek-v4-pro",
    "deepseek-v4-pro-0813",
    "deepseek-v4-pro-202606",
    "minimax-m3.1-flash",
    "minimax-m3",
    "mimo-v2.6-pro",
    "mimo-v2.6-flash",
];

/// 单个腾讯云 TokenHub 渠道规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub short_label: &'static str,
    pub region: &'static str,
    pub plan_id: &'static str,
    pub plan_label: &'static str,
    pub host: &'static str,
    pub openai_base: &'static str,
    pub anthropic_base: &'static str,
    pub console_url: &'static str,
    pub fallback_models: &'static [&'static str],
    pub aliases: &'static [&'static str],
}

/// 国内 Token Plan。
pub const PLAN_CN: ChannelSpec = ChannelSpec {
    id: "tencent-plan",
    label: "Tencent Cloud Token Plan (CN)",
    short_label: "腾讯云套餐",
    region: "cn",
    plan_id: "plan",
    plan_label: "Token Plan",
    host: "tokenhub.tencentmaas.com",
    openai_base: "https://tokenhub.tencentmaas.com/plan/v3",
    anthropic_base: "https://tokenhub.tencentmaas.com/plan/anthropic",
    console_url: "https://console.cloud.tencent.com/tokenhub/tokenplan",
    fallback_models: CN_PLAN_MODELS,
    aliases: &["tencent-cloud", "tencent", "tencent-token-plan"],
};

/// 国内按量付费。
pub const PAYG_CN: ChannelSpec = ChannelSpec {
    id: "tencent-cn",
    label: "Tencent Cloud TokenHub (CN · PAYG)",
    short_label: "腾讯云 CN",
    region: "cn",
    plan_id: "payg",
    plan_label: "按量付费",
    host: "tokenhub.tencentmaas.com",
    openai_base: "https://tokenhub.tencentmaas.com/v1",
    anthropic_base: "https://tokenhub.tencentmaas.com",
    console_url: "https://console.cloud.tencent.com/tokenhub/apikey",
    fallback_models: CN_PLAN_MODELS,
    aliases: &["tencent-tokenhub-cn"],
};

/// 国际按量付费（新加坡）。
pub const PAYG_INTL: ChannelSpec = ChannelSpec {
    id: "tencent-intl",
    label: "Tencent Cloud TokenHub (Global · PAYG)",
    short_label: "腾讯云 Global",
    region: "global",
    plan_id: "payg",
    plan_label: "按量付费",
    host: "tokenhub-intl.tencentmaas.com",
    openai_base: "https://tokenhub-intl.tencentmaas.com/v1",
    anthropic_base: "https://tokenhub-intl.tencentmaas.com",
    console_url: "https://console.tencentcloud.com/tokenhub/apikey",
    fallback_models: INTL_ENTERPRISE_MODELS,
    aliases: &["tencent-tokenhub"],
};

/// 国际企业套餐（新加坡）。
pub const ENTERPRISE_INTL: ChannelSpec = ChannelSpec {
    id: "tencent-enterprise-intl",
    label: "Tencent Cloud Enterprise Plan (Global)",
    short_label: "腾讯云国际企业版",
    region: "global",
    plan_id: "enterprise",
    plan_label: "企业套餐",
    host: "tokenhub-intl.tencentmaas.com",
    openai_base: "https://tokenhub-intl.tencentmaas.com/plan/v3",
    anthropic_base: "https://tokenhub-intl.tencentmaas.com/plan/anthropic",
    console_url: "https://console.tencentcloud.com/tokenhub/tokenplan",
    fallback_models: INTL_ENTERPRISE_MODELS,
    aliases: &["tencent-plan-intl"],
};

/// 全部渠道规格。
pub const CHANNELS: [ChannelSpec; 4] = [PLAN_CN, PAYG_CN, PAYG_INTL, ENTERPRISE_INTL];

/// 解析 provider id（含逻辑别名）到渠道规格。
pub fn resolve_channel(id: &str) -> Option<&'static ChannelSpec> {
    let trimmed = id.trim();
    CHANNELS
        .iter()
        .find(|c| c.id == trimmed || c.aliases.contains(&trimmed))
}

/// 网关路径 → 腾讯云 TokenHub 上游完整 URL。
pub fn upstream_url(spec: &ChannelSpec, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" => Some(format!("{}/chat/completions", spec.openai_base)),
        "/v1/responses" => Some(format!("{}/responses", spec.openai_base)),
        "/v1/messages" => Some(format!("{}/v1/messages", spec.anthropic_base)),
        "/v1/messages/count_tokens" => {
            Some(format!("{}/v1/messages/count_tokens", spec.anthropic_base))
        }
        EMBEDDINGS_PATH => Some(format!("{}/embeddings", spec.openai_base)),
        _ => None,
    }
}

/// 组装转发给 腾讯云 TokenHub 的请求头：保留原生 `User-Agent`，所有路径带 `Bearer`，Anthropic 路径同时附带 `x-api-key` 与 `anthropic-version`。
pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    bearer_plus_anthropic_auth_headers(
        client_headers,
        api_key,
        gateway_path,
        DEFAULT_ANTHROPIC_VERSION,
    )
}

/// 校验 API Key 非空且无空白/控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "腾讯云 TokenHub")
}

/// 构造内置回退模型目录。
pub fn curated_models(spec: &ChannelSpec, allowlist: Option<&[String]>) -> Vec<Value> {
    let items: Vec<Value> = spec
        .fallback_models
        .iter()
        .map(|id| json!({"id": id, "object": "model", "owned_by": "tencent-cloud"}))
        .collect();
    parse_openai_compatible_models(
        &json!({"data": items}),
        &PROTOCOLS,
        spec.host,
        false,
        allowlist,
    )
    .unwrap_or_default()
}

/// 解析上游 `/models` 响应（若为空则回退到内置清单）。
pub fn parse_models(
    spec: &ChannelSpec,
    body: &Value,
    allowlist: Option<&[String]>,
) -> Result<Vec<Value>, PluginError> {
    let parsed = parse_openai_compatible_models(body, &PROTOCOLS, spec.host, false, allowlist)?;
    if parsed.is_empty() && allowlist.is_none() {
        Ok(curated_models(spec, None))
    } else {
        Ok(parsed)
    }
}

/// `list-providers` 载荷。
pub fn providers_payload() -> Value {
    let auth = [AuthMethodSpec::api_key()];
    Value::Array(
        CHANNELS
            .iter()
            .map(|c| {
                ProviderDescriptor::new(
                    c.id,
                    c.label,
                    "tencent-cloud",
                    &PROTOCOLS,
                    &["api_key"],
                    false,
                )
                .brand_label("腾讯云 TokenHub")
                .short_label(c.short_label)
                .aggregator(true)
                .region(c.region)
                .plan(c.plan_id, c.plan_label)
                .aliases(c.aliases)
                .default_base_url(c.openai_base)
                .console_url(c.console_url)
                .auth_methods(&auth)
                .into_value()
            })
            .collect(),
    )
}

/// 声明式设置页（`zenpie-decl 1.1`）。
pub fn describe() -> Value {
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "腾讯云 TokenHub 渠道与上游地址", "children": [
                {"type": "table", "columns": ["渠道 ID", "区域/计费", "OpenAI / Responses", "Anthropic"], "rows": [
                    [PLAN_CN.id, "国内 Token Plan", PLAN_CN.openai_base, PLAN_CN.anthropic_base],
                    [PAYG_CN.id, "国内按量付费", PAYG_CN.openai_base, PAYG_CN.anthropic_base],
                    [PAYG_INTL.id, "国际按量付费", PAYG_INTL.openai_base, PAYG_INTL.anthropic_base],
                    [ENTERPRISE_INTL.id, "国际企业套餐", ENTERPRISE_INTL.openai_base, ENTERPRISE_INTL.anthropic_base]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "腾讯云 TokenHub 密钥与选项",
            "description": "按区域与计费渠道分别配置 API Key（各渠道独立 KeyPool，互不串账）。",
            "module": "default",
            "fields": [
                {
                    "key": "plan_api_key",
                    "label": "国内 Token Plan 密钥",
                    "description": "用于 tencent-plan（如 sk-tp-...）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PLAN_CN.id },
                    "placeholder": "sk-tp-..."
                },
                {
                    "key": "cn_api_key",
                    "label": "国内按量付费密钥",
                    "description": "用于 tencent-cn（广州节点）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PAYG_CN.id },
                    "placeholder": "sk-..."
                },
                {
                    "key": "intl_api_key",
                    "label": "国际按量付费密钥",
                    "description": "用于 tencent-intl（新加坡节点）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PAYG_INTL.id },
                    "placeholder": "sk-..."
                },
                {
                    "key": "enterprise_intl_api_key",
                    "label": "国际企业套餐密钥",
                    "description": "用于 tencent-enterprise-intl（新加坡企业套餐）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": ENTERPRISE_INTL.id },
                    "placeholder": "sk-tp-..."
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
                "description": "使用已保存的密钥请求腾讯云 TokenHub 模型目录。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "腾讯云 TokenHub 已就绪 · 支持国内/国际 Token Plan 与按量付费",
            "tone": "ok",
            "items": [
                { "label": "国内域名", "value": "tokenhub.tencentmaas.com", "tone": "ok", "mono": true },
                { "label": "国际域名", "value": "tokenhub-intl.tencentmaas.com", "tone": "neutral", "mono": true }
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
    api_key_only_msg: "腾讯云 TokenHub 仅支持通过 API 密钥接入，请在设置页中配置密钥",
    quota_unsupported_msg: "腾讯云 TokenHub 暂未开放统一余额查询接口",
);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        is_confirmed_quota_exhaustion, is_json_error_envelope, key_outcome,
        key_outcome_for_response,
        provider::parse_simple_allowlist,
        retry_after_ms, str_of,
        wasm::{
            ForwardCall, acquire_valid_key, bearer_json_headers, drop_req_body,
            forward_inference_call, http_json, http_status_error, pool_of as kit_pool_of,
            report_send_failure, run_test_connection, settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn spec_of(args: &Value) -> Result<&'static ChannelSpec, PluginError> {
        let id = str_of(args, "provider-id");
        resolve_channel(id).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-tencent 没有 `{id}` 这个 provider（可选：tencent-plan / tencent-cn / tencent-intl / tencent-enterprise-intl）"
            ))
        })
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe()))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let spec = spec_of(&args)?;
            let pool = kit_pool_of(&args, spec.id);
            let allowlist = parse_simple_allowlist(&settings("default"));
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;
            let url = format!("{}/models", spec.openai_base);
            let (status, resp_headers, parsed) = match http_json(
                "GET",
                &url,
                bearer_json_headers(&key),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            if matches!(status, 404 | 405) {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(curated_models(spec, allowlist.as_deref())));
            }
            if status < 400 && is_json_error_envelope(&parsed) {
                let retry = retry_after_ms(&resp_headers);
                let outcome = if is_confirmed_quota_exhaustion(&parsed) {
                    "quota-exhausted"
                } else {
                    "transient-error"
                };
                host::keypool_report(&pool, &key_id, outcome, retry);
                return Err(http_status_error(
                    outcome,
                    retry,
                    "获取腾讯云 TokenHub 模型列表失败：上游返回错误信封".to_string(),
                ));
            }
            let (outcome, retry) =
                key_outcome_for_response(status, retry_after_ms(&resp_headers), Some(&parsed));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(http_status_error(
                    outcome,
                    retry,
                    format!("获取腾讯云 TokenHub 模型列表失败：上游返回 {status}"),
                ));
            }
            Ok(Value::Array(parse_models(
                spec,
                &parsed,
                allowlist.as_deref(),
            )?))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let spec = match spec_of(&args) {
                Ok(s) => s,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-tencent 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(spec, gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-tencent 不支持推理路径 `{gateway_path}`"
                )));
            };
            let pool = kit_pool_of(&args, spec.id);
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
                    url: &url,
                    headers: auth_headers(&req["headers"], &key, gateway_path),
                    pool: &pool,
                    key_id: Some(&key_id),
                    default_timeout_ms: CALL_TIMEOUT_MS,
                },
                key_outcome,
            )
        })())
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        run_test_connection(
            &args,
            &[PLAN_CN.id, PAYG_CN.id, PAYG_INTL.id, ENTERPRISE_INTL.id],
            "provider-tencent 不支持该操作",
            |pid| models(json!({ "provider-id": pid, "cred": {} })),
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
        assert_eq!(resolve_channel("tencent-cloud"), Some(&PLAN_CN));
        assert_eq!(resolve_channel("tencent-tokenhub-cn"), Some(&PAYG_CN));
        assert_eq!(resolve_channel("tencent-tokenhub"), Some(&PAYG_INTL));
        assert_eq!(
            resolve_channel("tencent-enterprise-intl"),
            Some(&ENTERPRISE_INTL)
        );

        assert_eq!(
            upstream_url(&PLAN_CN, "/v1/responses").as_deref(),
            Some("https://tokenhub.tencentmaas.com/plan/v3/responses")
        );
        assert_eq!(
            upstream_url(&PLAN_CN, "/v1/messages").as_deref(),
            Some("https://tokenhub.tencentmaas.com/plan/anthropic/v1/messages")
        );
        assert_eq!(
            upstream_url(&PAYG_INTL, "/v1/chat/completions").as_deref(),
            Some("https://tokenhub-intl.tencentmaas.com/v1/chat/completions")
        );
        assert_eq!(
            upstream_url(&PAYG_INTL, "/v1/messages").as_deref(),
            Some("https://tokenhub-intl.tencentmaas.com/v1/messages")
        );

        let fallback = parse_models(&PLAN_CN, &json!({"data": []}), None).expect("fallback");
        assert!(fallback.iter().any(|m| m["id"] == "hy4"));
        assert!(fallback.iter().any(|m| m["id"] == "tc-code-latest"));

        assert_eq!(providers_payload().as_array().map(Vec::len), Some(4));

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
