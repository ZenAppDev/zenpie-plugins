use std::io;
use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;

use crate::mcp::SESSION_HEADER;

const MAX_INFLIGHT_STDIO_REQUESTS: usize = 32;
const MAX_STDIO_LINE_BYTES: usize = 2 * 1024 * 1024;
const MCP_TOKEN_ENV: &str = "ZENPIE_BROWSER_MCP_TOKEN";
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

#[derive(Debug, Clone)]
pub struct StdioConfig {
    pub gateway_http_url: String,
    pub listen_if_spawn: Option<SocketAddr>,
    pub mcp_token: Option<String>,
    pub auto_spawn: bool,
}

enum ProbeError {
    Auth(StatusCode),
    Other(String),
}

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

async fn probe_healthz(
    client: &Client,
    gateway_http_url: &str,
    mcp_token: Option<&str>,
) -> Result<Value, ProbeError> {
    let url = format!("{}/healthz", gateway_http_url.trim_end_matches('/'));
    let mut req = client.get(&url);
    if let Some(tok) = mcp_token.filter(|s| !s.is_empty()) {
        req = req.bearer_auth(tok);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| ProbeError::Other(e.to_string()))?;
    let status = resp.status();
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(ProbeError::Auth(status));
    }
    if !status.is_success() {
        return Err(ProbeError::Other(format!("healthz returned HTTP {status}")));
    }
    let raw = resp
        .bytes()
        .await
        .map_err(|e| ProbeError::Other(e.to_string()))?;
    serde_json::from_slice::<Value>(&raw).map_err(|e| ProbeError::Other(e.to_string()))
}

pub async fn query_healthz(
    client: &Client,
    gateway_http_url: &str,
    mcp_token: Option<&str>,
) -> Result<Value, String> {
    probe_healthz(client, gateway_http_url, mcp_token)
        .await
        .map_err(|e| match e {
            ProbeError::Auth(status) => format!("healthz returned HTTP {status}"),
            ProbeError::Other(msg) => msg,
        })
}

