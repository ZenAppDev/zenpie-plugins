use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    header,
    media::{MAX_MEDIA_REQ_BYTES, MAX_MEDIA_RESP_BYTES},
    retry_after_ms, str_of,
    wasm::{
        acquire_key as acquire, acquire_valid_key, bearer_json_headers as bearer, drop_req_body,
        http, json_response, pool_of as kit_pool_of, read_body_bounded, report_send_failure,
        run_test_connection, settings,
    },
    without_headers,
};

use super::*;

/// 元数据请求（模型列表、详情、额度）的超时。
const METADATA_TIMEOUT_MS: u32 = 15_000;
/// 推理请求超时，与网关给单次请求的预算一致。
const CALL_TIMEOUT_MS: u64 = 600_000;
/// 读错误体的块大小。
const CHUNK: usize = 8 * 1024;

/// 解析当前生效的接入主机名与是否开启自动故障切换。
fn resolve_active_host(raw_settings: &Value) -> (&'static str, bool) {
    match EndpointDomain::parse(raw_settings) {
        EndpointDomain::Primary => (PRIMARY_DOMAIN, false),
        EndpointDomain::Fallback => (FALLBACK_DOMAIN, false),
        EndpointDomain::Auto => {
            let cached = host::storage_read(ACTIVE_DOMAIN_MEM_KEY)
                .ok()
                .flatten()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .map(|s| s.trim().to_ascii_lowercase());
            if cached.as_deref() == Some(FALLBACK_DOMAIN) {
                (FALLBACK_DOMAIN, true)
            } else {
                (PRIMARY_DOMAIN, true)
            }
        }
    }
}

/// 将自动模式最近成功的备用主机写入易失存储，避免后续请求重复超时。
fn record_active_host(host: &'static str) {
    let _ = host::storage_write(ACTIVE_DOMAIN_MEM_KEY, host.as_bytes());
}

