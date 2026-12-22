//! `provider-baidu`：百度千帆（Baidu Qianfan）模型供应商（`provider` 多例槽位）。
//!
//! 对齐官方 `baidu-qianfan` 预设，隔离三个独立渠道与 KeyPool：
//! - `baidu-qianfan-personal`：Token Plan 个人版（`/v2/tokenplan/personal` + `/anthropic/tokenplan/personal`）
//! - `baidu-qianfan-team`：Token Plan 企业版（`/v2/tokenplan/team` + `/anthropic/tokenplan/team`）
//! - `baidu-qianfan`：按量付费 v2（`/v2` + `/anthropic`，支持动态 `/v2/models`）

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, RERANK_PATH,
    catalog::parse_openai_compatible_models,
    check_non_blank_key,
    provider::{
        AuthMethodSpec, DEFAULT_ANTHROPIC_VERSION, ProviderDescriptor,
        bearer_plus_anthropic_auth_headers,
    },
};

/// 支持协议列表。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];
/// 上游主机名。
pub const API_HOST: &str = "qianfan.baidubce.com";
/// Token Plan 控制台地址。
pub const PLAN_CONSOLE_URL: &str = "https://console.bce.baidu.com/qianfan/resource/token-plan";
/// 按量付费控制台地址。
pub const PAYG_CONSOLE_URL: &str = "https://console.bce.baidu.com/iam/#/iam/apikey/list";

/// Token Plan 个人版内置模型列表（千帆 Token Plan 端点不提供 `/models`）。
pub const PERSONAL_PLAN_MODELS: &[&str] = &[
    "qianfan-code-latest",
    "deepseek-v4.1-flash",
    "deepseek-v4-pro",
    "deepseek-v4-pro-0813",
    "deepseek-v4-flash-0731",
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5.2",
    "glm-5.1",
];

/// Token Plan 企业版内置模型列表（在个人版基础上增加企业专属模型）。
pub const TEAM_PLAN_MODELS: &[&str] = &[
    "qianfan-code-latest",
    "deepseek-v4.1-flash",
    "deepseek-v4-pro",
    "deepseek-v4-pro-0813",
    "deepseek-v4-flash",
    "deepseek-v4-flash-0731",
    "deepseek-v3.2",
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5.2",
    "glm-5.1",
    "glm-5",
];

/// 单个百度千帆渠道规格。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanSpec {
    /// provider id（同时作为缺省 KeyPool 名）。
    pub id: &'static str,
    /// 展示名。
    pub label: &'static str,
    /// 简短名。
    pub short_label: &'static str,
    /// 套餐标识。
    pub plan_id: &'static str,
    /// 套餐中文名。
    pub plan_label: &'static str,
    /// OpenAI Chat / Responses 根地址。
    pub openai_base: &'static str,
    /// Anthropic Messages 根地址。
    pub anthropic_base: &'static str,
    /// 控制台密钥页地址。
    pub console_url: &'static str,
    /// 是否支持动态 `/models`。
    pub lists_models: bool,
    /// 回退/内置模型列表。
    pub fallback_models: &'static [&'static str],
    /// 逻辑别名。
    pub aliases: &'static [&'static str],
}

/// Token Plan 个人版。
pub const PERSONAL: PlanSpec = PlanSpec {
    id: "baidu-qianfan-personal",
    label: "Baidu Qianfan Token Plan Personal",
    short_label: "千帆个人套餐",
    plan_id: "personal",
    plan_label: "Token Plan 个人版",
    openai_base: "https://qianfan.baidubce.com/v2/tokenplan/personal",
    anthropic_base: "https://qianfan.baidubce.com/anthropic/tokenplan/personal",
    console_url: PLAN_CONSOLE_URL,
    lists_models: false,
    fallback_models: PERSONAL_PLAN_MODELS,
    aliases: &["qianfan-token-plan", "qianfan-personal"],
};

/// Token Plan 企业版。
pub const TEAM: PlanSpec = PlanSpec {
    id: "baidu-qianfan-team",
    label: "Baidu Qianfan Token Plan Enterprise",
    short_label: "千帆企业套餐",
    plan_id: "team",
    plan_label: "Token Plan 企业版",
    openai_base: "https://qianfan.baidubce.com/v2/tokenplan/team",
    anthropic_base: "https://qianfan.baidubce.com/anthropic/tokenplan/team",
    console_url: PLAN_CONSOLE_URL,
    lists_models: false,
    fallback_models: TEAM_PLAN_MODELS,
    aliases: &["qianfan-team"],
};

/// 按量付费 v2。
pub const PAYG: PlanSpec = PlanSpec {
    id: "baidu-qianfan",
    label: "Baidu Qianfan (Pay As You Go)",
    short_label: "百度千帆",
    plan_id: "payg",
    plan_label: "按量付费",
    openai_base: "https://qianfan.baidubce.com/v2",
    anthropic_base: "https://qianfan.baidubce.com/anthropic",
    console_url: PAYG_CONSOLE_URL,
    lists_models: true,
    fallback_models: TEAM_PLAN_MODELS,
    aliases: &["baidu", "qianfan"],
};

