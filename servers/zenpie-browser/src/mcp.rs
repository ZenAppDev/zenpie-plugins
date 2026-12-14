//! Streamable HTTP MCP endpoint (`/mcp`), health probe (`/healthz`), extension
//! WebSocket relay (`/v1/browser/extension`), and media recording server (`/v1/media/{id}`).

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::ext::normalize_ws_url;
use crate::media::{
    MediaStore, RecordingBook, decode_screenshot_image, downscale_decoded_jpeg, encode_gif,
    encode_mp4, is_recording_worthy, media_download_handler, recording_caption,
    render_recording_frame_from_image,
};
use crate::relay::{BrowserRelay, bearer_token, ws_upgrade_handler};
use crate::schema::{
    BROWSER_INSTRUCTIONS, RECORD_TOOL, browser_tool_schema, is_direct_extension_tool,
    rewrite_tool_mentions, tool_result, unfold_call,
};

/// Header carrying the calling agent's session identifier so tabs stay isolated per session.
pub const SESSION_HEADER: &str = "x-zenpie-browser-session";

/// Default local listen address (`127.0.0.1:3627`).
pub const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:3627";

const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_MCP_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Configuration for [`start_server`] and [`run_server`].
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub listen: SocketAddr,
    pub public_url: Option<String>,
    pub key: Option<String>,
    pub mcp_token: Option<String>,
}

/// Shared application state across all HTTP and WebSocket handlers.
pub struct AppState {
    pub relay: Arc<BrowserRelay>,
    pub media: Arc<MediaStore>,
    pub recordings: RecordingBook,
    pub public_http_base: Option<String>,
    pub mcp_token: Option<String>,
}

impl AppState {
    pub fn new(config: &ServerConfig, bound_addr: SocketAddr) -> Arc<Self> {
        let public_http_base = config
            .public_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string());
        let ws_url = match &public_http_base {
            Some(base) => normalize_ws_url(base),
            None => format!("ws://{bound_addr}"),
        };
        Arc::new(Self {
            relay: Arc::new(BrowserRelay::new(ws_url, config.key.clone())),
            media: Arc::new(MediaStore::new()),
            recordings: RecordingBook::default(),
            public_http_base,
            mcp_token: config.mcp_token.clone().filter(|t| !t.trim().is_empty()),
        })
    }
}

/// Running server handle returned by [`start_server`].
pub struct RunningServer {
    pub local_addr: SocketAddr,
    pub state: Arc<AppState>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl RunningServer {
    /// Signals graceful shutdown and awaits background listener tasks.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// Builds the Axum router serving `/healthz`, `/v1/browser/extension`, `/mcp`, and `/v1/media/{id}`.
pub fn build_router(state: Arc<AppState>) -> Router {
    let ws_routes = Router::new()
        .route("/v1/browser/extension", get(ws_upgrade_handler))
        .with_state(Arc::clone(&state.relay));
    let media_routes = Router::new()
        .route("/v1/media/{id}", get(media_download_handler))
        .with_state(Arc::clone(&state.media));
    let mcp_routes = Router::new()
        .route("/healthz", get(healthz_handler))
        .route(
            "/mcp",
            post(mcp_post_handler)
                .get(mcp_method_not_allowed)
                .delete(mcp_method_not_allowed),
        )
        .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES))
        .with_state(state);

    Router::new()
        .merge(ws_routes)
        .merge(media_routes)
        .merge(mcp_routes)
}

/// Binds the TCP listener (plus opportunistic `[::1]:port` dual-stack loopback) and spawns the server.
pub async fn start_server(config: ServerConfig) -> Result<RunningServer, String> {
    let primary = TcpListener::bind(config.listen)
        .await
        .map_err(|e| format!("failed to bind {}: {e}", config.listen))?;
    let bound_addr = primary
        .local_addr()
        .map_err(|e| format!("failed to query bound address: {e}"))?;
    let state = AppState::new(&config, bound_addr);
    let app = build_router(Arc::clone(&state));
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let mut tasks = Vec::new();
    let app_primary = app.clone();
    let mut rx_primary = shutdown_rx.clone();
    tasks.push(tokio::spawn(async move {
        let svc = app_primary.into_make_service_with_connect_info::<SocketAddr>();
        let _ = axum::serve(primary, svc)
            .with_graceful_shutdown(async move {
                let _ = rx_primary.changed().await;
            })
            .await;
    }));

    // Opportunistically bind [::1]:<bound_port> when bound to IPv4 loopback so `localhost` works on IPv6-first hosts.
    if let IpAddr::V4(v4) = bound_addr.ip()
        && v4.is_loopback()
    {
        let v6_addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), bound_addr.port());
        if let Ok(v6_listener) = TcpListener::bind(v6_addr).await {
            let mut rx_v6 = shutdown_rx.clone();
            tasks.push(tokio::spawn(async move {
                let svc = app.into_make_service_with_connect_info::<SocketAddr>();
                let _ = axum::serve(v6_listener, svc)
                    .with_graceful_shutdown(async move {
                        let _ = rx_v6.changed().await;
                    })
                    .await;
            }));
        }
    }

    Ok(RunningServer {
        local_addr: bound_addr,
        state,
        shutdown_tx,
        tasks,
    })
}

