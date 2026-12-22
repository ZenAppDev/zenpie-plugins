use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::ext::{
    EXT_ID, EXT_ORIGIN, bundled_version, is_older_version, refresh_installed_extension,
};

const MAX_WS_FRAME_BYTES: usize = 64 * 1024 * 1024;
const CALL_TIMEOUT: Duration = Duration::from_secs(100);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const WS_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_EXTENSION_CONNS: usize = 32;

struct ConnPending {
    closed: bool,
    calls: HashMap<String, oneshot::Sender<Value>>,
}

pub struct BrowserConn {
    pub id: String,
    pub version: String,
    pub agent: String,
    pub key_authenticated: bool,
    pub connected_unix: u64,
    pub warned_outdated: AtomicBool,
    tx: mpsc::UnboundedSender<String>,
    pending: Mutex<ConnPending>,
}

impl BrowserConn {
    pub fn display_name(&self) -> String {
        browser_display_name(&self.agent)
    }

    fn insert_pending(&self, call_id: String, tx: oneshot::Sender<Value>) -> bool {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return false;
        }
        guard.calls.insert(call_id, tx);
        true
    }

    fn remove_pending(&self, call_id: &str) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.calls.remove(call_id);
    }

    fn complete_call(&self, call_id: &str, result: Value) {
        let sender = {
            let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            guard.calls.remove(call_id)
        };
        if let Some(tx) = sender {
            let _ = tx.send(result);
        }
    }

    fn close_and_drain(&self) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        guard.calls.clear();
    }
}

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
    next_conn_id: u64,
}

pub struct BrowserRelay {
    gateway_ws_url: String,
    access_key: Option<String>,
    allow_ext_refresh: bool,
    ext_refreshed: AtomicBool,
    active_sockets: AtomicUsize,
    next_call_id: AtomicU64,
    inner: Mutex<RelayInner>,
}

impl BrowserRelay {
    pub fn new(
        gateway_ws_url: String,
        access_key: Option<String>,
        allow_ext_refresh: bool,
    ) -> Self {
        Self {
            gateway_ws_url,
            access_key: access_key.filter(|k| !k.trim().is_empty()),
            allow_ext_refresh,
            ext_refreshed: AtomicBool::new(false),
            active_sockets: AtomicUsize::new(0),
            next_call_id: AtomicU64::new(0),
            inner: Mutex::new(RelayInner {
                conns: Vec::new(),
                chosen: HashMap::new(),
                next_conn_id: 0,
            }),
        }
    }

    pub fn access_key(&self) -> Option<&str> {
        self.access_key.as_deref()
    }

    pub fn all_browsers(&self) -> Vec<Arc<BrowserConn>> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conns.clone()
    }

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

    pub async fn call_extension(
        self: &Arc<Self>,
        session: &str,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        let Some(conn) = self.for_session(session) else {
            return Err(not_connected_message());
        };
        let call_id = (self.next_call_id.fetch_add(1, Ordering::Relaxed) + 1).to_string();
        let (tx, rx) = oneshot::channel();
        if !conn.insert_pending(call_id.clone(), tx) {
            return Err("couldn't reach ZenPie Browser extension: connection closed".to_string());
        }
        let cleanup = PendingGuard {
            conn: Arc::clone(&conn),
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

    fn try_acquire_socket_slot(self: &Arc<Self>) -> Option<SocketSlotGuard> {
        let mut cur = self.active_sockets.load(Ordering::Acquire);
        loop {
            if cur >= MAX_EXTENSION_CONNS {
                return None;
            }
            match self.active_sockets.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(SocketSlotGuard {
                        relay: Arc::clone(self),
                    });
                }
                Err(next) => cur = next,
            }
        }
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
            pending: Mutex::new(ConnPending {
                closed: false,
                calls: HashMap::new(),
            }),
        });
        guard.conns.push(Arc::clone(&conn));
        conn
    }

    fn remove_conn(&self, conn_id: &str) {
        let removed = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let found = guard
                .conns
                .iter()
                .position(|c| c.id == conn_id)
                .map(|idx| guard.conns.remove(idx));
            guard.chosen.retain(|_, v| v != conn_id);
            found
        };
        if let Some(conn) = removed {
            conn.close_and_drain();
        }
    }
}

struct SocketSlotGuard {
    relay: Arc<BrowserRelay>,
}

impl Drop for SocketSlotGuard {
    fn drop(&mut self) {
        self.relay.active_sockets.fetch_sub(1, Ordering::AcqRel);
    }
}

struct PendingGuard {
    conn: Arc<BrowserConn>,
    call_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.conn.remove_pending(&self.call_id);
    }
}

pub fn not_connected_message() -> String {
    format!(
        "ZenPie Browser isn't connected, so there is no browser to use. Ask the user to run `zenpie-browser setup` and load `~/{}` as an unpacked extension in `chrome://extensions` (or `edge://extensions`). Once loaded, it connects automatically whenever that browser and `zenpie-browser` are running.",
        crate::ext::DEFAULT_FOLDER_NAME
    )
}

