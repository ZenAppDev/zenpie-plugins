//! `provider-ollama`：自建局域网/内网与云端 Ollama 模型供应商（`provider` 多例槽位）。
//!
//! 支持免密连接局域网/Docker/内网 RFC1918 与 IPv6 ULA Ollama 服务，亦支持 `https://ollama.com` 或带认证反向代理；
//! 通过 `/api/tags`（回退 `/v1/models`）发现模型，并以零拷贝句柄直通 OpenAI 与 Anthropic 兼容推理端点。

use serde_json::{Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::{header, without_headers};

pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// Provider ID 与缺省 KeyPool 名。
pub const PROVIDER_ID: &str = "ollama";
/// 默认地址（可直接通过清单预置白名单访问；局域网用户可改为 `http://<LAN-IP>:11434` 并授权该主机）。
pub const DEFAULT_BASE_URL: &str = "https://ollama.com";
/// Anthropic 兼容接口默认版本头。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// 支持协议列表。
pub const PROTOCOLS: [&str; 2] = ["openai", "anthropic"];

/// 规范化 Ollama 服务根地址（去掉末尾 `/` 与可选 `/v1`）。
pub fn normalize_base_url(raw: &str) -> Result<String, PluginError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_BASE_URL.to_string());
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(PluginError::invalid_input(
            "Ollama Base URL 必须以 http:// 或 https:// 开头",
        ));
    }
    let no_slash = trimmed.trim_end_matches('/');
    let stripped = no_slash.strip_suffix("/v1").unwrap_or(no_slash);
    Ok(stripped.to_string())
}

/// 检查地址是否指向回环接口（宿主 SSRF 防护始终拦截回环地址，界面需主动提示用户改用局域网 IP）。
pub fn is_loopback_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let authority = rest.split('/').next().unwrap_or("");
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

/// 网关路径 → Ollama 上游 URL。
pub fn upstream_url(base_url: &str, gateway_path: &str) -> Option<String> {
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    match path {
        "/v1/chat/completions" | "/v1/responses" | "/v1/messages" | "/v1/embeddings" => {
            Some(format!("{base_url}{path}"))
        }
        _ => None,
    }
}

