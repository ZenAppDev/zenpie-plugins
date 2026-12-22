use std::fs;
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine as _;
use serde_json::Value;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

use crate::relay::is_loopback_host_header;

pub const EXT_ID: &str = "kbcgmfaijpifecgpiammnoihnpghlkfj";
pub const EXT_ORIGIN: &str = "chrome-extension://kbcgmfaijpifecgpiammnoihnpghlkfj";
pub const DEFAULT_FOLDER_NAME: &str = "ZenPie Browser Extension";
pub const DEFAULT_WS_URL: &str = "ws://127.0.0.1:3627";

const MANIFEST_JSON: &[u8] = include_bytes!("../assets/ext/manifest.json");
const POPUP_HTML: &[u8] = include_bytes!("../assets/ext/popup.html");
const POPUP_JS: &[u8] = include_bytes!("../assets/ext/popup.js");
const KEYS_JS: &[u8] = include_bytes!("../assets/ext/keys.js");
const HUMAN_JS: &[u8] = include_bytes!("../assets/ext/human.js");
const CDP_JS: &[u8] = include_bytes!("../assets/ext/cdp.js");
const DOM_JS: &[u8] = include_bytes!("../assets/ext/dom.js");
const RELAY_JS: &[u8] = include_bytes!("../assets/ext/relay.js");
const SNAPSHOT_JS: &[u8] = include_bytes!("../assets/ext/snapshot.js");
const TABS_JS: &[u8] = include_bytes!("../assets/ext/tabs.js");
const BACKGROUND_JS: &[u8] = include_bytes!("../assets/ext/background.js");
const ICON_16: &[u8] = include_bytes!("../assets/ext/icon-16.png");
const ICON_32: &[u8] = include_bytes!("../assets/ext/icon-32.png");
const ICON_48: &[u8] = include_bytes!("../assets/ext/icon-48.png");
const ICON_128: &[u8] = include_bytes!("../assets/ext/icon-128.png");

const STATIC_ASSETS: &[(&str, &[u8])] = &[
    ("manifest.json", MANIFEST_JSON),
    ("popup.html", POPUP_HTML),
    ("popup.js", POPUP_JS),
    ("keys.js", KEYS_JS),
    ("human.js", HUMAN_JS),
    ("cdp.js", CDP_JS),
    ("dom.js", DOM_JS),
    ("relay.js", RELAY_JS),
    ("snapshot.js", SNAPSHOT_JS),
    ("tabs.js", TABS_JS),
    ("background.js", BACKGROUND_JS),
    ("icon-16.png", ICON_16),
    ("icon-32.png", ICON_32),
    ("icon-48.png", ICON_48),
    ("icon-128.png", ICON_128),
];

pub fn bundled_version() -> String {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            serde_json::from_slice::<Value>(MANIFEST_JSON)
                .ok()
                .and_then(|v| v.get("version").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
        })
        .clone()
}

pub fn compute_extension_id(spki_base64: &str) -> Result<String, String> {
    let der = base64::engine::general_purpose::STANDARD
        .decode(spki_base64.trim())
        .map_err(|e| format!("invalid base64 public key: {e}"))?;
    let digest = zenpie_x::crypto::sha256(&der);
    let mut out = String::with_capacity(32);
    for &byte in &digest[..16] {
        out.push(char::from(b'a' + (byte >> 4)));
        out.push(char::from(b'a' + (byte & 0x0f)));
    }
    Ok(out)
}

pub fn bundled_manifest_key() -> Result<String, String> {
    let val: Value = serde_json::from_slice(MANIFEST_JSON)
        .map_err(|e| format!("invalid embedded manifest.json: {e}"))?;
    val.get("key")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "embedded manifest.json is missing key".to_string())
}

pub fn is_older_version(installed: &str, bundled: &str) -> bool {
    let parse = |s: &str| -> Option<Vec<u32>> {
        if s.trim().is_empty() {
            return None;
        }
        s.trim()
            .split('.')
            .map(|part| part.parse::<u32>().ok())
            .collect()
    };
    let (Some(a), Some(b)) = (parse(installed), parse(bundled)) else {
        return false;
    };
    let len = a.len().max(b.len());
    for i in 0..len {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        if av != bv {
            return av < bv;
        }
    }
    false
}

