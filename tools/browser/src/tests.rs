//! `tools-browser` 原生单元测试：参数校验、27 项动作映射、`mem.chosen` 会话隔离、
//! 自动选连、95s 中继调用、图片缩放、录屏动作条与 GIF/MP4 魔数及结构校验、UI 声明与动作。

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Mutex;

use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder, ImageReader, Rgb, RgbImage};
use mp4::Mp4Reader;
use serde_json::{Value, json};
use zenpie_decl::{StatusTone, validate_actions, validate_config_schema, validate_status_view};
use zenpie_plugins_kit::{b64_decode, b64_encode};

use crate::action::{ALL_ACTIONS, Action, recording_label, validate_and_normalize};
use crate::engine::{
    BROWSER_CALL_TIMEOUT_MS, BrowserConnection, BrowserIo, META_MEDIA_BLOBS, SessionScope,
    execute_browser_tool, finalize_recording_blob,
};
use crate::media::{
    ACTION_BAR_HEIGHT, HARD_MAX_ENCODED_MEDIA_BYTES, check_encoded_media_size, encode_gif,
    encode_mp4, process_screenshot, render_recording_frame,
};
use crate::ui::{
    UI_ACTION_DOWNLOAD_ZIP, UI_ACTION_INSTALL, UI_ACTION_REFRESH_STATUS, describe_ui,
    describe_ui_live, execute_ui_action,
};
use crate::{BROWSER_TOOL, discover_tools_response, tool_descriptor};

#[derive(Debug, Clone)]
struct RecordedCall {
    conn_id: String,
    payload: Value,
    timeout_ms: u32,
}
type CallHandler = Box<dyn Fn(&str, &Value) -> Result<Value, String> + Send>;
type ExtHandler = Box<dyn Fn(&Value) -> Result<Value, String> + Send>;

struct MockIo {
    conns: Mutex<Value>,
    storage: Mutex<BTreeMap<String, Vec<u8>>>,
    calls: Mutex<Vec<RecordedCall>>,
    ext_cmds: Mutex<Vec<Value>>,
    call_reply: Mutex<CallHandler>,
    ext_reply: Mutex<ExtHandler>,
}

impl MockIo {
    fn new(conns: Value) -> Self {
        Self {
            conns: Mutex::new(conns),
            storage: Mutex::new(BTreeMap::new()),
            calls: Mutex::new(Vec::new()),
            ext_cmds: Mutex::new(Vec::new()),
            call_reply: Mutex::new(Box::new(|_, _| Ok(json!({"ok": true})))),
            ext_reply: Mutex::new(Box::new(|cmd| {
                let action = cmd
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match action {
                    "status" => Ok(json!({
                        "installed": true,
                        "install_dir": "/tmp/zenpie-ext",
                        "version": "0.1.0",
                        "gateway_url": "http://127.0.0.1:3625",
                        "zip_path": "/api/v1/browser/extension.zip"
                    })),
                    "install" => Ok(json!({
                        "ok": true,
                        "install_dir": "/tmp/zenpie-ext",
                        "version": "0.1.0",
                        "ws_url": "ws://127.0.0.1:3625/v1/browser/extension",
                        "key_id": "key_b1"
                    })),
                    "zip" => Ok(json!({
                        "ok": true,
                        "download_path": "/api/v1/browser/extension.zip",
                        "filename": "zenpie-browser-extension.zip",
                        "size_bytes": 12345
                    })),
                    _ => Err(format!("unsupported ext cmd: {action}")),
                }
            })),
        }
    }

    fn on_call<F>(&self, f: F)
    where
        F: Fn(&str, &Value) -> Result<Value, String> + Send + 'static,
    {
        *self.call_reply.lock().expect("lock") = Box::new(f);
    }

    fn set_conns(&self, conns: Value) {
        *self.conns.lock().expect("lock") = conns;
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().expect("lock").clone()
    }

    fn ext_cmds(&self) -> Vec<Value> {
        self.ext_cmds.lock().expect("lock").clone()
    }

    fn storage_keys(&self) -> Vec<String> {
        self.storage.lock().expect("lock").keys().cloned().collect()
    }
}

impl BrowserIo for MockIo {
    fn browser_list(&self, _scope: &Value) -> Result<Value, String> {
        Ok(self.conns.lock().expect("lock").clone())
    }

