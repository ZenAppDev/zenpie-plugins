//! Concurrent stdio JSON-RPC bridge (`zenpie-browser mcp`) and process-tree-safe
//! background daemon auto-starter.
//!
//! Because ZenPie's `mcp-stdio-call` spawns a short-lived stdio child per RPC and
//! terminates its process group afterwards, `zenpie-browser mcp` checks whether
//! the local `zenpie-browser serve` daemon is already listening on `/healthz`; if
//! not, it invokes `zenpie-browser daemonize` to double-spawn `serve` in an
//! independent process group so the browser's WebSocket connection stays alive
//! across stdio calls.

use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tokio::task::JoinSet;

use crate::mcp::SESSION_HEADER;

/// Options for [`run_stdio`] and [`relay_stdio_streams`].
#[derive(Debug, Clone)]
pub struct StdioConfig {
    pub gateway_http_url: String,
    pub listen_if_spawn: Option<SocketAddr>,
    pub mcp_token: Option<String>,
    pub auto_spawn: bool,
}

/// Builds a pure-Rust `reqwest::Client` using `zenpie-x`'s `rustls-graviola` TLS provider and `.no_proxy()`.
pub fn build_http_client(timeout: Duration) -> Result<Client, String> {
    let tls = zenpie_x::tls::client_config_with_options(true, true, &[], false)
        .map_err(|e| format!("failed to initialize pure-Rust TLS client: {e}"))?;
    Client::builder()
        .use_preconfigured_tls(tls)
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))
}

/// Queries `GET <gateway>/healthz` and returns the parsed JSON status if healthy.
pub async fn query_healthz(
    client: &Client,
    gateway_http_url: &str,
    mcp_token: Option<&str>,
) -> Result<Value, String> {
    let url = format!("{}/healthz", gateway_http_url.trim_end_matches('/'));
    let mut req = client.get(&url);
    if let Some(tok) = mcp_token.filter(|s| !s.is_empty()) {
        req = req.bearer_auth(tok);
    }
    let resp = req.send().await.map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("healthz returned HTTP {}", resp.status()));
    }
    let raw = resp.bytes().await.map_err(|e| e.to_string())?;
    serde_json::from_slice::<Value>(&raw).map_err(|e| e.to_string())
}

/// Ensures the background `zenpie-browser serve` daemon is reachable, auto-spawning it on loopback if needed.
pub async fn ensure_daemon_running(cfg: &StdioConfig) -> Result<(), String> {
    let probe_client = build_http_client(Duration::from_millis(750))?;
    if query_healthz(
        &probe_client,
        &cfg.gateway_http_url,
        cfg.mcp_token.as_deref(),
    )
    .await
    .is_ok()
    {
        return Ok(());
    }
    if !cfg.auto_spawn {
        return Err(format!(
            "zenpie-browser daemon is not reachable at {}",
            cfg.gateway_http_url
        ));
    }
    let Some(listen_addr) = cfg.listen_if_spawn else {
        return Err(format!(
            "cannot auto-spawn non-local gateway {}",
            cfg.gateway_http_url
        ));
    };
    if !listen_addr.ip().is_loopback() {
        return Err(format!(
            "refusing to auto-spawn on non-loopback address {listen_addr}"
        ));
    }

    spawn_detached_via_daemonizer(listen_addr, cfg.mcp_token.as_deref())?;

    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if query_healthz(
            &probe_client,
            &cfg.gateway_http_url,
            cfg.mcp_token.as_deref(),
        )
        .await
        .is_ok()
        {
            return Ok(());
        }
    }
    Err(format!(
        "timed out waiting for auto-spawned zenpie-browser daemon on {listen_addr}"
    ))
}