pub fn normalize_ws_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.is_empty() {
        DEFAULT_WS_URL.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn validate_gateway_security(gateway_url: &str, key: &str) -> io::Result<()> {
    if key.trim().is_empty() {
        return Ok(());
    }
    let ws = normalize_ws_url(gateway_url);
    if ws.starts_with("wss://") {
        return Ok(());
    }
    if let Some(rest) = ws.strip_prefix("ws://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if is_loopback_host_header(authority) {
            return Ok(());
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "non-loopback gateway with an access key requires wss://",
        ));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "gateway URL must start with ws://, wss://, http://, or https://",
    ))
}

pub fn render_config_js(gateway_url: &str, key: &str) -> String {
    let ws = normalize_ws_url(gateway_url);
    let gw_json = serde_json::to_string(&ws).unwrap_or_else(|_| format!("\"{DEFAULT_WS_URL}\""));
    let key_json = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string());
    format!("export const GATEWAY = {gw_json};\nexport const KEY = {key_json};\n")
}

pub fn default_extension_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("ZENPIE_BROWSER_EXT_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(custom));
    }
    user_home_dir().map(|home| home.join(DEFAULT_FOLDER_NAME))
}

fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(p) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(p));
        }
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn write_extension_dir(dir: &Path, gateway_url: &str, key: &str) -> io::Result<()> {
    validate_gateway_security(gateway_url, key)?;
    fs::create_dir_all(dir)?;
    for &(name, bytes) in STATIC_ASSETS {
        write_if_changed(&dir.join(name), bytes, false)?;
    }
    let cfg = render_config_js(gateway_url, key);
    write_if_changed(
        &dir.join("config.js"),
        cfg.as_bytes(),
        !key.trim().is_empty(),
    )?;
    Ok(())
}

fn write_if_changed(path: &Path, bytes: &[u8], restricted: bool) -> io::Result<()> {
    if let Ok(existing) = fs::read(path)
        && existing == bytes
    {
        #[cfg(unix)]
        if restricted {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
        return Ok(());
    }
    if restricted {
        zenpie_x::atomic_write_restricted(path, bytes)
    } else {
        zenpie_x::atomic_write(path, bytes)
    }
}

pub fn refresh_installed_extension(gateway_url: &str) {
    let Some(dir) = default_extension_dir() else {
        return;
    };
    if !dir.join("manifest.json").is_file() {
        return;
    }
    for &(name, bytes) in STATIC_ASSETS {
        let _ = write_if_changed(&dir.join(name), bytes, false);
    }
    let cfg_path = dir.join("config.js");
    if !cfg_path.is_file() {
        let cfg = render_config_js(gateway_url, "");
        let _ = write_if_changed(&cfg_path, cfg.as_bytes(), false);
    }
}

pub fn build_extension_zip(gateway_url: &str, key: &str) -> io::Result<Vec<u8>> {
    validate_gateway_security(gateway_url, key)?;
    let buf = Cursor::new(Vec::new());
    let mut zw = zip::ZipWriter::new(buf);
    let static_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);
    let prefix = "zenpie-browser-extension";
    for &(name, bytes) in STATIC_ASSETS {
        zw.start_file(format!("{prefix}/{name}"), static_opts)
            .map_err(io::Error::other)?;
        zw.write_all(bytes)?;
    }
    let cfg_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(if key.trim().is_empty() { 0o644 } else { 0o600 });
    let cfg = render_config_js(gateway_url, key);
    zw.start_file(format!("{prefix}/config.js"), cfg_opts)
        .map_err(io::Error::other)?;
    zw.write_all(cfg.as_bytes())?;
    let cursor = zw.finish().map_err(io::Error::other)?;
    Ok(cursor.into_inner())
}

pub fn reveal_in_file_manager(dir: &Path) {
    let target = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("--")
            .arg(&target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let clean = zenpie_x::strip_verbatim_prefix(&target);
        let mut cmd = std::process::Command::new("explorer.exe");
        zenpie_x::process::configure_no_window(&mut cmd);
        let _ = cmd
            .arg(&clean)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg("--")
            .arg(&target)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}
