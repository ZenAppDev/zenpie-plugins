//! `provider-azure`：Azure OpenAI / AI Foundry 模型供应商（`provider` 多例槽位）。
//!
//! 对齐 Azure OpenAI GA v1 规范：
//! - 统一走 Azure GA v1 接口（`https://<resource>.openai.azure.com/openai/v1` 等，无需 `api-version`）；
//! - 接受纯资源名、根地址、`/openai`、`/openai/v1`、经典 deployment URL 或自定义 APIM 网关地址；
//! - 密钥始终通过 `api-key` 请求头传递（不发 `Authorization: Bearer`）；
//! - 模型列表优先查询 `{root}/deployments?api-version=2022-12-01`，失败回退 `{base}/models`。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    EMBEDDINGS_PATH, STRIPPED_HEADERS,
    catalog::{
        apply_media_metadata, attach_multimodal_image_capability, attach_reasoning_metadata,
        classify_media_model, is_multimodal_image_model, is_unsupported_catalog_model,
        parse_openai_compatible_models, url_host_lower,
    },
    check_non_blank_key, header, infer_passthrough_protocol_from_id,
    net::validate_user_http_url,
    provider::{
        AuthMethodSpec, ProviderDescriptor, apply_pure_passthrough_metadata, is_safe_gateway_path,
        non_empty_str, parse_simple_allowlist,
    },
    without_headers,
};

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "azure";
/// Azure 控制台地址。
pub const CONSOLE_URL: &str =
    "https://portal.azure.com/#view/Microsoft_Azure_ProjectOxford/CognitiveServicesHub/~/OpenAI";
/// Azure 数据面列举 deployments 使用的稳定 `api-version`。
pub const DEPLOYMENTS_API_VERSION: &str = "2022-12-01";
/// 支持协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "openai_responses"];

const AZURE_HOST_SUFFIXES: [&str; 3] = [
    ".openai.azure.com",
    ".cognitiveservices.azure.com",
    ".services.ai.azure.com",
];

/// 判断主机名是否属于 Azure OpenAI / AI Foundry 资源域名。
pub fn is_azure_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    let bare = lower.split(':').next().unwrap_or(&lower);
    AZURE_HOST_SUFFIXES
        .iter()
        .any(|suffix| bare.ends_with(suffix) && bare.len() > suffix.len())
}

/// 将用户粘贴的资源名、资源 URL、经典 deployment URL 或自定义 APIM 网关地址归一化为基础端点。
///
/// - 纯资源名（如 `my-res`）→ `https://my-res.openai.azure.com/openai/v1`
/// - Azure 资源域名任意路径（如 `https://my-res.cognitiveservices.azure.com/openai/deployments/...`）
///   → `https://my-res.cognitiveservices.azure.com/openai/v1`
/// - 非 Azure 自定义网关（如 APIM `https://apim.example.com/openai/v1`）→ 保留归一化 URL
pub fn normalize_azure_base(raw: &str) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::invalid_input(
            "尚未配置 Azure OpenAI 资源地址（请在设置页填写 endpoint，例如 my-resource 或 https://<resource>.openai.azure.com）",
        ));
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(PluginError::invalid_input(
            "Azure OpenAI endpoint 包含非法空白或控制字符",
        ));
    }
    if !trimmed.contains("://") && !trimmed.contains('/') && !trimmed.contains(['?', '#']) {
        let lower = trimmed.to_ascii_lowercase();
        let host = if !lower.contains('.') && !lower.contains(':') {
            format!("{lower}.openai.azure.com")
        } else {
            lower
        };
        if is_azure_host(&host) {
            return Ok(format!("https://{host}/openai/v1"));
        }
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = validate_user_http_url(&with_scheme, 2048, "Azure OpenAI endpoint")
        .map_err(PluginError::invalid_input)?;
    let (raw_path, query) = match parsed.path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (parsed.path_and_query.as_str(), None),
    };
    let path = raw_path.trim_end_matches('/');
    let host = parsed.host_lower();
    let authority = parsed.authority_no_userinfo();
    if is_azure_host(&host) {
        let path_lower = path.to_ascii_lowercase();
        if path.is_empty()
            || path_lower == "/openai"
            || path_lower == "/openai/v1"
            || path_lower.starts_with("/openai/deployments/")
        {
            return Ok(format!("{}://{authority}/openai/v1", parsed.scheme));
        }
    }
    if query.is_some() {
        return Err(PluginError::invalid_input(
            "Azure OpenAI endpoint 不能包含查询参数 `?`",
        ));
    }
    Ok(format!("{}://{authority}{path}", parsed.scheme))
}

