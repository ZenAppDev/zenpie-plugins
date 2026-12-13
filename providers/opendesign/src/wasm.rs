use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    header, retry_after_ms, str_of,
    wasm::{
        acquire_key as acquire, http_json, load_json, report_send_failure, save_json, settings,
    },
};

use super::*;

/// 控制面与元数据请求超时。
const CONTROL_TIMEOUT_MS: u32 = 20_000;
/// 推理请求默认超时，与网关预算对齐。
const CALL_TIMEOUT_MS: u64 = 600_000;
/// 流式 SSE 改写块大小。
const STREAM_CHUNK: usize = 8 * 1024;

fn pool_of(args: &Value) -> String {
    zenpie_plugins_kit::wasm::pool_of(args, PROVIDER_ID)
}

fn bearer_headers(token: &str) -> Vec<Value> {
    vec![header("authorization", &format!("Bearer {token}"))]
}

fn acquire_credential(pool: &str) -> Result<(String, Credential), PluginError> {
    let (key_id, secret) = acquire(pool)?;
    match parse_credential(&secret) {
        Ok(cred) => Ok((key_id, cred)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

/// 获取用于推理与模型列举的运行时 Key（支持 OAuth 双 Key 与裸 `sk-amr-…` API Key）。
fn acquire_runtime_key(pool: &str) -> Result<(String, String), PluginError> {
    let (key_id, cred) = acquire_credential(pool).map_err(|e| {
        if e.code == "invalid-input" {
            PluginError::invalid_input(format!(
                "尚未配置 Open Design 凭据：请通过浏览器设备码登录，或在设置页添加 API 密钥（分组 `provider-opendesign/{pool}`，sk-amr-…）"
            ))
        } else {
            e
        }
    })?;
    match cred.require_runtime_key() {
        Ok(k) => Ok((key_id, k.to_string())),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

pub fn authorize(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        validate_authorize_method(str_of(&args, "method"))?;
        let cfg = Settings::from_value(&settings("default"));
        let body = device_start_body(&cfg.device_host);
        let (status, _, resp) = http_json(
            "POST",
            &device_start_url(&cfg.control_base),
            Vec::new(),
            Some(&body),
            CONTROL_TIMEOUT_MS,
        )?;
        let started = interpret_device_start(status, &resp)?;
        let key = device_storage_key(&started.device_id);
        save_json(
            &key,
            &json!({
                "device_id": started.device_id,
                "device_secret": started.device_secret,
            }),
        )
        .map_err(|e| PluginError::internal(format!("暂存设备授权会话失败：{}", e.message)))?;
        Ok(started.public_payload)
    })())
}

pub fn finish(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let auth_id = str_of(&args, "auth-id").trim().to_string();
        if auth_id.is_empty() {
            return Err(PluginError::invalid_input(
                "缺少 auth-id（设备授权会话 ID）",
            ));
        }
        let storage_key = device_storage_key(&auth_id);
        let saved = load_json(&storage_key);
        let stored_secret = (str_of(&saved, "device_id") == auth_id)
            .then(|| str_of(&saved, "device_secret").trim().to_string())
            .filter(|s| !s.is_empty());
        let fallback_input = str_of(&args, "input").trim().to_string();
        let device_secret = stored_secret
            .or_else(|| (!fallback_input.is_empty()).then_some(fallback_input))
            .ok_or_else(|| {
                PluginError::new(
                    "needs-reauth",
                    "未找到对应的 Open Design 设备授权会话，请重新发起登录",
                )
            })?;

        let cfg = Settings::from_value(&settings("default"));
        let body = json!({ "deviceSecret": device_secret });
        let (status, _, resp) = http_json(
            "POST",
            &device_token_url(&cfg.control_base, &auth_id),
            Vec::new(),
            Some(&body),
            CONTROL_TIMEOUT_MS,
        )?;
        match interpret_device_poll(status, &resp) {
            DevicePoll::Approved(cred) => {
                let _ = host::storage_delete(&storage_key);
                Ok(cred.to_json())
            }
            DevicePoll::Pending => Err(PluginError::new("refused", "authorization_pending")),
            DevicePoll::Expired(msg) => {
                let _ = host::storage_delete(&storage_key);
                Err(PluginError::new("needs-reauth", msg))
            }
            DevicePoll::Transient(msg) => Err(PluginError::internal(msg)),
        }
    })())
}

