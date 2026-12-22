//! End-to-end integration tests for `zenpie-browser`:
//! - RSA public-key -> Chromium Extension ID derivation (`EXT_ID`)
//! - Unpacked folder & `.zip` extension installer
//! - WebSocket `Origin` & key access control + anti-CSRF `/mcp` protection
//! - Multi-browser selection (`browsers` / `use_browser`), inline JPEG screenshot downscaling
//! - Pure-Rust MP4 (H.264 `avc1`) & GIF session recording + HMAC-signed HTTP Range downloads
//! - Concurrent stdio JSON-RPC bridge & process-group-surviving background daemon auto-spawn

use std::io::{Cursor, Read};
use std::net::{SocketAddr, TcpListener};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use image::{ColorType, ImageEncoder, Rgba, RgbaImage};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use zenpie_browser::ext::{
    EXT_ID, EXT_ORIGIN, build_extension_zip, bundled_manifest_key, bundled_version,
    compute_extension_id, is_older_version, render_config_js, write_extension_dir,
};
use zenpie_browser::mcp::{SESSION_HEADER, ServerConfig, start_server};
use zenpie_browser::media::recording_caption;
use zenpie_browser::stdio::{StdioConfig, build_http_client, query_healthz, relay_stdio_streams};

fn sample_png_base64(width: u32, height: u32, color: [u8; 4]) -> String {
    let mut img = RgbaImage::from_pixel(width, height, Rgba(color));
    for y in (0..height).step_by(24) {
        for x in 0..width {
            img.put_pixel(x, y, Rgba([240, 245, 250, 255]));
        }
    }
    let mut png_bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png_bytes)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ColorType::Rgba8.into(),
        )
        .expect("encode sample png");
    base64::engine::general_purpose::STANDARD.encode(png_bytes)
}