pub async fn ensure_daemon_running(cfg: &StdioConfig) -> Result<(), String> {
    let probe_client = build_http_client(Duration::from_millis(750))?;
    match probe_healthz(
        &probe_client,
        &cfg.gateway_http_url,
        cfg.mcp_token.as_deref(),
    )
    .await
    {
        Ok(_) => return Ok(()),
        Err(ProbeError::Auth(status)) => {
            return Err(format!(
                "zenpie-browser daemon rejected authentication (HTTP {status}); check --mcp-token or {MCP_TOKEN_ENV}"
            ));
        }
        Err(ProbeError::Other(_)) => {}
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
    if !listen_addr.ip().to_canonical().is_loopback() {
        return Err(format!(
            "refusing to auto-spawn on non-loopback address {listen_addr}"
        ));
    }

    let token = cfg.mcp_token.clone();
    tokio::task::spawn_blocking(move || {
        spawn_detached_via_daemonizer(listen_addr, token.as_deref())
    })
    .await
    .map_err(|e| format!("failed to join daemon launcher task: {e}"))??;

    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        match probe_healthz(
            &probe_client,
            &cfg.gateway_http_url,
            cfg.mcp_token.as_deref(),
        )
        .await
        {
            Ok(_) => return Ok(()),
            Err(ProbeError::Auth(status)) => {
                return Err(format!(
                    "zenpie-browser daemon rejected authentication (HTTP {status}); check --mcp-token or {MCP_TOKEN_ENV}"
                ));
            }
            Err(ProbeError::Other(_)) => {}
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
    let mut cmd = detached_self_command("daemonize", listen_addr, mcp_token)?;
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch zenpie-browser daemonize: {e}"))?;
    let _ = child.wait();
    Ok(())
}

fn detached_self_command(
    subcommand: &str,
    listen_addr: SocketAddr,
    mcp_token: Option<&str>,
) -> Result<std::process::Command, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate current zenpie-browser executable: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(zenpie_x::process::CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.arg(subcommand)
        .arg("--listen")
        .arg(listen_addr.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(tok) = mcp_token.filter(|s| !s.is_empty()) {
        cmd.env(MCP_TOKEN_ENV, tok);
    } else {
        cmd.env_remove(MCP_TOKEN_ENV);
    }
    Ok(cmd)
}

pub fn run_daemonize_stage(listen_addr: SocketAddr, mcp_token: Option<&str>) -> Result<(), String> {
    let mut cmd = detached_self_command("serve", listen_addr, mcp_token)?;
    cmd.spawn()
        .map_err(|e| format!("failed to spawn detached zenpie-browser serve: {e}"))?;
    Ok(())
}

pub async fn run_stdio(cfg: StdioConfig) -> Result<(), String> {
    ensure_daemon_running(&cfg).await?;
    let session_id = generate_stdio_session_id();
    relay_stdio_streams(cfg, session_id, tokio::io::stdin(), tokio::io::stdout()).await
}

enum LineRead {
    Eof,
    Line(String),
    TooLong,
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<LineRead> {
    buf.clear();
    let mut overflowed = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if overflowed {
                return Ok(LineRead::TooLong);
            }
            if buf.is_empty() {
                return Ok(LineRead::Eof);
            }
            let s = String::from_utf8(std::mem::take(buf))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            return Ok(LineRead::Line(s));
        }
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let chunk = match newline_pos {
            Some(pos) => &available[..pos],
            None => available,
        };
        let consume_len = match newline_pos {
            Some(pos) => pos + 1,
            None => available.len(),
        };
        if !overflowed {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                overflowed = true;
                buf.clear();
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        reader.consume(consume_len);
        if newline_pos.is_some() {
            if overflowed {
                return Ok(LineRead::TooLong);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            let s = String::from_utf8(std::mem::take(buf))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            return Ok(LineRead::Line(s));
        }
    }
}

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
    let sem = Arc::new(Semaphore::new(MAX_INFLIGHT_STDIO_REQUESTS));
    let mut buf_reader = BufReader::new(reader);
    let mut line_buf = Vec::new();
    let mut tasks = JoinSet::new();

    loop {
        while tasks.try_join_next().is_some() {}
        let raw = match read_bounded_line(&mut buf_reader, &mut line_buf, MAX_STDIO_LINE_BYTES)
            .await
            .map_err(|e| format!("stdin read error: {e}"))?
        {
            LineRead::Eof => break,
            LineRead::TooLong => {
                let err_line = format!(
                    "{}\n",
                    json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32000, "message": "request line exceeds maximum length" }
                    })
                );
                let mut guard = writer.lock().await;
                let _ = guard.write_all(err_line.as_bytes()).await;
                let _ = guard.flush().await;
                continue;
            }
            LineRead::Line(s) => s,
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let permit = Arc::clone(&sem)
            .acquire_owned()
            .await
            .map_err(|_| "stdio concurrency semaphore closed".to_string())?;
        let client = client.clone();
        let url = mcp_url.clone();
        let session = session_id.clone();
        let token = cfg.mcp_token.clone();
        let out = Arc::clone(&writer);
        let payload = trimmed.to_string();

        tasks.spawn(async move {
            let _permit = permit;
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

fn error_reply_for(parsed: &Value, code: i32, message: impl Into<String>) -> Option<String> {
    let msg = message.into();
    match parsed {
        Value::Object(obj) => {
            let id = obj.get("id")?.clone();
            Some(
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": code, "message": msg }
                })
                .to_string(),
            )
        }
        Value::Array(items) => {
            let mut errors = Vec::new();
            for item in items {
                if let Some(id) = item.as_object().and_then(|o| o.get("id")).cloned() {
                    errors.push(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": code, "message": msg.clone() }
                    }));
                }
            }
            (!errors.is_empty()).then(|| Value::Array(errors).to_string())
        }
        _ => Some(
            json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": code, "message": msg }
            })
            .to_string(),
        ),
    }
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
            return error_reply_for(
                &parsed,
                -32000,
                format!("zenpie-browser relay unreachable: {e}"),
            );
        }
    };

    if resp.status() == StatusCode::ACCEPTED {
        return None;
    }
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return error_reply_for(&parsed, -32000, format!("HTTP {status}: {}", text.trim()));
    }

    let body = match resp.text().await {
        Ok(b) => b,
        Err(e) => {
            return error_reply_for(
                &parsed,
                -32000,
                format!("failed to read relay response body: {e}"),
            );
        }
    };
    let compact: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            return error_reply_for(
                &parsed,
                -32000,
                format!("invalid JSON from zenpie-browser relay: {e}"),
            );
        }
    };
    serde_json::to_string(&compact).ok().or_else(|| {
        error_reply_for(
            &parsed,
            -32000,
            "failed to serialize relay response".to_string(),
        )
    })
}

pub fn parse_loopback_listen_addr(gateway_http_url: &str) -> Option<SocketAddr> {
    let rest = gateway_http_url.trim().strip_prefix("http://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if let Ok(addr) = authority.parse::<SocketAddr>() {
        return (addr.ip().to_canonical().is_loopback() && addr.port() > 0).then_some(addr);
    }
    if let Some((host, port_str)) = authority.split_once(':')
        && host.eq_ignore_ascii_case("localhost")
        && let Ok(port) = port_str.parse::<u16>()
        && port > 0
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
