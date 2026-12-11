use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    header, retry_after_ms, str_of,
    wasm::{
        acquire_key as acquire, bearer_json_headers as bearer, http, report_send_failure, settings,
    },
};

use super::*;

/// 元数据请求（模型列表、详情、额度）的超时。
const METADATA_TIMEOUT_MS: u32 = 15_000;
/// 推理请求超时，与网关给单次请求的预算一致。
const CALL_TIMEOUT_MS: u64 = 600_000;
/// 读错误体的块大小。
const CHUNK: usize = 8 * 1024;

/// 请求要用哪个 KeyPool：网关在 `cred.pool` 里指定了就用它，否则用 provider 同名的池。
fn pool_of(args: &Value) -> String {
    let pool = str_of(&args["cred"], "pool");
    if pool.is_empty() {
        str_of(args, "provider-id").to_string()
    } else {
        pool.to_string()
    }
}

/// 请求对应的计费方式；不认识的 provider id 是入参错误。
fn plan_of(args: &Value) -> Result<&'static Plan, PluginError> {
    let id = str_of(args, "provider-id");
    plan(id).ok_or_else(|| {
        PluginError::invalid_input(format!(
            "provider-zenmux 没有 `{id}` 这个 provider（可用：{}）",
            PLANS.iter().map(|p| p.id).collect::<Vec<_>>().join("、")
        ))
    })
}

/// 领一把该计费方式的推理 Key；前缀或格式不符就标记失效，不发任何请求。
fn acquire_plan_key(plan: &Plan, pool: &str) -> Result<(String, String), PluginError> {
    let (key_id, secret) = acquire(pool)?;
    match check_key(plan, &secret) {
        Ok(key) => Ok((key_id, key)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

/// 拉取公开模型详情接口（不发送 API Key）；失败或响应异常时返回 `None`，不影响基础模型目录。
fn fetch_model_details() -> Option<Value> {
    let (status, _, body) = http(
        "GET",
        MODEL_DETAILS_URL,
        vec![header("accept", "application/json")],
        None,
        METADATA_TIMEOUT_MS,
    )
    .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let v: Value = serde_json::from_slice(&body).ok()?;
    if v.get("success") == Some(&Value::Bool(false)) || !v.get("data").is_some_and(Value::is_array)
    {
        return None;
    }
    Some(v)
}

pub fn list_providers(_: Value) -> Option<Value> {
    result(Ok(providers_payload()))
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        let plan = plan_of(&args)?;
        let allowlist = parse_allowlist(&settings("default"), plan)?;
        if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
            return Ok(Value::Array(Vec::new()));
        }
        let pool = pool_of(&args);
        let (key_id, key) = acquire_plan_key(plan, &pool)?;
        let (status, headers, body) =
            match http("GET", MODELS_URL, bearer(&key), None, METADATA_TIMEOUT_MS) {
                Ok(resp) => resp,
                Err(e) => {
                    report_send_failure(&pool, &key_id, &e);
                    return Err(e);
                }
            };
        let err_ty = error_type(&body);
        // GET /api/v1/models 不涉及内容安全拦截；403 若非 safety_check_failed 均视为凭据无权
        let (outcome, retry) = if status == 403 && err_ty.as_deref() != Some("safety_check_failed")
        {
            ("unauthorized", None)
        } else {
            key_outcome(status, err_ty.as_deref(), retry_after_ms(&headers))
        };
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            let message = format!("获取 ZenMux 模型列表失败：上游返回 {status}");
            return Err(match outcome {
                "unauthorized" => PluginError::new("unauthorized", message),
                "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(message, retry),
                _ => PluginError::internal(message),
            });
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("ZenMux 模型列表不是合法 JSON"))?;
        if !v.get("data").is_some_and(Value::is_array) {
            return Err(PluginError::internal("ZenMux 模型列表缺少 data 数组"));
        }
        let details = fetch_model_details();
        Ok(Value::Array(catalog_models(
            &v,
            details.as_ref(),
            plan,
            allowlist.as_deref(),
        )))
    })())
}

/// 读完 `403` 的响应体（最多 [`ERROR_BODY_CAP`] 字节）再装回响应，取出 `error.type`。
/// ZenMux 的错误体是短 JSON，不必走流式改写路径。
fn inspect_body(mut resp: Value) -> Result<(Value, Option<String>), PluginError> {
    let Some(handle) = resp.get("body").and_then(Value::as_u64) else {
        return Ok((resp, None));
    };
    let handle = handle as u32;
    let mut bytes = Vec::new();
    let mut buf = [0u8; CHUNK];
    while let Some(n) = host::body_read_chunk(handle, &mut buf)? {
        let keep = n.min(ERROR_BODY_CAP.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&buf[..keep]);
    }
    host::body_drop(handle);
    let rebuilt = host::body_from_bytes(&bytes);
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("body".into(), json!(rebuilt));
    }
    Ok((resp, error_type(&bytes)))
}