/// 核验 OAuth 凭据在控制面是否仍有效；Open Design 密钥本身为长期有效，不轮换。
pub fn refresh(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let cred_arg = &args["cred"];
        let (pool_lease, cred) = if cred_arg.is_object()
            && (cred_arg.get("runtime_key").is_some()
                || cred_arg.get("runtimeKey").is_some()
                || cred_arg.get("control_key").is_some()
                || cred_arg.get("controlKey").is_some()
                || cred_arg.get("access").is_some()
                || cred_arg.get("control").is_some())
        {
            (None, parse_credential_json(cred_arg)?)
        } else if let Some(raw) = cred_arg.get("secret").and_then(Value::as_str) {
            (None, parse_credential(raw)?)
        } else {
            let pool = pool_of(&args);
            match acquire_credential(&pool) {
                Ok((key_id, cred)) => (Some((pool, key_id)), cred),
                Err(e) => return Err(e),
            }
        };

        let Some(control_key) = cred.control_key.as_deref() else {
            if let Some((pool, key_id)) = &pool_lease {
                host::keypool_report(pool, key_id, "ok", None);
            }
            return Err(PluginError::unsupported(
                "Open Design API Key 为长期密钥且无刷新流程；OAuth 账号凭据可通过 refresh 核验登录状态",
            ));
        };

        let cfg = Settings::from_value(&settings("default"));
        let url = format!("{}/api/v1/workspaces/current", cfg.control_base);
        let (status, headers, body) = match http_json(
            "GET",
            &url,
            bearer_headers(control_key),
            None,
            CONTROL_TIMEOUT_MS,
        ) {
            Ok(r) => r,
            Err(e) => {
                if let Some((pool, key_id)) = &pool_lease {
                    report_send_failure(pool, key_id, &e);
                }
                return Err(e);
            }
        };
        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        if let Some((pool, key_id)) = &pool_lease {
            host::keypool_report(pool, key_id, outcome, retry);
        }
        if status == 401 || status == 403 {
            return Err(PluginError::new(
                "needs-reauth",
                "Open Design 账号登录已失效，请重新通过 OAuth 设备码登录",
            ));
        }
        if status == 429 {
            return Err(PluginError::quota_exhausted(
                "Open Design 账号服务限流，请稍后再试",
                retry,
            ));
        }
        if status >= 400 {
            return Err(PluginError::internal(format!(
                "核验 Open Design 账号状态失败：账号服务返回 {status}（{}）",
                said(&body, "上游异常")
            )));
        }
        Ok(cred.to_json())
    })())
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let raw_settings = settings("default");
        let allowlist = parse_allowlist(&raw_settings)?;
        if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
            return Ok(Value::Array(Vec::new()));
        }
        let cfg = Settings::from_value(&raw_settings);
        let pool = pool_of(&args);
        let (key_id, runtime_key) = acquire_runtime_key(&pool)?;
        let url = format!("{}/models", cfg.api_base);
        let (status, headers, body) = match http_json(
            "GET",
            &url,
            bearer_headers(&runtime_key),
            None,
            CONTROL_TIMEOUT_MS,
        ) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };
        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            let detail = said(&body, &format!("上游返回 {status}"));
            let msg = format!("获取 Open Design 模型列表失败：{detail}");
            return Err(match outcome {
                "unauthorized" => PluginError::new("unauthorized", msg),
                "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(msg, retry),
                _ => PluginError::internal(msg),
            });
        }
        if !body.get("data").is_some_and(Value::is_array) {
            return Err(PluginError::internal("Open Design 模型列表缺少 data 数组"));
        }
        Ok(Value::Array(catalog_models(&body, allowlist.as_deref())))
    })())
}

