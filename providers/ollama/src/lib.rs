//! `provider-ollama`：自建局域网/内网与云端 Ollama 模型供应商（`provider` 多例槽位）。
//!
//! 支持免密连接本机回环（`127.0.0.1` / `localhost` / `::1`）、局域网/Docker/内网 RFC1918、CGNAT 与 IPv6 ULA Ollama 服务，
//! 亦支持 `https://ollama.com` 或带认证反向代理；通过 `/api/tags`（回退 `/v1/models`）发现模型，
//! 并以零拷贝句柄直通 OpenAI 与 Anthropic 兼容推理端点。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{
    catalog::{
        apply_media_metadata, attach_reasoning_metadata, classify_media_model,
        is_unsupported_catalog_model, parse_openai_compatible_models,
    },
    header,
    provider::{
        AuthMethodSpec, COUNT_TOKENS_PATH, DEFAULT_ANTHROPIC_VERSION, ProviderDescriptor,
        apply_pure_passthrough_metadata, is_anthropic_path, is_safe_gateway_path,
        normalize_http_base_url,
    },
    without_headers,
};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;
pub use zenpie_plugins_kit::provider::is_loopback_url;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "ollama";
/// 默认地址（可直接通过清单预置白名单访问；局域网用户可改为 `http://<LAN-IP>:11434` 并授权该主机）。
pub const DEFAULT_BASE_URL: &str = "https://ollama.com";
/// Anthropic 兼容接口默认版本头。
pub const ANTHROPIC_VERSION: &str = DEFAULT_ANTHROPIC_VERSION;
/// 支持协议列表。
pub const PROTOCOLS: [&str; 3] = ["openai", "openai_responses", "anthropic"];

/// 规范化 Ollama 服务根地址（去掉末尾 `/` 与可选 `/v1`）。
pub fn normalize_base_url(raw: &str) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_BASE_URL.to_string());
    }
    let normalized = normalize_http_base_url(trimmed, "Ollama Base URL")?;
    let stripped = normalized
        .strip_suffix("/v1")
        .or_else(|| normalized.strip_suffix("/api"))
        .unwrap_or(&normalized);
    Ok(stripped.to_string())
}

pub fn upstream_url(base_url: &str, gateway_path: &str) -> Option<String> {
    if !is_safe_gateway_path(gateway_path) {
        return None;
    }
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions"
        | "/v1/responses"
        | "/v1/messages"
        | COUNT_TOKENS_PATH
        | "/v1/embeddings" => Some(format!("{base_url}{path}")),
        _ => None,
    }
}

pub fn auth_headers(
    client_headers: &Value,
    api_key: Option<&str>,
    gateway_path: &str,
) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    if is_anthropic_path(gateway_path) {
        if let Some(key) = api_key.filter(|k| !k.is_empty()) {
            headers.push(header("x-api-key", key));
        }
        if zenpie_plugins_kit::header_value(client_headers, "anthropic-version").is_none() {
            headers.push(header("anthropic-version", ANTHROPIC_VERSION));
        }
    } else if let Some(key) = api_key.filter(|k| !k.is_empty()) {
        headers.push(header("authorization", &format!("Bearer {key}")));
    }
    headers
}

