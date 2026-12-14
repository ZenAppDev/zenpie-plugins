//! WebSocket relay between MCP sessions and connected Chromium MV3 browser extensions.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::ext::{
    EXT_ID, EXT_ORIGIN, bundled_version, is_older_version, refresh_installed_extension,
};

const MAX_WS_FRAME_BYTES: usize = 64 * 1024 * 1024;
const CALL_TIMEOUT: Duration = Duration::from_secs(100);

/// Metadata for a single connected Chromium browser instance.
pub struct BrowserConn {
    pub id: String,
    pub version: String,
    pub agent: String,
    pub key_authenticated: bool,
    pub connected_unix: u64,
    pub warned_outdated: AtomicBool,
    tx: mpsc::UnboundedSender<String>,
}

impl BrowserConn {
    /// Human-readable browser name parsed from its `navigator.userAgent` (e.g. `Chrome 131`, `Edge 131`).
    pub fn display_name(&self) -> String {
        browser_display_name(&self.agent)
    }
}

/// Parses a Chromium `User-Agent` string into a concise `<Browser> <major>` label.
pub fn browser_display_name(ua: &str) -> String {
    for &(token, label) in &[
        ("Edg/", "Edge"),
        ("OPR/", "Opera"),
        ("Vivaldi/", "Vivaldi"),
        ("YaBrowser/", "Yandex"),
        ("Chrome/", "Chrome"),
    ] {
        if let Some(pos) = ua.find(token) {
            let rest = &ua[pos + token.len()..];
            let major = rest.split(['.', ' ']).next().unwrap_or_default();
            return if major.is_empty() {
                label.to_string()
            } else {
                format!("{label} {major}")
            };
        }
    }
    "Chromium".to_string()
}

struct RelayInner {
    conns: Vec<Arc<BrowserConn>>,
    chosen: HashMap<String, String>,
    pending: HashMap<String, oneshot::Sender<Value>>,
    next_conn_id: u64,
    next_call_id: u64,
}

/// Shared relay coordinating connected browser extensions and in-flight RPC calls.
pub struct BrowserRelay {
    gateway_ws_url: String,
    access_key: Option<String>,
    inner: Mutex<RelayInner>,
}

impl BrowserRelay {
    pub fn new(gateway_ws_url: String, access_key: Option<String>) -> Self {
        Self {
            gateway_ws_url,
            access_key: access_key.filter(|k| !k.trim().is_empty()),
            inner: Mutex::new(RelayInner {
                conns: Vec::new(),
                chosen: HashMap::new(),
                pending: HashMap::new(),
                next_conn_id: 0,
                next_call_id: 0,
            }),
        }
    }

    pub fn access_key(&self) -> Option<&str> {
        self.access_key.as_deref()
    }