/// 组装转发给 Ollama 的请求头（API Key 可选；保留原生 `User-Agent` 并剥离逐跳头与客户端凭据）。
pub fn auth_headers(
    client_headers: &Value,
    api_key: Option<&str>,
    gateway_path: &str,
) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    let path = gateway_path.split('?').next().unwrap_or(gateway_path);
    if path == "/v1/messages" {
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

/// 解析 Ollama 原生 `/api/tags` 响应。
pub fn parse_tags_models(body: &Value, allowlist: Option<&[String]>) -> Option<Vec<Value>> {
    let models = body.get("models")?.as_array()?;
    let mut out = Vec::new();
    for item in models {
        let Some(id) = item
            .get("name")
            .or_else(|| item.get("model"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        let lower = id.to_ascii_lowercase();
        let is_reasoning = lower.contains("r1")
            || lower.contains("qwq")
            || lower.contains("deepseek-r")
            || lower.contains("thinking");
        let is_vision = lower.contains("vision")
            || lower.contains("vl")
            || lower.contains("llava")
            || lower.contains("gemma3");
        let is_embedding =
            lower.contains("embed") || lower.contains("bge") || lower.contains("nomic");
        out.push(json!({
            "id": id,
            "name": id,
            "protocols": PROTOCOLS,
            "supported_apis": if is_embedding {
                json!(["embeddings"])
            } else {
                json!(["chat.completions", "responses", "messages"])
            },
            "capabilities": {
                "reasoning": is_reasoning,
                "vision": is_vision,
                "tool_call": !is_embedding,
            },
        }));
    }
    Some(out)
}

/// 解析 OpenAI 兼容 `/v1/models` 响应（作为 `/api/tags` 不可用时的回退）。
pub fn parse_openai_models(body: &Value, allowlist: Option<&[String]>) -> Vec<Value> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(allow) = allowlist
            && !allow.iter().any(|a| a == id)
        {
            continue;
        }
        out.push(json!({
            "id": id,
            "name": id,
            "protocols": PROTOCOLS,
            "supported_apis": ["chat.completions", "responses", "messages", "embeddings"],
        }));
    }
    out
}

/// 声明式设置页（`zenpie-decl 1.1` `config_schema` / `actions` / `status`）。
pub fn describe(cfg: &Value) -> Value {
    let raw_base = cfg.get("base_url").and_then(Value::as_str).unwrap_or("");
    let (base_display, tone, notices) = match normalize_base_url(raw_base) {
        Ok(url) if is_loopback_url(&url) => (
            url,
            "warn",
            vec![
                "ZenPie's Wasm sandbox blocks loopback (127.0.0.1 / ::1) for SSRF protection. Bind Ollama to your LAN interface (OLLAMA_HOST=0.0.0.0:11434), set Base URL to http://<lan-ip>:11434, and add that IP under Additional Allowed Hosts.".to_string(),
            ],
        ),
        Ok(url) => (url, "ok", Vec::<String>::new()),
        Err(err) => (
            DEFAULT_BASE_URL.to_string(),
            "warn",
            vec![format!("Invalid base_url `{raw_base}`: {}", err.message)],
        ),
    };

    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "section", "title": "Ollama 兼容端点", "children": [
                {"type": "table", "columns": ["网关路径", "协议", "Ollama 上游"], "rows": [
                    ["/v1/chat/completions", "openai", format!("{base_display}/v1/chat/completions")],
                    ["/v1/responses", "openai", format!("{base_display}/v1/responses")],
                    ["/v1/messages", "anthropic", format!("{base_display}/v1/messages")],
                    ["/v1/embeddings", "openai", format!("{base_display}/v1/embeddings")]
                ]}
            ]}
        ],
        "config_schema": {
            "title": "Ollama Connection & Private-Network Options",
            "description": "Connect to a self-hosted LAN/intranet Ollama server (zero-auth) or Ollama Cloud. For LAN servers, add the server IP or hostname to Additional Allowed Hosts.",
            "module": "default",
            "fields": [
                {
                    "key": "base_url",
                    "label": "Ollama Base URL",
                    "description": "Base URL of your Ollama server (e.g. http://192.168.1.50:11434 for LAN or https://ollama.com for Cloud).",
                    "group": "Connection",
                    "kind": { "type": "text" },
                    "default": DEFAULT_BASE_URL,
                    "placeholder": "http://192.168.1.50:11434"
                },
                {
                    "key": "granted_hosts",
                    "label": "Additional Allowed Hosts",
                    "description": "Grant LAN/RFC1918 IPs or internal hostnames (e.g. 192.168.1.50 or ollama.lan) for self-hosted Ollama.",
                    "group": "Connection",
                    "kind": { "type": "allow_hosts" }
                },
                {
                    "key": "api_key",
                    "label": "Optional API Key",
                    "description": "Leave empty for unauthenticated LAN Ollama; set for Ollama Cloud or an authenticated reverse proxy.",
                    "group": "Authentication",
                    "kind": { "type": "secret", "pool": PROVIDER_ID },
                    "placeholder": "optional-bearer-token",
                    "advanced": true
                },
                {
                    "key": "models",
                    "label": "Model Allowlist",
                    "description": "Optional list of Ollama model tags to expose (leave empty for all available models).",
                    "group": "Options",
                    "kind": { "type": "string_list" },
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "Test Connection",
                "description": "Query Ollama `/api/tags` (or `/v1/models`) to verify connectivity and count installed models.",
                "style": "default"
            }
        ],
        "status": {
            "summary": format!("Ollama preset · {base_display}"),
            "tone": tone,
            "items": [
                { "label": "Base URL", "value": base_display, "tone": tone, "mono": true },
                { "label": "Private Network", "value": "enabled (RFC1918 / IPv6 ULA)", "tone": "ok", "mono": false },
                { "label": "Auth Mode", "value": "zero-auth (optional key)", "tone": "neutral", "mono": false }
            ],
            "notices": notices
        }
    })
}

zenpie_plugin::abi_section!("provider-plugin");
zenpie_plugin::export!("provider", "list-providers", list_providers);
zenpie_plugin::export!("provider", "authorize", no_oauth);
zenpie_plugin::export!("provider", "finish", no_oauth);
zenpie_plugin::export!("provider", "refresh", no_oauth);
zenpie_plugin::export!("provider", "models", models);
zenpie_plugin::export!("provider", "call", call);
zenpie_plugin::export!("provider", "quota", no_quota);
zenpie_plugin::export!("ui-decl", "describe", ui_describe);
zenpie_plugin::export!("ui-decl", "render-view", ui_describe);
zenpie_plugin::export!("ui-decl", "invoke-action", ui_invoke_action);

fn no_oauth(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "provider-ollama 面向自建/云端 Ollama，不使用 OAuth 授权",
    )))
}

fn no_quota(_: Value) -> Option<Value> {
    result(Err(PluginError::unsupported(
        "provider-ollama 不提供配额查询接口",
    )))
}