/// 发送可重放 HTTP 请求；在 `auto` 模式下遇连接/超时错误时自动切到另一域名立即重试一次。
fn http_with_failover<F>(
    is_auto: bool,
    active_host: &'static str,
    method: &str,
    make_url: F,
    headers: Vec<Value>,
    body: Option<&[u8]>,
    timeout_ms: u32,
) -> Result<(&'static str, u16, Value, Vec<u8>), PluginError>
where
    F: Fn(&str) -> String,
{
    match http(
        method,
        &make_url(active_host),
        headers.clone(),
        body,
        timeout_ms,
    ) {
        Ok((status, resp_headers, raw)) => Ok((active_host, status, resp_headers, raw)),
        Err(first_err) if is_auto && is_connect_failover_error(&first_err) => {
            let next = alternate_host(active_host);
            let (status, resp_headers, raw) =
                http(method, &make_url(next), headers, body, timeout_ms)?;
            record_active_host(next);
            Ok((next, status, resp_headers, raw))
        }
        Err(e) => Err(e),
    }
}

/// 发送可重放 `host::http_send` 请求；在 `auto` 模式下遇连接/超时错误自动切换另一域名并缓存。
fn http_send_buffered_with_failover<F>(
    is_auto: bool,
    active_host: &'static str,
    method: &str,
    make_url: F,
    headers: &[Value],
    body_bytes: Option<&[u8]>,
    timeout_ms: u64,
) -> Result<Value, PluginError>
where
    F: Fn(&str) -> String,
{
    let send_once = |host: &str| {
        let body_val = body_bytes
            .map(|b| json!(host::body_from_bytes(b)))
            .unwrap_or(Value::Null);
        host::http_send(&json!({
            "method": method,
            "url": make_url(host),
            "headers": headers,
            "body": body_val,
            "timeout-ms": timeout_ms,
        }))
    };
    match send_once(active_host) {
        Ok(resp) => Ok(resp),
        Err(first_err) if is_auto && is_connect_failover_error(&first_err) => {
            let next = alternate_host(active_host);
            let resp = send_once(next)?;
            record_active_host(next);
            Ok(resp)
        }
        Err(e) => Err(e),
    }
}

/// 请求要用哪个 KeyPool：网关在 `cred.pool` 里指定了就用它，否则用 provider 同名的池。
fn pool_of(args: &Value) -> String {
    kit_pool_of(args, str_of(args, "provider-id"))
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
    acquire_valid_key(pool, |secret| check_key(plan, secret))
}

/// 最近一次成功的模型详情响应落盘保存（非 `mem.` 前缀走持久存储），详情接口偶发失败时沿用，避免模型变体与搜索能力凭空消失。
const DETAILS_STORAGE_KEY: &str = "zenmux.model_details";

fn valid_model_details(body: &[u8]) -> Option<Value> {
    let v: Value = serde_json::from_slice(body).ok()?;
    if v.get("success") == Some(&Value::Bool(false)) || !v.get("data").is_some_and(Value::is_array)
    {
        return None;
    }
    Some(v)
}

fn cached_model_details() -> Option<Value> {
    let body = host::storage_read(DETAILS_STORAGE_KEY).ok().flatten()?;
    valid_model_details(&body)
}

/// 拉取公开模型详情接口（不发送 API Key）；失败或响应异常时返回 `None`，不影响基础模型目录。
fn fetch_model_details(host: &str) -> Option<Value> {
    let (status, _, body) = http(
        "GET",
        &model_details_url_for(host),
        vec![header("accept", "application/json")],
        None,
        METADATA_TIMEOUT_MS,
    )
    .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let v = valid_model_details(&body)?;
    let _ = host::storage_write(DETAILS_STORAGE_KEY, &body);
    Some(v)
}

pub fn list_providers(_: Value) -> Option<Value> {
    let raw = settings("default");
    let host = EndpointDomain::parse(&raw).display_host();
    result(Ok(providers_payload_for_host(host)))
}

fn load_models(
    plan: &Plan,
    pool: &str,
    raw_settings: &Value,
) -> Result<(Value, Option<Value>), PluginError> {
    let (key_id, key) = acquire_plan_key(plan, pool)?;
    let (active_host, is_auto) = resolve_active_host(raw_settings);
    let (used_host, status, headers, body) = match http_with_failover(
        is_auto,
        active_host,
        "GET",
        models_url_for,
        bearer(&key),
        None,
        METADATA_TIMEOUT_MS,
    ) {
        Ok(resp) => resp,
        Err(e) => {
            report_send_failure(pool, &key_id, &e);
            return Err(e);
        }
    };
    let err_ty = error_type(&body);
    // GET /api/v1/models 不涉及内容安全拦截；403 若非 safety_check_failed 均视为凭据无权
    let (outcome, retry) = if status == 403 && err_ty.as_deref() != Some("safety_check_failed") {
        ("unauthorized", None)
    } else {
        key_outcome(status, err_ty.as_deref(), retry_after_ms(&headers))
    };
    host::keypool_report(pool, &key_id, outcome, retry);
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
    let details = fetch_model_details(used_host).or_else(cached_model_details);
    Ok((v, details))
}

fn plan_section(plan: &Plan) -> &'static str {
    if plan.id == BUILDER.id {
        "builder"
    } else {
        "payg"
    }
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        let plan = plan_of(&args)?;
        let raw_settings = settings("default");
        let allowlist = parse_allowlist(&raw_settings, plan)?;
        if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
            return Ok(Value::Array(Vec::new()));
        }
        let custom = parse_custom_models(&raw_settings, plan_section(plan))?;
        let pool = pool_of(&args);
        let (v, details) = load_models(plan, &pool, &raw_settings)?;
        Ok(Value::Array(catalog_models_with_custom(
            &v,
            details.as_ref(),
            plan,
            allowlist.as_deref(),
            &custom,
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
    loop {
        match host::body_read_chunk(handle, &mut buf) {
            Ok(Some(n)) => {
                let keep = n.min(ERROR_BODY_CAP.saturating_sub(bytes.len()));
                bytes.extend_from_slice(&buf[..keep]);
            }
            Ok(None) => break,
            Err(e) => {
                host::body_drop(handle);
                return Err(e);
            }
        }
    }
    host::body_drop(handle);
    let rebuilt = host::body_from_bytes(&bytes);
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("body".into(), json!(rebuilt));
    }
    Ok((resp, error_type(&bytes)))
}

struct MediaCallCtx<'a> {
    pool: &'a str,
    key_id: &'a str,
    key: &'a str,
    active_host: &'static str,
    is_auto: bool,
}