pub fn call(args: Value) -> Option<Value> {
    let prepared = (|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let req = &args["req"];
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        if !is_allowed_inference_method(method) {
            return Err(PluginError::invalid_input(format!(
                "provider-opendesign 推理接口只支持 POST / GET，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        let endpoint = Endpoint::from_gateway_path(gateway_path).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-opendesign 不支持推理路径 `{gateway_path}`（支持 {CHAT_PATH}、{RESPONSES_PATH}、{MESSAGES_PATH}、{MESSAGES_COUNT_TOKENS_PATH}、{EMBEDDINGS_PATH}、{RERANK_PATH}、{SYSTEMONE_PATH} 与规范媒体路径 /v1/images/*、/v1/videos/*）"
            ))
        })?;
        if !endpoint.is_allowed_method(method) {
            return Err(PluginError::invalid_input(format!(
                "provider-opendesign 路径 `{gateway_path}` 只支持 {}，收到 `{method}`",
                endpoint.upstream_method()
            )));
        }
        let cfg = Settings::from_value(&settings("default"));
        let pool = pool_of(&args);
        let (key_id, runtime_key) = acquire_runtime_key(&pool)?;
        let body = if endpoint.upstream_method() == "GET" {
            if let Some(handle) = req.get("body").and_then(Value::as_u64) {
                host::body_drop(handle as u32);
            }
            Value::Null
        } else {
            req.get("body").cloned().unwrap_or(Value::Null)
        };
        let resp = match host::http_send(&json!({
            "method": endpoint.upstream_method(),
            "url": endpoint.upstream_url(&cfg.api_base),
            "headers": auth_headers(&req["headers"], &runtime_key, endpoint.clone()),
            // 请求体句柄零拷贝直通
            "body": body,
            "timeout-ms": req.get("timeout-ms").and_then(Value::as_u64).unwrap_or(CALL_TIMEOUT_MS),
        })) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let (outcome, retry) = key_outcome(status, retry_after_ms(&resp["headers"]));
        host::keypool_report(&pool, &key_id, outcome, retry);
        Ok((endpoint, status, resp))
    })();

    let (endpoint, status, resp) = match prepared {
        Ok(v) => v,
        Err(e) => return result(Err(e)),
    };

    // 仅在 2xx Anthropic /v1/messages SSE 流上增量修复 amr-link redacted_thinking 块；
    // 其余全部路径保持零拷贝 BodyHandle 直通。
    if !should_rewrite_messages_sse(endpoint, status, &resp["headers"]) {
        return result(Ok(resp));
    }
    let Some(upstream) = resp.get("body").and_then(Value::as_u64).map(|h| h as u32) else {
        return result(Ok(resp));
    };
    let (reader, writer) = host::body_new_pipe();
    let headers = rewritten_sse_headers(&resp["headers"]);
    host::early_return(&json!({
        "ok": {
            "status": status,
            "headers": headers,
            "body": reader,
        }
    }));

    let mut rewriter = ThinkingSseRewriter::new();
    let mut buf = vec![0u8; STREAM_CHUNK];
    loop {
        match host::body_read_chunk(upstream, &mut buf) {
            Ok(Some(n)) => {
                let out = rewriter.push(&buf[..n]);
                if !out.is_empty() && host::body_write_chunk(writer, &out).is_err() {
                    host::body_drop(upstream);
                    host::body_finish(writer, None);
                    return None;
                }
            }
            Ok(None) => break,
            Err(e) => {
                host::body_drop(upstream);
                host::body_finish(writer, Some(&e));
                return None;
            }
        }
    }
    let tail = rewriter.finish();
    if !tail.is_empty() {
        let _ = host::body_write_chunk(writer, &tail);
    }
    host::body_drop(upstream);
    host::body_finish(writer, None);
    None
}

