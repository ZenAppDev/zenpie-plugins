# MCP Hub (`mcp-hub`)

Default **exclusive** Model Context Protocol control hub for ZenPie (`slot = "mcp"`, `cardinality = "exclusive"`). Runs inside `zenpie` with eager activation (`activation = "eager"`) and mounts directly into the left **Capability Center** sidebar (`ui.nav_slot = "capability"`).

## Overview

`mcp-hub` implements ZenPie's `mcp-hub` WIT interface (`discover-catalog`, `load-tool-schema`, `call-tool`) as a **pure MCP catalog aggregator and 3D assignment matrix**. It contains zero hardcoded search engine or media vendor implementations:

- **Remote MCP servers** (`servers`): Streamable HTTP JSON/SSE upstream servers with encrypted Bearer (`auth_pool`) or multi-header (`auth_headers`) `KeyPool` credentials.
- **Reflected `Slot::Tools` plugin tools** (`ctx.plugin_tools`): standalone tool plugins such as [`tools-web-search`](../../tools/web-search) (`web_search`, `fetch`) and [`tools-media-gen`](../../tools/media-gen) (`generate_image`, `generate_video`, `generation_result`) are injected by the host via `ctx.plugin_tools` and governed by the exact same 3D matrix (`enabled × targets × load_mode`).
  - Assignment precedence: `tool:<plugin_id>::<name>` → `tool:<plugin_id>` → legacy bare `<name>`.
  - Unassigned plugin tools are **hidden by default** (`enabled: false`), preserving strict per-agent isolation.
  - Schema loading (`load-tool-schema`) and invocation (`call-tool`) for `tool:*` entries are routed directly by the host to the owning `Slot::Tools` plugin.
- **Federated peer tools** (`ctx.peers`): `peer:<peer_id>` rows, hidden by default, single-hop forwarded by the host.
- **Curated & external MCP registry search** (`registry-*` actions via `ui-decl#invoke-action`).

```json
{
  "servers": [{"id": "context7", "url": "https://mcp.context7.com/mcp"}],
  "assignments": [
    {"id": "context7", "targets": {"mode": "global"}, "load_mode": "dynamic"},
    {"id": "tool:tools-web-search::web_search", "enabled": true, "targets": {"mode": "specific", "agents": ["claude", "codex"]}, "load_mode": "dynamic"},
    {"id": "tool:tools-media-gen", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
    {"id": "peer:corp-gpu", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"}
  ]
}
```

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `mcp` / `exclusive` |
| Version | `0.0.3` |
| Runtime Host | `zenpie` |
| Minimum Host | `0.0.2` (`abi_version = "1.0"`) |
| Backend / Activation | `wasm` (`wasm32-unknown-unknown`) / `eager` |
| UI Navigation / Layout | `capability` / `master_detail` |
| Capabilities | `http_allow_hosts = ["raw.githubusercontent.com", "registry.modelcontextprotocol.io", "glama.ai", "api.smithery.ai"]`, `storage = true` |

## Build & Install

```bash
cargo xtask build
zenpie plugins pack core/mcp-hub
zenpie plugins install --dev core/mcp-hub
```