pub fn parse_tags_models(body: &Value, allowlist: Option<&[String]>) -> Option<Vec<Value>> {
    let models = body.get("models")?.as_array()?;
    let mut out = Vec::new();
    for item in models {
        let Some(item_obj) = item.as_object() else {
            continue;
        };
        let Some(id) = item_obj
            .get("name")
            .or_else(|| item_obj.get("model"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if is_unsupported_catalog_model(id, item_obj) {
            continue;
        }
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        if let Some(media_kind) = classify_media_model(id, item_obj) {
            let mut map = serde_json::Map::new();
            map.insert("id".into(), json!(id));
            map.insert("name".into(), json!(id));
            apply_media_metadata(&mut map, media_kind);
            out.push(Value::Object(map));
            continue;
        }
        let lower = id.to_ascii_lowercase();
        let is_embedding =
            lower.contains("embed") || lower.contains("bge") || lower.contains("nomic");
        if is_embedding {
            let mut map = serde_json::Map::new();
            map.insert("id".into(), json!(id));
            map.insert("name".into(), json!(id));
            apply_pure_passthrough_metadata(
                &mut map,
                &["embeddings".to_string()],
                &["embeddings".to_string()],
            );
            out.push(Value::Object(map));
            continue;
        }
        let mut entry = serde_json::Map::new();
        entry.insert("id".into(), json!(id));
        entry.insert("name".into(), json!(id));
        entry.insert("protocols".into(), json!(PROTOCOLS));
        entry.insert(
            "supported_apis".into(),
            json!(["chat.completions", "responses", "messages"]),
        );
        let mut caps = serde_json::Map::new();
        caps.insert("tool_call".into(), json!(true));
        if lower.contains("vision")
            || lower.contains("vl")
            || lower.contains("llava")
            || lower.contains("gemma3")
        {
            caps.insert("supports_images".into(), json!(true));
        }
        entry.insert("capabilities".into(), Value::Object(caps));
        attach_reasoning_metadata(id, item_obj, &mut entry);
        if (lower.contains("r1")
            || lower.contains("qwq")
            || lower.contains("deepseek-r")
            || lower.contains("thinking")
            || lower.contains("gpt-oss"))
            && let Some(c) = entry.get_mut("capabilities").and_then(Value::as_object_mut)
        {
            c.entry("reasoning").or_insert_with(|| json!(true));
        }
        out.push(Value::Object(entry));
    }
    Some(out)
}

pub fn parse_openai_models(
    body: &Value,
    allowlist: Option<&[String]>,
) -> Result<Vec<Value>, PluginError> {
    parse_openai_compatible_models(body, &PROTOCOLS, "", false, allowlist)
}

/// 声明式设置页（`zenpie-decl 1.1` `config_schema` / `actions` / `status`）。
pub fn describe(cfg: &Value) -> Value {
    let raw_base = cfg.get("base_url").and_then(Value::as_str).unwrap_or("");
    let (base_display, tone, notices) = match normalize_base_url(raw_base) {
        Ok(url) => (url, "ok", Vec::<String>::new()),
        Err(err) => (
            DEFAULT_BASE_URL.to_string(),
            "warn",
            vec![format!("服务地址 `{raw_base}` 格式不正确：{}", err.message)],
        ),
    };

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Ollama 接口与上游地址", "children": [
                {"type": "table", "columns": ["网关路径", "格式", "Ollama 地址"], "rows": [
                    ["/v1/chat/completions", "openai", format!("{base_display}/v1/chat/completions")],
                    ["/v1/responses", "openai", format!("{base_display}/v1/responses")],
                    ["/v1/messages", "anthropic", format!("{base_display}/v1/messages")],
                    [COUNT_TOKENS_PATH, "anthropic", format!("{base_display}{COUNT_TOKENS_PATH}")],
                    ["/v1/embeddings", "openai", format!("{base_display}/v1/embeddings")]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Ollama 连接设置",
            "description": "连接本机或局域网自建的 Ollama（免密钥）或 Ollama Cloud。连本机或局域网服务时，请把对应主机（如 127.0.0.1、localhost 或局域网 IP）加入下方白名单。",
            "module": "default",
            "fields": [
                {
                    "key": "base_url",
                    "label": "Ollama 服务地址",
                    "description": "填写本机/局域网 Ollama 地址（如 http://127.0.0.1:11434、http://192.168.1.50:11434）或云端地址（https://ollama.com）。",
                    "group": "连接设置",
                    "kind": { "type": "text" },
                    "default": DEFAULT_BASE_URL,
                    "placeholder": "http://127.0.0.1:11434"
                },
                {
                    "key": "granted_hosts",
                    "label": "允许访问的主机地址",
                    "description": "放行本机回环、局域网 IP 或内网域名（如 127.0.0.1、localhost、192.168.1.50、ollama.lan），用于连接自建 Ollama。",
                    "group": "连接设置",
                    "kind": { "type": "allow_hosts" }
                },
                {
                    "key": "api_key",
                    "label": "可选 API 密钥",
                    "description": "局域网自建 Ollama 留空即可；连接 Ollama Cloud 或带鉴权的反向代理时再填写。",
                    "group": "密钥配置",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "可选访问令牌",
                    "advanced": true
                },
                {
                    "key": "models",
                    "label": "模型白名单",
                    "description": "可选：仅展示列表中的 Ollama 模型名称（留空则展示全部可用模型）。",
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
                "description": "请求 Ollama /api/tags（或 /v1/models）验证连通性并统计可用模型数量。",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Ollama 已配置 · {base_display}"),
            "tone": tone,
            "items": [
                { "label": "服务地址", "value": base_display, "tone": tone, "mono": true },
                { "label": "本机与内网访问", "value": "已允许（支持本机回环与局域网地址）", "tone": "ok", "mono": false },
                { "label": "登录方式", "value": "免密钥（可按需填写密钥）", "tone": "neutral", "mono": false }
            ],
            "notices": notices
        }
    })
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    models: wasm::models,
    call: wasm::call,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    api_key_only_msg: "provider-ollama 面向自建/云端 Ollama，不使用 OAuth 授权",
    quota_unsupported_msg: "provider-ollama 不提供配额查询接口",
);

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(Value::Array(vec![
        ProviderDescriptor::new(
            PROVIDER_ID,
            "Ollama",
            PROVIDER_ID,
            &PROTOCOLS,
            &["none", "api_key"],
            false,
        )
        .brand_label("Ollama")
        .short_label("Ollama")
        .aliases(&["ollama-local"])
        .default_base_url(DEFAULT_BASE_URL)
        .console_url("https://ollama.com")
        .auth_methods(&[
            AuthMethodSpec::new("none", "免密钥（局域网/内网）", Some("none")),
            AuthMethodSpec::api_key(),
        ])
        .into_value(),
    ])))
}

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
            ForwardCall, drop_req_body, forward_inference_call, http_json, http_status_error,
            optional_key, pool_of as kit_pool_of, report_send_failure, run_test_connection,
            settings,
        },
    };

    const METADATA_TIMEOUT_MS: u32 = 10_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        kit_pool_of(args, PROVIDER_ID)
    }

    fn metadata_headers(api_key: Option<&str>) -> Vec<Value> {
        let mut headers = vec![header("accept", "application/json")];
        if let Some(key) = api_key {
            headers.push(header("authorization", &format!("Bearer {key}")));
        }
        headers
    }

    fn configured_base_and_allowlist() -> Result<(String, Option<Vec<String>>), PluginError> {
        let cfg = settings("default");
        let base = normalize_base_url(str_of(&cfg, "base_url"))?;
        Ok((base, parse_simple_allowlist(&cfg)))
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe(&settings("default"))))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let (base, allowlist) = configured_base_and_allowlist()?;
            let pool = pool_of(&args);
            let cred = optional_key(&pool)?;
            let key_ref = cred.as_ref().map(|(_, k)| k.as_str());

            let tags_url = format!("{base}/api/tags");
            let (status, tags_headers, body) = match http_json(
                "GET",
                &tags_url,
                metadata_headers(key_ref),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    if let Some((key_id, _)) = &cred {
                        report_send_failure(&pool, key_id, &e);
                    }
                    return Err(e);
                }
            };
            if status < 400
                && !is_json_error_envelope(&body)
                && let Some(parsed) = parse_tags_models(&body, allowlist.as_deref())
            {
                if let Some((key_id, _)) = &cred {
                    host::keypool_report(&pool, key_id, "ok", None);
                }
                return Ok(Value::Array(parsed));
            }
            if status >= 400 {
                let (tags_outcome, tags_retry) =
                    key_outcome_for_response(status, retry_after_ms(&tags_headers), Some(&body));
                if matches!(
                    tags_outcome,
                    "unauthorized" | "quota-exhausted" | "rate-limited"
                ) {
                    if let Some((key_id, _)) = &cred {
                        host::keypool_report(&pool, key_id, tags_outcome, tags_retry);
                    }
                    return Err(http_status_error(
                        tags_outcome,
                        tags_retry,
                        format!("Ollama /api/tags 请求失败：HTTP {status}"),
                    ));
                }
            }

            let fallback_url = format!("{base}/v1/models");
            let (fb_status, fb_headers, fb_body) = match http_json(
                "GET",
                &fallback_url,
                metadata_headers(key_ref),
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    if let Some((key_id, _)) = &cred {
                        report_send_failure(&pool, key_id, &e);
                    }
                    return Err(e);
                }
            };
            if fb_status < 400 && is_json_error_envelope(&fb_body) {
                let retry = retry_after_ms(&fb_headers);
                let outcome = if is_confirmed_quota_exhaustion(&fb_body) {
                    "quota-exhausted"
                } else {
                    "transient-error"
                };
                if let Some((key_id, _)) = &cred {
                    host::keypool_report(&pool, key_id, outcome, retry);
                }
                return Err(http_status_error(
                    outcome,
                    retry,
                    "Ollama /v1/models 返回错误信封".to_string(),
                ));
            }
            let (outcome, retry) =
                key_outcome_for_response(fb_status, retry_after_ms(&fb_headers), Some(&fb_body));
            if let Some((key_id, _)) = &cred {
                host::keypool_report(&pool, key_id, outcome, retry);
            }
            if fb_status >= 400 {
                return Err(http_status_error(
                    outcome,
                    retry,
                    format!(
                        "无法获取 Ollama 模型列表（/api/tags HTTP {status}，/v1/models HTTP {fb_status}）"
                    ),
                ));
            }
            Ok(Value::Array(parse_openai_models(
                &fb_body,
                allowlist.as_deref(),
            )?))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-ollama 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let (base, _) = match configured_base_and_allowlist() {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let gateway_path = str_of(req, "url");
            let Some(url) = upstream_url(&base, gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-ollama 不支持推理路径 `{gateway_path}`"
                )));
            };
            let pool = pool_of(&args);
            let cred = match optional_key(&pool) {
                Ok(cred) => cred,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let key_id = cred.as_ref().map(|(id, _)| id.as_str());
            let key_ref = cred.as_ref().map(|(_, k)| k.as_str());
            forward_inference_call(
                ForwardCall {
                    req,
                    method: "POST",
                    url: &url,
                    headers: auth_headers(&req["headers"], key_ref, gateway_path),
                    pool: &pool,
                    key_id,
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
            "provider-ollama 不支持该操作",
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
    fn base_url_models_and_ui_decl_validate() {
        assert_eq!(normalize_base_url("").expect("default"), DEFAULT_BASE_URL);
        assert_eq!(
            normalize_base_url("http://192.168.1.50:11434/v1/").expect("lan"),
            "http://192.168.1.50:11434"
        );
        assert!(normalize_base_url("ftp://192.168.1.50:11434").is_err());
        assert!(is_loopback_url("http://127.0.0.1:11434"));
        assert!(is_loopback_url("http://localhost:11434"));
        assert!(is_loopback_url("http://[::1]:11434"));
        assert!(!is_loopback_url("http://192.168.1.50:11434"));

        let models = parse_tags_models(
            &json!({"models": [{"name": "llama3.2:latest"}, {"name": "deepseek-r1:14b"}]}),
            None,
        )
        .expect("tags");
        assert_eq!(models.len(), 2);
        assert_eq!(models[1]["capabilities"]["reasoning"], true);

        let ui: PluginUiDescribe = serde_json::from_value(describe(&Value::Null)).expect("decl");
        validate_config_schema(ui.config_schema.as_ref().expect("schema")).expect("schema");
        validate_actions(&ui.actions).expect("actions");
        validate_status_view(ui.status.as_ref().expect("status")).expect("status");

        let loopback_ui: PluginUiDescribe =
            serde_json::from_value(describe(&json!({"base_url": "http://127.0.0.1:11434"})))
                .expect("loopback ok");
        let status = loopback_ui.status.as_ref().expect("status");
        validate_status_view(status).expect("ok status");
        assert!(status.notices.is_empty());

        let invalid_ui: PluginUiDescribe =
            serde_json::from_value(describe(&json!({"base_url": "ftp://127.0.0.1:11434"})))
                .expect("invalid warn");
        let invalid_status = invalid_ui.status.as_ref().expect("status");
        validate_status_view(invalid_status).expect("warn status");
        assert!(!invalid_status.notices.is_empty());
    }
}