/// 全部渠道规格。
pub const PLANS: [PlanSpec; 3] = [PERSONAL, TEAM, PAYG];

/// 解析 provider id（含逻辑别名）到渠道规格。
pub fn resolve_plan(id: &str) -> Option<&'static PlanSpec> {
    let trimmed = id.trim();
    PLANS
        .iter()
        .find(|p| p.id == trimmed || p.aliases.contains(&trimmed))
}

/// 网关路径 → 百度千帆上游完整 URL。
pub fn upstream_url(spec: &PlanSpec, gateway_path: &str) -> Option<String> {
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
        RERANK_PATH => Some(format!("{}/rerank", spec.openai_base)),
        _ => None,
    }
}

/// 组装转发给 百度千帆 的请求头：保留原生 `User-Agent`，所有路径带 `Bearer`，Anthropic 路径同时附带 `x-api-key` 与 `anthropic-version`。
pub fn auth_headers(client_headers: &Value, api_key: &str, gateway_path: &str) -> Vec<Value> {
    bearer_plus_anthropic_auth_headers(
        client_headers,
        api_key,
        gateway_path,
        DEFAULT_ANTHROPIC_VERSION,
    )
}

/// 校验千帆 API Key 非空且无空白/控制字符。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "百度千帆")
}

/// 构造内置套餐模型目录（应用可选白名单）。
pub fn curated_models(spec: &PlanSpec, allowlist: Option<&[String]>) -> Vec<Value> {
    let items: Vec<Value> = spec
        .fallback_models
        .iter()
        .map(|id| json!({"id": id, "object": "model", "owned_by": "baidu-qianfan"}))
        .collect();
    parse_openai_compatible_models(
        &json!({"data": items}),
        &PROTOCOLS,
        API_HOST,
        false,
        allowlist,
    )
    .unwrap_or_default()
}

