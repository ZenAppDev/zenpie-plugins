//! `tools-browser` 真实 `wasmi` Stage 4（ABI `1.2`）端到端集成测试。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder, Rgb, RgbImage};
use serde_json::{Value, json};
use zenpie_host::bus::{BoxFuture, CallContext, ErrorCode, PluginError};
use zenpie_host::wasm::{
    BrowserRelayService, HostServices, MemorySettings, WasmPlugin, WasmRuntime,
};
use zenpie_host::{HostPolicy, Manifest};
use zenpie_plugins_kit::{b64_decode, b64_encode};
use zenpie_plugins_test_support::{MemoryStorage, compile_plugin_wasm};

struct FakeBrowserRelay {
    conns: Mutex<Value>,
    calls: Mutex<Vec<(String, Value, Duration)>>,
    ext_cmds: Mutex<Vec<Value>>,
    shot_b64: String,
    rec_frame_b64: String,
}

impl FakeBrowserRelay {
    fn new(conns: Value, shot_b64: String, rec_frame_b64: String) -> Self {
        Self {
            conns: Mutex::new(conns),
            calls: Mutex::new(Vec::new()),
            ext_cmds: Mutex::new(Vec::new()),
            shot_b64,
            rec_frame_b64,
        }
    }
    fn calls(&self) -> Vec<(String, Value, Duration)> {
        self.calls.lock().expect("lock").clone()
    }
}

impl BrowserRelayService for FakeBrowserRelay {
    fn list(&self, _plugin_id: &str, _scope: Value) -> Result<Value, PluginError> {
        Ok(self.conns.lock().expect("lock").clone())
    }

    fn call(
        &self,
        _plugin_id: &str,
        conn_id: String,
        payload: Value,
        timeout: Duration,
    ) -> BoxFuture<'static, Result<Value, PluginError>> {
        self.calls
            .lock()
            .expect("lock")
            .push((conn_id, payload.clone(), timeout));
        let shot = self.shot_b64.clone();
        let frame = self.rec_frame_b64.clone();
        Box::pin(async move {
            let action = payload
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let res = match action {
                "browser_screenshot" => json!({
                    "tab_id": "t1",
                    "title": "Wasm Test",
                    "url": "https://example.com",
                    "image_b64": shot,
                    "mime_type": "image/png"
                }),
                "browser_navigate" => json!({
                    "tab_id": "t1",
                    "url": payload["args"]["url"],
                    "navigated": true,
                    "recording_frame_b64": frame
                }),
                "browser_click" => json!({
                    "tab_id": "t1",
                    "clicked": {"ref": "e1"},
                    "recording_frame_b64": frame
                }),
                "browser_record_start" => json!({"recording": true}),
                "browser_record_stop" => json!({"recording": false}),
                _ => json!({"ok": true, "action": action}),
            };
            Ok(res)
        })
    }

    fn ext_control(
        &self,
        _plugin_id: &str,
        cmd: Value,
    ) -> BoxFuture<'static, Result<Value, PluginError>> {
        self.ext_cmds.lock().expect("lock").push(cmd.clone());
        Box::pin(async move {
            let act = cmd
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match act {
                "status" => Ok(json!({
                    "installed": true,
                    "install_dir": "/tmp/zenpie-browser-ext",
                    "version": "0.1.0",
                    "gateway_url": "http://127.0.0.1:3625",
                    "zip_path": "/api/v1/browser/extension.zip"
                })),
                "install" => Ok(json!({
                    "ok": true,
                    "install_dir": "/tmp/zenpie-browser-ext",
                    "version": "0.1.0",
                    "ws_url": "ws://127.0.0.1:3625/v1/browser/extension"
                })),
                "zip" => Ok(json!({
                    "ok": true,
                    "download_path": "/api/v1/browser/extension.zip",
                    "filename": "zenpie-browser-extension.zip",
                    "size_bytes": 4096
                })),
                other => Err(PluginError::new(
                    ErrorCode::Unsupported,
                    format!("unsupported ext_control action: {other}"),
                )),
            }
        })
    }
}