fn list_providers(_: Value) -> Option<Value> {
    result(Ok(json!([{
        "id": PROVIDER_ID,
        "name": "Ollama",
        "kind": PROVIDER_ID,
        "protocols": PROTOCOLS,
        "auth": ["none", "api_key"],
        "quota_supported": false,
    }])))
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::{
        key_outcome, retry_after_ms, str_of,
        wasm::{acquire_key, http, report_send_failure, settings},
    };

    const METADATA_TIMEOUT_MS: u32 = 10_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;

    fn pool_of(args: &Value) -> String {
        let pool = str_of(&args["cred"], "pool");
        if pool.is_empty() {
            PROVIDER_ID.to_string()
        } else {
            pool.to_string()
        }
    }

    fn optional_key(pool: &str) -> Option<(String, String)> {
        let (key_id, secret) = acquire_key(pool).ok()?;
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some((key_id, trimmed.to_string()))
        }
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
        let allowlist = cfg.get("models").and_then(Value::as_array).map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        });
        Ok((base, allowlist))
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        let cfg = settings("default");
        result(Ok(describe(&cfg)))
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let (base, allowlist) = configured_base_and_allowlist()?;
            let pool = pool_of(&args);
            let cred = optional_key(&pool);
            let key_ref = cred.as_ref().map(|(_, k)| k.as_str());

            let tags_url = format!("{base}/api/tags");
            let (status, _headers, body) = match http(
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
                && let Ok(v) = serde_json::from_slice::<Value>(&body)
                && let Some(parsed) = parse_tags_models(&v, allowlist.as_deref())
            {
                if let Some((key_id, _)) = &cred {
                    host::keypool_report(&pool, key_id, "ok", None);
                }
                return Ok(Value::Array(parsed));
            }
            if status == 401 || status == 403 {
                if let Some((key_id, _)) = &cred {
                    host::keypool_report(&pool, key_id, "unauthorized", None);
                }
                return Err(PluginError::new(
                    "unauthorized",
                    format!("Ollama 拒绝认证：HTTP {status}"),
                ));
            }

            // 回退到 OpenAI 兼容 `/v1/models`
            let fallback_url = format!("{base}/v1/models");
            let (fb_status, fb_headers, fb_body) = match http(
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
            let (outcome, retry) = key_outcome(fb_status, retry_after_ms(&fb_headers));
            if let Some((key_id, _)) = &cred {
                host::keypool_report(&pool, key_id, outcome, retry);
            }
            if fb_status >= 400 {
                return Err(PluginError::internal(format!(
                    "无法获取 Ollama 模型列表（/api/tags HTTP {status}，/v1/models HTTP {fb_status}）"
                )));
            }
            let v: Value = serde_json::from_slice(&fb_body)
                .map_err(|_| PluginError::internal("Ollama /v1/models 响应不是合法 JSON"))?;
            Ok(Value::Array(parse_openai_models(&v, allowlist.as_deref())))
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !method.eq_ignore_ascii_case("POST") {
                return Err(PluginError::invalid_input(format!(
                    "provider-ollama 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let (base, _) = configured_base_and_allowlist()?;
            let gateway_path = str_of(req, "url");
            let url = upstream_url(&base, gateway_path).ok_or_else(|| {
                PluginError::invalid_input(format!(
                    "provider-ollama 不支持推理路径 `{gateway_path}`"
                ))
            })?;
            let pool = pool_of(&args);
            let cred = optional_key(&pool);
            let key_ref = cred.as_ref().map(|(_, k)| k.as_str());
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], key_ref, gateway_path),
                "body": req.get("body").cloned().unwrap_or(Value::Null),
                "timeout-ms": req.get("timeout-ms").and_then(Value::as_u64).unwrap_or(CALL_TIMEOUT_MS),
            })) {
                Ok(r) => r,
                Err(e) => {
                    if let Some((key_id, _)) = &cred {
                        report_send_failure(&pool, key_id, &e);
                    }
                    return Err(e);
                }
            };
            if let Some((key_id, _)) = &cred {
                let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
                let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
                host::keypool_report(&pool, key_id, outcome, retry);
            }
            Ok(resp)
        })())
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        let call = args.get("call").unwrap_or(&args);
        if str_of(call, "action") != "test_connection" {
            return no_oauth(args);
        }
        let Some(reply) = models(json!({ "provider-id": PROVIDER_ID, "cred": {} })) else {
            return result(Err(PluginError::internal("测试连接未返回结果")));
        };
        match zenpie_plugin::unwrap_result(reply) {
            Ok(list) => {
                let count = list.as_array().map_or(0, Vec::len);
                result(Ok(json!({
                    "ok": true,
                    "provider_id": PROVIDER_ID,
                    "models_count": count,
                    "message": format!("Connected to Ollama ({count} models discovered)."),
                })))
            }
            Err(e) => result(Err(e)),
        }
    }
}

#[cfg(target_arch = "wasm32")]
use wasm::{call, models, ui_describe, ui_invoke_action};

#[cfg(not(target_arch = "wasm32"))]
fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&Value::Null)))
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
fn ui_invoke_action(_: Value) -> Option<Value> {
    None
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
                .expect("loopback warn");
        let status = loopback_ui.status.as_ref().expect("status");
        validate_status_view(status).expect("warn status");
        assert!(!status.notices.is_empty());
    }
}