async fn spawn_fake_extension(
    ws_addr: SocketAddr,
    version: &str,
    user_agent: &str,
    browser_tag: &str,
) -> tokio::task::JoinHandle<()> {
    let url = format!("ws://{ws_addr}/v1/browser/extension");
    let mut req = url.into_client_request().expect("ws request");
    req.headers_mut()
        .insert("Origin", EXT_ORIGIN.parse().expect("origin header"));
    let (ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("connect fake extension");
    let (mut sink, mut stream) = ws.split();

    let hello = json!({
        "type": "hello",
        "version": version,
        "agent": user_agent,
    });
    sink.send(WsMessage::Text(hello.to_string().into()))
        .await
        .expect("send hello");

    let tag = browser_tag.to_string();
    let png_b64 = sample_png_base64(1400, 900, [28, 62, 94, 255]);

    tokio::spawn(async move {
        while let Some(Ok(frame)) = stream.next().await {
            let WsMessage::Text(text) = frame else {
                continue;
            };
            let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(call_id) = msg.get("id").and_then(Value::as_str) else {
                continue;
            };
            let tool = msg.get("tool").and_then(Value::as_str).unwrap_or_default();
            let args = msg.get("args").cloned().unwrap_or(Value::Null);
            let result = match tool {
                "browser_tabs" => json!({
                    "content": [{
                        "type": "text",
                        "text": format!("1 tabs (* is active):\n* t101 [ZenPie] \"{tag} Tab\" https://example.com")
                    }]
                }),
                "browser_click" => {
                    let r = args.get("ref").and_then(Value::as_str).unwrap_or("e1");
                    json!({
                        "content": [{
                            "type": "text",
                            "text": format!("Clicked {r} on {tag}; use browser_tabs select to switch.\n\nTab t101: Example — https://example.com\n1 refs\n\n- button \"Submit\" [ref=e1]")
                        }]
                    })
                }
                "browser_type" => json!({
                    "content": [{
                        "type": "text",
                        "text": format!("Typed into e2 on {tag}.")
                    }]
                }),
                "browser_screenshot" => json!({
                    "content": [
                        { "type": "image", "data": png_b64, "mimeType": "image/png" },
                        { "type": "text", "text": "Tab t101: Example — https://example.com" }
                    ]
                }),
                other => json!({
                    "content": [{ "type": "text", "text": format!("unhandled {other}") }],
                    "isError": true
                }),
            };
            let reply = json!({ "id": call_id, "result": result });
            if sink
                .send(WsMessage::Text(reply.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
        }
    })
}

#[test]
fn manifest_key_derives_exact_chromium_extension_id_and_packages_assets() {
    let key = bundled_manifest_key().expect("bundled manifest key");
    let derived = compute_extension_id(&key).expect("derive extension id");
    assert_eq!(derived, EXT_ID);
    assert_eq!(EXT_ORIGIN, format!("chrome-extension://{EXT_ID}"));
    assert_eq!(bundled_version(), env!("CARGO_PKG_VERSION"));

    assert!(is_older_version("0.0.9", "0.1.0"));
    assert!(!is_older_version("0.1.0", "0.1.0"));
    assert!(!is_older_version("0.2.0", "0.1.0"));
    assert_eq!(
        render_config_js("https://relay.example.com/", "sec\"ret"),
        "export const GATEWAY = \"wss://relay.example.com\";\nexport const KEY = \"sec\\\"ret\";\n"
    );

    // Privacy check: recording captions never include typed text / passwords.
    let cap = recording_caption(
        2,
        "type",
        &json!({ "ref": "e5", "text": "super-secret-password-123" }),
    );
    assert_eq!(cap, "2  type  e5");
    assert!(!cap.contains("super-secret"));

    // Unpacked directory write + idempotent overwrite
    let tmp = tempfile::tempdir().expect("tempdir");
    let ext_dir = tmp.path().join("ZenPie Browser Extension");
    write_extension_dir(&ext_dir, "http://127.0.0.1:3627", "").expect("write unpacked");
    assert!(ext_dir.join("manifest.json").is_file());
    assert!(ext_dir.join("background.js").is_file());
    assert!(ext_dir.join("tabs.js").is_file());
    assert!(ext_dir.join("icon-128.png").is_file());
    let cfg_text = std::fs::read_to_string(ext_dir.join("config.js")).expect("read config.js");
    assert!(cfg_text.contains("ws://127.0.0.1:3627"));

    // ZIP archive bundle
    let zip_bytes =
        build_extension_zip("https://zenpie.example.com", "k_remote_1").expect("build zip");
    let mut archive = zip::ZipArchive::new(Cursor::new(zip_bytes)).expect("open zip");
    let mut zip_cfg = String::new();
    archive
        .by_name("zenpie-browser-extension/config.js")
        .expect("config.js in zip")
        .read_to_string(&mut zip_cfg)
        .expect("read zip config.js");
    assert!(zip_cfg.contains("wss://zenpie.example.com"));
    assert!(zip_cfg.contains("k_remote_1"));
}

#[tokio::test]
async fn relay_enforces_origin_handles_multi_browser_screenshots_recordings_and_stdio() {
    let srv = start_server(ServerConfig {
        listen: "127.0.0.1:0".parse().expect("addr"),
        public_url: None,
        key: None,
        mcp_token: None,
        upload_root: None,
    })
    .await
    .expect("start server");
    let addr = srv.local_addr;
    let base_http = format!("http://{addr}");
    let client = build_http_client(Duration::from_secs(15)).expect("http client");

    // 1. Anti-CSRF: browser Origin header on /mcp and /healthz must be rejected with 403.
    let csrf_resp = client
        .post(format!("{base_http}/mcp"))
        .header("Origin", "https://attacker.example")
        .header("content-type", "application/json")
        .body("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}")
        .send()
        .await
        .expect("csrf check");
    assert_eq!(csrf_resp.status(), reqwest::StatusCode::FORBIDDEN);

    // 2. Wrong extension Origin on WebSocket must be rejected before upgrade.
    let mut bad_ws_req = format!("ws://{addr}/v1/browser/extension")
        .into_client_request()
        .expect("bad ws req");
    bad_ws_req.headers_mut().insert(
        "Origin",
        "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .expect("bad origin"),
    );
    assert!(
        tokio_tungstenite::connect_async(bad_ws_req).await.is_err(),
        "foreign extension ID must be rejected"
    );

    // 3. Connect two fake browsers: b1 (Chrome, older 0.0.9) and b2 (Edge, current version).
    let ext1 = spawn_fake_extension(
        addr,
        "0.0.9",
        "Mozilla/5.0 AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36",
        "ChromeOne",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(60)).await;

    let ext2 = spawn_fake_extension(
        addr,
        &bundled_version(),
        "Mozilla/5.0 AppleWebKit/537.36 Chrome/132.0.0.0 Safari/537.36 Edg/132.0.0.0",
        "EdgeTwo",
    )
    .await;

    for _ in 0..30 {
        let st = query_healthz(&client, &base_http, None)
            .await
            .expect("healthz");
        if st["browsers"].as_array().map_or(0, Vec::len) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // 4. List browsers & switch session-A to b1 (Chrome), verify outdated notice + action name rewrite + inline JPEG screenshot.
    let call_mcp = |session: &str, body: Value| {
        let c = client.clone();
        let url = format!("{base_http}/mcp");
        let s = session.to_string();
        async move {
            let bytes = c
                .post(url)
                .header(SESSION_HEADER, s)
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .await
                .expect("post /mcp")
                .bytes()
                .await
                .expect("bytes /mcp");
            serde_json::from_slice::<Value>(&bytes).expect("json /mcp")
        }
    };

    let browsers_res = call_mcp(
        "sess-a",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "browser", "arguments": { "action": "browsers" } }
        }),
    )
    .await;
    let browsers_txt = browsers_res["result"]["content"][0]["text"]
        .as_str()
        .expect("browsers text");
    assert!(browsers_txt.contains("b1 Chrome 131"));
    assert!(browsers_txt.contains("* b2 Edge 132"));

    let use_res = call_mcp(
        "sess-a",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "browser", "arguments": { "action": "use_browser", "browser": "chrome" } }
        }),
    )
    .await;
    assert!(
        use_res["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("b1 (Chrome 131)")
    );

    let click_res = call_mcp(
        "sess-a",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "browser",
                "arguments": { "action": "click", "ref": "e1", "screenshot": true }
            }
        }),
    )
    .await;
    let content = click_res["result"]["content"]
        .as_array()
        .expect("click content");
    // Item 0: one-time outdated extension notice (0.0.9 < 0.1.0)
    assert!(
        content[0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("0.0.9")
    );
    // Item 1: rewritten tool mention ("browser_tabs select" -> "the tab_select action")
    assert!(
        content[1]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("the tab_select action")
    );
    // Item 2: downscaled inline JPEG <= 1024px wide
    assert_eq!(content[2]["type"], "image");
    assert_eq!(content[2]["mimeType"], "image/jpeg");
    let jpeg_bytes = base64::engine::general_purpose::STANDARD
        .decode(content[2]["data"].as_str().expect("jpeg b64"))
        .expect("decode jpeg");
    let decoded_jpeg = image::load_from_memory(&jpeg_bytes).expect("load jpeg");
    assert_eq!(decoded_jpeg.width(), 1024);

    // 5. Session recording: record_start -> click + type -> record_stop (MP4 & GIF) + HTTP Range download.
    for (fmt, magic) in [("mp4", &b"ftyp"[..]), ("gif", &b"GIF89a"[..])] {
        let _ = call_mcp(
            "sess-rec",
            json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": "browser", "arguments": { "action": "record_start" } }
            }),
        )
        .await;
        let _ = call_mcp(
            "sess-rec",
            json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": { "name": "browser", "arguments": { "action": "click", "ref": "e1" } }
            }),
        )
        .await;
        let _ = call_mcp(
            "sess-rec",
            json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": { "name": "browser", "arguments": { "action": "type", "ref": "e2", "text": "hunter2" } }
            }),
        )
        .await;
        let stop_res = call_mcp(
            "sess-rec",
            json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": { "name": "browser", "arguments": { "action": "record_stop", "format": fmt } }
            }),
        )
        .await;
        let media_url = stop_res["result"]["_meta"]["zenpie/files"][0]["url"]
            .as_str()
            .expect("signed media url");
        let dl = client.get(media_url).send().await.expect("get media");
        assert_eq!(dl.status(), reqwest::StatusCode::OK);
        let media_bytes = dl.bytes().await.expect("media bytes");
        if fmt == "mp4" {
            assert_eq!(&media_bytes[4..8], magic);
        } else {
            assert_eq!(&media_bytes[..6], magic);
        }

        // Range request check
        let partial = client
            .get(media_url)
            .header("Range", "bytes=0-15")
            .send()
            .await
            .expect("range get");
        assert_eq!(partial.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.bytes().await.expect("partial bytes").len(), 16);

        // Tampered signature must fail
        let tampered = format!("{media_url}0");
        let bad_dl = client.get(tampered).send().await.expect("tampered get");
        assert_eq!(bad_dl.status(), reqwest::StatusCode::NOT_FOUND);
    }

    // 6. Concurrent stdio JSON-RPC stream relay test.
    let (mut client_in, bridge_in) = tokio::io::duplex(16 * 1024);
    let (bridge_out, client_out) = tokio::io::duplex(64 * 1024);
    let stdio_cfg = StdioConfig {
        gateway_http_url: base_http.clone(),
        listen_if_spawn: None,
        mcp_token: None,
        auto_spawn: false,
    };
    let bridge_task = tokio::spawn(async move {
        relay_stdio_streams(stdio_cfg, "stdio-test".to_string(), bridge_in, bridge_out).await
    });

    let input_lines = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":101,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":102,\"method\":\"tools/list\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":103,\"method\":\"tools/call\",\"params\":{\"name\":\"browser\",\"arguments\":{\"action\":\"tabs\"}}}\n"
    );
    client_in
        .write_all(input_lines.as_bytes())
        .await
        .expect("write stdio input");
    drop(client_in);

    let mut out_lines = BufReader::new(client_out).lines();
    let mut replies = Vec::new();
    while let Some(line) = out_lines.next_line().await.expect("read stdio output") {
        replies.push(serde_json::from_str::<Value>(&line).expect("valid json line"));
    }
    bridge_task.await.expect("bridge join").expect("bridge ok");
    assert_eq!(replies.len(), 3, "notification produces no stdout line");
    let mut ids: Vec<i64> = replies.iter().filter_map(|v| v["id"].as_i64()).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![101, 102, 103]);

    ext1.abort();
    ext2.abort();
    srv.shutdown().await;
}