    fn browser_call(
        &self,
        conn_id: &str,
        payload: &Value,
        timeout_ms: u32,
    ) -> Result<Value, String> {
        self.calls.lock().expect("lock").push(RecordedCall {
            conn_id: conn_id.to_string(),
            payload: payload.clone(),
            timeout_ms,
        });
        (self.call_reply.lock().expect("lock"))(conn_id, payload)
    }

    fn browser_ext_control(&self, cmd: &Value) -> Result<Value, String> {
        self.ext_cmds.lock().expect("lock").push(cmd.clone());
        (self.ext_reply.lock().expect("lock"))(cmd)
    }

    fn storage_read(&self, key: &str) -> Option<Vec<u8>> {
        self.storage.lock().expect("lock").get(key).cloned()
    }

    fn storage_write(&self, key: &str, data: &[u8]) -> Result<(), String> {
        self.storage
            .lock()
            .expect("lock")
            .insert(key.to_string(), data.to_vec());
        Ok(())
    }

    fn storage_delete(&self, key: &str) {
        self.storage.lock().expect("lock").remove(key);
    }
}

fn make_test_png_b64(width: u32, height: u32, seed: u8) -> String {
    let mut img = RgbImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let r = ((x.wrapping_mul(3) + u32::from(seed) * 17) & 0xff) as u8;
            let g = ((y.wrapping_mul(5) + u32::from(seed) * 31) & 0xff) as u8;
            let b = (((x ^ y) + u32::from(seed) * 7) & 0xff) as u8;
            img.put_pixel(x, y, Rgb([r, g, b]));
        }
    }
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(img.as_raw(), width, height, ColorType::Rgb8.into())
        .expect("encode png");
    b64_encode(&png)
}

