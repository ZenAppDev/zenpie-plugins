# MCP Hub (`mcp-hub`)

Default **exclusive** Model Context Protocol control hub for ZenPie (`slot = "mcp"`, `cardinality = "exclusive"`). Runs inside `zenpie` with eager activation (`activation = "eager"`) and mounts into the **Tools & Skills** sidebar group (`ui.nav_slot = "capability"`).

## Overview

`mcp-hub` implements ZenPie's `mcp-hub` WIT interface (`discover-catalog`, `load-tool-schema`, `call-tool`) as a **pure MCP catalog aggregator and 3D assignment matrix**. It contains zero hardcoded search engine or media vendor implementations:

- **Upstream MCP servers** (`servers`):
  - **Remote HTTPS & Local Loopback HTTP** (`url`): Streamable HTTP JSON/SSE servers with encrypted Bearer (`auth_pool`) or multi-header (`auth_headers`) `KeyPool` credentials. Plain HTTP is strictly limited to **loopback IP addresses only** (`127.0.0.0/8`, `::1`); remote servers still require public HTTPS and non-loopback private/LAN/link-local/metadata addresses remain blocked by host SSRF policy.
  - **Local stdio MCP servers** (`command`, `args`, `env`): local subprocess MCP servers executed over the host's protocol-agnostic `mcp_stdio_call` step-exchange bridge (`mcp-hub` drives `initialize`, `notifications/initialized`, and target JSON-RPC requests; the host enforces command/env isolation, line-delimited framing, timeouts, and process-tree cleanup). Environment secrets are referenced by `KeyPool` name only (`{"name", "pool"}`), resolved at invocation time via `keypool_acquire`, never displayed in UI tables, and never written to logs.
- **Declarative UI (`zenpie-decl 1.1`)**: `ui-decl#describe` exposes `status` (`StatusView`) and typed actions so the desktop renders MCP forms generically; `invoke-action` owns paste-import parsing (`mcpServers`/single-object JSON, bare HTTP(S)/loopback URL, `curl`, `claude mcp add`, with inline secret scrubbing), server dedup/normalization and CRUD shaping, progressive-disclosure tool grouping (Pi 250-char summary line, `initialize.instructions`, `zenpie_find_tools` / `zenpie_call_tool` meta-tools, bilingual CJK synonyms + stemming), and the curated/external registry search against the Official Registry, Glama, and Smithery (yellow pages install remote HTTPS endpoints only). No plaintext secret ever crosses the Wasm boundary.

- **Reflected `Slot::Tools` plugin tools** (`ctx.plugin_tools`): standalone tool plugins such as [`tools-web-search`](../../tools/web-search) (`web_search`, `fetch`) and [`tools-media-gen`](../../tools/media-gen) (`generate_image`, `generate_video`, `generation_result`) are injected by the host via `ctx.plugin_tools` and governed by the exact same 3D matrix (`enabled × targets × load_mode`).
  - Assignment precedence: `tool:<plugin_id>::<name>` → `tool:<plugin_id>` → legacy bare `<name>`.
  - Unassigned plugin tools are **hidden by default** (`enabled: false`), preserving strict per-agent isolation.
  - Schema loading (`load-tool-schema`) and invocation (`call-tool`) for `tool:*` entries are routed directly by the host to the owning `Slot::Tools` plugin.
- **Federated peer tools** (`ctx.peers`): `peer:<peer_id>` rows, hidden by default, single-hop forwarded by the host.

```json
{
  "servers": [
    {
      "id": "context7",
      "label": "Context7",
      "url": "https://mcp.context7.com/mcp"
    },
    {
      "id": "local-mcp",
      "label": "Local Loopback MCP",
      "url": "http://127.0.0.1:8787/mcp"
    },
    {
      "id": "github-stdio",
      "label": "GitHub (stdio)",
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": [
        {"name": "GITHUB_PERSONAL_ACCESS_TOKEN", "pool": "mcp-github-stdio-0"}
      ],
      "source": {"kind": "manual"}
    }
  ],
  "assignments": [
    {"id": "context7", "targets": {"mode": "global"}, "load_mode": "dynamic"},
    {"id": "local-mcp", "targets": {"mode": "global"}, "load_mode": "static"},
    {"id": "github-stdio", "targets": {"mode": "specific", "agents": ["claude", "codex"]}, "load_mode": "dynamic"},
    {"id": "tool:tools-web-search::web_search", "enabled": true, "targets": {"mode": "specific", "agents": ["claude", "codex"]}, "load_mode": "dynamic"},
    {"id": "tool:tools-media-gen", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
    {"id": "peer:corp-gpu", "enabled": true, "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"}
  ]
}
```

## Permissions & Capability Expansion

`0.0.3` → `0.0.4` (which also raises `min_host_version` to `"0.0.6"`) requests two additional `mcp`-slot capabilities, and every later version — including the current `0.0.5` — keeps them, so upgrading from `0.0.3` triggers explicit user reconfirmation:

- **`allow_local_http = true`** (loopback HTTP): permits plain HTTP Streamable MCP requests **strictly to loopback IP addresses** (`127.0.0.0/8`, `::1`) explicitly configured and granted by the user. Remote servers still require public HTTPS; RFC1918/ULA private networks, link-local, CGNAT, and cloud metadata addresses remain blocked by host SSRF checks.
- **`mcp_stdio = true`** (local process execution): permits invoking user-configured local stdio MCP servers through the host's protocol-agnostic `mcp_stdio_call` step-exchange bridge (host enforces command validation, minimal inherited env isolation, line-delimited JSON framing, timeouts, and process-tree cleanup; `mcp-hub` owns the MCP JSON-RPC handshake). In headless/remote server mode, stdio MCP execution remains **disabled by default** unless the operator explicitly opts in with `--allow-stdio-mcp`. Subprocess environment variables reference encrypted `KeyPool` entries only and are injected solely into the spawned process without logging or plaintext persistence.
