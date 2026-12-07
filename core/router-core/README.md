# Router Core (`router-core`)

Default **exclusive** routing control plugin for ZenPie (`slot = "router"`, `cardinality = "exclusive"`). Runs inside `zenpied` with eager activation (`activation = "eager"`) so inference traffic routes with minimal overhead on startup.

## Overview

`router-core` implements ZenPie's `router` WIT interface (`select-candidates` and `on-outcome`) to orchestrate route groups across registered model providers and multi-key pools without requiring any external network or filesystem privileges.

### Scheduling Strategies

- **`random`**: Distributes eligible upstream candidates randomly across healthy providers and keys.
- **`round_robin`**: Rotates through candidates sequentially (with optional weight distribution).
- **`failover`**: Evaluates candidates in priority order and falls back automatically when an upstream fails.
- **Automatic Cooldown & Recovery**: Respects HTTP `429` (`Retry-After`), `5xx`, and timeout signals reported via `on-outcome`, placing degraded candidates into temporary cooldown and probing them automatically after recovery; `401` invalid credentials are flagged and skipped immediately.

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `router` / `exclusive` |
| Runtime Host | `zenpied` |
| Backend / Activation | `wasm` (`wasm32-wasip2`) / `eager` |
| UI Layout | `form_settings` (mounted inside **Models & Routing**) |
| Capabilities | None (`http_allow_hosts = []`, `use_slots = []`, `storage = false`) |

## Build & Install

```bash
cargo build --target wasm32-wasip2 --release
zenpied plugins pack core/router-core
zenpied plugins install --dev core/router-core
```
