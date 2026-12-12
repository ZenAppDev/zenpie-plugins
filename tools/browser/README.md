# tools-browser

Official ZenPie `tools` plugin (ABI `1.2`) reflecting a single `browser` MCP tool with 27 actions over the host-controlled `browser_relay` channel.

## Features

- **Single `browser` MCP tool (27 actions)**: `browsers`, `use_browser`, `navigate`, `back`, `forward`, `reload`, `snapshot`, `screenshot`, `click`, `fill`, `type`, `press`, `hover`, `select`, `scroll`, `drag`, `evaluate`, `wait`, `tabs`, `new_tab`, `switch_tab`, `close_tab`, `resize`, `console`, `network`, `record_start`, `record_stop`.
- **Session isolation**: Per-`(caller_key_id, browser_session)` selection stored in volatile `mem.chosen.<hash>` keys and isolated Chrome tab groups (`ZenPie`, `ZenPie 2`, ...).
- **Pure-Rust media pipeline (zero C / zero asm)**:
  - Screenshots resized to longest side `<= 1024px` (configurable) JPEG and emitted via `_meta["zenpie/media_blobs"]` (`inline: true`).
  - Recordings capture frames resized to longest side `<= 800px` with an action strip, bounded by frame count and memory budget, and encode to animated GIF or H.264 MP4 (`rusty_h264-encoder` without `asm` + `mp4`) emitted via `_meta["zenpie/media_blobs"]` (`inline: false`).
- **Bundled Chrome MV3 extension (`assets/ext/`)**: Contains zero real keys; host generates `zenpie-config.js` on install or ZIP download with a scoped browser key (`zpb_...`).

## Capabilities

- `browser_relay = true`: Communicate with authenticated browser extensions and trigger host extension install / ZIP export.
- `storage = true`: Volatile `mem.*` storage for per-session browser selection and bounded recording frame buffers (never persisted to disk).
- `http_allow_hosts = []`: Zero direct outbound network access.