/// 处理图像生成/编辑调用：Gemini 多模态模型转 Vertex `:generateContent` 并翻译响应，其余直通 `/api/v1/images/*`。
fn call_media_image(
    args: &Value,
    route: &MediaRoute,
    gateway_path: &str,
    ctx: &MediaCallCtx<'_>,
) -> Result<Value, PluginError> {
    let MediaCallCtx {
        pool,
        key_id,
        key,
        active_host,
        is_auto,
    } = *ctx;
    let raw_bytes = match args["req"].get("body").and_then(Value::as_u64) {
        Some(h) => read_body_bounded(
            h as u32,
            MAX_MEDIA_REQ_BYTES,
            "ZenMux 生图请求体超过 32 MiB 上限",
        )?,
        None => Vec::new(),
    };
    let req_json: Value = serde_json::from_slice(&raw_bytes)
        .map_err(|e| PluginError::invalid_input(format!("生图请求体不是合法 JSON：{e}")))?;
    let model = str_of(&req_json, "model").trim();
    let timeout_ms = args["req"]
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(CALL_TIMEOUT_MS);

    if is_gemini_multimodal_image_model(model) {
        let is_edit = matches!(route, MediaRoute::ImageEdits);
        let (vertex_url_template, vertex_body) =
            build_vertex_gemini_image_request_for(active_host, &req_json, is_edit)?;
        let suffix = vertex_url_template
            .strip_prefix(&format!("https://{active_host}"))
            .unwrap_or(vertex_url_template.as_str())
            .to_string();
        let payload = serde_json::to_vec(&vertex_body)
            .map_err(|e| PluginError::internal(format!("序列化生图请求失败：{e}")))?;
        let mut hdrs = without_headers(
            &Value::Array(auth_headers(&args["req"]["headers"], key, gateway_path)),
            &["content-type"],
        );
        hdrs.push(header("content-type", "application/json"));
        let resp = match http_send_buffered_with_failover(
            is_auto,
            active_host,
            "POST",
            |h| format!("https://{h}{suffix}"),
            &hdrs,
            Some(&payload),
            timeout_ms,
        ) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(pool, key_id, &e);
                return Err(e);
            }
        };
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let resp_body = match resp.get("body").and_then(Value::as_u64) {
            Some(h) => read_body_bounded(
                h as u32,
                MAX_MEDIA_RESP_BYTES,
                "ZenMux 生图响应体超过 64 MiB 上限",
            )?,
            None => Vec::new(),
        };
        let err_ty = if status >= 400 {
            error_type(&resp_body)
        } else {
            None
        };
        let (outcome, retry) =
            key_outcome(status, err_ty.as_deref(), retry_after_ms(&resp["headers"]));
        host::keypool_report(pool, key_id, outcome, retry);
        if status >= 400 {
            let err_handle = host::body_from_bytes(&resp_body);
            return Ok(json!({
                "status": status,
                "headers": resp.get("headers").cloned().unwrap_or(json!([])),
                "body": err_handle,
            }));
        }
        let upstream_json: Value = serde_json::from_slice(&resp_body)
            .map_err(|_| PluginError::internal("ZenMux Gemini 生图响应不是合法 JSON"))?;
        let normalized = translate_vertex_gemini_image_response(model, &upstream_json)?;
        return Ok(json_response(200, &normalized));
    }

    let hdrs = auth_headers(&args["req"]["headers"], key, gateway_path);
    let resp = match http_send_buffered_with_failover(
        is_auto,
        active_host,
        "POST",
        |h| direct_media_upstream_url_for(h, route),
        &hdrs,
        Some(&raw_bytes),
        timeout_ms,
    ) {
        Ok(r) => r,
        Err(e) => {
            report_send_failure(pool, key_id, &e);
            return Err(e);
        }
    };
    let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
    let (resp, err_ty) = if status == BODY_INSPECTED_STATUS {
        inspect_body(resp)?
    } else {
        (resp, None)
    };
    let (outcome, retry) = key_outcome(status, err_ty.as_deref(), retry_after_ms(&resp["headers"]));
    host::keypool_report(pool, key_id, outcome, retry);
    Ok(resp)
}

