use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    retry_after_ms, str_of,
    wasm::{
        acquire_key as acquire, bearer_json_headers as bearer, http, report_send_failure, settings,
    },
};

use super::*;

/// 元数据请求（模型列表、额度）的超时。
const METADATA_TIMEOUT_MS: u32 = 15_000;
/// 推理请求超时，与网关给单次请求的预算一致。
const CALL_TIMEOUT_MS: u64 = 600_000;
/// 读错误体的块大小。
const CHUNK: usize = 8 * 1024;

/// 请求要用哪个 KeyPool：网关在 `cred.pool` 里指定了就用它，否则用解析后站点（`site.id`）同名的池。
///
/// 在 `region = "cn"` 模式下，即使调用方传 `provider-id = "minimax"`，解析后的 `site.id` 也是
/// `"minimax-cn"`，从而统一使用国内站 KeyPool，避免把残留的国际站 Key 发往国内站而被误判失效。
fn pool_of(args: &Value, site: &Site) -> String {
    let pool = str_of(&args["cred"], "pool");
    if !pool.is_empty() {
        pool.to_string()
    } else {
        site.id.to_string()
    }
}

/// 领一把格式合法的 MiniMax API Key；格式非法时标记失效，不发任何网络请求。
fn acquire_valid_key(pool: &str) -> Result<(String, String), PluginError> {
    let (key_id, secret) = acquire(pool)?;
    match check_key(&secret) {
        Ok(key) => Ok((key_id, key)),
        Err(e) => {
            host::keypool_report(pool, &key_id, "unauthorized", None);
            Err(e)
        }
    }
}

pub fn list_providers(_: Value) -> Option<Value> {
    result((|| {
        let cfg = Settings::parse(&settings("default"))?;
        Ok(Value::Array(
            cfg.active_sites()
                .into_iter()
                .map(|site| {
                    json!({
                        "id": site.id,
                        "name": site.label,
                        "kind": "minimax",
                        "region": site.region.as_str(),
                        "endpoint": format!("https://{}", site.host),
                        "protocols": PROTOCOLS,
                        "auth": ["api_key"],
                        "quota_supported": true,
                    })
                })
                .collect(),
        ))
    })())
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        let raw_settings = settings("default");
        let cfg = Settings::parse(&raw_settings)?;
        let site = cfg.resolve_site(str_of(&args, "provider-id"))?;
        let allowlist = parse_allowlist(&raw_settings, &site)?;
        if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
            return Ok(Value::Array(Vec::new()));
        }
        let pool = pool_of(&args, &site);
        let (key_id, key) = acquire_valid_key(&pool)?;
        let (status, headers, body) = match http(
            "GET",
            &site.models_url(),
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
        let base_err = base_resp_error(&body);
        let base_code = base_err.as_ref().map(|(c, _)| *c);
        let err_ty = error_type(&body);
        // GET /v1/models 不涉及内容安全拦截；403 非安全拦截均视为凭据无权
        let (outcome, retry) =
            if status == 403 && !routing::is_safety_error(base_code, err_ty.as_deref()) {
                ("unauthorized", None)
            } else {
                key_outcome(
                    status,
                    base_code,
                    err_ty.as_deref(),
                    retry_after_ms(&headers),
                )
            };
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 || base_err.is_some() {
            let detail = base_err
                .map(|(c, m)| {
                    if m.is_empty() {
                        format!("错误码 {c}")
                    } else {
                        format!("错误码 {c}：{m}")
                    }
                })
                .unwrap_or_else(|| format!("上游返回 {status}"));
            let message = format!("获取 {} 模型列表失败：{detail}", site.label);
            return Err(match outcome {
                "unauthorized" => PluginError::new("unauthorized", message),
                "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(message, retry),
                _ => PluginError::internal(message),
            });
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("MiniMax 模型列表不是合法 JSON"))?;
        if !v.get("data").is_some_and(Value::is_array) {
            return Err(PluginError::internal("MiniMax 模型列表缺少 data 数组"));
        }
        Ok(Value::Array(catalog_models(&v, allowlist.as_deref())))
    })())
}

