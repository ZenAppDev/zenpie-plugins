//! 只监听 IPv4 回环。WebSocket 限定扩展来源，工具端只接受带认证的非网页请求。
mod auth;
mod download;
mod relay;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State, ws::WebSocketUpgrade},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    env,
    io::{self, IsTerminal, Read, Write},
    sync::{Arc, Mutex},
    time::Duration,
};
use tools_browser::{MAX_REQUEST, PORT, http_token, validate};
use zenpie_plugins_kit::mcp_error_result;

use crate::{
    auth::{ORIGIN, pairing_key, valid_hex},
    download::Downloads,
    relay::Relay,
};

type Shared = Arc<Bridge>;

struct Bridge {
    port: u16,
    host: String,
    key: String,
    authorization: String,
    relay: Mutex<Relay>,
    clips: Mutex<Downloads>,
}

impl Bridge {
    fn new(port: u16, key: String) -> Shared {
        Arc::new(Bridge {
            port,
            host: format!("127.0.0.1:{port}"),
            authorization: format!("Bearer {}", http_token(&key)),
            key,
            relay: Mutex::new(Relay::default()),
            clips: Mutex::new(Downloads::default()),
        })
    }

    fn local(&self, h: &HeaderMap) -> bool {
        h.get(header::HOST).is_some_and(|v| v == self.host.as_str())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    session: String,
    args: Value,
}

async fn browser(
    State(s): State<Shared>,
    headers: HeaderMap,
    Json(call): Json<Call>,
) -> Result<Json<Value>, StatusCode> {
    if !s.local(&headers)
        || headers.contains_key(header::ORIGIN)
        || headers.contains_key("sec-fetch-site")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if !headers
        .get(header::AUTHORIZATION)
        .is_some_and(|v| v == s.authorization.as_str())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if !valid_hex(&call.session, 64) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if let Err(e) = validate(&call.args) {
        return Ok(Json(mcp_error_result(format!("BAD_ARGS: {e}"))));
    }
    Ok(Json(relay::call(&s, call).await))
}

async fn connect(
    State(s): State<Shared>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !s.local(&headers) || !headers.get(header::ORIGIN).is_some_and(|v| v == ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    upgrade
        .max_frame_size(24 * 1024 * 1024)
        .max_message_size(24 * 1024 * 1024)
        .on_upgrade(move |socket| relay::serve(s, socket))
}

async fn download(State(s): State<Shared>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if !s.local(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match s.clips.lock().unwrap().get(&id) {
        Some(response) => response.into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn router(state: Shared) -> Router {
    Router::new()
        .route("/v1/browser", post(browser))
        .route("/v1/extension", get(connect))
        .route("/recordings/{id}", get(download))
        .layer(DefaultBodyLimit::max(MAX_REQUEST))
        .with_state(state)
}

// 托管时不读用户的默认配对文件。网关退出会关闭管道，即使异常退出也不会留下桥接进程。
fn managed_key() -> io::Result<String> {
    let mut input = [0_u8; 65];
    io::stdin().read_exact(&mut input)?;
    let key = std::str::from_utf8(&input[..64]).map_err(io::Error::other)?;
    if input[64] != b'\n' || !valid_hex(key, 64) {
        return Err(io::Error::other("托管配对码无效"));
    }
    std::thread::spawn(|| {
        let _ = io::stdin().read(&mut [0_u8; 1]);
        std::process::exit(0);
    });
    Ok(key.to_string())
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut port = PORT;
    let mut show = false;
    let mut managed = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                port = args
                    .next()
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|n| *n >= 1024)
                    .ok_or_else(|| io::Error::other("请指定 1024 到 65535 的端口"))?
            }
            "--pair" => show = true,
            "--managed" => managed = true,
            "-h" | "--help" => {
                println!(
                    "zenpie-browser [--port {PORT}]    启动本机桥接程序，按 Ctrl+C 停止\nzenpie-browser --pair           创建或显示配对码后退出"
                );
                return Ok(());
            }
            _ => return Err(io::Error::other("未知参数，请运行 zenpie-browser --help")),
        }
    }
    if managed && show {
        return Err(io::Error::other("托管模式不支持显示配对码"));
    }
    let (key, created) = if managed {
        (managed_key()?, false)
    } else {
        pairing_key()?
    };
    if show {
        println!("{key}");
        return Ok(());
    }
    let state = Bridge::new(port, key);
    let listener = tokio::net::TcpListener::bind(&state.host).await?;
    eprintln!("ZenPie Browser 已在 {} 启动，按 Ctrl+C 停止。", state.host);
    if managed {
        println!("ZENPIE_READY_V1");
        io::stdout().flush()?;
    } else if created && io::stderr().is_terminal() {
        eprintln!(
            "请在浏览器扩展和 ZenPie 插件中各填一次配对码，勿分享给他人。\n{}",
            state.key
        );
    } else {
        eprintln!("需要配对码时，请在另一终端运行 zenpie-browser --pair。");
    }
    let app = router(state.clone());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            state.clips.lock().unwrap().expire();
            state.relay.lock().unwrap().expire();
        }
    });
    axum::serve(listener, app).await
}