#[test]
fn discover_exposes_single_browser_tool_with_all_27_actions() {
    let disc = discover_tools_response();
    let tools = disc["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], BROWSER_TOOL);

    let schema = tool_descriptor(BROWSER_TOOL).expect("descriptor");
    let actions = schema["input_schema"]["properties"]["action"]["enum"]
        .as_array()
        .expect("action enum");
    assert_eq!(actions.len(), 27);
    assert_eq!(ALL_ACTIONS.len(), 27);
    for expected in ALL_ACTIONS {
        let parsed = Action::parse(expected).expect("parse action");
        assert_eq!(parsed.as_str(), expected);
        assert_eq!(parsed.extension_command(), format!("browser_{expected}"));
        assert!(actions.iter().any(|a| a.as_str() == Some(expected)));
    }
    assert!(tool_descriptor("other_tool").is_err());
}

#[test]
fn validation_enforces_required_fields_url_schemes_and_bounds() {
    assert!(validate_and_normalize(&json!({})).is_err());
    assert!(validate_and_normalize(&json!({"action": "unknown"})).is_err());

    // navigate scheme checks
    assert!(
        validate_and_normalize(&json!({"action": "navigate", "url": "javascript:alert(1)"}))
            .is_err()
    );
    assert!(
        validate_and_normalize(&json!({"action": "navigate", "url": "file:///etc/passwd"}))
            .is_err()
    );
    assert!(
        validate_and_normalize(&json!({"action": "navigate", "url": "chrome://settings"})).is_err()
    );
    let nav =
        validate_and_normalize(&json!({"action": "navigate", "url": "https://example.com/a"}))
            .expect("valid nav");
    assert_eq!(nav.command, "browser_navigate");
    assert_eq!(nav.args["url"], "https://example.com/a");

    // click / fill / type / press / drag / resize / wait / record_stop
    assert!(validate_and_normalize(&json!({"action": "click"})).is_err());
    assert!(
        validate_and_normalize(&json!({"action": "click", "ref": "e1", "button": "bogus"}))
            .is_err()
    );
    assert!(validate_and_normalize(&json!({"action": "fill", "ref": "e2"})).is_err());
    assert!(validate_and_normalize(&json!({"action": "type", "text": ""})).is_err());
    assert!(validate_and_normalize(&json!({"action": "press"})).is_err());
    assert!(
        validate_and_normalize(&json!({"action": "select", "ref": "e3", "values": []})).is_err()
    );
    assert!(validate_and_normalize(&json!({"action": "drag", "from": "e1"})).is_err());
    assert!(validate_and_normalize(&json!({"action": "evaluate", "expression": "   "})).is_err());
    assert!(validate_and_normalize(&json!({"action": "wait"})).is_err());
    assert!(validate_and_normalize(&json!({"action": "wait", "seconds": 99})).is_err());
    assert!(validate_and_normalize(&json!({"action": "switch_tab"})).is_err());
    assert!(validate_and_normalize(&json!({"action": "switch_tab", "tab_id": "bad"})).is_err());
    assert!(
        validate_and_normalize(&json!({"action": "resize", "width": 50, "height": 50})).is_err()
    );
    assert!(validate_and_normalize(&json!({"action": "record_stop", "format": "avi"})).is_err());

    let fill = validate_and_normalize(&json!({"action": "fill", "ref": "e5", "text": "hello"}))
        .expect("fill alias");
    assert_eq!(fill.command, "browser_fill");
    assert_eq!(fill.args["value"], "hello");

    let wait = validate_and_normalize(&json!({"action": "wait", "text": "Ready", "timeout": 15}))
        .expect("wait");
    assert_eq!(wait.command, "browser_wait");
    assert_eq!(wait.args["timeout_ms"], 15000);

    // recording label never leaks passwords/text/expression
    let fill_lbl = recording_label(3, Action::Fill, &fill.args);
    assert!(fill_lbl.contains("#3 fill e5"));
    assert!(!fill_lbl.contains("hello"));
}

#[test]
fn session_isolation_via_mem_chosen_and_auto_select_fallback() {
    let io = MockIo::new(json!([
        {"conn_id": "b1", "agent": "Mozilla/5.0 Chrome/130.0.0.0", "version": "0.1.0", "own": true, "since_ms": 1000},
        {"conn_id": "b2", "agent": "Mozilla/5.0 Edg/130.0.0.0", "version": "0.1.0", "own": true, "since_ms": 2000}
    ]));

    let ctx_a = json!({"caller_key_id": "key_a", "browser_session": "sess_1"});
    let ctx_b = json!({"caller_key_id": "key_a", "browser_session": "sess_2"});
    let ctx_c = json!({"caller_key_id": "key_b", "browser_session": "sess_1"});

    let scope_a = SessionScope::from_ctx(&ctx_a);
    let scope_b = SessionScope::from_ctx(&ctx_b);
    let scope_c = SessionScope::from_ctx(&ctx_c);
    assert_ne!(scope_a.chosen_key(), scope_b.chosen_key());
    assert_ne!(scope_a.chosen_key(), scope_c.chosen_key());
    assert!(scope_a.chosen_key().starts_with("mem.chosen."));

    // Session A explicitly selects b1
    let use_res = execute_browser_tool(
        &io,
        &json!({"action": "use_browser", "browser": "b1"}),
        &ctx_a,
        &json!({}),
    );
    assert_eq!(use_res["isError"], false);
    assert!(io.storage_keys().contains(&scope_a.chosen_key()));

    // Session A routes to b1 with 95000ms timeout and browser_tabs command
    let _ = execute_browser_tool(&io, &json!({"action": "tabs"}), &ctx_a, &json!({}));
    // Session B (unselected) auto-selects latest (b2, since_ms=2000)
    let _ = execute_browser_tool(&io, &json!({"action": "tabs"}), &ctx_b, &json!({}));
    // Session C (different caller_key_id, same browser_session name) also auto-selects b2
    let _ = execute_browser_tool(&io, &json!({"action": "tabs"}), &ctx_c, &json!({}));

    let calls = io.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].conn_id, "b1");
    assert_eq!(calls[0].timeout_ms, BROWSER_CALL_TIMEOUT_MS);
    assert_eq!(calls[0].payload["action"], "browser_tabs");
    assert_eq!(calls[0].payload["session"], scope_a.ext_session);
    assert_eq!(calls[1].conn_id, "b2");
    assert_eq!(calls[1].payload["session"], scope_b.ext_session);
    assert_eq!(calls[2].conn_id, "b2");
    assert_eq!(calls[2].payload["session"], scope_c.ext_session);

    // If b1 disconnects, Session A automatically falls back to remaining b2
    io.set_conns(json!([
        {"conn_id": "b2", "agent": "Mozilla/5.0 Edg/130.0.0.0", "version": "0.1.0", "own": true, "since_ms": 2000}
    ]));
    let _ = execute_browser_tool(&io, &json!({"action": "reload"}), &ctx_a, &json!({}));
    let last = io.calls().pop().expect("last call");
    assert_eq!(last.conn_id, "b2");
    assert_eq!(last.payload["action"], "browser_reload");
}