/// 从模块设置读取已解析的 Azure 端点。
pub fn configured_base(raw_settings: &Value) -> Result<String, PluginError> {
    let raw = non_empty_str(raw_settings, "endpoint")
        .or_else(|| non_empty_str(raw_settings, "api_base"))
        .or_else(|| non_empty_str(raw_settings, "base_url"))
        .unwrap_or_default();
    normalize_azure_base(raw)
}

/// 网关路径 → Azure OpenAI 上游完整 URL。
pub fn upstream_url(base: &str, gateway_path: &str) -> Option<String> {
    if base.contains('?') || !is_safe_gateway_path(gateway_path) {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    let trimmed = base.trim_end_matches('/');
    match path {
        "/v1/chat/completions" => Some(format!("{trimmed}/chat/completions")),
        "/v1/responses" => Some(format!("{trimmed}/responses")),
        EMBEDDINGS_PATH => Some(format!("{trimmed}/embeddings")),
        _ => None,
    }
}

pub fn model_discovery_urls(base: &str) -> [String; 2] {
    let trimmed = base.trim_end_matches('/');
    if let Some(prefix) = trimmed.strip_suffix("/models") {
        return [
            format!("{prefix}/openai/deployments?api-version={DEPLOYMENTS_API_VERSION}"),
            trimmed.to_string(),
        ];
    }
    let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    [
        format!("{root}/deployments?api-version={DEPLOYMENTS_API_VERSION}"),
        format!("{trimmed}/models"),
    ]
}

/// 组装转发给 Azure OpenAI 的请求头：使用 `api-key`，绝不发 `Authorization: Bearer`。
pub fn auth_headers(client_headers: &Value, api_key: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.retain(|h| {
        h.get("name")
            .and_then(Value::as_str)
            .is_none_or(|n| !n.eq_ignore_ascii_case("api-key"))
    });
    headers.push(header("api-key", api_key));
    headers
}

/// 构造元数据查询使用的 `api-key` JSON 请求头。
pub fn metadata_headers(api_key: &str) -> Vec<Value> {
    vec![
        header("accept", "application/json"),
        header("api-key", api_key),
    ]
}

/// 校验 API Key。
pub fn check_key(secret: &str) -> Result<String, PluginError> {
    check_non_blank_key(secret, "Azure OpenAI")
}

/// 解析 Azure `/deployments` 或 `/models` 响应。
fn is_active_deployment_status(obj: &serde_json::Map<String, Value>) -> bool {
    let Some(status) = obj
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return true;
    };
    status.eq_ignore_ascii_case("succeeded")
        || status.eq_ignore_ascii_case("running")
        || status.eq_ignore_ascii_case("active")
}