    /// Returns all currently connected browser instances in connection order.
    pub fn all_browsers(&self) -> Vec<Arc<BrowserConn>> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conns.clone()
    }

    /// Resolves the target browser for `session` (its explicitly chosen browser if still connected, else the latest).
    pub fn for_session(&self, session: &str) -> Option<Arc<BrowserConn>> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !session.is_empty()
            && let Some(chosen_id) = guard.chosen.get(session)
            && let Some(found) = guard.conns.iter().find(|c| &c.id == chosen_id)
        {
            return Some(Arc::clone(found));
        }
        guard.conns.last().cloned()
    }

    /// Formats the `browsers` action list, marking the active browser for `session` with `*`.
    pub fn list_browsers_text(&self, session: &str) -> String {
        let all = self.all_browsers();
        if all.is_empty() {
            return not_connected_message();
        }
        let active_id = self.for_session(session).map(|c| c.id.clone());
        let mut lines = Vec::with_capacity(all.len() + 1);
        lines.push(format!(
            "{} browsers with ZenPie Browser are connected (* is the one calls go to; use_browser picks another by id or name):",
            all.len()
        ));
        for c in &all {
            let mark = if active_id.as_deref() == Some(c.id.as_str()) {
                "*"
            } else {
                " "
            };
            lines.push(format!(
                "{mark} {} {}, extension {}",
                c.id,
                c.display_name(),
                c.version
            ));
        }
        lines.join("\n")
    }

    /// Pins `session` to a browser matched by ID (`b1`) or unique case-insensitive name substring (`edge`).
    pub fn choose_browser(&self, session: &str, which: &str) -> Result<Arc<BrowserConn>, String> {
        let needle = which.trim().to_ascii_lowercase();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.conns.is_empty() {
            return Err(not_connected_message());
        }
        let mut matches = Vec::new();
        for c in &guard.conns {
            if c.id.eq_ignore_ascii_case(&needle) {
                matches = vec![Arc::clone(c)];
                break;
            }
            if !needle.is_empty() && c.display_name().to_ascii_lowercase().contains(&needle) {
                matches.push(Arc::clone(c));
            }
        }
        match matches.len() {
            0 => Err(format!(
                "no connected browser matches {which:?}: call browser_tabs with action browsers to list them"
            )),
            1 => {
                let chosen = Arc::clone(&matches[0]);
                guard.chosen.insert(session.to_string(), chosen.id.clone());
                Ok(chosen)
            }
            n => Err(format!(
                "{n} connected browsers match {which:?}: pick one by its id (browser_tabs with action browsers lists them)"
            )),
        }
    }

    /// Sends a tool invocation over WebSocket to `session`'s browser and awaits its JSON response.
    pub async fn call_extension(
        self: &Arc<Self>,
        session: &str,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        let Some(conn) = self.for_session(session) else {
            return Err(not_connected_message());
        };
        let (call_id, rx) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.next_call_id += 1;
            let id = guard.next_call_id.to_string();
            let (tx, rx) = oneshot::channel();
            guard.pending.insert(id.clone(), tx);
            (id, rx)
        };
        let cleanup = PendingGuard {
            relay: Arc::clone(self),
            call_id: call_id.clone(),
        };

        let normalized_args = if args.is_null() {
            json!({})
        } else {
            args.clone()
        };
        let payload = json!({
            "id": call_id,
            "session": session,
            "tool": tool,
            "args": normalized_args,
        });
        let encoded = serde_json::to_string(&payload)
            .map_err(|e| format!("failed to serialize request: {e}"))?;
        conn.tx.send(encoded).map_err(|_| {
            "couldn't reach ZenPie Browser extension: connection closed".to_string()
        })?;

        let res = tokio::time::timeout(CALL_TIMEOUT, rx)
            .await
            .map_err(|_| {
                format!(
                    "ZenPie Browser didn't answer in {}s: the page may be stuck; take a snapshot or screenshot to inspect it",
                    CALL_TIMEOUT.as_secs()
                )
            })?
            .map_err(|_| "ZenPie Browser disconnected while handling the call".to_string());
        drop(cleanup);
        res
    }

    /// Prepends a one-time reload notice per connection if the browser is running an older extension version.
    pub fn maybe_prepend_outdated_notice(&self, session: &str, result: &mut Value) {
        let Some(conn) = self.for_session(session) else {
            return;
        };
        let bundled = bundled_version();
        if !is_older_version(&conn.version, &bundled) {
            return;
        }
        if conn
            .warned_outdated
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let how = if conn.key_authenticated {
            "run `zenpie-browser setup --zip ...` again, unzip over the extension folder, and click Reload on chrome://extensions"
        } else {
            "click Reload on chrome://extensions (edge://extensions in Edge) — zenpie-browser has already updated its folder on disk"
        };
        let note = format!(
            "Tell the user: ZenPie Browser in their browser is {} and zenpie-browser has {}, which takes effect once they {}.",
            conn.version, bundled, how
        );
        if let Some(arr) = result.get_mut("content").and_then(Value::as_array_mut) {
            arr.insert(0, json!({ "type": "text", "text": note }));
        }
    }

    /// JSON summary served by `GET /healthz` and `zenpie-browser status`.
    pub fn status_json(&self) -> Value {
        let all = self.all_browsers();
        let list: Vec<Value> = all
            .iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "browser": c.display_name(),
                    "user_agent": c.agent,
                    "extension_version": c.version,
                    "connected_unix": c.connected_unix,
                })
            })
            .collect();
        json!({
            "ok": true,
            "pid": std::process::id(),
            "server_version": env!("CARGO_PKG_VERSION"),
            "bundled_extension_version": bundled_version(),
            "extension_id": EXT_ID,
            "connected": !list.is_empty(),
            "browsers": list,
        })
    }

    fn register_conn(
        &self,
        version: String,
        agent: String,
        key_authenticated: bool,
        tx: mpsc::UnboundedSender<String>,
    ) -> Arc<BrowserConn> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.next_conn_id += 1;
        let conn = Arc::new(BrowserConn {
            id: format!("b{}", guard.next_conn_id),
            version,
            agent,
            key_authenticated,
            connected_unix: zenpie_x::now_unix_secs(),
            warned_outdated: AtomicBool::new(false),
            tx,
        });
        guard.conns.push(Arc::clone(&conn));
        conn
    }

    fn remove_conn(&self, conn_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conns.retain(|c| c.id != conn_id);
        guard.chosen.retain(|_, v| v != conn_id);
    }

    fn complete_call(&self, call_id: &str, result: Value) {
        let sender = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.pending.remove(call_id)
        };
        if let Some(tx) = sender {
            let _ = tx.send(result);
        }
    }
}