/// Runs the persistent daemon until `SIGINT` / `Ctrl+C` is received.
pub async fn run_server(config: ServerConfig) -> Result<(), String> {
    let server = start_server(config).await?;
    eprintln!(
        "zenpie-browser {} listening on http://{} (MCP: http://{}/mcp, Extension WS: ws://{}/v1/browser/extension)",
        env!("CARGO_PKG_VERSION"),
        server.local_addr,
        server.local_addr,
        server.local_addr,
    );
    let _ = tokio::signal::ctrl_c().await;
    server.shutdown().await;
    Ok(())
}

async fn healthz_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if headers.contains_key(header::ORIGIN) {
        return (
            StatusCode::FORBIDDEN,
            "browser pages may not query zenpie-browser",
        )
            .into_response();
    }
    if !authorize_mcp_caller(&state, peer, &headers) {
        return (StatusCode::FORBIDDEN, "unauthorized").into_response();
    }
    Json(state.relay.status_json()).into_response()
}

async fn mcp_method_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST")],
        "Streamable HTTP stateless endpoint supports POST /mcp",
    )
        .into_response()
}

async fn mcp_post_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if headers.contains_key(header::ORIGIN) {
        return (
            StatusCode::FORBIDDEN,
            "browser origins are not permitted on /mcp",
        )
            .into_response();
    }
    if !authorize_mcp_caller(&state, peer, &headers) {
        return (StatusCode::FORBIDDEN, "valid bearer token required").into_response();
    }

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return Json(jsonrpc_error(
                Value::Null,
                -32700,
                format!("parse error: {e}"),
            ))
            .into_response();
        }
    };

    if let Some(batch) = payload.as_array() {
        let mut responses = Vec::new();
        for item in batch {
            if let Some(resp) = dispatch_rpc(&state, &headers, item).await {
                responses.push(resp);
            }
        }
        if responses.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        return Json(Value::Array(responses)).into_response();
    }

    match dispatch_rpc(&state, &headers, &payload).await {
        Some(resp) => Json(resp).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

fn authorize_mcp_caller(state: &AppState, peer: SocketAddr, headers: &HeaderMap) -> bool {
    let required = state.mcp_token.as_deref().or_else(|| {
        (!peer.ip().is_loopback())
            .then(|| state.relay.access_key())
            .flatten()
    });
    if let Some(expected) = required {
        let Some(actual) = bearer_token(headers) else {
            return false;
        };
        return zenpie_x::crypto::constant_time_eq(actual.as_bytes(), expected.as_bytes());
    }
    peer.ip().is_loopback()
}

async fn dispatch_rpc(state: &AppState, headers: &HeaderMap, msg: &Value) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            -32600,
            "invalid JSON-RPC object",
        ));
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(
            id.unwrap_or(Value::Null),
            -32600,
            "missing method",
        ));
    };

    // JSON-RPC notifications carry no `id` and expect HTTP 202 with no response body.
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let req_id = id.unwrap_or(Value::Null);
    let params = obj.get("params").unwrap_or(&Value::Null);

    match method {
        "initialize" => {
            let client_ver = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            Some(jsonrpc_ok(
                req_id,
                json!({
                    "protocolVersion": client_ver,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "zenpie-browser",
                        "title": "ZenPie Browser",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": BROWSER_INSTRUCTIONS,
                }),
            ))
        }
        "ping" => Some(jsonrpc_ok(req_id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(
            req_id,
            json!({ "tools": [browser_tool_schema()] }),
        )),
        "tools/call" => match handle_tool_call(state, headers, params).await {
            Ok(result) => Some(jsonrpc_ok(req_id, result)),
            Err((code, message)) => Some(jsonrpc_error(req_id, code, message)),
        },
        _ => Some(jsonrpc_error(
            req_id,
            -32601,
            format!("method not found: {method}"),
        )),
    }
}

