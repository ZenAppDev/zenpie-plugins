//! Embedded Chromium Manifest V3 extension assets, deterministic Extension ID
//! verification, atomic unpacked-folder installer, and `.zip` bundler.

use std::fs;
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine as _;
use serde_json::Value;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

/// Fixed Chromium Extension ID derived from the 2048-bit RSA public key in `manifest.json`.
pub const EXT_ID: &str = "kbcgmfaijpifecgpiammnoihnpghlkfj";

/// Exact `Origin` header sent by Chromium when the ZenPie Browser extension connects.
pub const EXT_ORIGIN: &str = "chrome-extension://kbcgmfaijpifecgpiammnoihnpghlkfj";

/// Visible user-home directory name where `zenpie-browser setup` writes unpacked files.
pub const DEFAULT_FOLDER_NAME: &str = "ZenPie Browser Extension";

/// Default local WebSocket relay URL written into `config.js`.
pub const DEFAULT_WS_URL: &str = "ws://127.0.0.1:3627";

const MANIFEST_JSON: &[u8] = include_bytes!("../assets/ext/manifest.json");
const POPUP_HTML: &[u8] = include_bytes!("../assets/ext/popup.html");
const POPUP_JS: &[u8] = include_bytes!("../assets/ext/popup.js");
const KEYS_JS: &[u8] = include_bytes!("../assets/ext/keys.js");
const HUMAN_JS: &[u8] = include_bytes!("../assets/ext/human.js");
const CDP_JS: &[u8] = include_bytes!("../assets/ext/cdp.js");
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
    ("snapshot.js", SNAPSHOT_JS),
    ("tabs.js", TABS_JS),
    ("background.js", BACKGROUND_JS),
    ("icon-16.png", ICON_16),
    ("icon-32.png", ICON_32),
    ("icon-48.png", ICON_48),
    ("icon-128.png", ICON_128),
];

/// Returns the version declared in the embedded `manifest.json` (parsed once via `OnceLock`).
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

/// Computes a Chromium Extension ID (`a..=p` 32-char string) from a base64-encoded SPKI public key.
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

/// Extracts the `"key"` field from the embedded `manifest.json`.
pub fn bundled_manifest_key() -> Result<String, String> {
    let val: Value = serde_json::from_slice(MANIFEST_JSON)
        .map_err(|e| format!("invalid embedded manifest.json: {e}"))?;
    val.get("key")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "embedded manifest.json is missing key".to_string())
}

/// Returns `true` when `installed` is a valid semver-like dotted version strictly older than `bundled`.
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

/// Normalizes an HTTP or WebSocket base URL into a WebSocket origin (`ws://` or `wss://`, no trailing slash).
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

/// Renders `config.js` with JSON-escaped `GATEWAY` and `KEY` constants.
pub fn render_config_js(gateway_url: &str, key: &str) -> String {
    let ws = normalize_ws_url(gateway_url);
    let gw_json = serde_json::to_string(&ws).unwrap_or_else(|_| format!("\"{DEFAULT_WS_URL}\""));
    let key_json = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string());
    format!("export const GATEWAY = {gw_json};\nexport const KEY = {key_json};\n")
}

/// Resolves the default unpacked extension directory (`$ZENPIE_BROWSER_EXT_DIR` or `~/ZenPie Browser Extension`).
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

/// Writes the unpacked MV3 extension into `dir` atomically, touching only files whose contents changed.
pub fn write_extension_dir(dir: &Path, gateway_url: &str, key: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    for &(name, bytes) in STATIC_ASSETS {
        write_if_changed(&dir.join(name), bytes)?;
    }
    let cfg = render_config_js(gateway_url, key);
    write_if_changed(&dir.join("config.js"), cfg.as_bytes())?;
    Ok(())
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Ok(existing) = fs::read(path)
        && existing == bytes
    {
        return Ok(());
    }
    zenpie_x::atomic_write(path, bytes)
}

/// Refreshes an already-installed default unpacked extension folder in-place (preserving any key if `key` is empty).
pub fn refresh_installed_extension(gateway_url: &str, key: &str) {
    let Some(dir) = default_extension_dir() else {
        return;
    };
    if !dir.join("manifest.json").is_file() {
        return;
    }
    let _ = write_extension_dir(&dir, gateway_url, key);
}

/// Builds a deterministic `.zip` archive containing the `zenpie-browser-extension/` directory.
pub fn build_extension_zip(gateway_url: &str, key: &str) -> io::Result<Vec<u8>> {
    let buf = Cursor::new(Vec::new());
    let mut zw = zip::ZipWriter::new(buf);
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);
    let prefix = "zenpie-browser-extension";
    for &(name, bytes) in STATIC_ASSETS {
        zw.start_file(format!("{prefix}/{name}"), opts)
            .map_err(io::Error::other)?;
        zw.write_all(bytes)?;
    }
    let cfg = render_config_js(gateway_url, key);
    zw.start_file(format!("{prefix}/config.js"), opts)
        .map_err(io::Error::other)?;
    zw.write_all(cfg.as_bytes())?;
    let cursor = zw.finish().map_err(io::Error::other)?;
    Ok(cursor.into_inner())
}

/// Best-effort reveal of `dir` in the user's desktop file manager (Finder / Explorer / xdg-open).
pub fn reveal_in_file_manager(dir: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        zenpie_x::process::configure_no_window(&mut cmd);
        let _ = cmd
            .arg(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}