struct PendingGuard {
    relay: Arc<BrowserRelay>,
    call_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut guard = self.relay.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending.remove(&self.call_id);
    }
}

pub fn not_connected_message() -> String {
    format!(
        "ZenPie Browser isn't connected, so there is no browser to use. Ask the user to run `zenpie-browser setup` and load `~/{}` as an unpacked extension in `chrome://extensions` (or `edge://extensions`). Once loaded, it connects automatically whenever that browser and `zenpie-browser` are running.",
        crate::ext::DEFAULT_FOLDER_NAME
    )
}

#[derive(Deserialize)]
pub struct ExtensionWsQuery {
    pub key: Option<String>,
}

/// Verifies `Origin == chrome-extension://<EXT_ID>` plus loopback/key auth and upgrades `/v1/browser/extension`.
pub async fn ws_upgrade_handler(
    State(relay): State<Arc<BrowserRelay>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(query): Query<ExtensionWsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if origin != EXT_ORIGIN {
        return (
            StatusCode::FORBIDDEN,
            "only the official ZenPie Browser extension origin may connect here",
        )
            .into_response();
    }

    let provided_key = query
        .key
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| bearer_token(&headers));

    let key_authenticated = if let Some(expected) = relay.access_key() {
        let Some(actual) = provided_key else {
            return (StatusCode::FORBIDDEN, "access key required").into_response();
        };
        if !zenpie_x::crypto::constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
            return (StatusCode::FORBIDDEN, "invalid access key").into_response();
        }
        true
    } else {
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if !peer.ip().is_loopback() || !is_loopback_host_header(host) {
            return (
                StatusCode::FORBIDDEN,
                "remote browser connections require starting zenpie-browser with --key",
            )
                .into_response();
        }
        false
    };

    ws.max_message_size(MAX_WS_FRAME_BYTES)
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .on_upgrade(move |socket| handle_extension_socket(relay, socket, key_authenticated))
}

async fn handle_extension_socket(
    relay: Arc<BrowserRelay>,
    socket: WebSocket,
    key_authenticated: bool,
) {
    let (mut ws_sink, mut ws_stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if ws_sink.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    let mut registered_id: Option<String> = None;
    while let Some(Ok(frame)) = ws_stream.next().await {
        let text = match frame {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => match String::from_utf8(b.to_vec()) {
                Ok(s) => s,
                Err(_) => continue,
            },
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(msg) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        match msg.get("type").and_then(Value::as_str) {
            Some("hello") => {
                let version = msg
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or("0.0.0")
                    .to_string();
                let agent = msg
                    .get("agent")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if registered_id.is_none() {
                    let conn =
                        relay.register_conn(version.clone(), agent, key_authenticated, tx.clone());
                    registered_id = Some(conn.id.clone());
                }
                if !key_authenticated && is_older_version(&version, &bundled_version()) {
                    let ws_url = relay.gateway_ws_url.clone();
                    drop(tokio::task::spawn_blocking(move || {
                        refresh_installed_extension(&ws_url, "");
                    }));
                }
            }
            Some("ping") => {
                let _ = tx.send("{\"type\":\"pong\"}".to_string());
            }
            _ => {
                if let Some(id) = msg.get("id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    let result = msg.get("result").cloned().unwrap_or(Value::Null);
                    relay.complete_call(id, result);
                }
            }
        }
    }

    if let Some(conn_id) = registered_id {
        relay.remove_conn(&conn_id);
    }
    writer.abort();
}

pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn is_loopback_host_header(host_header: &str) -> bool {
    let host = if let Some(bracketed) = host_header.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        host_header.split(':').next().unwrap_or_default()
    };
    host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host == "::1"
        || host.starts_with("127.")
}