pub fn quota(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::quota::QuotaReply;
    use zenpie_plugins_kit::wasm::is_unconfigured_error;

    result((|| {
        validate_provider_id(str_of(&args, "provider-id"))?;
        let cfg = Settings::from_value(&settings("default"));
        let pool = pool_of(&args);
        let (key_id, cred) = match acquire_credential(&pool) {
            Ok(pair) => pair,
            Err(e) if is_unconfigured_error(&e) => {
                let msg = if e.code == "invalid-input" {
                    "尚未配置 Open Design 凭据：请先通过浏览器设备码登录以查看 Design Plan 额度（仅填写 API 密钥不支持查询套餐额度）".to_string()
                } else {
                    e.message
                };
                return Ok(QuotaReply::unconfigured(msg)
                    .plan(PROVIDER_ID)
                    .label("Open Design")
                    .quota_pool(Some(pool))
                    .into_value());
            }
            Err(e) => return Err(e),
        };
        let control_key = match cred.require_control_key() {
            Ok(k) => k,
            Err(e) => {
                // API Key 对推理仍然有效，不能因查不到控制面额度而惩罚它
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(QuotaReply::unsupported(e.message)
                    .plan(PROVIDER_ID)
                    .label("Open Design")
                    .into_value());
            }
        };

        let ws_url = format!("{}/api/v1/workspaces/current", cfg.control_base);
        let (ws_status, ws_headers, ws_body) = match http_json(
            "GET",
            &ws_url,
            bearer_headers(control_key),
            None,
            CONTROL_TIMEOUT_MS,
        ) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };
        if ws_status >= 400 {
            let (outcome, retry) = key_outcome(ws_status, retry_after_ms(&ws_headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if ws_status == 429 {
                return Err(PluginError::quota_exhausted(
                    "Open Design 账号服务限流，请稍后再试",
                    retry,
                ));
            }
        }
        let ws = parse_workspace(ws_status, &ws_body)?;

        let preflight_url = format!(
            "{}/api/v1/workspaces/{}/billing/preflight",
            cfg.control_base,
            encode_path_segment(&ws.active_id)
        );
        let (pf_status, pf_headers, pf_body) = match http_json(
            "GET",
            &preflight_url,
            bearer_headers(control_key),
            None,
            CONTROL_TIMEOUT_MS,
        ) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };
        let (outcome, retry) = key_outcome(pf_status, retry_after_ms(&pf_headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if pf_status == 401 || pf_status == 403 {
            return Err(PluginError::new(
                "needs-reauth",
                "Open Design 拒绝了账号登录凭据，请重新通过 OAuth 设备码登录",
            ));
        }
        if pf_status == 429 {
            return Err(PluginError::quota_exhausted(
                "Open Design 额度查询被限流，请稍后再试",
                retry,
            ));
        }
        if !(200..300).contains(&pf_status) {
            return Err(PluginError::internal(format!(
                "读取 Open Design Design Plan 额度失败：账号服务返回 {pf_status}（{}）",
                said(&pf_body, "无响应内容")
            )));
        }

        // billing/summary 与 reset-cards 均为增量补充，失败时平滑降级
        let summary = http_json(
            "GET",
            &format!("{}/api/v1/billing/summary", cfg.control_base),
            bearer_headers(control_key),
            None,
            CONTROL_TIMEOUT_MS,
        )
        .ok()
        .filter(|(s, _, _)| (200..300).contains(s))
        .map(|(_, _, b)| b);

        let reset_cards = http_json(
            "GET",
            &format!(
                "{}/api/v1/reset-cards?limit=100&tab=available",
                cfg.control_base
            ),
            bearer_headers(control_key),
            None,
            CONTROL_TIMEOUT_MS,
        )
        .ok()
        .filter(|(s, _, _)| (200..300).contains(s))
        .and_then(|(_, _, b)| parse_reset_cards(&b));

        let user = cred.email.as_deref().or(cred.account_id.as_deref());
        Ok(quota_view(
            &pf_body,
            summary.as_ref(),
            reset_cards.as_ref(),
            ws.tier.as_deref(),
            user,
        ))
    })())
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    if str_of(call, "action") != "test_connection" {
        return result(Err(PluginError::unsupported(
            "Open Design 设置页仅支持测试连接，账号登录请使用授权登录入口",
        )));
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
                "message": format!("已连接到 Open Design（获取到 {count} 个可用模型）。"),
            })))
        }
        Err(e) => result(Err(e)),
    }
}