fn make_png_b64(w: u32, h: u32) -> String {
    let mut img = RgbImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            img.put_pixel(x, y, Rgb([(x % 255) as u8, (y % 255) as u8, 128]));
        }
    }
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(img.as_raw(), w, h, ColorType::Rgb8.into())
        .expect("encode png");
    b64_encode(&bytes)
}

fn load_browser_wasm(
    conns: Value,
    module_settings: Value,
    shot_b64: String,
    rec_frame_b64: String,
) -> (Arc<WasmPlugin>, Arc<FakeBrowserRelay>) {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(crate_dir.join("plugin.toml")).expect("read plugin.toml");
    let manifest = Manifest::parse(&text).expect("parse plugin.toml");
    manifest
        .validate(&HostPolicy::default())
        .expect("plugin.toml passes Stage 0");

    let wasm_bytes = compile_plugin_wasm(crate_dir, env!("CARGO_PKG_NAME"));
    let runtime = WasmRuntime::default();
    let module = runtime
        .compile(&wasm_bytes, &manifest)
        .expect("tools-browser passes Stage 4 ABI 1.2 validation");

    let relay = Arc::new(FakeBrowserRelay::new(conns, shot_b64, rec_frame_b64));
    let storage = Arc::new(MemoryStorage::new(&manifest.id));
    let settings = Arc::new(MemorySettings::default());
    settings.set(&manifest.id, "default", module_settings);

    let services = HostServices {
        settings: Some(settings),
        storage: Some(storage),
        browser: Some(relay.clone()),
        ..HostServices::default()
    };
    let plugin = runtime.plugin(module, &manifest, services);
    (plugin, relay)
}

async fn call_wasm(
    plugin: &Arc<WasmPlugin>,
    interface: &str,
    function: &str,
    args: Value,
) -> Result<Value, PluginError> {
    let out = plugin
        .call(
            &CallContext::host(),
            interface,
            function,
            serde_json::to_vec(&args).expect("json"),
        )
        .await
        .expect("wasm export should not trap");
    out.into_result()
}

