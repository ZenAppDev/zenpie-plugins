# MCP Hub (`mcp-hub`)

Default **exclusive** Model Context Protocol control hub for ZenPie (`slot = "mcp"`, `cardinality = "exclusive"`). Runs inside `zenpie` with eager activation (`activation = "eager"`) and mounts directly into the left **Capability Center** sidebar (`ui.nav_slot = "capability"`).

## Overview

`mcp-hub` implements ZenPie's `mcp-hub` WIT interface (`discover-catalog`, `load-tool-schema`, `call-tool`) to unify upstream MCP servers behind `zenpie`'s `/mcp` endpoint (and the `zenpie mcp` stdio bridge).

Web search is **not** a separate slot or plugin: it is reflected as two standard MCP tools served by `mcp-hub` itself ([07-websearch.md](https://github.com/ZenAppDev/zenpie/blob/main/docs/architecture/07-websearch.md)):

| Tool | Input | Output |
| --- | --- | --- |
| `web_search` | `query`, optional `max_results` (1–20) | `{source, query, results: [{title, url, snippet}]}` |
| `fetch` | `url` | `{source, url, title, content, truncated, content_type}` |

### Search sources and `KeyPool`

- **Built-in providers**: AnySearch (`api.anysearch.com`, supports both `KeyPool` Bearer auth and zero-key anonymous mode), Tavily (`api.tavily.com`), Exa (`api.exa.ai`), Brave Search (`api.search.brave.com`), and self-hosted SearXNG (`base_url`, host must be granted by the user).
- **Cross-source fallback** in `search.sources` order, only on transport errors, `401/403`, `402` (quota exhausted), `408`, `429` and `5xx`; other `4xx` fail fast. When every source fails the tool returns an aggregated error, never an empty success.
- **Per-source multi-key pools** via the host `KeyPool` primitive (`keypool-acquire` / `keypool-report`) with `random` / `round_robin` / `failover` policies, `Retry-After` / `402` cooldown and instant removal of invalid keys. For `anysearch`, leaving its KeyPool unconfigured (or setting `"pool": null`) automatically sends anonymous requests without an `Authorization` header; if keys are configured and all are invalid or cooling down, fallback moves to the next source rather than silently bypassing credentials.
- **3rd-party MCP `web_search` delegation (`search.mcp_tool`)**: optionally set `"mcp_tool": "<server_id>::<tool_name>"` under `search` to delegate `web_search` directly to an upstream MCP server tool when `search.sources` is empty, or as a fallback when all configured `search.sources` fail. Inference-emulated `web_search` calls (`ctx.from_inference = true`) are allowed as long as the `web_search` assignment is not explicitly disabled (`enabled: false`) and matches `ctx.agent` (if any).
- **`fetch` is delegated to the provider's extract API** (AnySearch `/v1/extract`, Tavily `/extract`, Exa `/contents`). AnySearch `/v1/search` clamps `max_results` to `1–10` and unwraps its `{code: 0, data: ...}` envelope. The plugin never connects to the target page itself, so no runtime "allow any host" grant is needed. Target URLs must be `http(s)` and are rejected when they point at `localhost` or private / loopback / link-local IP literals; extracted text is capped at 100k characters with an explicit `truncated` flag.

### User-Controlled Distribution Matrix

Configured in ZenPie Desktop (MCP page) via `MasterDetail` layout. Upstream servers and the two search tools share the same `assignments` list:

- **What to load**: enable or disable individual upstream MCP servers and the `web_search` / `fetch` tools.
- **Server auth (`auth_pool` & `auth_headers`)**: upstream HTTP servers support both Bearer KeyPool auth (`auth_pool`) and custom multi-header credentials (`auth_headers`, e.g. `CONTEXT7_API_KEY`) backed by encrypted host `KeyPool`s, plus live `test-server` / `registry-capabilities` actions via `ui-decl/invoke-action`.
- **Target agents (`SettingType::AgentTargets`)**: global or per agent. Search tools are **hidden until explicitly assigned**.
- **Static vs. Dynamic (`SettingType::LoadMode`)**: `static` exposes full schemas up front; `dynamic` only exposes them through `zenpie_find_tools` / `zenpie_call_tool`.

```json
{
  "servers": [{"id": "context7", "url": "https://mcp.context7.com/mcp"}],
  "search": {"sources": [{"id": "anysearch", "kind": "anysearch"}, {"id": "tavily", "kind": "tavily"}, {"id": "brave", "kind": "brave"}]},
  "assignments": [
    {"id": "context7", "targets": {"mode": "global"}, "load_mode": "dynamic"},
    {"id": "web_search", "targets": {"mode": "specific", "agents": ["claude", "codex"]}, "load_mode": "static"},
    {"id": "fetch", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "dynamic"}
  ]
}
```

### Federated Peer Tools

The hub also owns the 3D matrix for **tools exported by federated peers** ([08-multi-instance-federation.md §5.1](https://github.com/ZenAppDev/zenpie/blob/main/docs/architecture/08-multi-instance-federation.md), [09-mcp-hub.md](https://github.com/ZenAppDev/zenpie/blob/main/docs/architecture/09-mcp-hub.md)):

- `zenpie` passes the own tools of every online, zone-allowed peer in `discover-catalog`'s `ctx.peers` (`[{id, name, tools: [{name, description, suggested_load_mode, input_schema}]}]`). The plugin never contacts peers; `tools/call` is forwarded one hop by the host.
- One assignment row per peer: `{"id": "peer:<peer_id>", ...}`. **Peers without an assignment are hidden** — adding a peer never widens what any agent can see.
- Entries use id `peer:<peer_id>::<tool>` and carry `peer: {id, tool}`. The native tool name is kept unless it clashes with `web_search` / `fetch`, a local upstream prefix `<server>__`, or the same name on another visible peer; then it becomes `<peer_id>__<tool>`.
- Requires a host that passes `ctx.peers`.

```json
{"assignments": [
  {"id": "peer:corp-gpu", "targets": {"mode": "specific", "agents": ["claude"]}, "load_mode": "static"},
  {"id": "peer:cloud-hk", "targets": {"mode": "global"}, "load_mode": "dynamic"}
]}
```

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `mcp` / `exclusive` |
| Runtime Host | `zenpie` |
| Minimum Host | `0.0.1` (`abi_version = "1.0"`) |
| Backend / Activation | `wasm` (`wasm32-unknown-unknown`) / `eager` |
| UI Navigation / Layout | `capability` / `master_detail` |
| Capabilities | `http_allow_hosts = ["api.anysearch.com", "api.tavily.com", "api.exa.ai", "api.search.brave.com"]`, `storage = true` |

## Build & Install

```bash
cargo xtask build
zenpie plugins pack core/mcp-hub
zenpie plugins install --dev core/mcp-hub
```