#[tokio::test]
async fn stdio_auto_spawns_daemon_that_survives_process_group_termination() {
    // Pick an unused loopback port, release it, then invoke the real `zenpie-browser mcp` binary.
    let probe = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = probe.local_addr().expect("ephemeral addr");
    drop(probe);

    let gateway_url = format!("http://{addr}");
    let bin = env!("CARGO_BIN_EXE_zenpie-browser");

    let mut cmd = tokio::process::Command::new(bin);
    zenpie_x::process::configure_tokio_no_window(&mut cmd);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd.args(["mcp", "--gateway", &gateway_url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().expect("spawn zenpie-browser mcp");
    let mcp_pid = child.id().expect("child pid");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");

    stdin
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
        .await
        .expect("write tools/list");
    stdin.flush().await.expect("flush");

    let mut reader = BufReader::new(stdout).lines();
    let line = tokio::time::timeout(Duration::from_secs(8), reader.next_line())
        .await
        .expect("stdio reply timeout")
        .expect("stdio read")
        .expect("stdio eof");
    let parsed: Value = serde_json::from_str(&line).expect("parse tools/list reply");
    assert_eq!(parsed["result"]["tools"][0]["name"], "browser");

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    // Simulate ZenPie's mcp-stdio-call cleanup killing the entire stdio process group:
    let _ = zenpie_x::process::force_terminate_process_group(mcp_pid);
    tokio::time::sleep(Duration::from_millis(150)).await;

    // The auto-spawned `zenpie-browser serve` daemon MUST still be alive!
    let client = build_http_client(Duration::from_secs(2)).expect("client");
    let health = query_healthz(&client, &gateway_url, None)
        .await
        .expect("daemon survived process-group kill");
    assert_eq!(health["ok"], true);
    assert_eq!(health["extension_id"], EXT_ID);

    // Clean up the background test daemon listening on `addr` so no orphan process remains.
    let daemon_pid = health["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
    terminate_daemon(daemon_pid, addr.port());
}

fn terminate_daemon(pid: Option<u32>, port: u16) {
    if let Some(pid) = pid {
        let _ = zenpie_x::process::force_terminate_pid(pid);
        return;
    }
    #[cfg(unix)]
    {
        if let Ok(out) = std::process::Command::new("lsof")
            .args(["-ti", &format!("tcp:{port}")])
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Ok(pid) = line.trim().parse::<u32>() {
                    let _ = zenpie_x::process::force_terminate_pid(pid);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        let _ = port;
    }
}