fn spawn_detached_via_daemonizer(
    listen_addr: SocketAddr,
    mcp_token: Option<&str>,
) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate current zenpie-browser executable: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    zenpie_x::process::configure_no_window(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.arg("daemonize")
        .arg("--listen")
        .arg(listen_addr.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(tok) = mcp_token.filter(|s| !s.is_empty()) {
        cmd.arg("--mcp-token").arg(tok);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch zenpie-browser daemonize: {e}"))?;
    let _ = child.wait();
    Ok(())
}

/// Second-stage launcher invoked by `zenpie-browser daemonize`: spawns `serve` in its own process group and exits immediately.
pub fn run_daemonize_stage(listen_addr: SocketAddr, mcp_token: Option<&str>) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate current zenpie-browser executable: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    zenpie_x::process::configure_no_window(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.arg("serve")
        .arg("--listen")
        .arg(listen_addr.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(tok) = mcp_token.filter(|s| !s.is_empty()) {
        cmd.arg("--mcp-token").arg(tok);
    }
    cmd.spawn()
        .map_err(|e| format!("failed to spawn detached zenpie-browser serve: {e}"))?;
    Ok(())
}

/// Runs the stdio MCP bridge against `tokio::io::stdin()` and `tokio::io::stdout()`.
pub async fn run_stdio(cfg: StdioConfig) -> Result<(), String> {
    ensure_daemon_running(&cfg).await?;
    let session_id = generate_stdio_session_id();
    relay_stdio_streams(cfg, session_id, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Relays newline-delimited JSON-RPC messages from `reader` concurrently to `POST <gateway>/mcp` and writes replies to `writer`.
pub async fn relay_stdio_streams<R, W>(
    cfg: StdioConfig,
    session_id: String,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let client = build_http_client(Duration::from_secs(120))?;
    let mcp_url = format!("{}/mcp", cfg.gateway_http_url.trim_end_matches('/'));
    let writer = Arc::new(Mutex::new(writer));
    let mut lines = BufReader::new(reader).lines();
    let mut tasks = JoinSet::new();

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("stdin read error: {e}"))?
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let client = client.clone();
        let url = mcp_url.clone();
        let session = session_id.clone();
        let token = cfg.mcp_token.clone();
        let out = Arc::clone(&writer);
        let payload = trimmed.to_string();

        tasks.spawn(async move {
            let reply = forward_one_line(&client, &url, &session, token.as_deref(), &payload).await;
            if let Some(mut line_out) = reply {
                line_out.push('\n');
                let mut guard = out.lock().await;
                let _ = guard.write_all(line_out.as_bytes()).await;
                let _ = guard.flush().await;
            }
        });
    }

    while tasks.join_next().await.is_some() {}
    Ok(())
}

async fn forward_one_line(
    client: &Client,
    mcp_url: &str,
    session: &str,
    mcp_token: Option<&str>,
    raw_line: &str,
) -> Option<String> {
    let parsed: Value = match serde_json::from_str(raw_line) {
        Ok(v) => v,
        Err(e) => {
            return Some(
                json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                })
                .to_string(),
            );
        }
    };
    let req_id = parsed.get("id").cloned();

    let mut req = client
        .post(mcp_url)
        .header("content-type", "application/json")
        .header(SESSION_HEADER, session)
        .body(raw_line.to_string());
    if let Some(tok) = mcp_token.filter(|s| !s.is_empty()) {
        req = req.bearer_auth(tok);
    }

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let id = req_id?;
            return Some(
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": format!("zenpie-browser relay unreachable: {e}") }
                })
                .to_string(),
            );
        }
    };

    if resp.status() == reqwest::StatusCode::ACCEPTED {
        return None;
    }
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let id = req_id?;
        return Some(
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32000, "message": format!("HTTP {status}: {}", text.trim()) }
            })
            .to_string(),
        );
    }

    let body = resp.text().await.ok()?;
    let compact: Value = serde_json::from_str(&body).ok()?;
    serde_json::to_string(&compact).ok()
}

/// Parses a `http://127.0.0.1:PORT` or `http://localhost:PORT` URL into a loopback `SocketAddr` for auto-spawning.
pub fn parse_loopback_listen_addr(gateway_http_url: &str) -> Option<SocketAddr> {
    let rest = gateway_http_url.trim().strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if let Ok(addr) = authority.parse::<SocketAddr>() {
        return addr.ip().is_loopback().then_some(addr);
    }
    if let Some(port_str) = authority.strip_prefix("localhost:")
        && let Ok(port) = port_str.parse::<u16>()
    {
        return Some(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    None
}

fn generate_stdio_session_id() -> String {
    let mut bytes = [0u8; 8];
    if zenpie_x::crypto::random_bytes(&mut bytes).is_ok() {
        format!("stdio-{}", zenpie_x::crypto::hex_lower(&bytes))
    } else {
        format!(
            "stdio-{}",
            &zenpie_x::crypto::sha256_hex(zenpie_x::unique_stamp().as_bytes())[..16]
        )
    }
}
