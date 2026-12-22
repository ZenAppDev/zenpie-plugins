//! `provider-copilot`：订阅类供应商（GitHub Copilot，OAuth 设备码流程）。
//!
//! - `authorize` → `POST {github_base}/login/device/code`，返回 `{auth_id, user_code, verification_uri, interval}`；
//! - `finish` → `POST {github_base}/login/oauth/access_token`；授权未完成返回 `refused`（`authorization_pending`），
//!   成功返回凭据 `{"github_token": ...}`，由宿主以 `enc:v1:` 存进 KeyPool；
//! - `call` → 用 GitHub token 换短期 Copilot token（`{api_base}/copilot_internal/v2/token`，缓存于插件存储），
//!   再调用 `{copilot_base}/chat/completions`；上游 `401` 时刷新 token 重试一次（插件没有时钟，不靠过期时间判断）。

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use zenpie_plugin::{PluginError, result};
use zenpie_plugins_kit::provider::{AuthMethodSpec, ProviderDescriptor};
use zenpie_plugins_kit::{
    canonical_supported_api, extract_model_protocols_and_apis, header, is_passthrough_protocol,
    join_url, str_of, without_headers,
};

/// 不透传给上游的请求头：客户端自带凭据与宿主保留/逐跳头（保留 `User-Agent` 等原生头）。
/// 不转发给上游的客户端凭据头与宿主保留 / 逐跳头（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::STRIPPED_HEADERS;

/// 网关路径 → Copilot API 上游地址（剥离前导 `/v1`，如 `/v1/embeddings` → `{copilot_base}/embeddings`）。
pub fn upstream_url(copilot_base: &str, gateway_path: &str) -> String {
    let suffix = gateway_path.strip_prefix("/v1").unwrap_or(gateway_path);
    join_url(copilot_base, suffix)
}

/// 校验并解析 Copilot 允许转发的推理路径（拒绝 `#`/`?` 注入与非允许路径）。
pub fn resolve_inference_url(copilot_base: &str, gateway_path: &str) -> Option<String> {
    if gateway_path.contains('#') || gateway_path.contains('?') {
        return None;
    }
    let allowed = matches!(
        gateway_path,
        "/v1/chat/completions"
            | "/chat/completions"
            | "/v1/responses"
            | "/responses"
            | "/v1/embeddings"
            | "/embeddings"
            | "/v1/rerank"
            | "/rerank"
            | "/v1/systemone"
            | "/systemone"
    );
    allowed.then(|| upstream_url(copilot_base, gateway_path))
}

/// 组装发往 Copilot API 的鉴权与标识请求头。
pub fn auth_headers(client_headers: &Value, token: &str) -> Vec<Value> {
    let mut headers = without_headers(client_headers, STRIPPED_HEADERS);
    headers.push(header("authorization", &format!("Bearer {token}")));
    headers.push(header(
        "editor-version",
        concat!("ZenPie/", env!("CARGO_PKG_VERSION")),
    ));
    headers.push(header("copilot-integration-id", "zenpie"));
    headers
}

/// 设置（纯函数解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// OAuth App client id（必填）。
    pub client_id: String,
    /// GitHub 站点。
    pub github_base: String,
    /// GitHub API。
    pub api_base: String,
    /// Copilot API。
    pub copilot_base: String,
}

impl Settings {
    /// 从模块设置解析。
    pub fn from(v: &Value) -> Self {
        let s = |k: &str, d: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .filter(|x| !x.is_empty())
                .unwrap_or(d)
                .trim_end_matches('/')
                .to_string()
        };
        Self {
            client_id: s("client_id", ""),
            github_base: s("github_base", "https://github.com"),
            api_base: s("api_base", "https://api.github.com"),
            copilot_base: s("copilot_base", "https://api.githubcopilot.com"),
        }
    }
}

/// `application/x-www-form-urlencoded` 编码（复用 `zenpie-plugins-kit`）。
pub use zenpie_plugins_kit::form_urlencoded as form;