pub fn call(args: Value) -> Option<Value> {
    result((|| {
        let plan = plan_of(&args)?;
        let req = &args["req"];
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        if !is_allowed_inference_method(method) {
            return Err(PluginError::invalid_input(format!(
                "provider-zenmux 推理接口只支持 POST，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        let url = upstream_url(gateway_path).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-zenmux 不支持推理路径 `{gateway_path}`（支持 {CHAT_PATH}、{RESPONSES_PATH}、{MESSAGES_PATH}、{EMBEDDINGS_PATH}、{RERANK_PATH}、{SYSTEMONE_PATH} 与 /v1beta/models/{{vendor}}/{{model}}:{{generateContent|streamGenerateContent}}）"
            ))
        })?;
        let pool = pool_of(&args);
        let (key_id, key) = acquire_plan_key(plan, &pool)?;
        let resp = match host::http_send(&json!({
            "method": "POST",
            "url": url,
            "headers": auth_headers(&req["headers"], &key, gateway_path),
            // 句柄直通：客户端请求体不进 Wasm 内存
            "body": req.get("body").cloned().unwrap_or(Value::Null),
            "timeout-ms": req.get("timeout-ms").and_then(Value::as_u64).unwrap_or(CALL_TIMEOUT_MS),
        })) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let (resp, error_type) = if status == BODY_INSPECTED_STATUS {
            inspect_body(resp)?
        } else {
            (resp, None)
        };
        let (outcome, retry) = key_outcome(
            status,
            error_type.as_deref(),
            retry_after_ms(&resp["headers"]),
        );
        host::keypool_report(&pool, &key_id, outcome, retry);
        // 响应句柄原样交回网关（流式 SSE 直通）；状态码由网关决定是否跨源回退
        Ok(resp)
    })())
}

/// 从管理接口错误体提取人类可读的错误摘要（支持 `{message}` 与 `{error: {message}}`）。
fn management_error_detail(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let msg = v
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| v.pointer("/error/message").and_then(Value::as_str))?
        .trim();
    (!msg.is_empty()).then(|| msg.to_string())
}

pub fn quota(args: Value) -> Option<Value> {
    result((|| {
        let plan = plan_of(&args)?;
        let pool = quota_pool_of(&args);
        let prefixes = MANAGEMENT_KEY_PREFIXES.join(" 或 ");
        let (key_id, secret) = acquire(&pool).map_err(|e| match e.code.as_str() {
            "invalid-input" => PluginError::invalid_input(format!(
                "查看额度需要 ZenMux 管理密钥（{prefixes} 开头）：请在设置页「管理密钥」中填入（分组 `{pool}`，可在 {MANAGEMENT_CONSOLE_URL} 创建）；不填不影响对话"
            )),
            "needs-reauth" => PluginError::new(
                "needs-reauth",
                format!(
                    "密钥分组 `{pool}` 当前没有可用的 ZenMux 管理密钥（{prefixes} 开头）：请前往 {MANAGEMENT_CONSOLE_URL} 创建或更新管理密钥；不填不影响正常对话"
                ),
            ),
            _ => e,
        })?;
        let key = match check_management_key(&secret) {
            Ok(key) => key,
            Err(e) => {
                host::keypool_report(&pool, &key_id, "unauthorized", None);
                return Err(e);
            }
        };
        let (status, headers, body) = match http(
            "GET",
            &format!("{API_BASE}/{}", plan.usage_path),
            bearer(&key),
            None,
            METADATA_TIMEOUT_MS,
        ) {
            Ok(resp) => resp,
            Err(e) => {
                report_send_failure(&pool, &key_id, &e);
                return Err(e);
            }
        };
        let (outcome, retry) = management_key_outcome(status, retry_after_ms(&headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            let detail = management_error_detail(&body);
            return Err(match outcome {
                "unauthorized" => {
                    PluginError::new("unauthorized", "ZenMux 管理 Key 无效或已被吊销")
                }
                "quota-exhausted" | "rate-limited" => {
                    PluginError::quota_exhausted("ZenMux 管理接口限流，请稍后再试", retry)
                }
                _ => PluginError::internal(match detail {
                    Some(msg) => format!("查询 ZenMux 额度失败：上游返回 {status}（{msg}）"),
                    None => format!("查询 ZenMux 额度失败：上游返回 {status}"),
                }),
            });
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("ZenMux 额度响应不是合法 JSON"))?;
        if v.get("success") == Some(&Value::Bool(false)) {
            let message = str_of(&v, "message").trim();
            return Err(PluginError::internal(if message.is_empty() {
                "查询 ZenMux 额度失败".to_string()
            } else {
                format!("查询 ZenMux 额度失败：{message}")
            }));
        }
        quota_view(plan, v.get("data").unwrap_or(&Value::Null))
    })())
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    if str_of(call, "action") != "test_connection" {
        return api_key_only(args);
    }
    let target_id = call
        .get("provider_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(PAYG.id);
    let Some(reply) = models(json!({ "provider-id": target_id, "cred": {} })) else {
        return result(Err(PluginError::internal("测试连接未返回结果")));
    };
    match zenpie_plugin::unwrap_result(reply) {
        Ok(list) => {
            let count = list.as_array().map_or(0, Vec::len);
            result(Ok(json!({
                "ok": true,
                "provider_id": target_id,
                "models_count": count,
                "message": format!("已连接到 {target_id}（获取到 {count} 个可用模型）。"),
            })))
        }
        Err(e) => result(Err(e)),
    }
}
