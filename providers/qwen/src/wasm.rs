//! Wasm 端宿主能力集成（`wasm32-unknown-unknown`）。

use serde_json::{Value, json};
use zenpie_plugin::guest::host;
use zenpie_plugins_kit::{
    media::MAX_MEDIA_REQ_BYTES,
    retry_after_ms, str_of,
    wasm::{
        ForwardCall, acquire_valid_key as kit_acquire_valid_key, bearer_json_headers as bearer,
        drop_req_body, forward_inference_call, forward_video_content_download, http,
        http_status_error, json_response, pool_of as kit_pool_of,
        read_req_json as kit_read_req_json, report_send_failure, run_test_connection, settings,
    },
};

use super::*;

const METADATA_TIMEOUT_MS: u32 = 15_000;
const CALL_TIMEOUT_MS: u64 = 600_000;

fn pool_of(args: &Value, spec: &ProviderSpec) -> String {
    kit_pool_of(args, spec.id)
}

fn acquire_valid_key(pool: &str) -> Result<(String, String), PluginError> {
    kit_acquire_valid_key(pool, check_key)
}

pub fn ui_describe(_: Value) -> Option<Value> {
    result(Ok(describe()))
}

pub fn models(args: Value) -> Option<Value> {
    result((|| {
        let raw_settings = settings("default");
        let spec = resolve_provider(str_of(&args, "provider-id"))?;
        let allowlist = parse_allowlist(&raw_settings, spec)?;
        if allowlist.as_deref().is_some_and(<[String]>::is_empty) {
            return Ok(Value::Array(Vec::new()));
        }
        let pool = pool_of(&args, spec);
        let (key_id, key) = acquire_valid_key(&pool)?;
        let (status, headers, body) = match http(
            "GET",
            &spec.models_url(),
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

        if spec.is_plan && status == 404 {
            host::keypool_report(&pool, &key_id, "ok", None);
            return Ok(Value::Array(alibaba_plan_models(allowlist.as_deref())));
        }

        let (outcome, retry) = key_outcome(status, retry_after_ms(&headers));
        host::keypool_report(&pool, &key_id, outcome, retry);
        if status >= 400 {
            return Err(http_status_error(
                outcome,
                retry,
                format!("获取 {} 模型列表失败：HTTP {status}", spec.label),
            ));
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| PluginError::internal("Alibaba Qwen 模型列表不是合法 JSON"))?;
        let list = catalog_models(&v, allowlist.as_deref());
        if spec.is_plan && list.is_empty() {
            return Ok(Value::Array(alibaba_plan_models(allowlist.as_deref())));
        }
        Ok(Value::Array(list))
    })())
}

const ASYNC_IMAGE_POLL_ROUNDS: usize = 25;
const ASYNC_IMAGE_POLL_MS: u64 = 2_000;

fn read_req_json(req: &Value) -> Result<Value, PluginError> {
    kit_read_req_json(
        req,
        MAX_MEDIA_REQ_BYTES,
        "媒体请求体超过 32 MiB 上限",
        "媒体请求体必须是合法 JSON",
    )
}

struct MediaLease<'a> {
    pool: &'a str,
    key_id: &'a str,
    key: &'a str,
    timeout_ms: u32,
}

fn send_dashscope_json(
    lease: &MediaLease<'_>,
    method: &str,
    url: &str,
    async_header: bool,
    body: Option<&Value>,
) -> Result<(u16, Value), PluginError> {
    let mut hdrs = vec![zenpie_plugins_kit::header(
        "authorization",
        &format!("Bearer {}", lease.key),
    )];
    if async_header {
        hdrs.push(zenpie_plugins_kit::header("x-dashscope-async", "enable"));
    }
    let (status, resp_headers, parsed) =
        match zenpie_plugins_kit::wasm::http_json(method, url, hdrs, body, lease.timeout_ms) {
            Ok(r) => r,
            Err(e) => {
                report_send_failure(lease.pool, lease.key_id, &e);
                return Err(e);
            }
        };
    let (outcome, retry) = key_outcome(status, retry_after_ms(&resp_headers));
    host::keypool_report(lease.pool, lease.key_id, outcome, retry);
    Ok((status, parsed))
}

