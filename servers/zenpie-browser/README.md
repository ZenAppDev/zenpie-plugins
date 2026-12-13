# ZenPie Browser (`zenpie-browser`)

Standalone pure-Rust browser MCP server and Chromium Manifest V3 extension relay for [ZenPie](https://github.com/ZenAppDev/zenpie) (and any Streamable HTTP or stdio MCP host).

Lets AI coding agents operate inside **your own Chromium browser** (Chrome, Edge, Brave, Arc, Vivaldi) — reusing your existing signed-in sessions inside isolated background `"ZenPie"` tab groups without hijacking or closing your own open tabs, and requiring **zero changes** to the `zenpie` core binary or Wasm host ABI.

## Highlights

- **Zero-C Pure Rust (`#![forbid(unsafe_code)]`)**: WebSocket relay, Streamable HTTP `/mcp`, concurrent stdio bridge, inline JPEG screenshot downscaling, and `record_start` / `record_stop` H.264 MP4 (`avc1`) & animated GIF encoders are 100% pure Rust.
- **Stealth & Privacy-Preserving MV3 Extension**:
  - Locked deterministic Extension ID (`kbcgmfaijpifecgpiammnoihnpghlkfj`) via embedded RSA public key — local loopback connections enforce strict `Origin` verification with zero manual token setup.
  - Minimal permissions (`debugger`, `tabs`, `tabGroups`, `storage`, `alarms` — no `<all_urls>` or `scripting` host injection).
  - Leaves `Runtime.enable`, `DOM.enable`, and `Accessibility.enable` **off** by default (auto-enabling console capture only on `localhost` / `.test` or when `action: "console"` is explicitly called), runs internal probes in an isolated world (`"zenpie"`), never mutates page DOM attributes, and detaches `chrome.debugger` automatically after 20s of inactivity.
  - Captures tab screenshots strictly via `Page.captureScreenshot` on the agent's target tab (never `chrome.tabs.captureVisibleTab`, preventing foreground tab privacy leaks).
  - Cloning protection for user tabs: referencing one of your own tabs opens its URL in a background tab inside the agent's `"ZenPie"` tab group instead of taking over your tab.
- **Dual ZenPie MCP Integration**:
  - **Loopback HTTP MCP**: Connect ZenPie `mcp-hub` directly to `http://127.0.0.1:3627/mcp`.
  - **Stdio MCP (`zenpie-browser mcp`)**: Automatically checks `/healthz` and double-spawns a detached `zenpie-browser serve` background daemon in its own process group if not running, surviving per-call stdio process-group cleanup.

## Quick Start

### 1. Install `zenpie-browser`

```bash
cargo install --git https://github.com/ZenAppDev/zenpie-plugins zenpie-browser
```

*(Or from a local checkout: `cargo install --path servers/zenpie-browser`.)*

### 2. Unpack & load the Chromium extension

```bash
zenpie-browser setup
```

This writes the unpacked extension to `~/ZenPie Browser Extension` and reveals it in Finder / Explorer.

1. Open `chrome://extensions` (or `edge://extensions`).
2. Turn on **Developer mode** (top-right).
3. Click **Load unpacked** and choose `~/ZenPie Browser Extension`.

### 3. Connect to ZenPie (or Claude Code / Codex / Cursor)

#### Option A — Stdio MCP (zero manual daemon startup)

Add a local **stdio** MCP server in ZenPie (`MCP 服务 → 添加本机 stdio 服务`):

- **Command**: `zenpie-browser`
- **Args**: `["mcp"]`

`zenpie-browser mcp` automatically starts `zenpie-browser serve` on `127.0.0.1:3627` in the background on first call.

#### Option B — Loopback HTTP MCP

Run the persistent daemon (e.g. in a terminal or login service):

```bash
zenpie-browser serve
```

Then add a local **HTTP** MCP server in ZenPie (`MCP 服务 → 添加 HTTP 服务`):

- **URL**: `http://127.0.0.1:3627/mcp`

### Remote / Docker Setup

When `zenpie-browser serve` runs inside a container or remote host:

```bash
# On the server / container:
zenpie-browser serve --listen 0.0.0.0:3627 --public-url https://browser-relay.example.com --key <secret-key> --mcp-token <mcp-bearer-token>

# Export a pre-configured .zip for your local desktop browser:
zenpie-browser setup --zip ./zenpie-browser-extension.zip --gateway wss://browser-relay.example.com --key <secret-key>
```

## Unified `browser` Tool Actions

`tools/list` exposes a single `browser` tool with 27 actions (reducing tool-schema token overhead while remaining backward-compatible with direct `browser_*` tool calls):

- **Tabs & Browsers**: `tabs`, `tab_new`, `tab_select`, `tab_close`, `browsers`, `use_browser`
- **Navigation**: `navigate`, `back`, `forward`, `reload`
- **Inspection**: `snapshot` (AXTree + stable `e1`/`e2` refs, including cross-site OOPIF iframes), `screenshot`, `text`, `console`, `evaluate`
- **Human-Paced Interaction**: `click` (curved Bézier movement + occlusion detection + `NO_EFFECT` check), `hover`, `type` (keystroke cadence + CJK IME composition), `press`, `select`, `scroll`, `drag`, `upload`, `wait`, `dialog`
- **Session Recording**: `record_start`, `record_stop` (`mp4` or `gif` via 1-hour HMAC-SHA256 signed `/v1/media/{id}` URL)