pub async fn ws_upgrade_handler(
    State(relay): State<Arc<BrowserRelay>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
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

    let pre_authenticated = if let Some(expected) = relay.access_key() {
        if let Some(actual) = bearer_token(&headers) {
            if !zenpie_x::crypto::constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
                return (StatusCode::FORBIDDEN, "invalid access key").into_response();
            }
            true
        } else {
            false
        }
    } else {
        let host_ok = single_host_header(&headers).is_some_and(is_loopback_host_header);
        if !peer.ip().to_canonical().is_loopback() || !host_ok {
            return (
                StatusCode::FORBIDDEN,
                "remote browser connections require starting zenpie-browser with --key",
            )
                .into_response();
        }
        false
    };

    let Some(slot) = relay.try_acquire_socket_slot() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "too many browser connections",
        )
            .into_response();
    };

    ws.max_message_size(MAX_WS_FRAME_BYTES)
        .max_frame_size(MAX_WS_FRAME_BYTES)
        .on_upgrade(move |socket| handle_extension_socket(relay, socket, pre_authenticated, slot))
}

async fn handle_extension_socket(
    relay: Arc<BrowserRelay>,
    socket: WebSocket,
    pre_authenticated: bool,
    _slot: SocketSlotGuard,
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

    let hello_deadline = Instant::now() + HELLO_TIMEOUT;
    let hello_msg = loop {
        let next = tokio::time::timeout_at(hello_deadline, ws_stream.next()).await;
        let Ok(Some(Ok(frame))) = next else {
            writer.abort();
            return;
        };
        let text = match frame {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => match String::from_utf8(b.to_vec()) {
                Ok(s) => s,
                Err(_) => {
                    writer.abort();
                    return;
                }
            },
            Message::Close(_) => {
                writer.abort();
                return;
            }
            _ => continue,
        };
        let Ok(msg) = serde_json::from_str::<Value>(&text) else {
            writer.abort();
            return;
        };
        break msg;
    };

    if hello_msg.get("type").and_then(Value::as_str) != Some("hello") {
        writer.abort();
        return;
    }

    let key_authenticated = if let Some(expected) = relay.access_key() {
        if !pre_authenticated {
            let Some(actual) = hello_msg
                .get("key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                writer.abort();
                return;
            };
            if !zenpie_x::crypto::constant_time_eq(actual.as_bytes(), expected.as_bytes()) {
                writer.abort();
                return;
            }
        }
        true
    } else {
        false
    };

    let version = hello_msg
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("0.0.0")
        .to_string();
    let agent = hello_msg
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let conn = relay.register_conn(version.clone(), agent, key_authenticated, tx.clone());

    if !key_authenticated
        && relay.allow_ext_refresh
        && is_older_version(&version, &bundled_version())
        && relay
            .ext_refreshed
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    {
        let ws_url = relay.gateway_ws_url.clone();
        drop(tokio::task::spawn_blocking(move || {
            refresh_installed_extension(&ws_url);
        }));
    }

    while let Ok(Some(Ok(frame))) = tokio::time::timeout(WS_IDLE_TIMEOUT, ws_stream.next()).await {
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
            Some("hello") => {}
            Some("ping") => {
                let _ = tx.send("{\"type\":\"pong\"}".to_string());
            }
            _ => {
                if let Some(id) = msg.get("id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    let result = msg.get("result").cloned().unwrap_or(Value::Null);
                    conn.complete_call(id, result);
                }
            }
        }
    }

    relay.remove_conn(&conn.id);
    writer.abort();
}

pub fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn single_host_header(headers: &HeaderMap) -> Option<&str> {
    let mut vals = headers.get_all(header::HOST).iter();
    let first = vals.next()?;
    if vals.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

enum ParsedHost<'a> {
    Ip(IpAddr),
    Domain(&'a str),
}

fn parse_strict_port(port: &str) -> Option<u16> {
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|&p| p > 0)
}

fn parse_host_header(raw: &str) -> Option<ParsedHost<'_>> {
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let (addr_str, tail) = rest.split_once(']')?;
        if !tail.is_empty() {
            let port = tail.strip_prefix(':')?;
            parse_strict_port(port)?;
        }
        let v6: Ipv6Addr = addr_str.parse().ok()?;
        return Some(ParsedHost::Ip(IpAddr::V6(v6)));
    }
    let host = match raw.split_once(':') {
        Some((h, port)) => {
            parse_strict_port(port)?;
            h
        }
        None => raw,
    };
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        return Some(ParsedHost::Ip(IpAddr::V4(v4)));
    }
    if zenpie_x::is_valid_allow_host(host) {
        return Some(ParsedHost::Domain(host));
    }
    None
}

pub fn is_valid_host_header(host_header: &str) -> bool {
    parse_host_header(host_header).is_some()
}

pub fn is_loopback_host_header(host_header: &str) -> bool {
    match parse_host_header(host_header) {
        Some(ParsedHost::Ip(ip)) => ip.to_canonical().is_loopback(),
        Some(ParsedHost::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}