#[tokio::test]
async fn stage4_abi_1_2_tools_isolation_screenshot_recording_and_ui() {
    let shot_png_b64 = make_png_b64(320, 180);
    let rec_png_b64 = make_png_b64(96, 64);
    let (plugin, relay) = load_browser_wasm(
        json!([
            {"conn_id": "b1", "agent": "Chrome/130.0", "version": "0.1.0", "own": true, "since_ms": 1000},
            {"conn_id": "b2", "agent": "Edg/130.0", "version": "0.1.0", "own": true, "since_ms": 2000}
        ]),
        json!({
            "gateway_url": "http://127.0.0.1:3625",
            "screenshot_max_side": 256,
            "recording_max_side": 320
        }),
        shot_png_b64,
        rec_png_b64,
    );

    // 1. discover-tools & load-tool-schema
    let disc = call_wasm(&plugin, "tools", "discover-tools", json!({}))
        .await
        .expect("discover-tools");
    let tools = disc["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "browser");

    let schema = call_wasm(
        &plugin,
        "tools",
        "load-tool-schema",
        json!({"tool": "browser"}),
    )
    .await
    .expect("load-tool-schema");
    assert_eq!(
        schema["input_schema"]["properties"]["action"]["enum"]
            .as_array()
            .expect("enum")
            .len(),
        27
    );

    // 2. validation failure returns isError: true without touching relay
    let bad = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "navigate", "url": "javascript:1"}, "ctx": {}}),
    )
    .await
    .expect("mcp err");
    assert_eq!(bad["isError"], true);
    assert!(relay.calls().is_empty());

    // 3. session isolation via mem.chosen + 95000ms timeout
    let ctx_s1 = json!({"caller_key_id": "k1", "browser_session": "s1"});
    let ctx_s2 = json!({"caller_key_id": "k1", "browser_session": "s2"});
    let pick = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "use_browser", "conn_id": "b1"}, "ctx": ctx_s1}),
    )
    .await
    .expect("use_browser");
    assert_eq!(pick["isError"], false);

    let _ = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "tabs"}, "ctx": ctx_s1}),
    )
    .await
    .expect("s1 tabs");
    let _ = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "tabs"}, "ctx": ctx_s2}),
    )
    .await
    .expect("s2 tabs");

    let calls = relay.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "b1");
    assert_eq!(calls[0].2, Duration::from_millis(95_000));
    assert_eq!(calls[1].0, "b2");

    // 4. screenshot -> pure Rust JPEG <= 1024 + media_blobs inline=true
    let shot = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "screenshot"}, "ctx": ctx_s1}),
    )
    .await
    .expect("screenshot");
    assert_eq!(shot["isError"], false);
    let shot_blob = &shot["_meta"]["zenpie/media_blobs"][0];
    assert_eq!(shot_blob["mime_type"], "image/jpeg");
    assert_eq!(shot_blob["inline"], true);
    let shot_bytes = b64_decode(shot_blob["data_b64"].as_str().expect("b64")).expect("b64");
    assert_eq!(&shot_bytes[..3], &[0xff, 0xd8, 0xff]);

    // 5. record_start -> navigate -> click -> record_stop (MP4) + GIF
    let _ = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "record_start"}, "ctx": ctx_s1}),
    )
    .await
    .expect("record_start");
    let _ = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "navigate", "url": "https://example.com"}, "ctx": ctx_s1}),
    )
    .await
    .expect("navigate");
    let _ = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "click", "ref": "e1"}, "ctx": ctx_s1}),
    )
    .await
    .expect("click");
    let rec_mp4 = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "record_stop", "format": "mp4"}, "ctx": ctx_s1}),
    )
    .await
    .expect("record_stop mp4");
    assert_eq!(rec_mp4["isError"], false);
    let mp4_blob = &rec_mp4["_meta"]["zenpie/media_blobs"][0];
    assert_eq!(mp4_blob["mime_type"], "video/mp4");
    assert_eq!(mp4_blob["inline"], false);
    let mp4_bytes = b64_decode(mp4_blob["data_b64"].as_str().expect("b64")).expect("b64");
    assert_eq!(&mp4_bytes[4..8], b"ftyp");

    // Also test GIF recording inside wasmi
    let _ = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "record_start"}, "ctx": ctx_s2}),
    )
    .await
    .expect("record_start gif");
    let _ = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "click", "ref": "e1"}, "ctx": ctx_s2}),
    )
    .await
    .expect("click gif");
    let rec_gif = call_wasm(
        &plugin,
        "tools",
        "call-tool",
        json!({"tool": "browser", "arguments": {"action": "record_stop", "format": "gif"}, "ctx": ctx_s2}),
    )
    .await
    .expect("record_stop gif");
    assert_eq!(rec_gif["isError"], false);
    let gif_blob = &rec_gif["_meta"]["zenpie/media_blobs"][0];
    assert_eq!(gif_blob["mime_type"], "image/gif");
    assert_eq!(gif_blob["inline"], false);
    let gif_bytes = b64_decode(gif_blob["data_b64"].as_str().expect("b64")).expect("b64");
    assert!(gif_bytes.starts_with(b"GIF89a") || gif_bytes.starts_with(b"GIF87a"));

    // 6. ui-decl describe / render-view / invoke-action
    let ui = call_wasm(&plugin, "ui-decl", "describe", json!({}))
        .await
        .expect("ui describe");
    assert_eq!(ui["layout"], "form_settings");
    assert_eq!(ui["status"]["tone"], "ok");
    assert!(ui["config_schema"]["fields"].as_array().is_some());

    let inst = call_wasm(
        &plugin,
        "ui-decl",
        "invoke-action",
        json!({"call": {"action": "install"}}),
    )
    .await
    .expect("invoke install");
    assert_eq!(inst["ok"], true);
    assert_eq!(inst["install_dir"], "/tmp/zenpie-browser-ext");

    let zip = call_wasm(
        &plugin,
        "ui-decl",
        "invoke-action",
        json!({"call": {"action": "download_zip"}}),
    )
    .await
    .expect("invoke zip");
    assert_eq!(zip["ok"], true);
    assert_eq!(zip["download_path"], "/api/v1/browser/extension.zip");
}
