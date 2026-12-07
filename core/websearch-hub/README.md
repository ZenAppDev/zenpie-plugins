# WebSearch Hub (`websearch-hub`)

Default **exclusive** web search control hub for ZenPie (`slot = "websearch"`, `cardinality = "exclusive"`). Runs inside `zenpied` with lazy activation (`activation = "lazy"`) and mounts into the left **Capability Center** sidebar (`ui.nav_slot = "capability"`).

## Overview

`websearch-hub` implements ZenPie's `websearch` WIT interface (`search` and `fetch`) to provide a single unified external search entry point while internally coordinating multiple upstream search providers and multi-key credential pools via the host `KeyPool` primitive (`keypool-acquire` / `keypool-report`).

### Multi-Provider + `KeyPool` Scheduling

- **Built-in allowlisted search providers**: Tavily (`api.tavily.com`), Exa (`api.exa.ai`), and Brave Search (`api.search.brave.com`).
- **Two-level `KeyPool` scheduling (`SettingType::KeyPool`)**: Supports multiple API keys per provider plus cross-provider fallback using `random`, `round_robin`, or `failover` policies, with automatic `429`/`5xx`/timeout cooldown and instant skipping on `401` invalid keys.
- **Target agents (`SettingType::AgentTargets`)**: Control exactly which agents (`opencode`, `claude`, `codex`, `pi`, `dsh`, `zed`, or community agents) can see and invoke web search tools.
- **Static vs. Dynamic exposure (`SettingType::LoadMode`)**:
  - `static`: Exposes full `web_search` and `fetch` tool schemas immediately to selected agents.
  - `dynamic`: Registers search tools inside the on-demand discovery catalog and lazily initializes the search backend upon first invocation.

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `websearch` / `exclusive` |
| Runtime Host | `zenpied` |
| Backend / Activation | `wasm` (`wasm32-wasip2`) / `lazy` |
| UI Navigation / Layout | `capability` / `master_detail` |
| Capabilities | `http_allow_hosts = ["api.tavily.com", "api.exa.ai", "api.search.brave.com"]`, `storage = true` |

## Build & Install

```bash
cargo build --target wasm32-wasip2 --release
zenpied plugins pack core/websearch-hub
zenpied plugins install --dev core/websearch-hub
```