#[test]
fn screenshot_resizes_to_1024_jpeg_and_emits_inline_media_blob() {
    let raw_png = make_test_png_b64(1600, 900, 1);
    let processed = process_screenshot(&raw_png, 1024, 75).expect("process screenshot");
    assert_eq!(processed.width, 1024);
    assert!(processed.height <= 1024);
    assert_eq!(&processed.jpeg_bytes[..3], &[0xff, 0xd8, 0xff]);

    let io = MockIo::new(json!([
        {"conn_id": "b1", "agent": "Chrome/130.0", "version": "0.1.0", "own": true, "since_ms": 1000}
    ]));
    let png_for_mock = raw_png.clone();
    io.on_call(move |_, payload| {
        assert_eq!(payload["action"], "browser_screenshot");
        Ok(json!({
            "tab_id": "t7",
            "title": "Demo",
            "url": "https://example.com",
            "image_b64": png_for_mock,
            "mime_type": "image/png"
        }))
    });

    let res = execute_browser_tool(
        &io,
        &json!({"action": "screenshot"}),
        &json!({"caller_key_id": "k1"}),
        &json!({}),
    );
    assert_eq!(res["isError"], false);
    let blobs = res["_meta"][META_MEDIA_BLOBS]
        .as_array()
        .expect("media_blobs");
    assert_eq!(blobs.len(), 1);
    assert_eq!(blobs[0]["mime_type"], "image/jpeg");
    assert_eq!(blobs[0]["inline"], true);
    let decoded = b64_decode(blobs[0]["data_b64"].as_str().expect("b64")).expect("decode");
    assert_eq!(&decoded[..3], &[0xff, 0xd8, 0xff]);
    let img = ImageReader::new(Cursor::new(&decoded))
        .with_guessed_format()
        .expect("format")
        .decode()
        .expect("decode jpeg");
    assert_eq!(img.width().max(img.height()), 1024);
}

#[test]
fn recording_frame_action_bar_gif_and_h264_mp4_magic_and_media_blobs() {
    let f1_png = make_test_png_b64(1200, 800, 1);
    let f2_png = make_test_png_b64(1200, 800, 5);

    let frame1 = render_recording_frame(&f1_png, "#1 navigate https://example.com", 800)
        .expect("render frame 1");
    let frame2 = render_recording_frame(&f2_png, "#2 click e12", 800).expect("render frame 2");
    assert_eq!(&frame1[..3], &[0xff, 0xd8, 0xff]);

    let decoded_f1 = ImageReader::new(Cursor::new(&frame1))
        .with_guessed_format()
        .expect("fmt")
        .decode()
        .expect("decode");
    assert!(decoded_f1.width() <= 800);
    assert!(decoded_f1.height() <= 800);
    assert_eq!(decoded_f1.width() % 2, 0);
    assert_eq!(decoded_f1.height() % 2, 0);
    assert!(decoded_f1.height() > ACTION_BAR_HEIGHT);

    // GIF magic & decode verification
    let gif_bytes = encode_gif(&[frame1.clone(), frame2.clone()], 100).expect("encode gif");
    assert!(
        gif_bytes.starts_with(b"GIF89a") || gif_bytes.starts_with(b"GIF87a"),
        "expected GIF magic"
    );

    // Pure-Rust H.264 MP4 magic & Mp4Reader verification
    let mp4_bytes = encode_mp4(&[frame1, frame2], 1000).expect("encode mp4");
    assert!(mp4_bytes.len() > 64);
    assert_eq!(&mp4_bytes[4..8], b"ftyp");
    assert_eq!(&mp4_bytes[8..12], b"isom");
    let mp4_len = mp4_bytes.len() as u64;
    let reader = Mp4Reader::read_header(Cursor::new(&mp4_bytes), mp4_len).expect("valid mp4");
    assert_eq!(reader.tracks().len(), 1);
    let track = reader.tracks().values().next().expect("video track");
    assert_eq!(track.sample_count(), 2);

    // Full record_start -> navigate -> click -> record_stop workflow with inline=false
    let io = MockIo::new(json!([
        {"conn_id": "b1", "agent": "Chrome/130.0", "version": "0.1.0", "own": true, "since_ms": 1000}
    ]));
    let frame_a = make_test_png_b64(320, 200, 2);
    let frame_b = make_test_png_b64(320, 200, 9);
    io.on_call(move |_, payload| {
        let act = payload["action"].as_str().unwrap_or_default();
        match act {
            "browser_record_start" => Ok(json!({"recording": true})),
            "browser_navigate" => Ok(json!({"tab_id": "t1", "recording_frame_b64": frame_a})),
            "browser_click" => Ok(json!({"tab_id": "t1", "recording_frame_b64": frame_b})),
            "browser_record_stop" => Ok(json!({"recording": false})),
            _ => Ok(json!({"ok": true})),
        }
    });

    let ctx = json!({"caller_key_id": "rec_key", "browser_session": "rec_sess"});
    let start = execute_browser_tool(&io, &json!({"action": "record_start"}), &ctx, &json!({}));
    assert_eq!(start["isError"], false);

    let nav = execute_browser_tool(
        &io,
        &json!({"action": "navigate", "url": "https://example.com"}),
        &ctx,
        &json!({}),
    );
    assert_eq!(nav["isError"], false);

    let clk = execute_browser_tool(
        &io,
        &json!({"action": "click", "ref": "e1"}),
        &ctx,
        &json!({}),
    );
    assert_eq!(clk["isError"], false);

    let stop_mp4 = execute_browser_tool(
        &io,
        &json!({"action": "record_stop", "format": "mp4"}),
        &ctx,
        &json!({}),
    );
    assert_eq!(stop_mp4["isError"], false);
    let blobs = stop_mp4["_meta"][META_MEDIA_BLOBS]
        .as_array()
        .expect("mp4 blobs");
    assert_eq!(blobs.len(), 1);
    assert_eq!(blobs[0]["mime_type"], "video/mp4");
    assert_eq!(blobs[0]["inline"], false);
    let mp4_out = b64_decode(blobs[0]["data_b64"].as_str().expect("b64")).expect("decode");
    assert_eq!(&mp4_out[4..8], b"ftyp");
    // Storage frames cleaned up after record_stop
    assert!(io.storage_keys().iter().all(|k| !k.starts_with("mem.rec.")));
}