pub fn parse_models(
    base: &str,
    body: &Value,
    allowlist: Option<&[String]>,
) -> Result<Vec<Value>, PluginError> {
    let host = url_host_lower(base);
    let filtered_body = match body
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| body.as_array())
    {
        Some(items) => {
            let active: Vec<Value> = items
                .iter()
                .filter(|item| item.as_object().is_some_and(is_active_deployment_status))
                .cloned()
                .collect();
            json!({"data": active})
        }
        None => body.clone(),
    };
    let parsed =
        parse_openai_compatible_models(&filtered_body, &PROTOCOLS, &host, false, allowlist)?;
    let mut out = Vec::with_capacity(parsed.len());
    for mut item in parsed {
        let Some(obj) = item.as_object_mut() else {
            out.push(item);
            continue;
        };
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let underlying = obj
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != id)
            .map(str::to_string);
        if let Some(base_model) = underlying {
            if is_unsupported_catalog_model(&base_model, obj) {
                continue;
            }
            if let Some(media_kind) = classify_media_model(&base_model, obj) {
                apply_media_metadata(obj, media_kind);
            } else if let Some(pt) = infer_passthrough_protocol_from_id(&base_model) {
                let protos = vec![pt.to_string()];
                obj.remove("supported_apis");
                apply_pure_passthrough_metadata(obj, &protos, &protos);
            } else {
                let src = obj.clone();
                attach_reasoning_metadata(&base_model, &src, obj);
                if is_multimodal_image_model(&base_model, obj) {
                    attach_multimodal_image_capability(obj);
                }
            }
        }
        out.push(item);
    }
    Ok(out)
}

pub fn manual_deployments_fallback(allowlist: Option<&[String]>) -> Vec<Value> {
    let Some(list) = allowlist else {
        return Vec::new();
    };
    let items: Vec<Value> = list
        .iter()
        .map(|id| json!({"id": id, "object": "model", "owned_by": "azure"}))
        .collect();
    parse_openai_compatible_models(&json!({"data": items}), &PROTOCOLS, "", false, None)
        .unwrap_or_default()
}

/// `list-providers` 载荷。
pub fn providers_payload(raw_settings: &Value) -> Value {
    let mut desc = ProviderDescriptor::new(
        PROVIDER_ID,
        "Azure OpenAI",
        PROVIDER_ID,
        &PROTOCOLS,
        &["api_key"],
        false,
    )
    .brand_label("Azure OpenAI")
    .short_label("Azure")
    .aliases(&["azure-openai", "azure-foundry"])
    .console_url(CONSOLE_URL)
    .auth_methods(&[AuthMethodSpec::api_key()]);
    if let Ok(base) = configured_base(raw_settings) {
        desc = desc.default_base_url(base);
    }
    Value::Array(vec![desc.into_value()])
}

/// 声明式设置页（`zenpie-decl 1.1`）。
pub fn describe(raw_settings: &Value) -> Value {
    let resolved = configured_base(raw_settings).ok();
    let (summary, tone, endpoint_display) = match &resolved {
        Some(base) => (
            "Azure OpenAI 已配置 · 使用 /openai/v1 与 api-key 鉴权",
            "ok",
            base.clone(),
        ),
        None => (
            "请先配置 Azure 资源端点（endpoint）并放行对应域名",
            "neutral",
            "未配置".to_string(),
        ),
    };
    let allow_count = parse_simple_allowlist(raw_settings).map_or(0, |v| v.len());
    let notices: Vec<&str> = if resolved.is_none() {
        vec![
            "填写资源名（如 my-res）或完整地址（https://<resource>.openai.azure.com），并在宿主 granted_hosts 放行该域名。",
        ]
    } else {
        Vec::new()
    };
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Azure OpenAI 接口说明", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "相对上游路径"], "rows": [
                    ["/v1/chat/completions", "openai", "{base}/chat/completions"],
                    ["/v1/responses", "openai_responses", "{base}/responses"],
                    ["/v1/embeddings", "embeddings", "{base}/embeddings"]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Azure OpenAI 资源与密钥",
            "description": "配置你的 Azure OpenAI / AI Foundry 资源端点与 API 密钥（通过 api-key 请求头发送）。",
            "module": "default",
            "fields": [
                {
                    "key": "endpoint",
                    "label": "Azure 资源地址 / 名称",
                    "description": "支持资源名（my-resource）或完整 URL（https://<resource>.openai.azure.com），自动归一化为 /openai/v1。",
                    "group": "资源配置",
                    "kind": { "type": "text" },
                    "placeholder": "https://<resource>.openai.azure.com"
                },
                {
                    "key": "granted_hosts",
                    "label": "允许访问的 Azure 资源域名",
                    "description": "按最小权限原则，本插件不预放行任意外部主机；请在此放行你的 Azure 资源域名（如 <resource>.openai.azure.com）或自定义 APIM 网关域名。",
                    "group": "资源配置",
                    "kind": { "type": "allow_hosts" }
                },
                {
                    "key": "api_key",
                    "label": "Azure API 密钥",
                    "description": "来自 Azure Portal Keys and Endpoint，以 api-key 请求头发送。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "32位十六进制或 Foundry API Key"
                },
                {
                    "key": "models",
                    "label": "部署名称列表 / 白名单",
                    "description": "可选：填写 Azure 部署名（如 gpt-5-chat）；既用于过滤也作为数据面禁用枚举时的回退列表。",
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
                "description": "使用 api-key 查询 Azure 资源部署与模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": summary,
            "tone": tone,
            "items": [
                { "label": "归一化端点", "value": endpoint_display, "tone": tone, "mono": true },
                { "label": "手动部署数", "value": allow_count.to_string(), "tone": "neutral", "mono": true },
                { "label": "密钥标识", "value": "provider-azure/azure", "tone": "neutral", "mono": true }
            ],
            "notices": notices
        }
    })
}