async fn handle_tool_call(
    state: &AppState,
    headers: &HeaderMap,
    params: &Value,
) -> Result<Value, (i32, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((-32602, "invalid params: missing tool name".to_string()));
    };
    let raw_args = params.get("arguments").unwrap_or(&Value::Null);
    let session = resolve_session(headers, params);

    let is_unified = name == "browser";
    let (action_label, ext_tool, ext_args, want_shot) = if is_unified {
        match unfold_call(raw_args) {
            Ok(u) => {
                if u.tool == RECORD_TOOL {
                    let format = u
                        .args
                        .get("format")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let stop = u.action == "record_stop";
                    return Ok(handle_recording(state, headers, &session, stop, format).await);
                }
                (u.action, u.tool, u.args, u.want_screenshot)
            }
            Err(msg) => return Ok(tool_result(msg, true)),
        }
    } else if is_direct_extension_tool(name) {
        (
            name.trim_start_matches("browser_").to_string(),
            name.to_string(),
            raw_args.clone(),
            false,
        )
    } else {
        return Err((-32602, format!("unknown tool: {name}")));
    };

    let finalize = |mut res: Value| -> Value {
        if is_unified {
            rewrite_tool_mentions(&mut res);
        }
        res
    };

    let tabs_action = if ext_tool == "browser_tabs" {
        ext_args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    } else {
        String::new()
    };

    if ext_tool == "browser_tabs" {
        match tabs_action.as_str() {
            "browsers" => {
                return Ok(finalize(tool_result(
                    state.relay.list_browsers_text(&session),
                    false,
                )));
            }
            "use" => {
                let target = ext_args
                    .get("browser")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return match state.relay.choose_browser(&session, target) {
                    Ok(conn) => Ok(finalize(tool_result(
                        format!(
                            "Calls now go to {} ({}). browser_tabs lists its tabs.",
                            conn.id,
                            conn.display_name()
                        ),
                        false,
                    ))),
                    Err(err) => Ok(finalize(tool_result(err, true))),
                };
            }
            _ => {}
        }
    }

    let mut result = match state
        .relay
        .call_extension(&session, &ext_tool, &ext_args)
        .await
    {
        Ok(val) => val,
        Err(err) => return Ok(finalize(tool_result(err, true))),
    };

    if result.get("content").and_then(Value::as_array).is_none() {
        return Ok(tool_result(
            "ZenPie Browser extension returned a malformed tool response: reload it in chrome://extensions",
            true,
        ));
    }

    // Annotate tab listing when multiple browsers are connected so the model knows which browser owns them.
    if ext_tool == "browser_tabs" && (tabs_action.is_empty() || tabs_action == "list") {
        let all = state.relay.all_browsers();
        if all.len() > 1
            && let Some(active) = state.relay.for_session(&session)
            && let Some(arr) = result.get_mut("content").and_then(Value::as_array_mut)
        {
            arr.insert(
                0,
                json!({
                    "type": "text",
                    "text": format!(
                        "These are {}'s tabs ({}); {} browsers are connected: browser_tabs with action browsers lists them.",
                        active.id,
                        active.display_name(),
                        all.len()
                    )
                }),
            );
        }
    }

    let is_err = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let record_frame = state.recordings.is_active(&session)
        && !is_err
        && is_recording_worthy(&ext_tool, &tabs_action);

    if (want_shot || record_frame) && !is_err {
        let (pic_b64, why) = capture_window_base64(&state.relay, &session).await;
        if pic_b64.is_empty() {
            if want_shot {
                append_inline_screenshot_result(&mut result, None, &why);
            }
        } else {
            let caption = if record_frame {
                let step = state.recordings.frame_count(&session) + 1;
                Some(recording_caption(step, &action_label, raw_args))
            } else {
                None
            };
            // Decode PNG once and run CPU-bound image scaling/encoding off the async reactor.
            let processed = tokio::task::spawn_blocking(move || {
                let img = decode_screenshot_image(&pic_b64).ok()?;
                let inline_jpeg = want_shot.then(|| downscale_decoded_jpeg(&img)).flatten();
                let rec_frame = caption
                    .as_deref()
                    .and_then(|c| render_recording_frame_from_image(&img, c).ok());
                Some((inline_jpeg, rec_frame))
            })
            .await
            .ok()
            .flatten();

            let (inline_jpeg, rec_frame) = processed.unwrap_or((None, None));
            if want_shot {
                append_inline_screenshot_result(&mut result, inline_jpeg, &why);
            }
            if let Some(frame) = rec_frame {
                state.recordings.push_frame(&session, frame);
            }
        }
    }

    let mut out = finalize(result);
    state
        .relay
        .maybe_prepend_outdated_notice(&session, &mut out);
    Ok(out)
}