/// 解析千帆 `/v2/models` 响应（若为空则回退到内置清单）。
pub fn parse_models(
    spec: &PlanSpec,
    body: &Value,
    allowlist: Option<&[String]>,
) -> Result<Vec<Value>, PluginError> {
    let parsed = parse_openai_compatible_models(body, &PROTOCOLS, API_HOST, false, allowlist)?;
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
        PLANS
            .iter()
            .map(|p| {
                ProviderDescriptor::new(
                    p.id,
                    p.label,
                    "baidu-qianfan",
                    &PROTOCOLS,
                    &["api_key"],
                    false,
                )
                .brand_label("百度千帆")
                .short_label(p.short_label)
                .aggregator(true)
                .region("cn")
                .plan(p.plan_id, p.plan_label)
                .aliases(p.aliases)
                .default_base_url(p.openai_base)
                .console_url(p.console_url)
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
            {"type": "section", "title": "百度千帆渠道与上游地址", "children": [
                {"type": "table", "columns": ["渠道 ID", "计费类型", "OpenAI / Responses", "Anthropic"], "rows": [
                    [PERSONAL.id, PERSONAL.plan_label, PERSONAL.openai_base, PERSONAL.anthropic_base],
                    [TEAM.id, TEAM.plan_label, TEAM.openai_base, TEAM.anthropic_base],
                    [PAYG.id, PAYG.plan_label, PAYG.openai_base, PAYG.anthropic_base]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "百度千帆密钥与选项",
            "description": "按套餐分别配置 API Key（加密保存在本机密钥库，三个渠道互不串账）。",
            "module": "default",
            "fields": [
                {
                    "key": "personal_api_key",
                    "label": "Token Plan 个人版密钥",
                    "description": "用于 baidu-qianfan-personal（个人套餐额度）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PERSONAL.id },
                    "placeholder": "bce-v3/..."
                },
                {
                    "key": "team_api_key",
                    "label": "Token Plan 企业版密钥",
                    "description": "用于 baidu-qianfan-team（企业套餐额度）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": TEAM.id },
                    "placeholder": "bce-v3/..."
                },
                {
                    "key": "api_key",
                    "label": "按量付费 API 密钥",
                    "description": "用于 baidu-qianfan（v2 按量付费端点）。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PAYG.id },
                    "placeholder": "bce-v3/..."
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的模型（留空展示全部可用模型）。",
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
                "description": "校验已保存密钥并拉取可用千帆模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": "百度千帆已就绪 · 支持 Token Plan 与 v2 按量付费",
            "tone": "ok",
            "items": [
                { "label": "上游域名", "value": API_HOST, "tone": "ok", "mono": true },
                { "label": "支持格式", "value": "OpenAI · Responses · Anthropic", "tone": "neutral", "mono": false }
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
    api_key_only_msg: "百度千帆仅支持通过 API 密钥接入，请在设置页中配置对应渠道密钥",
    quota_unsupported_msg: "百度千帆暂未开放统一账户余额查询接口",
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
            ForwardCall, KeyedJsonReq, acquire_valid_key, bearer_json_headers, drop_req_body,
            fetch_json_with_keypool, forward_inference_call, http_json, http_status_error,
            pool_of as kit_pool_of, report_send_failure, run_test_connection, settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn spec_of(args: &Value) -> Result<&'static PlanSpec, PluginError> {
        let id = str_of(args, "provider-id");
        resolve_plan(id).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-baidu 没有 `{id}` 这个 provider（可选：baidu-qianfan-personal / baidu-qianfan-team / baidu-qianfan）"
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
            if !spec.lists_models {
                return Ok(Value::Array(curated_models(spec, allowlist.as_deref())));
            }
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
                    "获取百度千帆模型列表失败：上游返回错误信封".to_string(),
                ));
            }
            let (outcome, retry) =
                key_outcome_for_response(status, retry_after_ms(&resp_headers), Some(&parsed));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                return Err(http_status_error(
                    outcome,
                    retry,
                    format!("获取百度千帆模型列表失败：上游返回 {status}"),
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
                    "provider-baidu 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(spec, gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-baidu 不支持推理路径 `{gateway_path}`"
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

    fn probe_connection(pid: &str) -> Option<Value> {
        let args = json!({ "provider-id": pid, "cred": {} });
        let Ok(spec) = spec_of(&args) else {
            return models(args);
        };
        if spec.lists_models {
            return models(args);
        }
        result((|| {
            let pool = kit_pool_of(&args, spec.id);
            let allowlist = parse_simple_allowlist(&settings("default"));
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;
            let probe_model = spec
                .fallback_models
                .first()
                .copied()
                .unwrap_or("qianfan-code-latest");
            let probe_body = json!({
                "model": probe_model,
                "messages": [{"role": "user", "content": "ping"}],
                "max_tokens": 1
            });
            let url = format!("{}/chat/completions", spec.openai_base);
            let _ = fetch_json_with_keypool(KeyedJsonReq {
                method: "POST",
                url: &url,
                headers: bearer_json_headers(&key),
                body: Some(&probe_body),
                timeout_ms: METADATA_TIMEOUT_MS,
                pool: &pool,
                key_id: &key_id,
                error_prefix: "探测百度千帆连接失败",
            })?;
            Ok(Value::Array(curated_models(spec, allowlist.as_deref())))
        })())
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        run_test_connection(
            &args,
            &[PERSONAL.id, TEAM.id, PAYG.id],
            "provider-baidu 不支持该操作",
            probe_connection,
        )
    }
}

#[cfg(test)]
mod tests {
    use zenpie_plugins_kit::{header, header_value};

    use super::*;
    use zenpie_decl::{
        PluginUiDescribe, validate_actions, validate_config_schema, validate_status_view,
    };

    #[test]
    fn plans_routing_models_and_ui_decl_validate() {
        assert_eq!(resolve_plan("baidu-qianfan-personal"), Some(&PERSONAL));
        assert_eq!(resolve_plan("qianfan-token-plan"), Some(&PERSONAL));
        assert_eq!(resolve_plan("baidu-qianfan-team"), Some(&TEAM));
        assert_eq!(resolve_plan("baidu"), Some(&PAYG));
        assert_eq!(resolve_plan("unknown"), None);

        assert_eq!(
            upstream_url(&PERSONAL, "/v1/chat/completions").as_deref(),
            Some("https://qianfan.baidubce.com/v2/tokenplan/personal/chat/completions")
        );
        assert_eq!(
            upstream_url(&PERSONAL, "/v1/responses").as_deref(),
            Some("https://qianfan.baidubce.com/v2/tokenplan/personal/responses")
        );
        assert_eq!(
            upstream_url(&TEAM, "/v1/messages").as_deref(),
            Some("https://qianfan.baidubce.com/anthropic/tokenplan/team/v1/messages")
        );
        assert_eq!(
            upstream_url(&PAYG, "/v1/messages/count_tokens").as_deref(),
            Some("https://qianfan.baidubce.com/anthropic/v1/messages/count_tokens")
        );
        assert_eq!(upstream_url(&PAYG, "/v1/unknown"), None);

        let ant = Value::Array(auth_headers(
            &json!([
                header("user-agent", "claude-code/1.0"),
                header("authorization", "Bearer leak")
            ]),
            "bce-v3-secret",
            "/v1/messages",
        ));
        assert_eq!(
            header_value(&ant, "x-api-key").as_deref(),
            Some("bce-v3-secret")
        );
        assert_eq!(
            header_value(&ant, "authorization").as_deref(),
            Some("Bearer bce-v3-secret")
        );
        assert_eq!(
            header_value(&ant, "anthropic-version").as_deref(),
            Some(DEFAULT_ANTHROPIC_VERSION)
        );
        assert_eq!(
            header_value(&ant, "user-agent").as_deref(),
            Some("claude-code/1.0")
        );

        let personal_models = curated_models(&PERSONAL, None);
        assert!(
            personal_models
                .iter()
                .any(|m| m["id"] == "qianfan-code-latest")
        );
        let team_models = curated_models(&TEAM, Some(&["glm-5".to_string()]));
        assert_eq!(team_models.len(), 1);
        assert_eq!(team_models[0]["id"], "glm-5");

        let providers = providers_payload();
        assert_eq!(providers.as_array().map(Vec::len), Some(3));

        let ui: PluginUiDescribe = serde_json::from_value(describe()).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");
    }
}