/// 读完 `403` 的响应体（最多 [`ERROR_BODY_CAP`] 字节）再原样装回句柄，取出错误码与 `error.type`。
fn inspect_body(mut resp: Value) -> Result<(Value, Option<i64>, Option<String>), PluginError> {
    let Some(handle) = resp.get("body").and_then(Value::as_u64) else {
        return Ok((resp, None, None));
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
    let base_code = base_resp_error(&bytes).map(|(c, _)| c);
    let err_ty = error_type(&bytes);
    Ok((resp, base_code, err_ty))
}

fn json_response(status: u16, body: &Value) -> Value {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let handle = host::body_from_bytes(&bytes);
    json!({
        "status": status,
        "headers": [zenpie_plugins_kit::header("content-type", "application/json")],
        "body": handle,
    })
}

fn drop_req_body(req: &Value) {
    if let Some(handle) = req.get("body").and_then(Value::as_u64) {
        host::body_drop(handle as u32);
    }
}

fn read_req_json(req: &Value) -> Result<Value, PluginError> {
    let Some(handle) = req.get("body").and_then(Value::as_u64) else {
        return Ok(json!({}));
    };
    let raw = host::body_read_all(handle as u32)?;
    serde_json::from_slice(&raw)
        .map_err(|_| PluginError::invalid_input("媒体请求体必须是合法 JSON"))
}

fn send_minimax_json(
    method: &str,
    url: &str,
    key: &str,
    body: Option<&Value>,
    timeout_ms: u32,
    pool: &str,
    key_id: &str,
) -> Result<(u16, Value), PluginError> {
    let (status, headers, parsed) = match zenpie_plugins_kit::wasm::http_json(
        method,
        url,
        vec![zenpie_plugins_kit::header(
            "authorization",
            &format!("Bearer {key}"),
        )],
        body,
        timeout_ms,
    ) {
        Ok(r) => r,
        Err(e) => {
            report_send_failure(pool, key_id, &e);
            return Err(e);
        }
    };
    let raw_bytes = serde_json::to_vec(&parsed).unwrap_or_default();
    let base_code = base_resp_error(&raw_bytes).map(|(c, _)| c);
    let err_ty = error_type(&raw_bytes);
    let (outcome, retry) = key_outcome(
        status,
        base_code,
        err_ty.as_deref(),
        retry_after_ms(&headers),
    );
    host::keypool_report(pool, key_id, outcome, retry);
    Ok((status, parsed))
}

fn resolve_file_download_url(
    site: &Site,
    file_id: &str,
    key: &str,
    timeout_ms: u32,
    pool: &str,
    key_id: &str,
) -> Result<Option<String>, PluginError> {
    let retrieve_url = file_retrieve_url(site.host, file_id);
    let (status, body) =
        send_minimax_json("GET", &retrieve_url, key, None, timeout_ms, pool, key_id)?;
    if status >= 400 {
        return Ok(None);
    }
    Ok(extract_minimax_download_url(&body))
}

fn call_media(
    site: &Site,
    route: MediaRoute,
    req: &Value,
    pool: &str,
    key_id: &str,
    key: &str,
) -> Result<Value, PluginError> {
    let timeout_ms = req
        .get("timeout-ms")
        .and_then(Value::as_u64)
        .unwrap_or(CALL_TIMEOUT_MS)
        .min(u32::MAX as u64) as u32;
    match route {
        MediaRoute::ImageGenerations | MediaRoute::ImageEdits => {
            let is_edit = matches!(route, MediaRoute::ImageEdits);
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("image-01")
                .to_string();
            let body = build_minimax_image_request(&req_json, is_edit)?;
            let url = image_generation_url(site.host);
            let (status, upstream) =
                send_minimax_json("POST", &url, key, Some(&body), timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_minimax_image_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoCreate => {
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("MiniMax-Hailuo-02")
                .to_string();
            let body = build_minimax_video_request(&req_json)?;
            let url = video_generation_url(site.host);
            let (status, upstream) =
                send_minimax_json("POST", &url, key, Some(&body), timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_minimax_video_create_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoStatus(id) => {
            drop_req_body(req);
            let url = video_query_url(site.host, &id);
            let (status, upstream) =
                send_minimax_json("GET", &url, key, None, timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let prelim = translate_minimax_video_status_response(&id, &upstream, None);
            let download_url = if prelim["status"] == "completed"
                && let Some(fid) = prelim.get("file_id").and_then(Value::as_str)
            {
                resolve_file_download_url(site, fid, key, timeout_ms, pool, key_id)?
            } else {
                None
            };
            let normalized =
                translate_minimax_video_status_response(&id, &upstream, download_url.as_deref());
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoContent(id) => {
            drop_req_body(req);
            let url = video_query_url(site.host, &id);
            let (status, upstream) =
                send_minimax_json("GET", &url, key, None, timeout_ms, pool, key_id)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let prelim = translate_minimax_video_status_response(&id, &upstream, None);
            let Some(fid) = prelim.get("file_id").and_then(Value::as_str) else {
                return Ok(json_response(
                    409,
                    &json!({"error": {"message": "视频尚未生成完成或缺少 file_id"}}),
                ));
            };
            let Some(download_url) =
                resolve_file_download_url(site, fid, key, timeout_ms, pool, key_id)?
            else {
                return Ok(json_response(
                    409,
                    &json!({"error": {"message": "无法解析 MiniMax 视频下载地址"}}),
                ));
            };
            if !download_url.starts_with("https://") {
                return Err(PluginError::internal("MiniMax 返回了非 HTTPS 视频地址"));
            }
            let mut dl_headers = Vec::new();
            if let Some(range) = zenpie_plugins_kit::header_value(&req["headers"], "range") {
                dl_headers.push(zenpie_plugins_kit::header("range", &range));
            }
            if download_url.starts_with(&format!("https://{}/", site.host)) {
                dl_headers.push(zenpie_plugins_kit::header(
                    "authorization",
                    &format!("Bearer {key}"),
                ));
            }
            let resp = match host::http_send(&json!({
                "method": "GET",
                "url": download_url,
                "headers": dl_headers,
                "body": Value::Null,
                "timeout-ms": timeout_ms,
            })) {
                Ok(r) => r,
                Err(e) => {
                    report_send_failure(pool, key_id, &e);
                    return Err(e);
                }
            };
            Ok(resp)
        }
    }
}

pub fn call(args: Value) -> Option<Value> {
    result((|| {
        let cfg = Settings::parse(&settings("default"))?;
        let site = cfg.resolve_site(str_of(&args, "provider-id"))?;
        let req = &args["req"];
        let method = req.get("method").and_then(Value::as_str).unwrap_or("POST");
        if !is_allowed_inference_method(method) {
            return Err(PluginError::invalid_input(format!(
                "provider-minimax 推理接口只支持 POST / GET，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        if let Some(route) = parse_media_route(method, gateway_path) {
            let pool = pool_of(&args, &site);
            let (key_id, key) = acquire_valid_key(&pool)?;
            return call_media(&site, route, req, &pool, &key_id, &key);
        }
        if !method.eq_ignore_ascii_case("POST") {
            return Err(PluginError::invalid_input(format!(
                "provider-minimax 对话接口 `{gateway_path}` 只支持 POST，收到 `{method}`"
            )));
        }
        let url = site.upstream_url(gateway_path).ok_or_else(|| {
            PluginError::invalid_input(format!(
                "provider-minimax 不支持推理路径 `{gateway_path}`（支持 {CHAT_PATH}、{RESPONSES_PATH}、{MESSAGES_PATH}、{COUNT_TOKENS_PATH}、{EMBEDDINGS_PATH}、{RERANK_PATH} 与 {SYSTEMONE_PATH}）"
            ))
        })?;
        let pool = pool_of(&args, &site);
        let (key_id, key) = acquire_valid_key(&pool)?;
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
        let (resp, base_code, err_ty) = if status == BODY_INSPECTED_STATUS {
            inspect_body(resp)?
        } else {
            (resp, None, None)
        };
        let (outcome, retry) = key_outcome(
            status,
            base_code,
            err_ty.as_deref(),
            retry_after_ms(&resp["headers"]),
        );
        host::keypool_report(&pool, &key_id, outcome, retry);
        // 响应句柄原样交回网关（流式 SSE 直通）；状态码由网关决定是否跨源回退
        Ok(resp)
    })())
}

pub fn quota(args: Value) -> Option<Value> {
    result((|| {
        let cfg = Settings::parse(&settings("default"))?;
        let site = cfg.resolve_site(str_of(&args, "provider-id"))?;
        let pool = pool_of(&args, &site);
        let (key_id, secret) = acquire(&pool).map_err(|e| {
            if e.code == "invalid-input" {
                PluginError::invalid_input(format!(
                    "尚未配置 {} API 密钥：请在设置页填入密钥（分组 `{pool}`，编程套餐密钥以 {CODING_PLAN_KEY_PREFIX} 开头）",
                    site.label
                ))
            } else {
                e
            }
        })?;
        let key = match check_key(&secret) {
            Ok(k) => k,
            Err(e) => {
                host::keypool_report(&pool, &key_id, "unauthorized", None);
                return Err(e);
            }
        };
        let coding_plan_key = is_coding_plan_key(&key);
        let (status, headers, body) = match http(
            "GET",
            &site.quota_url(),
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
        let base_err = base_resp_error(&body);
        let base_code = base_err.as_ref().map(|(c, _)| *c);
        let err_ty = error_type(&body);
        let auth_refused =
            status == 401 || status == 403 || is_auth_error(base_code, err_ty.as_deref());

        // 按量付费 Key（非 sk-cp-）在 /v1/token_plan/remains 会被 MiniMax 以 2049/1004 拒绝：
        // 绝不能误摘健康的按量付费推理 Key，返回 unsupported 让宿主不展示多余配额卡片。
        if auth_refused && !coding_plan_key {
            host::keypool_report(&pool, &key_id, "ok", None);
            return Err(PluginError::unsupported(format!(
                "{} 当前 Key 不是编程 / Token 套餐 Key（{CODING_PLAN_KEY_PREFIX} 开头），按量付费 Key 不提供套餐窗口查询",
                site.label
            )));
        }

        let (outcome, retry) = if auth_refused {
            ("unauthorized", None)
        } else {
            key_outcome(
                status,
                base_code,
                err_ty.as_deref(),
                retry_after_ms(&headers),
            )
        };
        host::keypool_report(&pool, &key_id, outcome, retry);

        if status >= 400 || base_err.is_some() {
            let detail = base_err
                .map(|(c, m)| {
                    if m.is_empty() {
                        format!("错误码 {c}")
                    } else {
                        format!("错误码 {c}：{m}")
                    }
                })
                .unwrap_or_else(|| format!("上游返回 {status}"));
            let message = format!("查询 {} 额度失败：{detail}", site.label);
            return Err(match outcome {
                "unauthorized" => PluginError::new(
                    "unauthorized",
                    format!("{message}（请确认 Key 有效且与国际站 / 国内站匹配）"),
                ),
                "quota-exhausted" | "rate-limited" => PluginError::quota_exhausted(message, retry),
                _ => PluginError::internal(message),
            });
        }

        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("MiniMax 额度响应不是合法 JSON"))?;
        quota_view(&site, &v)
    })())
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe(&settings("default"))))
}

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    let call = args.get("call").unwrap_or(&args);
    if str_of(call, "action") != "test_connection" {
        return api_key_only(args);
    }
    let cfg = Settings::parse(&settings("default")).unwrap_or_default();
    let target_id = call
        .get("provider_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(match cfg.region {
            RegionMode::China => "minimax-cn",
            RegionMode::Global | RegionMode::Both => "minimax",
        });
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