pub fn call(args: Value) -> Option<Value> {
    result((|| {
        let req = &args["req"];
        let plan = match plan_of(&args) {
            Ok(p) => p,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        let gateway_path = str_of(req, "url");
        let media_route = parse_media_route(method, gateway_path);
        let is_get_video = matches!(
            media_route,
            Some(MediaRoute::VideoStatus(_) | MediaRoute::VideoContent(_))
        );
        if method.eq_ignore_ascii_case("GET") && !is_get_video {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-zenmux 对 `{gateway_path}` 不支持 GET 方法"
            )));
        }
        if !is_allowed_inference_method(method) {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-zenmux 不支持方法 `{method}`"
            )));
        }
        let pool = pool_of(&args);
        let (key_id, key) = match acquire_plan_key(plan, &pool) {
            Ok(pair) => pair,
            Err(e) => {
                drop_req_body(req);
                return Err(e);
            }
        };
        let raw_settings = settings("default");
        let (active_host, is_auto) = resolve_active_host(&raw_settings);
        if let Some(route @ (MediaRoute::ImageGenerations | MediaRoute::ImageEdits)) =
            media_route.as_ref()
        {
            return call_media_image(
                &args,
                route,
                gateway_path,
                &MediaCallCtx {
                    pool: &pool,
                    key_id: &key_id,
                    key: &key,
                    active_host,
                    is_auto,
                },
            );
        }
        let Some(url) = upstream_url_for(active_host, gateway_path) else {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-zenmux 不支持推理路径 `{gateway_path}`（支持 {CHAT_PATH}、{RESPONSES_PATH}、{MESSAGES_PATH}、{EMBEDDINGS_PATH}、{RERANK_PATH}、{SYSTEMONE_PATH}、{IMAGES_GENERATIONS_PATH}、{VIDEOS_PATH} 与 /v1beta/models/{{vendor}}/{{model}}:{{generateContent|streamGenerateContent}}）"
            )));
        };
        let timeout_ms = req
            .get("timeout-ms")
            .and_then(Value::as_u64)
            .unwrap_or(CALL_TIMEOUT_MS);
        let hdrs = auth_headers(&req["headers"], &key, gateway_path);
        let resp = if is_get_video {
            drop_req_body(req);
            match http_send_buffered_with_failover(
                is_auto,
                active_host,
                "GET",
                |h| upstream_url_for(h, gateway_path).unwrap_or_else(|| url.clone()),
                &hdrs,
                None,
                timeout_ms,
            ) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(pool.as_str(), &key_id, &e);
                    return Err(e);
                }
            }
        } else {
            let body = req.get("body").cloned().unwrap_or(Value::Null);
            match host::http_send(&json!({
                "method": "POST",
                "url": url,
                "headers": hdrs,
                // 句柄直通：客户端请求体不进 Wasm 内存
                "body": body,
                "timeout-ms": timeout_ms,
            })) {
                Ok(r) => r,
                Err(e) => {
                    if is_auto && is_connect_failover_error(&e) {
                        record_active_host(alternate_host(active_host));
                    }
                    report_send_failure(pool.as_str(), &key_id, &e);
                    return Err(e);
                }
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
    use zenpie_plugins_kit::quota::QuotaReply;
    use zenpie_plugins_kit::wasm::is_unconfigured_error;

    result((|| {
        let plan = plan_of(&args)?;
        let pool = quota_pool_of(&args);
        let prefixes = MANAGEMENT_KEY_PREFIXES.join(" 或 ");
        let (key_id, secret) = match acquire(&pool) {
            Ok(pair) => pair,
            Err(e) if is_unconfigured_error(&e) => {
                let msg = match e.code.as_str() {
                    "invalid-input" => format!(
                        "查看额度需要 ZenMux 管理密钥（{prefixes} 开头）：请在设置页「管理密钥」中填入（分组 `{pool}`，可在 {MANAGEMENT_CONSOLE_URL} 创建）；不填不影响对话"
                    ),
                    "needs-reauth" => format!(
                        "密钥分组 `{pool}` 当前没有可用的 ZenMux 管理密钥（{prefixes} 开头）：请前往 {MANAGEMENT_CONSOLE_URL} 创建或更新管理密钥；不填不影响正常对话"
                    ),
                    _ => e.message,
                };
                return Ok(QuotaReply::unconfigured(msg)
                    .plan(plan.id)
                    .label(plan.label)
                    .quota_pool(Some(pool))
                    .into_value());
            }
            Err(e) => return Err(e),
        };
        let key = match check_management_key(&secret) {
            Ok(key) => key,
            Err(e) => {
                host::keypool_report(&pool, &key_id, "unauthorized", None);
                return Err(e);
            }
        };
        let raw_settings = settings("default");
        let (active_host, is_auto) = resolve_active_host(&raw_settings);
        let (_, status, headers, body) = match http_with_failover(
            is_auto,
            active_host,
            "GET",
            |h| usage_url_for(h, plan),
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
    result(Ok(describe_with_settings(&settings("default"))))
}

fn test_model_action(call: &Value) -> Option<Value> {
    result((|| {
        let inputs = call.get("inputs").unwrap_or(call);
        let raw_model = inputs
            .get("model_id")
            .or_else(|| call.get("model_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_input("请填写要测试的模型 ID（vendor/model）"))?;
        let raw_slug = inputs
            .get("provider_slug")
            .or_else(|| call.get("provider_slug"))
            .and_then(Value::as_str);
        let spec = ModelSpec::parse(raw_model)?.with_provider_slug(raw_slug)?;
        let explicit = inputs
            .get("provider_id")
            .or_else(|| call.get("provider_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let targets: Vec<&str> = match explicit {
            Some(id) => vec![id],
            None => vec![PAYG.id, BUILDER.id],
        };
        let raw_settings = settings("default");
        let mut last_err: Option<PluginError> = None;
        for target_id in targets {
            let Some(target) = plan(target_id) else {
                return Err(PluginError::invalid_input(format!(
                    "provider-zenmux 没有 `{target_id}` 这个 provider（可用：{}）",
                    PLANS.iter().map(|p| p.id).collect::<Vec<_>>().join("、")
                )));
            };
            let (models_body, details_body) = match load_models(target, target.id, &raw_settings) {
                Ok(pair) => pair,
                Err(e) => {
                    let try_next =
                        explicit.is_none() && zenpie_plugins_kit::wasm::is_unconfigured_error(&e);
                    last_err = Some(e);
                    if try_next {
                        continue;
                    }
                    break;
                }
            };
            let mut out = test_model_in_catalog(&spec, &models_body, details_body.as_ref())?;
            out["provider_id"] = json!(target.id);
            return Ok(out);
        }
        Err(last_err.unwrap_or_else(|| PluginError::internal("测试模型未返回结果")))
    })())
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let (call, action) = zenpie_plugins_kit::action_call(&args);
    if action == "test_model" {
        return test_model_action(call);
    }
    run_test_connection(
        &args,
        &[PAYG.id, BUILDER.id],
        "provider-zenmux 不支持该操作",
        |pid| models(json!({ "provider-id": pid, "cred": {} })),
    )
}
