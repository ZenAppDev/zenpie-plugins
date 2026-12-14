mod oauth_flow;

use zenpie_plugin::guest::host;
use zenpie_plugin::result;
use zenpie_plugins_kit::wasm::{
    acquire_key as acquire, drop_req_body, http, read_body_bounded, report_send_failure,
    run_test_connection, settings,
};
use zenpie_plugins_kit::{header, retry_after_ms, str_of};

use super::*;
use oauth_flow::resolve_key_or_report;
pub use oauth_flow::{authorize, finish, refresh};

const METADATA_TIMEOUT_MS: u32 = 15_000;
const CALL_TIMEOUT_MS: u64 = 600_000;
const CHUNK: usize = 8 * 1024;
const MAX_PAT_RETRY_BODY_BYTES: usize = 32 * 1024 * 1024;

fn current_settings() -> Result<PluginSettings, PluginError> {
    PluginSettings::parse(&settings("default"))
}

fn spec_of(args: &Value) -> Result<&'static ProviderSpec, PluginError> {
    let cfg = current_settings()?;
    let id = str_of(args, "provider-id");
    if let Some(spec) = resolve_provider(id, cfg) {
        return Ok(spec);
    }
    if let Some(disabled) = PROVIDERS.iter().find(|p| p.id == id) {
        return Err(PluginError::invalid_input(format!(
            "当前区域设置 `region = {}` 未启用 `{}`（请在插件设置切换 region 为 `{}` 或 `both`）",
            cfg.region.as_str(),
            disabled.id,
            disabled.site.region_code()
        )));
    }
    Err(PluginError::invalid_input(format!(
        "provider-glm 没有 `{id}` 这个 provider（可用：{}、glm、glm-coding、glm-payg）",
        visible_providers(cfg)
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>()
            .join("、")
    )))
}

fn pool_of(spec: &ProviderSpec, args: &Value) -> String {
    zenpie_plugins_kit::wasm::pool_of(args, spec.id)
}

fn unconfigured_pool_err(spec: &ProviderSpec, pool: &str, e: PluginError) -> PluginError {
    if e.code == "invalid-input" {
        let extra = if spec.supports_oauth() {
            " 或完成 ZCode OAuth 登录"
        } else {
            ""
        };
        PluginError::invalid_input(format!(
            "尚未配置 `{}` 凭据：请在设置页添加 API 密钥（分组 `{pool}`）{extra}",
            spec.id
        ))
    } else {
        e
    }
}

fn acquire_cred(
    spec: &ProviderSpec,
    pool: &str,
) -> Result<(String, StoredCredential), PluginError> {
    let (key_id, secret) = acquire(pool)?;
    match parse_stored_credential(spec, &secret) {
        Ok(cred) => Ok((key_id, cred)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

pub fn list_providers(_: Value) -> Option<Value> {
    result(current_settings().map(providers_payload))
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        let spec = spec_of(&args)?;
        let pool = pool_of(spec, &args);
        let (key_id, cred) = acquire_cred(spec, &pool)?;
        let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
        let url = format!("{}/models", spec.openai_base());

        let mut force_refresh = false;
        loop {
            let active_key = resolve_key_or_report(&pool, &key_id, &cred, force_refresh)?;
            let headers = vec![
                header("accept", "application/json"),
                header("authorization", &format!("Bearer {active_key}")),
            ];
            let (status, resp_headers, body) =
                match http("GET", &url, headers, None, METADATA_TIMEOUT_MS) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
            if matches!(status, 404 | 405) {
                host::keypool_report(&pool, &key_id, "ok", None);
                return Ok(Value::Array(curated_models(spec)));
            }
            if (200..300).contains(&status)
                && let Some(env) = parse_zhipu_envelope(&body)
            {
                let mapped_status = zhipu_code_status(env.code);
                if is_pat && mapped_status == 401 && !force_refresh {
                    force_refresh = true;
                    continue;
                }
                let (outcome, retry) = key_outcome(mapped_status, Some(env.code), None);
                host::keypool_report(&pool, &key_id, outcome, retry);
                return Err(match outcome {
                    "unauthorized" => PluginError::new("unauthorized", env.msg),
                    "quota-exhausted" | "rate-limited" => {
                        PluginError::quota_exhausted(env.msg, retry)
                    }
                    _ => PluginError::internal(env.msg),
                });
            }
            if is_pat && status == 401 && !force_refresh {
                force_refresh = true;
                continue;
            }
            let biz_code = if status >= 400 {
                extract_error_code(&body)
            } else {
                None
            };
            let (outcome, retry) = key_outcome(status, biz_code, retry_after_ms(&resp_headers));
            host::keypool_report(&pool, &key_id, outcome, retry);
            if status >= 400 {
                let message = format!("获取 GLM 模型列表失败：上游返回 {status}");
                return Err(match outcome {
                    "unauthorized" => PluginError::new("unauthorized", message),
                    "quota-exhausted" | "rate-limited" => {
                        PluginError::quota_exhausted(message, retry)
                    }
                    _ => PluginError::internal(message),
                });
            }
            let parsed: Value = serde_json::from_slice(&body)
                .map_err(|_| PluginError::internal("GLM 模型列表不是合法 JSON"))?;
            let merged = merge_upstream_models(spec, &parsed);
            return if merged.is_empty() {
                Ok(Value::Array(curated_models(spec)))
            } else {
                Ok(Value::Array(merged))
            };
        }
    })())
}