#[test]
fn recording_enforces_frame_limit() {
    let io = MockIo::new(json!([
        {"conn_id": "b1", "agent": "Chrome/130.0", "version": "0.1.0", "own": true, "since_ms": 1000}
    ]));
    let tiny_png = make_test_png_b64(64, 48, 3);
    io.on_call(move |_, payload| {
        if payload["action"] == "browser_click" {
            Ok(json!({"recording_frame_b64": tiny_png}))
        } else {
            Ok(json!({"ok": true}))
        }
    });

    let ctx = json!({"caller_key_id": "k_cap", "browser_session": "s_cap"});
    let settings = json!({"recording_max_frames": 5});
    let _ = execute_browser_tool(&io, &json!({"action": "record_start"}), &ctx, &settings);
    for _ in 0..8 {
        let _ = execute_browser_tool(
            &io,
            &json!({"action": "click", "ref": "e1"}),
            &ctx,
            &settings,
        );
    }
    let stop_gif = execute_browser_tool(
        &io,
        &json!({"action": "record_stop", "format": "gif"}),
        &ctx,
        &settings,
    );
    assert_eq!(stop_gif["isError"], false);
    let text = stop_gif["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("共 5 帧"));
    let blobs = stop_gif["_meta"][META_MEDIA_BLOBS]
        .as_array()
        .expect("gif blobs");
    assert_eq!(blobs[0]["mime_type"], "image/gif");
    assert_eq!(blobs[0]["inline"], false);
    let gif_out = b64_decode(blobs[0]["data_b64"].as_str().expect("b64")).expect("decode");
    assert!(gif_out.starts_with(b"GIF89a") || gif_out.starts_with(b"GIF87a"));
}

#[test]
fn ui_decl_1_1_validates_status_settings_and_actions() {
    let conns = vec![BrowserConnection {
        conn_id: "b1".into(),
        agent: "Mozilla/5.0 Chrome/130.0.0.0".into(),
        version: "0.1.0".into(),
        own: true,
        since_ms: 1700000000000,
    }];
    let settings = json!({
        "gateway_url": "http://127.0.0.1:3625",
        "screenshot_max_side": 1024,
        "recording_max_side": 800
    });
    let desc = describe_ui(&settings, &conns, None);
    let schema = desc.config_schema.as_ref().expect("config_schema");
    validate_config_schema(schema).expect("valid config_schema");
    validate_actions(&desc.actions).expect("valid actions");
    let status = desc.status.as_ref().expect("status");
    validate_status_view(status).expect("valid status");
    assert_eq!(status.tone, StatusTone::Ok);
    assert!(schema.fields.iter().any(|f| f.key == "gateway_url"));
    assert!(schema.fields.iter().any(|f| f.key == "screenshot_max_side"));
    assert!(schema.fields.iter().any(|f| f.key == "recording_max_side"));
    assert!(desc.actions.iter().any(|a| a.id == UI_ACTION_INSTALL));
    assert!(desc.actions.iter().any(|a| a.id == UI_ACTION_DOWNLOAD_ZIP));

    let offline = describe_ui(&json!({}), &[], None);
    assert_eq!(
        offline.status.as_ref().expect("status").tone,
        StatusTone::Warn
    );

    let io = MockIo::new(json!([
        {"conn_id": "b1", "agent": "Chrome/130.0", "version": "0.1.0", "own": true, "since_ms": 100}
    ]));
    let live = describe_ui_live(&io, &settings);
    assert_eq!(live.status.as_ref().expect("status").tone, StatusTone::Ok);

    let install = execute_ui_action(
        &io,
        &json!({"action": UI_ACTION_INSTALL, "inputs": {"rotate_key": true}}),
        &settings,
    )
    .expect("install action");
    assert_eq!(install["ok"], true);
    assert_eq!(install["install_dir"], "/tmp/zenpie-ext");

    let zip = execute_ui_action(&io, &json!({"action": UI_ACTION_DOWNLOAD_ZIP}), &settings)
        .expect("zip action");
    assert_eq!(zip["ok"], true);
    assert_eq!(zip["download_path"], "/api/v1/browser/extension.zip");

    let status_act =
        execute_ui_action(&io, &json!({"action": UI_ACTION_REFRESH_STATUS}), &settings)
            .expect("refresh status");
    assert_eq!(status_act["connected"], true);

    let cmds = io.ext_cmds();
    assert!(
        cmds.iter()
            .any(|c| c["action"] == "install" && c["rotate_key"] == true)
    );
    assert!(cmds.iter().any(|c| c["action"] == "zip"));
}

#[test]
fn bundled_mv3_extension_has_no_real_key_and_implements_all_27_commands() {
    let manifest_raw = include_str!("../assets/ext/manifest.json");
    let manifest: Value = serde_json::from_str(manifest_raw).expect("valid manifest.json");
    assert_eq!(manifest["manifest_version"], 3);
    assert!(
        manifest.get("key").is_none(),
        "manifest must not contain a hardcoded key"
    );

    let config_js = include_str!("../assets/ext/zenpie-config.js");
    assert!(config_js.contains("ZENPIE_BROWSER_CONFIG"));
    assert!(!config_js.contains("zpb_"));

    let actions_js = include_str!("../assets/ext/actions.js");
    for act in ALL_ACTIONS {
        let handler_name = format!("browser_{act}");
        assert!(
            actions_js.contains(&handler_name),
            "assets/ext/actions.js missing handler {handler_name}"
        );
    }
}

#[test]
fn encoded_media_size_cap_rejects_oversized_gif_and_mp4_with_mcp_err() {
    assert_eq!(HARD_MAX_ENCODED_MEDIA_BYTES, 10 * 1024 * 1024);
    let png = make_test_png_b64(96, 64, 4);
    let frame = render_recording_frame(&png, "#1 click e1", 320).expect("render frame");
    let gif = encode_gif(std::slice::from_ref(&frame), 100).expect("encode gif");
    let mp4 = encode_mp4(std::slice::from_ref(&frame), 1000).expect("encode mp4");

    assert!(check_encoded_media_size(&gif, gif.len(), "GIF").is_ok());
    assert!(check_encoded_media_size(&mp4, mp4.len(), "MP4").is_ok());

    let tiny_cap = 64usize;
    let gif_err = check_encoded_media_size(&gif, tiny_cap, "GIF").expect_err("gif exceeds cap");
    assert!(gif_err.contains("帧数"));
    assert!(gif_err.contains("尺寸"));

    let mp4_err = check_encoded_media_size(&mp4, tiny_cap, "MP4").expect_err("mp4 exceeds cap");
    assert!(mp4_err.contains("帧数"));
    assert!(mp4_err.contains("尺寸"));

    let res_gif = finalize_recording_blob(&gif, "image/gif", "GIF", 1, false, 60, tiny_cap);
    assert_eq!(res_gif["isError"], true);
    assert!(res_gif.get("_meta").is_none());
    let msg = res_gif["content"][0]["text"].as_str().expect("error text");
    assert!(msg.contains("帧数") && msg.contains("尺寸"));

    let res_mp4 = finalize_recording_blob(&mp4, "video/mp4", "MP4 (H.264)", 1, false, 60, tiny_cap);
    assert_eq!(res_mp4["isError"], true);
    assert!(res_mp4.get("_meta").is_none());
}