fn call_media(
    spec: &ProviderSpec,
    route: MediaRoute,
    req: &Value,
    lease: &MediaLease<'_>,
) -> Result<Value, PluginError> {
    match route {
        MediaRoute::ImageGenerations | MediaRoute::ImageEdits => {
            let is_edit = matches!(route, MediaRoute::ImageEdits);
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("wanx2.1-t2i-turbo")
                .to_string();
            let (url, body, is_async) = build_dashscope_image_request(spec, &req_json, is_edit)?;
            let (status, mut upstream) =
                send_dashscope_json(lease, "POST", &url, is_async, Some(&body))?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            if is_async
                && upstream.pointer("/output/results").is_none()
                && let Some(task_id) = upstream
                    .pointer("/output/task_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            {
                let poll_url = dashscope_task_url(spec, &task_id);
                for _ in 0..ASYNC_IMAGE_POLL_ROUNDS {
                    let st = upstream
                        .pointer("/output/task_status")
                        .and_then(Value::as_str)
                        .map(normalize_dashscope_status)
                        .unwrap_or("queued");
                    if matches!(st, "completed" | "failed") {
                        break;
                    }
                    host::sleep_ms(ASYNC_IMAGE_POLL_MS);
                    let (ps, polled) = send_dashscope_json(lease, "GET", &poll_url, false, None)?;
                    if ps >= 400 {
                        return Ok(json_response(ps, &polled));
                    }
                    upstream = polled;
                }
            }
            let normalized = translate_dashscope_image_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoCreate => {
            let req_json = read_req_json(req)?;
            let model = req_json
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("wan2.1-t2v-turbo")
                .to_string();
            let (url, body) = build_dashscope_video_request(spec, &req_json)?;
            let (status, upstream) = send_dashscope_json(lease, "POST", &url, true, Some(&body))?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_dashscope_video_create_response(&model, &upstream)?;
            Ok(json_response(200, &normalized))
        }
        MediaRoute::VideoStatus(id) => {
            drop_req_body(req);
            let url = dashscope_task_url(spec, &id);
            let (status, upstream) = send_dashscope_json(lease, "GET", &url, false, None)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            Ok(json_response(
                200,
                &translate_dashscope_task_status_response(&id, &upstream),
            ))
        }
        MediaRoute::VideoContent(id) => {
            drop_req_body(req);
            let url = dashscope_task_url(spec, &id);
            let (status, upstream) = send_dashscope_json(lease, "GET", &url, false, None)?;
            if status >= 400 {
                return Ok(json_response(status, &upstream));
            }
            let normalized = translate_dashscope_task_status_response(&id, &upstream);
            let Some(video_url) = normalized.get("video_url").and_then(Value::as_str) else {
                return Ok(json_response(
                    409,
                    &json!({"error": {"message": "视频尚未生成完成或缺少下载地址"}}),
                ));
            };
            if !video_url.starts_with("https://") {
                return Err(PluginError::internal("DashScope 返回了非 HTTPS 视频地址"));
            }
            let bearer_val = format!("Bearer {}", lease.key);
            let auth = video_url
                .starts_with(&format!("https://{}/", spec.host))
                .then_some(("authorization", bearer_val.as_str()));
            forward_video_content_download(
                req,
                video_url,
                auth,
                lease.pool,
                Some(lease.key_id),
                CALL_TIMEOUT_MS,
            )
        }
    }
}

pub fn call(args: Value) -> Option<Value> {
    result((|| {
        let req = &args["req"];
        let spec = match resolve_provider(str_of(&args, "provider-id")) {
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
                "provider-qwen 推理接口只支持 POST / GET，收到 `{method}`"
            )));
        }
        let gateway_path = str_of(req, "url");
        if let Some(route) = parse_media_route(method, gateway_path) {
            let pool = pool_of(&args, spec);
            let (key_id, key) = match acquire_valid_key(&pool) {
                Ok(pair) => pair,
                Err(e) => {
                    drop_req_body(req);
                    return Err(e);
                }
            };
            let timeout_ms = req
                .get("timeout-ms")
                .and_then(Value::as_u64)
                .unwrap_or(CALL_TIMEOUT_MS)
                .min(u32::MAX as u64) as u32;
            let lease = MediaLease {
                pool: &pool,
                key_id: &key_id,
                key: &key,
                timeout_ms,
            };
            return call_media(spec, route, req, &lease);
        }
        if !method.eq_ignore_ascii_case("POST") {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-qwen 对话接口 `{gateway_path}` 只支持 POST，收到 `{method}`"
            )));
        }
        let Some(url) = upstream_url(spec, gateway_path) else {
            drop_req_body(req);
            return Err(PluginError::invalid_input(format!(
                "provider-qwen `{}` 不支持推理路径 `{gateway_path}`",
                spec.id
            )));
        };
        let pool = pool_of(&args, spec);
        let (key_id, key) = match acquire_valid_key(&pool) {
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

pub fn ui_invoke_action(args: Value) -> Option<Value> {
    run_test_connection(
        &args,
        &[
            QWEN_CN.id,
            QWEN_GLOBAL.id,
            BAILIAN_PLAN.id,
            QWEN_PLAN.id,
            ALIBABA_PLAN.id,
        ],
        "provider-qwen 不支持该操作",
        |pid| models(json!({ "provider-id": pid, "cred": {} })),
    )
}