async fn capture_window_base64(relay: &Arc<BrowserRelay>, session: &str) -> (String, String) {
    match relay
        .call_extension(session, "browser_screenshot", &json!({}))
        .await
    {
        Ok(val) => {
            if val.get("isError").and_then(Value::as_bool) == Some(true) {
                return (String::new(), "screenshot returned an error".to_string());
            }
            if let Some(items) = val.get("content").and_then(Value::as_array) {
                for item in items {
                    if item.get("type").and_then(Value::as_str) == Some("image")
                        && let Some(data) = item.get("data").and_then(Value::as_str)
                        && !data.is_empty()
                    {
                        return (data.to_string(), String::new());
                    }
                }
            }
            (
                String::new(),
                "extension returned no image payload".to_string(),
            )
        }
        Err(e) => (String::new(), e),
    }
}

fn append_inline_screenshot_result(result: &mut Value, inline_jpeg: Option<String>, why: &str) {
    let Some(content) = result.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    if let Some(small) = inline_jpeg {
        content.push(json!({
            "type": "image",
            "data": small,
            "mimeType": "image/jpeg",
        }));
        return;
    }
    let reason = if why.is_empty() {
        "couldn't decode image"
    } else {
        why
    };
    content.push(json!({
        "type": "text",
        "text": format!("(no screenshot: {reason})"),
    }));
}

async fn handle_recording(
    state: &AppState,
    headers: &HeaderMap,
    session: &str,
    stop: bool,
    format: &str,
) -> Value {
    if !stop {
        state.recordings.start(session);
        return tool_result(
            "Recording started. After each page-changing action an annotated frame of the tab is captured; call record_stop to encode an MP4 or GIF download link.",
            false,
        );
    }

    let (kind_label, mime_type, is_gif) = match format {
        "" | "mp4" => ("MP4", "video/mp4", false),
        "gif" => ("GIF", "image/gif", true),
        _ => {
            return tool_result(
                "BAD_ARGS: record_stop format must be \"mp4\" or \"gif\".",
                true,
            );
        }
    };

    let Some(completed) = state.recordings.stop(session) else {
        return tool_result(
            "Nothing is being recorded in this session: call record_start first.",
            true,
        );
    };
    if completed.frames.is_empty() {
        return tool_result(
            "The recording has no frames: no page-changing action was taken after record_start.",
            true,
        );
    }

    let frame_count = completed.frames.len();
    let truncated = completed.truncated;
    let elapsed = completed.elapsed;
    let frames = completed.frames;
    let encoded = tokio::task::spawn_blocking(move || {
        if is_gif {
            encode_gif(&frames)
        } else {
            encode_mp4(&frames)
        }
    })
    .await
    .map_err(|e| format!("encoder worker failed: {e}"))
    .and_then(|res| res);
    let data = match encoded {
        Ok(bytes) => bytes,
        Err(e) => return tool_result(format!("Failed to encode {kind_label}: {e}"), true),
    };

    let kb = data.len().div_ceil(1024);
    let rel_path = state.media.put(data, mime_type);
    let base = media_base_url(state, headers);
    let url = format!("{base}{rel_path}");
    let ext = if is_gif { ".gif" } else { ".mp4" };
    let secs = elapsed.as_secs();
    let mut msg = format!(
        "Recorded {frame_count} frames over {secs}s, a {kb} KB {kind_label}. Download within 1 hour (signed URL, no auth header needed), e.g. curl -o recording{ext} '{url}'\n{url}"
    );
    if truncated {
        msg.push_str(&format!(
            "\n(Kept the first {} frames; subsequent actions were omitted.)",
            RecordingBook::max_frames()
        ));
    }

    json!({
        "content": [{ "type": "text", "text": msg }],
        "isError": false,
        "_meta": {
            "zenpie/files": [{ "url": url, "mimeType": mime_type }]
        }
    })
}

fn media_base_url(state: &AppState, headers: &HeaderMap) -> String {
    if let Some(base) = &state.public_http_base {
        return base.clone();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_LISTEN_ADDR);
    format!("http://{host}")
}

fn resolve_session(headers: &HeaderMap, params: &Value) -> String {
    for hdr in [SESSION_HEADER, "mcp-session-id"] {
        if let Some(val) = headers.get(hdr).and_then(|v| v.to_str().ok())
            && let Some(clean) = sanitize_session(val)
        {
            return clean;
        }
    }
    if let Some(meta_sess) = params
        .get("_meta")
        .and_then(|m| m.get("zenpie/session"))
        .and_then(Value::as_str)
        && let Some(clean) = sanitize_session(meta_sess)
    {
        return clean;
    }
    "default".to_string()
}

fn sanitize_session(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
        .take(96)
        .collect();
    (!clean.is_empty()).then_some(clean)
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i32, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}