/// 检查 `/v1/responses` 的非流式 JSON `200` 响应体是否包裹了智谱业务拒绝信封。
/// 若响应体超过 64 KiB 则视为真实正常回复，拼接回句柄原样透传（不截断）。
fn inspect_responses_200(mut resp: Value) -> Result<(Value, u16, Option<i64>), PluginError> {
    let Some(handle) = resp.get("body").and_then(Value::as_u64) else {
        return Ok((resp, 200, None));
    };
    let handle = handle as u32;
    let mut bytes = Vec::new();
    let mut buf = [0u8; CHUNK];
    let mut exceeded = false;
    loop {
        match host::body_read_chunk(handle, &mut buf) {
            Ok(Some(n)) => {
                bytes.extend_from_slice(&buf[..n]);
                if bytes.len() > ENVELOPE_INSPECT_CAP {
                    exceeded = true;
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => {
                host::body_drop(handle);
                return Err(e);
            }
        }
    }
    if exceeded {
        let (read_h, write_h) = host::body_new_pipe();
        let mut pipe_err: Option<PluginError> = host::body_write_chunk(write_h, &bytes).err();
        if pipe_err.is_none() {
            loop {
                match host::body_read_chunk(handle, &mut buf) {
                    Ok(Some(n)) => {
                        if let Err(e) = host::body_write_chunk(write_h, &buf[..n]) {
                            pipe_err = Some(e);
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        pipe_err = Some(e);
                        break;
                    }
                }
            }
        }
        host::body_drop(handle);
        if let Some(err) = pipe_err {
            host::body_finish(write_h, Some(&err));
            host::body_drop(read_h);
            return Err(err);
        }
        host::body_finish(write_h, None);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("body".into(), json!(read_h));
        }
        return Ok((resp, 200, None));
    }
    host::body_drop(handle);
    if let Some(env) = parse_zhipu_envelope(&bytes) {
        let mapped = zhipu_code_status(env.code);
        let normalized = zhipu_error_body(&env);
        let rebuilt = host::body_from_bytes(&normalized);
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("status".into(), json!(mapped));
            obj.insert("body".into(), json!(rebuilt));
        }
        return Ok((resp, mapped, Some(env.code)));
    }
    let rebuilt = host::body_from_bytes(&bytes);
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("body".into(), json!(rebuilt));
    }
    Ok((resp, 200, None))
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
        if !is_allowed_inference_method(method) {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-glm 推理接口只支持 POST，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        let url = match upstream_url(spec, gateway_path) {
            Some(u) => u,
            None => {
                drop_req_body(req);
                return Err(
                    if gateway_path == RESPONSES_PATH && spec.plan == PlanKind::Payg {
                        PluginError::invalid_input(format!(
                            "`{}`（按量付费）不支持 {RESPONSES_PATH}，请改用 {CHAT_PATH} / {MESSAGES_PATH} 或切换到 Coding Plan",
                            spec.id
                        ))
                    } else {
                        PluginError::invalid_input(format!(
                            "provider-glm 不支持推理路径 `{gateway_path}`"
                        ))
                    },
                );
            }
        };
        let pool = pool_of(spec, &args);
        let (key_id, cred) = match acquire_cred(spec, &pool) {
            Ok(pair) => pair,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
        let timeout = req
            .get("timeout-ms")
            .and_then(Value::as_u64)
            .unwrap_or(CALL_TIMEOUT_MS);

        // PAT 模式可能因短期令牌过期触发一次 401 自动刷新重试，按上限读取请求体；
        // 普通 API Key / 持久化 OAuth Key 走零拷贝句柄直通（字节不进 Wasm 内存）。
        let buffered_req = if is_pat {
            match req.get("body").and_then(Value::as_u64) {
                Some(h) => Some(read_body_bounded(
                    h as u32,
                    MAX_PAT_RETRY_BODY_BYTES,
                    "GLM OAuth PAT 请求体超过 32 MiB 上限",
                )?),
                None => Some(Vec::new()),
            }
        } else {
            None
        };

        let mut force_refresh = false;
        loop {
            let active_key = resolve_key_or_report(&pool, &key_id, &cred, force_refresh)?;
            let body_val = match &buffered_req {
                Some(bytes) => json!(host::body_from_bytes(bytes)),
                None => req.get("body").cloned().unwrap_or(Value::Null),
            };
            let resp = match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": auth_headers(&req["headers"], &active_key, gateway_path),
                "body": body_val,
                "timeout-ms": timeout,
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let raw_status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
            let (resp, status, biz_code) = if raw_status == 200
                && matches!(gateway_path, RESPONSES_PATH | CHAT_PATH | MESSAGES_PATH)
                && should_inspect_responses_200(&resp["headers"])
            {
                inspect_responses_200(resp)?
            } else {
                (resp, raw_status, None)
            };
            if is_pat && status == 401 && !force_refresh {
                if let Some(h) = resp.get("body").and_then(Value::as_u64) {
                    host::body_drop(h as u32);
                }
                force_refresh = true;
                continue;
            }
            let (outcome, retry) = key_outcome(status, biz_code, retry_after_ms(&resp["headers"]));
            host::keypool_report(&pool, &key_id, outcome, retry);
            return Ok(resp);
        }
    })())
}

