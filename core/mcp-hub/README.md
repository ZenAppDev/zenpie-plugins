# MCP Hub (`mcp-hub`)

Default **exclusive** Model Context Protocol control hub for ZenPie (`slot = "mcp"`, `cardinality = "exclusive"`). Runs inside `zenpied` with eager activation (`activation = "eager"`) and mounts directly into the left **Capability Center** sidebar (`ui.nav_slot = "capability"`).

## Overview

`mcp-hub` implements ZenPie's `mcp-hub` WIT interface (`discover-catalog`, `load-tool-schema`, `call-tool`) to unify remote HTTP, local stdio, and Wasm MCP servers behind `zenpied`'s `/mcp` endpoint (and `zenpied mcp` stdio bridge). It also consumes active `websearch` and `skills` capability slots via the host Capability Slot Bus (`use_slots = ["websearch", "skills"]`) when exposing search or dynamic skill tools to MCP clients.

### User-Controlled Distribution Matrix

Configured in ZenPie Desktop via `MasterDetail` layout with native `zenpie-decl` controls:

- **What to load**: Enable or disable individual upstream MCP servers and tools.
- **Target agents (`SettingType::AgentTargets`)**: Assign MCP profiles globally or selectively per installed agent (`opencode`, `claude`, `codex`, `pi`, `dsh`, `zed`, or community agents).
- **Static vs. Dynamic progressive loading (`SettingType::LoadMode`)**:
  - `static`: Exposes full tool schemas up front for immediate tool calling.
  - `dynamic`: Exposes a lightweight discovery catalog first, expanding full tool schemas and lazily starting upstream processes only when matched and invoked.

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `mcp` / `exclusive` |
| Runtime Host | `zenpied` |
| Backend / Activation | `wasm` (`wasm32-wasip2`) / `eager` |
| UI Navigation / Layout | `capability` / `master_detail` |
| Capabilities | `use_slots = ["websearch", "skills"]`, `storage = true` |

## Build & Install

```bash
cargo build --target wasm32-wasip2 --release
zenpied plugins pack core/mcp-hub
zenpied plugins install --dev core/mcp-hub
```