#[cfg(target_arch = "wasm32")]
fn list_providers(args: Value) -> Option<Value> {
    wasm::list_providers(args)
}

#[cfg(not(target_arch = "wasm32"))]
fn list_providers(_: Value) -> Option<Value> {
    result(Ok(providers_payload(&json!({}))))
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "Azure OpenAI 仅支持通过 API 密钥接入，请在设置页中配置资源地址与密钥",
    quota_unsupported_msg: "Azure OpenAI 暂不提供统一余额查询接口",
);

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        is_confirmed_quota_exhaustion, is_json_error_envelope, key_outcome,
        key_outcome_for_response, retry_after_ms, str_of,
        wasm::{
            ForwardCall, acquire_valid_key, drop_req_body, forward_inference_call, http_json,
            http_status_error, pool_of as kit_pool_of, report_send_failure, run_test_connection,
            settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    pub fn list_providers(_: Value) -> Option<Value> {
        result(Ok(providers_payload(&settings("default"))))
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let cfg = settings("default");
            let base = configured_base(&cfg)?;
            let allowlist = parse_simple_allowlist(&cfg);
            let pool = kit_pool_of(&args, PROVIDER_ID);
            let (key_id, key) = acquire_valid_key(&pool, check_key)?;

            let mut last_err: Option<PluginError> = None;
            let mut last_outcome: Option<(&'static str, Option<u64>)> = None;
            for url in model_discovery_urls(&base) {
                let (status, resp_headers, parsed) = match http_json(
                    "GET",
                    &url,
                    metadata_headers(&key),
                    None,
                    METADATA_TIMEOUT_MS,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
                if (200..300).contains(&status) {
                    if is_json_error_envelope(&parsed) {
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
                            format!("获取 Azure OpenAI 模型列表失败（{url} 返回错误信封）"),
                        ));
                    }
                    host::keypool_report(&pool, &key_id, "ok", None);
                    let models = parse_models(&base, &parsed, allowlist.as_deref())?;
                    if !models.is_empty() {
                        return Ok(Value::Array(models));
                    }
                    continue;
                }
                let (outcome, retry) =
                    key_outcome_for_response(status, retry_after_ms(&resp_headers), Some(&parsed));
                if matches!(outcome, "unauthorized" | "quota-exhausted" | "rate-limited") {
                    host::keypool_report(&pool, &key_id, outcome, retry);
                    return Err(http_status_error(
                        outcome,
                        retry,
                        format!("获取 Azure OpenAI 模型列表失败（{url} 返回 {status}）"),
                    ));
                }
                last_outcome = Some((outcome, retry));
                last_err = Some(http_status_error(
                    outcome,
                    retry,
                    format!("获取 Azure OpenAI 模型列表失败（{url} 返回 {status}）"),
                ));
            }

            let manual = manual_deployments_fallback(allowlist.as_deref());
            if !manual.is_empty() {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(manual));
            }
            if let Some((outcome, retry)) = last_outcome {
                host::keypool_report(&pool, &key_id, outcome, retry);
            }
            Err(last_err.unwrap_or_else(|| {
                PluginError::internal(
                    "Azure OpenAI 未返回任何部署，请在设置的 models 中手动填写部署名称",
                )
            }))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let base = match configured_base(&settings("default")) {
                Ok(b) => b,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-azure 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(&base, gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-azure 不支持推理路径 `{gateway_path}`"
                )));
            };
            let pool = kit_pool_of(&args, PROVIDER_ID);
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
                    headers: auth_headers(&req["headers"], &key),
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
            &[PROVIDER_ID],
            "provider-azure 不支持该操作",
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
    use zenpie_plugins_kit::header_value;

    #[test]
    fn normalization_headers_models_and_ui_decl_validate() {
        assert!(is_azure_host("my-res.openai.azure.com"));
        assert!(is_azure_host("my-res.cognitiveservices.azure.com"));
        assert!(is_azure_host("my-res.services.ai.azure.com"));
        assert!(!is_azure_host(".openai.azure.com"));
        assert!(!is_azure_host("api.openai.com"));

        assert_eq!(
            normalize_azure_base("my-res").expect("bare name"),
            "https://my-res.openai.azure.com/openai/v1"
        );
        assert_eq!(
            normalize_azure_base(
                "https://my-res.cognitiveservices.azure.com/openai/deployments/gpt-5/chat/completions?api-version=2024-10-21"
            )
            .expect("classic url"),
            "https://my-res.cognitiveservices.azure.com/openai/v1"
        );
        assert_eq!(
            normalize_azure_base("https://apim.corp.example.com/openai/v1/").expect("apim"),
            "https://apim.corp.example.com/openai/v1"
        );
        assert!(normalize_azure_base("   ").is_err());

        let base = "https://my-res.openai.azure.com/openai/v1";
        assert_eq!(
            upstream_url(base, "/v1/chat/completions").as_deref(),
            Some("https://my-res.openai.azure.com/openai/v1/chat/completions")
        );
        assert_eq!(
            upstream_url(base, "/v1/responses").as_deref(),
            Some("https://my-res.openai.azure.com/openai/v1/responses")
        );
        assert_eq!(
            model_discovery_urls(base),
            [
                "https://my-res.openai.azure.com/openai/deployments?api-version=2022-12-01",
                "https://my-res.openai.azure.com/openai/v1/models",
            ]
        );

        let hdrs = Value::Array(auth_headers(
            &json!([
                header("authorization", "Bearer must-strip"),
                header("api-key", "old-key-strip"),
                header("user-agent", "codex/1.0")
            ]),
            "azure-secret-key",
        ));
        assert_eq!(
            header_value(&hdrs, "api-key").as_deref(),
            Some("azure-secret-key")
        );
        assert!(header_value(&hdrs, "authorization").is_none());
        assert_eq!(
            header_value(&hdrs, "user-agent").as_deref(),
            Some("codex/1.0")
        );

        let parsed = parse_models(base, &json!({"data": [{"id": "gpt-5-deploy"}]}), None)
            .expect("deployments");
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0]["protocols"],
            json!(["openai", "openai_responses"])
        );

        for cfg in [
            json!({}),
            json!({"endpoint": "my-res", "models": ["gpt-5"]}),
        ] {
            let raw = describe(&cfg);
            let fields = raw["config_schema"]["fields"].as_array().expect("fields");
            assert!(
                fields
                    .iter()
                    .any(|f| f["key"] == "granted_hosts" && f["kind"]["type"] == "allow_hosts"),
                "provider-azure must expose allow_hosts field"
            );
            let ui: PluginUiDescribe = serde_json::from_value(raw).expect("decl");
            validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
            validate_actions(&ui.actions).expect("actions");
            validate_status_view(ui.status.as_ref().expect("status")).expect("status");
        }
    }
}
