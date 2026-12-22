# ZenPie Browser (`zenpie-browser`)

Standalone native MCP server and Chromium MV3 extension relay for [ZenPie](https://github.com/ZenAppDev/zenpie), and for any other MCP host that supports Streamable HTTP or stdio. It is not a plugin: it runs as its own program, outside the plugin sandbox.

It lets an AI coding agent work in your own Chromium browser (Chrome, Edge, Brave, Arc, Vivaldi), using tabs where you are already signed in. The agent works in separate "ZenPie" tab groups in the background. It does not change the `zenpie` program or the Wasm host interface.

## What it protects

- Your open tabs stay yours. If the agent points at one of your tabs, it opens that URL in its own background tab instead of taking over your tab.
- Screenshots are taken from the agent's target tab only. It does not read your foreground tab to do that.
- The extension does not turn on console reading by default. Console capture starts only on local developer hosts (such as `localhost` or a `.test` address), or when the `console` action is called. Internal checks run in an isolated page world, and the extension does not change page contents.
- The debugger connection is released automatically after 20 seconds without a tool call, so the browser is not left attached.

## What the extension needs

The bundled extension asks for these permissions: `debugger`, `tabs`, `tabGroups`, `storage`, and `alarms`. It does not ask for access to all URLs, and it has no page content scripts.

On a loopback connection, the fixed extension ID and the embedded public key tell the server which extension is calling, so you do not need to set up a token by hand.

## How it connects

- **Loopback HTTP:** point ZenPie `mcp-hub` at `http://127.0.0.1:3627/mcp`.
- **Stdio:** `zenpie-browser mcp` starts `zenpie-browser serve` in the background on its first call if the server is not already running.

## Quick Start

### 1. Install `zenpie-browser`

```bash
cargo install --git https://github.com/ZenAppDev/zenpie-plugins zenpie-browser
```

From a local checkout, use `cargo install --path servers/zenpie-browser` instead.

### 2. Unpack and load the Chromium extension

```bash
zenpie-browser setup
```

This writes the unpacked extension to `~/ZenPie Browser Extension` and opens that folder in Finder or Explorer.

1. Open `chrome://extensions` (or `edge://extensions`).
2. Turn on **Developer mode** (top-right).
3. Click **Load unpacked** and choose `~/ZenPie Browser Extension`.

### 3. Connect to ZenPie (or Claude Code / Codex / Cursor)

#### Option A — Stdio MCP (no manual daemon startup)

Add a local **stdio** MCP server in ZenPie (**MCP 服务 → 添加本机 stdio 服务**):

- **Command**: `zenpie-browser`
- **Args**: `["mcp"]`

`zenpie-browser mcp` starts `zenpie-browser serve` on `127.0.0.1:3627` in the background on its first call.

#### Option B — Loopback HTTP MCP

Run the persistent daemon in a terminal or as a login service:

```bash
zenpie-browser serve
```

Then add a local **HTTP** MCP server in ZenPie (**MCP 服务 → 添加 HTTP 服务**):

- **URL**: `http://127.0.0.1:3627/mcp`

To check whether the daemon is running and which browsers are connected, run `zenpie-browser status`.

### Remote / Docker setup

When `zenpie-browser serve` runs in a container or on a remote host:

```bash
# On the server / container:
zenpie-browser serve --listen 0.0.0.0:3627 --public-url https://browser-relay.example.com --key <secret-key> --mcp-token <mcp-bearer-token>

# Export a pre-configured .zip for your local desktop browser:
zenpie-browser setup --zip ./zenpie-browser-extension.zip --gateway wss://browser-relay.example.com --key <secret-key>
```

### File uploads

`upload` is disabled by default. Setting `--upload-root <dir>` or `ZENPIE_BROWSER_UPLOAD_ROOT=<dir>` on `zenpie-browser serve` restricts `upload` to regular files resolving inside that directory.

## Browser actions

The `tools/list` response has one `browser` tool with 27 actions. Older direct `browser_*` tool calls still work.

Tabs and browsers:

- `tabs`, `tab_new`, `tab_select`, `tab_close`
- `browsers`, `use_browser`

Navigation:

- `navigate`, `back`, `forward`, `reload`

Reading a page:

- `snapshot` — page structure with stable `e1`/`e2` references, including cross-site OOPIF iframes
- `screenshot`, `text`, `console`, `evaluate`

Clicking and typing:

- `click`, `hover`, `press`, `select`, `scroll`, `drag`, `upload`, `wait`, `dialog`
- `type` — sends text, including CJK input method composition

Recording:

- `record_start`, `record_stop` — saves MP4 or GIF. The download link is a signed address that expires after one hour.