/// 设备码换 token 的响应解释（纯函数）。
pub fn interpret_token_response(v: &Value) -> Result<Value, PluginError> {
    if let Some(t) = v.get("access_token").and_then(Value::as_str) {
        return Ok(json!({"github_token": t}));
    }
    match str_of(v, "error") {
        "authorization_pending" | "slow_down" => {
            Err(PluginError::new("refused", str_of(v, "error")))
        }
        "expired_token" | "access_denied" => {
            Err(PluginError::new("needs-reauth", str_of(v, "error")))
        }
        other => Err(PluginError::internal(format!("换取 token 失败：{other}"))),
    }
}

/// 解析 Copilot `GET /models` 响应并归一化对话与透传模型目录（纯函数）。
///
/// 保留对话模型与透传模型（如 `capabilities.type == "embeddings"` / `rerank` / `systemone`），
/// 过滤其它非对话非透传类型，避免新上线模型被误过滤。
pub fn parse_models_response(body: &Value) -> Result<Vec<Value>, PluginError> {
    let items = body
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| body.as_array())
        .ok_or_else(|| PluginError::internal("Copilot 模型列表缺少 data 数组"))?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let (extracted_protos, extracted_apis) = extract_model_protocols_and_apis(id, obj);
        let has_passthrough = extracted_protos.iter().any(|p| is_passthrough_protocol(p));
        if let Some(kind) = obj
            .get("capabilities")
            .and_then(|c| c.get("type"))
            .and_then(Value::as_str)
            && !kind.eq_ignore_ascii_case("chat")
            && !has_passthrough
        {
            continue;
        }
        if !seen.insert(id.to_string()) {
            continue;
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        let mut entry = Map::new();
        entry.insert("id".into(), json!(id));
        entry.insert("name".into(), json!(name));
        entry.insert("object".into(), json!("model"));
        entry.insert(
            "owned_by".into(),
            json!(
                obj.get("vendor")
                    .or_else(|| obj.get("owned_by"))
                    .and_then(Value::as_str)
                    .unwrap_or("github-copilot")
            ),
        );
        let pure_passthrough = !extracted_protos.is_empty()
            && extracted_protos.iter().all(|p| is_passthrough_protocol(p));
        if pure_passthrough {
            let pref_api = canonical_supported_api(&extracted_protos[0]).unwrap_or("embeddings");
            entry.insert("protocols".into(), json!(extracted_protos));
            entry.insert("supported_apis".into(), json!(extracted_apis));
            entry.insert("preferred_api".into(), json!(pref_api));
        } else {
            entry.insert("protocols".into(), json!(["openai", "openai_responses"]));
            entry.insert(
                "supported_apis".into(),
                json!(["chat.completions", "responses"]),
            );
            entry.insert("preferred_api".into(), json!("chat.completions"));
            entry.insert(
                "web_search".into(),
                json!({
                    "protocols": [],
                    "with_function_tools": false,
                    "quirks": [],
                }),
            );
        }
        if let Some(picker) = obj.get("model_picker_enabled").and_then(Value::as_bool) {
            entry.insert("model_picker_enabled".into(), json!(picker));
        }
        if let Some(limits) = obj
            .get("capabilities")
            .and_then(|c| c.get("limits"))
            .and_then(Value::as_object)
        {
            let mut limit = Map::new();
            if let Some(ctx) = limits
                .get("max_context_window_tokens")
                .or_else(|| limits.get("max_prompt_tokens"))
                .and_then(Value::as_u64)
            {
                limit.insert("context".into(), json!(ctx));
            }
            if let Some(max_out) = limits.get("max_output_tokens").and_then(Value::as_u64) {
                limit.insert("output".into(), json!(max_out));
            }
            if !limit.is_empty() {
                entry.insert("limit".into(), Value::Object(limit));
            }
        }
        if !pure_passthrough
            && let Some(supports) = obj
                .get("capabilities")
                .and_then(|c| c.get("supports"))
                .and_then(Value::as_object)
        {
            let tool_call = supports
                .get("tool_calls")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let vision = supports
                .get("vision")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let adaptive_thinking = supports
                .get("adaptive_thinking")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let thinking = supports
                .get("thinking")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let explicit_efforts: Vec<String> = supports
                .get("reasoning_effort")
                .or_else(|| supports.get("reasoning_efforts"))
                .or_else(|| obj.get("reasoning_efforts"))
                .and_then(Value::as_array)
                .map(|arr| {
                    let mut list = Vec::new();
                    for item in arr {
                        if let Some(raw) = item.as_str() {
                            let norm = raw.trim().to_ascii_lowercase();
                            if !norm.is_empty() && !list.contains(&norm) {
                                list.push(norm);
                            }
                        }
                    }
                    list
                })
                .unwrap_or_default();
            let reasoning_efforts: Vec<String> = if !explicit_efforts.is_empty() {
                explicit_efforts
            } else if adaptive_thinking {
                ["low", "medium", "high", "max"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            } else if thinking {
                ["low", "medium", "high"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            } else {
                Vec::new()
            };
            let reasoning = adaptive_thinking || thinking || !reasoning_efforts.is_empty();
            entry.insert(
                "capabilities".into(),
                json!({
                    "tool_call": tool_call,
                    "reasoning": reasoning,
                    "input": { "text": true, "image": vision },
                    "output": { "text": true },
                }),
            );
            if !reasoning_efforts.is_empty() {
                entry.insert("reasoning_efforts".into(), json!(reasoning_efforts));
            }
            if let Some(default_effort) = supports
                .get("default_reasoning_effort")
                .or_else(|| obj.get("default_reasoning_effort"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
            {
                entry.insert("default_reasoning_effort".into(), json!(default_effort));
            }
        }
        out.push(Value::Object(entry));
    }
    Ok(out)
}

zenpie_plugins_kit::export_provider_plugin!(
    list_providers: list_providers,
    authorize: wasm::authorize,
    finish: wasm::finish,
    models: wasm::models,
    call: wasm::call,
    ui_describe: wasm::ui_describe,
    ui_invoke_action: wasm::ui_invoke_action,
    unsupported_msg: "provider-copilot 不支持该操作",
);

fn list_providers(_: Value) -> Option<Value> {
    let auth_methods = [AuthMethodSpec::device_code("GitHub 设备码登录")];
    let desc = ProviderDescriptor::new(
        "copilot",
        "GitHub Copilot",
        "copilot",
        &["openai", "openai_responses"],
        &["device_code"],
        false,
    )
    .aggregator(true)
    .brand_label("GitHub Copilot")
    .short_label("Copilot")
    .aliases(&["github-copilot"])
    .plan("subscription", "Copilot 订阅")
    .default_base_url("https://api.githubcopilot.com")
    .console_url("https://github.com/settings/copilot")
    .auth_methods(&auth_methods);
    result(Ok(Value::Array(vec![desc.into_value()])))
}

/// 声明式设置页（兼容 1.0 `layout`/`nodes` + `zenpie-decl 1.1` `config_schema`/`actions`/`status`）。
pub fn describe_ui(settings: &Value) -> Value {
    let s = Settings::from(settings);
    let configured = !s.client_id.is_empty();
    let mut notices: Vec<String> = Vec::new();
    if !configured {
        notices.push("请先在下方填写 GitHub OAuth 应用的 Client ID，再发起设备码登录。".into());
    }
    json!({
        "layout": "form_settings",
        "nodes": [
            {"type": "key_value", "label": "登录方式", "value": "GitHub 浏览器设备码登录"},
            {"type": "key_value", "label": "凭据保存", "value": "加密保存在本机密钥库（copilot）"}
        ],
        "config_schema": {
            "title": "GitHub Copilot 设置",
            "description": "配置 GitHub OAuth 应用的 Client ID，以及可选的自定义接口地址。",
            "module": "default",
            "fields": [
                {
                    "key": "client_id",
                    "label": "GitHub OAuth 应用 Client ID",
                    "description": "发起 GitHub 浏览器设备码登录必填项。",
                    "group": "账号登录",
                    "kind": { "type": "text" },
                    "required": true,
                    "placeholder": "Iv1...."
                },
                {
                    "key": "copilot_token",
                    "label": "Copilot 登录凭据",
                    "description": "完成设备码登录后自动加密保存在本机密钥库中。",
                    "group": "账号登录",
                    "kind": { "type": "secret", "pool": "copilot" }
                },
                {
                    "key": "github_base",
                    "label": "GitHub 站点地址",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": "https://github.com",
                    "advanced": true
                },
                {
                    "key": "api_base",
                    "label": "GitHub API 地址",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": "https://api.github.com",
                    "advanced": true
                },
                {
                    "key": "copilot_base",
                    "label": "Copilot 接口地址",
                    "group": "高级地址设置",
                    "kind": { "type": "text" },
                    "default": "https://api.githubcopilot.com",
                    "advanced": true
                }
            ]
        },
        "actions": [
            {
                "id": "test_connection",
                "label": "测试连接",
                "description": "使用当前登录凭据获取 Copilot 可用模型列表。",
                "style": "default"
            }
        ],
        "status": {
            "summary": if configured { "已配置 OAuth 应用 · 可开始登录与对话" } else { "尚未填写 GitHub OAuth Client ID" },
            "tone": if configured { "ok" } else { "warn" },
            "items": [
                {
                    "label": "OAuth 应用配置",
                    "value": if configured { "已填写" } else { "未填写" },
                    "tone": if configured { "ok" } else { "warn" },
                    "mono": false
                },
                {
                    "label": "Copilot 接口地址",
                    "value": s.copilot_base,
                    "tone": "neutral",
                    "mono": true
                },
                {
                    "label": "密钥标识",
                    "value": "provider-copilot/copilot",
                    "tone": "neutral",
                    "mono": true
                }
            ],
            "notices": notices
        }
    })
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;
    use zenpie_plugin::guest::host;
    use zenpie_plugins_kit::provider::{
        is_post_only,
        oauth::{check_ascii_token, extract_oauth_error_detail},
    };
    use zenpie_plugins_kit::wasm::oauth::{
        load_cached_oauth_json, post_form_json, save_cached_oauth_json, with_oauth_refresh_lock,
    };
    use zenpie_plugins_kit::wasm::{
        drop_req_body, http, pool_of as kit_pool_of, read_body_bounded, report_send_failure,
        run_test_connection, settings,
    };
    use zenpie_plugins_kit::{
        header, key_outcome, key_outcome_for_response, parse_unix_timestamp_secs, retry_after_ms,
        sha256_hex,
    };

    const CONTROL_TIMEOUT_MS: u32 = 15_000;
    const CALL_TIMEOUT_MS: u64 = 600_000;
    const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
    const COPILOT_TOKEN_REFRESH_LEAD_SECS: u64 = 60;

    fn now_unix_secs(args: &Value) -> u64 {
        args.get("now-unix-secs")
            .and_then(Value::as_i64)
            .filter(|&n| n > 0)
            .map_or(0, |n| n as u64)
    }

    fn cfg() -> Result<Settings, PluginError> {
        let s = Settings::from(&settings("default"));
        if s.client_id.is_empty() {
            return Err(PluginError::invalid_input(
                "请先在插件设置中填写 GitHub OAuth App 的 client_id",
            ));
        }
        Ok(s)
    }

    fn post_form(url: &str, body: &str) -> Result<Value, PluginError> {
        let (status, _, v) = post_form_json(url, Vec::new(), body, CONTROL_TIMEOUT_MS)?;
        if status >= 400 {
            return Err(PluginError::internal(format!("{url} 返回 {status}")));
        }
        Ok(v)
    }

    pub fn authorize(_: Value) -> Option<Value> {
        result((|| {
            let s = cfg()?;
            let v = post_form(
                &format!("{}/login/device/code", s.github_base),
                &form(&[("client_id", &s.client_id), ("scope", "read:user")]),
            )?;
            if v.get("error").is_some_and(|e| !e.is_null()) {
                let detail = extract_oauth_error_detail(&v)
                    .unwrap_or_else(|| "GitHub 设备码登录初始化失败".into());
                return Err(PluginError::internal(detail));
            }
            let device_code = str_of(&v, "device_code").trim();
            let user_code = str_of(&v, "user_code").trim();
            let verification_uri = str_of(&v, "verification_uri").trim();
            if device_code.is_empty() || user_code.is_empty() || verification_uri.is_empty() {
                return Err(PluginError::internal(
                    "GitHub 设备码响应缺少 device_code / user_code / verification_uri",
                ));
            }
            Ok(json!({
                "auth_id": device_code, "user_code": user_code,
                "verification_uri": verification_uri, "interval": v["interval"], "expires_in": v["expires_in"],
            }))
        })())
    }

    pub fn finish(args: Value) -> Option<Value> {
        result((|| {
            let s = cfg()?;
            let body = form(&[
                ("client_id", &s.client_id),
                ("device_code", str_of(&args, "auth-id")),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ]);
            interpret_token_response(&post_form(
                &format!("{}/login/oauth/access_token", s.github_base),
                &body,
            )?)
        })())
    }

    fn load_fresh_cached_token(
        pool: &str,
        key_id: &str,
        seed_hash: &str,
        now: u64,
    ) -> Option<String> {
        let cached = load_cached_oauth_json(pool, key_id, seed_hash)?;
        let token = cached
            .get("token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        if now > 0
            && let Some(exp) = parse_unix_timestamp_secs(cached.get("expires_at"))
            && exp as u64 <= now.saturating_add(COPILOT_TOKEN_REFRESH_LEAD_SECS)
        {
            return None;
        }
        Some(token.to_string())
    }

    fn copilot_token(
        s: &Settings,
        pool: &str,
        key_id: &str,
        github_token: &str,
        force: bool,
        now: u64,
    ) -> Result<String, PluginError> {
        let seed_hash = sha256_hex(github_token.as_bytes());
        let stale = load_cached_oauth_json(pool, key_id, &seed_hash)
            .and_then(|v| v.get("token").and_then(Value::as_str).map(str::to_string));
        if !force && let Some(t) = load_fresh_cached_token(pool, key_id, &seed_hash, now) {
            return Ok(t);
        }
        with_oauth_refresh_lock(pool, key_id, now, |acquired| {
            if let Some(t) = load_fresh_cached_token(pool, key_id, &seed_hash, now)
                && (!force || stale.as_deref() != Some(t.as_str()))
            {
                return Ok(t);
            }
            if !acquired {
                return Err(PluginError::new(
                    "timeout",
                    "等待 Copilot 令牌刷新锁超时，请稍后重试",
                ));
            }
            let (status, headers, raw) = match http(
                "GET",
                &format!("{}/copilot_internal/v2/token", s.api_base),
                vec![
                    header("authorization", &format!("token {github_token}")),
                    header("accept", "application/json"),
                ],
                None,
                CONTROL_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(pool, key_id, &e);
                    return Err(e);
                }
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
            let (outcome, retry) =
                key_outcome_for_response(status, retry_after_ms(&headers), Some(&v));
            if status >= 400 {
                host::keypool_report(pool, key_id, outcome, retry);
                let msg = format!("换取 Copilot token 失败：{status}");
                return Err(match status {
                    401 | 403 => PluginError::new("needs-reauth", msg),
                    402 | 429 => PluginError::quota_exhausted(msg, retry),
                    _ => PluginError::internal(msg),
                });
            }
            let token = v
                .get("token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| PluginError::internal("Copilot token 响应缺少 token"))?;
            let expires_at = parse_unix_timestamp_secs(v.get("expires_at"));
            let mut payload = json!({"token": token});
            if let Some(exp) = expires_at {
                payload["expires_at"] = json!(exp);
            }
            save_cached_oauth_json(pool, key_id, &seed_hash, payload);
            Ok(token.to_string())
        })
    }

    fn pool_of(args: &Value) -> String {
        kit_pool_of(args, "copilot")
    }

    fn acquire_github_token(pool: &str) -> Result<(String, String), PluginError> {
        let (key_id, secret) = host::keypool_acquire(pool)?;
        let cred: Value = serde_json::from_str(&secret).unwrap_or(Value::Null);
        let raw_token = str_of(&cred, "github_token");
        if raw_token.is_empty() {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            return Err(PluginError::new(
                "needs-reauth",
                "Copilot 凭据缺少 github_token，请重新完成 OAuth 设备码登录",
            ));
        }
        match check_ascii_token(raw_token, "Copilot github_token") {
            Ok(tok) => Ok((key_id, tok)),
            Err(e) => {
                host::keypool_report(pool, &key_id, "unauthorized", None);
                Err(e)
            }
        }
    }

    pub fn models(args: Value) -> Option<Value> {
        result((|| {
            let s = Settings::from(&settings("default"));
            let pool = pool_of(&args);
            let now = now_unix_secs(&args);
            let (key_id, github_token) = acquire_github_token(&pool)?;
            let url = format!("{}/models", s.copilot_base);
            let mut force = false;
            loop {
                let token = copilot_token(&s, &pool, &key_id, &github_token, force, now)?;
                let headers = vec![
                    header("authorization", &format!("Bearer {token}")),
                    header("accept", "application/json"),
                    header(
                        "editor-version",
                        concat!("ZenPie/", env!("CARGO_PKG_VERSION")),
                    ),
                    header("copilot-integration-id", "zenpie"),
                    header("openai-intent", "conversation-panel"),
                ];
                let (status, resp_headers, raw) =
                    match http("GET", &url, headers, None, CONTROL_TIMEOUT_MS) {
                        Ok(r) => r,
                        Err(e) => {
                            report_send_failure(&pool, &key_id, &e);
                            return Err(e);
                        }
                    };
                if status == 401 && !force {
                    force = true;
                    continue;
                }
                let (outcome, retry) = key_outcome(status, retry_after_ms(&resp_headers));
                host::keypool_report(&pool, &key_id, outcome, retry);
                if status >= 400 {
                    let msg = format!("获取 Copilot 模型列表失败：上游返回 {status}");
                    return Err(match status {
                        401 | 403 => PluginError::new("needs-reauth", msg),
                        429 => PluginError::quota_exhausted(msg, retry),
                        _ => PluginError::internal(msg),
                    });
                }
                let body: Value = serde_json::from_slice(&raw)
                    .map_err(|_| PluginError::internal("Copilot 模型列表不是合法 JSON"))?;
                return Ok(Value::Array(parse_models_response(&body)?));
            }
        })())
    }

    pub fn call(args: Value) -> Option<Value> {
        result((|| {
            let req = &args["req"];
            let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
            if !is_post_only(method) {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-copilot 推理接口只支持 POST，收到 `{method}`"
                )));
            }
            let s = Settings::from(&settings("default"));
            let gateway_path = str_of(req, "url");
            let Some(url) = resolve_inference_url(&s.copilot_base, gateway_path) else {
                drop_req_body(req);
                return Err(PluginError::invalid_input(format!(
                    "provider-copilot 不支持推理路径 `{gateway_path}`"
                )));
            };
            let pool = pool_of(&args);
            let now = now_unix_secs(&args);
            let (key_id, github_token) = match acquire_github_token(&pool) {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let body = match req.get("body").and_then(Value::as_u64) {
                Some(h) => read_body_bounded(
                    h as u32,
                    MAX_REQUEST_BYTES,
                    "GitHub Copilot 请求体超过 32 MiB 上限",
                )?,
                None => Vec::new(),
            };
            let timeout_ms = req
                .get("timeout-ms")
                .and_then(Value::as_u64)
                .unwrap_or(CALL_TIMEOUT_MS);
            let mut force = false;
            loop {
                let token = copilot_token(&s, &pool, &key_id, &github_token, force, now)?;
                let headers = auth_headers(&req["headers"], &token);
                let resp = match host::http_send(&json!({
                    "method": "POST", "url": url, "headers": headers,
                    "body": host::body_from_bytes(&body), "timeout-ms": timeout_ms,
                })) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
                let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
                if status == 401 && !force {
                    if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                        host::body_drop(h as u32);
                    }
                    force = true;
                    continue;
                }
                let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
                host::keypool_report(&pool, &key_id, outcome, retry);
                return Ok(resp);
            }
        })())
    }

    pub fn ui_describe(_: Value) -> Option<Value> {
        result(Ok(describe_ui(&settings("default"))))
    }

    pub fn ui_invoke_action(args: Value) -> Option<Value> {
        run_test_connection(
            &args,
            &["copilot"],
            "provider-copilot 不支持该操作",
            |id| models(json!({ "provider-id": id, "cred": {} })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenpie_plugins_kit::{EMBEDDINGS_PATH, RERANK_PATH, SYSTEMONE_PATH};

    #[test]
    fn settings_defaults_and_overrides() {
        let d = Settings::from(&json!({}));
        assert_eq!(d.copilot_base, "https://api.githubcopilot.com");
        assert!(d.client_id.is_empty());
        let o = Settings::from(&json!({"client_id": "abc", "github_base": "http://127.0.0.1:9/"}));
        assert_eq!(o.github_base, "http://127.0.0.1:9");

        let ui: zenpie_decl::PluginUiDescribe =
            serde_json::from_value(describe_ui(&json!({}))).expect("zenpie-decl 1.1 envelope");
        zenpie_decl::validate_config_schema(ui.config_schema.as_ref().expect("schema"))
            .expect("valid schema");
        zenpie_decl::validate_actions(&ui.actions).expect("valid actions");
        let st = ui.status.as_ref().expect("status");
        zenpie_decl::validate_status_view(st).expect("valid status");
        assert_eq!(st.tone, zenpie_decl::StatusTone::Warn);
    }

    #[test]
    fn form_and_token_interpretation() {
        assert_eq!(
            form(&[("a", "x y"), ("grant_type", "urn:x:y")]),
            "a=x+y&grant_type=urn%3Ax%3Ay"
        );
        assert_eq!(
            interpret_token_response(&json!({"access_token": "gho_1"})).expect("ok"),
            json!({"github_token": "gho_1"})
        );
        assert_eq!(
            interpret_token_response(&json!({"error": "authorization_pending"}))
                .expect_err("pending")
                .code,
            "refused"
        );
        assert_eq!(
            interpret_token_response(&json!({"error": "expired_token"}))
                .expect_err("expired")
                .code,
            "needs-reauth"
        );
    }

    #[test]
    fn parse_models_filters_embeddings_and_normalizes_chat_models() {
        let body = json!({
            "data": [
                {
                    "id": "gpt-4.1",
                    "name": "GPT-4.1",
                    "vendor": "Azure OpenAI",
                    "model_picker_enabled": true,
                    "capabilities": {
                        "type": "chat",
                        "limits": {
                            "max_context_window_tokens": 128000,
                            "max_output_tokens": 16384
                        },
                        "supports": {
                            "tool_calls": true,
                            "vision": true,
                            "adaptive_thinking": false
                        }
                    }
                },
                {
                    "id": "claude-sonnet-4.5",
                    "name": "Claude Sonnet 4.5",
                    "vendor": "Anthropic",
                    "capabilities": {
                        "type": "chat",
                        "limits": { "max_prompt_tokens": 200000, "max_output_tokens": 64000 },
                        "supports": { "tool_calls": true, "vision": true, "thinking": true }
                    }
                },
                {
                    "id": "text-embedding-3-small",
                    "capabilities": { "type": "embeddings" }
                },
                {
                    "id": "legacy-code-edits",
                    "capabilities": { "type": "edits" }
                },
                {
                    "id": "gpt-4.1",
                    "name": "Duplicate"
                },
                {
                    "id": "future-copilot-next",
                    "name": "Future Next"
                }
            ]
        });
        let models = parse_models_response(&body).expect("parse ok");
        let ids: Vec<&str> = models
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str))
            .collect();
        assert_eq!(
            ids,
            [
                "gpt-4.1",
                "claude-sonnet-4.5",
                "text-embedding-3-small",
                "future-copilot-next"
            ]
        );
        assert_eq!(
            models[0]["limit"],
            json!({"context": 128000, "output": 16384})
        );
        assert_eq!(models[0]["capabilities"]["input"]["image"], json!(true));
        assert!(models[0].get("reasoning_efforts").is_none());
        assert_eq!(models[1]["capabilities"]["reasoning"], json!(true));
        assert_eq!(
            models[1]["reasoning_efforts"],
            json!(["low", "medium", "high"])
        );
        assert_eq!(models[2]["protocols"], json!(["embeddings"]));
        assert_eq!(models[2]["supported_apis"], json!(["embeddings"]));
        assert!(models[2].get("reasoning_efforts").is_none());
        assert_eq!(
            models[3]["protocols"],
            json!(["openai", "openai_responses"])
        );
    }

    #[test]
    fn parse_models_emits_real_reasoning_efforts_from_copilot_capabilities() {
        let body = json!({
            "data": [
                {
                    "id": "gpt-5",
                    "name": "GPT-5",
                    "capabilities": {
                        "type": "chat",
                        "supports": {
                            "tool_calls": true,
                            "reasoning_effort": ["Low", "medium", "high", "xhigh", "high"],
                            "default_reasoning_effort": "Medium"
                        }
                    }
                },
                {
                    "id": "claude-opus-4.6",
                    "name": "Claude Opus 4.6",
                    "capabilities": {
                        "type": "chat",
                        "supports": {
                            "tool_calls": true,
                            "adaptive_thinking": true
                        }
                    }
                },
                {
                    "id": "gpt-4o",
                    "name": "GPT-4o",
                    "capabilities": {
                        "type": "chat",
                        "supports": {
                            "tool_calls": true,
                            "adaptive_thinking": false,
                            "thinking": false
                        }
                    }
                }
            ]
        });
        let models = parse_models_response(&body).expect("parse ok");
        assert_eq!(models[0]["capabilities"]["reasoning"], json!(true));
        assert_eq!(
            models[0]["reasoning_efforts"],
            json!(["low", "medium", "high", "xhigh"])
        );
        assert_eq!(models[0]["default_reasoning_effort"], json!("medium"));

        assert_eq!(models[1]["capabilities"]["reasoning"], json!(true));
        assert_eq!(
            models[1]["reasoning_efforts"],
            json!(["low", "medium", "high", "max"])
        );

        assert_eq!(models[2]["capabilities"]["reasoning"], json!(false));
        assert!(models[2].get("reasoning_efforts").is_none());
    }

    #[test]
    fn passthrough_paths_and_headers_forward_cleanly() {
        let base = "https://api.githubcopilot.com";
        assert_eq!(
            upstream_url(base, EMBEDDINGS_PATH),
            "https://api.githubcopilot.com/embeddings"
        );
        assert_eq!(
            upstream_url(base, RERANK_PATH),
            "https://api.githubcopilot.com/rerank"
        );
        assert_eq!(
            upstream_url(base, SYSTEMONE_PATH),
            "https://api.githubcopilot.com/systemone"
        );
        let hdrs = Value::Array(auth_headers(
            &json!([
                header("x-api-key", "zpk_gateway_key"),
                header("authorization", "Bearer zpk_gateway_key"),
                header("content-type", "application/json")
            ]),
            "cp-tok-1",
        ));
        assert_eq!(
            zenpie_plugins_kit::header_value(&hdrs, "authorization").as_deref(),
            Some("Bearer cp-tok-1")
        );
        assert!(zenpie_plugins_kit::header_value(&hdrs, "x-api-key").is_none());
        assert_eq!(
            zenpie_plugins_kit::header_value(&hdrs, "copilot-integration-id").as_deref(),
            Some("zenpie")
        );
    }
}