pub fn quota(args: Value) -> Option<Value> {
    use zenpie_plugins_kit::quota::QuotaReply;
    use zenpie_plugins_kit::wasm::is_unconfigured_error;

    result((|| {
        let spec = spec_of(&args)?;
        let pool = pool_of(spec, &args);
        let (key_id, cred) = match acquire_cred(spec, &pool) {
            Ok(pair) => pair,
            Err(e) => {
                let err = unconfigured_pool_err(spec, &pool, e);
                if is_unconfigured_error(&err) {
                    return Ok(QuotaReply::unconfigured(err.message)
                        .plan(spec.id)
                        .label(spec.label)
                        .quota_pool(Some(pool))
                        .into_value());
                }
                return Err(err);
            }
        };
        let is_pat = matches!(cred, StoredCredential::OAuthPat { .. });
        let origin = spec.site.api_origin();

        let mut force_refresh = false;
        loop {
            let active_key = resolve_key_or_report(&pool, &key_id, &cred, force_refresh)?;

            if spec.plan == PlanKind::Payg {
                let url = format!("{origin}/api/biz/account/query-customer-account-report");
                let (status, resp_headers, raw) = match http(
                    "GET",
                    &url,
                    vec![
                        header("accept", "application/json"),
                        header("authorization", &format!("Bearer {active_key}")),
                    ],
                    None,
                    METADATA_TIMEOUT_MS,
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        report_send_failure(&pool, &key_id, &e);
                        return Err(e);
                    }
                };
                let data = match unwrap_biz_envelope(status, &raw) {
                    Ok(d) => {
                        host::keypool_report(&pool, &key_id, "ok", None);
                        d
                    }
                    Err(e) => {
                        let biz_code = extract_error_code(&raw);
                        let mapped = biz_code.map(zhipu_code_status).unwrap_or(status);
                        if is_pat && mapped == 401 && !force_refresh {
                            force_refresh = true;
                            continue;
                        }
                        let (outcome, retry) =
                            key_outcome(mapped, biz_code, retry_after_ms(&resp_headers));
                        host::keypool_report(&pool, &key_id, outcome, retry);
                        return Err(e);
                    }
                };
                return payg_balance_view(spec, &data);
            }

            // Coding Plan：查 /api/monitor/usage/quota/limit + 可选 /api/biz/subscription/list
            let limit_url = format!("{origin}/api/monitor/usage/quota/limit");
            let (status, resp_headers, raw) = match http(
                "GET",
                &limit_url,
                vec![
                    header("accept", "application/json"),
                    header("authorization", &active_key),
                ],
                None,
                METADATA_TIMEOUT_MS,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
            let limit_data = match unwrap_biz_envelope(status, &raw) {
                Ok(d) => {
                    host::keypool_report(&pool, &key_id, "ok", None);
                    d
                }
                Err(e) => {
                    let biz_code = extract_error_code(&raw);
                    let mapped = biz_code.map(zhipu_code_status).unwrap_or(status);
                    if is_pat && mapped == 401 && !force_refresh {
                        force_refresh = true;
                        continue;
                    }
                    let (outcome, retry) =
                        key_outcome(mapped, biz_code, retry_after_ms(&resp_headers));
                    host::keypool_report(&pool, &key_id, outcome, retry);
                    return Err(e);
                }
            };
            let subs_data = http(
                "GET",
                &format!("{origin}/api/biz/subscription/list"),
                vec![
                    header("accept", "application/json"),
                    header("authorization", &active_key),
                ],
                None,
                METADATA_TIMEOUT_MS,
            )
            .ok()
            .and_then(|(s, _, b)| unwrap_biz_envelope(s, &b).ok());

            return Ok(coding_quota_view(spec, &limit_data, subs_data.as_ref()));
        }
    })())
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&settings("default"))))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let cfg = match current_settings() {
        Ok(c) => c,
        Err(e) => return result(Err(e)),
    };
    let candidates: Vec<&str> = visible_providers(cfg).into_iter().map(|p| p.id).collect();
    run_test_connection(
        &args,
        &candidates,
        "智谱 GLM 请在设置页调整区域与密钥，或使用浏览器授权登录",
        |id| models(json!({ "provider-id": id, "cred": {} })),
    )
}
