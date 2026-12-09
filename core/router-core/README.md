# Router Core (`router-core`)

Default **exclusive** routing control plugin for ZenPie (`slot = "router"`, `cardinality = "exclusive"`). Runs inside `zenpied` with eager activation (`activation = "eager"`) so inference traffic routes with minimal overhead on startup.

## Overview

`router-core` implements ZenPie's `router` WIT interface (`select-candidates` and `on-outcome`) to orchestrate route groups across registered model providers and multi-key pools without requiring any external network or filesystem privileges.

### Scheduling Strategies

- **`random`**: Distributes eligible upstream candidates randomly across healthy providers and keys.
- **`round_robin`**: Rotates through candidates sequentially (with optional weight distribution).
- **`failover`**: Evaluates candidates in priority order and falls back automatically when an upstream fails.
- **Automatic Cooldown & Recovery**: Respects HTTP `429` (`Retry-After`), `5xx`, and timeout signals reported via `on-outcome`, placing degraded candidates into temporary cooldown and probing them automatically after recovery; `401` invalid credentials are flagged and skipped immediately.

### Protocol Filtering (`openai` / `anthropic` / `gemini`)

`router-core` routes requests by matching the gateway's inbound `protocol` (`"openai"`, `"anthropic"`, or `"gemini"`) against each candidate:

- Local `provider` candidates may declare `"protocol": "gemini"` (single protocol) or `"protocols": ["gemini", "openai"]` (multi-protocol, avoiding duplicate entries for providers such as `provider-zenmux` or `provider-std`'s `gemini` adapter). Omitting both defaults to `"openai"`.
- `target = "peer"` candidates match all standard protocols (`openai`, `anthropic`, `gemini`) unless `protocol` / `protocols` is explicitly specified.
- `select-candidates({"op": "list-models"})` returns `[{"id": "<name>", "protocols": [...]}]` so `zenpied`'s `/v1/federation/catalog` and `/v1beta/models` accurately reflect which models support Gemini, OpenAI, and Anthropic.

### Federation: Peer Candidates, Aliases and Zone Safety

Since `0.2.0` a route group may mix local providers with **single-hop peer candidates** ([08-multi-instance-federation.md §4](https://github.com/ZenAppDev/zenpie/blob/main/docs/architecture/08-multi-instance-federation.md)):

```json
{
  "routes": [
    {"name": "gemini-pro", "strategy": "failover", "candidates": [
      {"plugin": "provider-zenmux", "provider": "zenmux-builder", "model": "google/gemini-2.5-pro", "protocols": ["gemini", "openai"]},
      {"plugin": "provider-std", "provider": "gemini", "model": "gemini-2.5-pro", "protocol": "gemini"}
    ]},
    {"name": "code-model", "strategy": "failover", "candidates": [
      {"target": "peer", "peer_id": "corp-gpu", "model": "deepseek-r1-70b"},
      {"target": "peer", "peer_id": "cloud-hk", "model": "claude-sonnet-4-5"}
    ]},
    {"name": "fast-chat", "allow_cross_zone_fallback": true, "candidates": [
      {"target": "peer", "peer_id": "home-gpu", "model": "qwen"},
      {"target": "peer", "peer_id": "cloud-hk", "model": "deepseek-chat"}
    ]}
  ],
  "aliases": {"claude-sonnet-4-5": "cloud-hk/claude-sonnet-4-5", "coder": "code-model"}
}
```

- **`target = "peer"`** candidates are emitted unchanged (`peer_id`, `model`, `allow_cross_zone_fallback`); `zenpied` forwards them one hop with `X-Zenpie-Hops-Remaining: 0`. The legacy compact form `{"plugin": "peer", "provider": "<peer_id>"}` is still accepted.
- **Protocol filtering**: peer candidates match every protocol (`openai`, `anthropic`, `gemini`) unless `protocol` or `protocols` is set explicitly (the peer routes by protocol itself).
- **Zone safety**: `allow_cross_zone_fallback` defaults to `false` and can be set per route group or per candidate (candidate wins). The router only passes the switch through; `zenpied` blocks silent fallback from `local`/`intranet` to `external` nodes.
- **Logical aliases** bind an unprefixed name to `<peer_id>/<model>` or to another route group. Lookup order: route name → alias → `default_route`. `list-models` returns route names followed by aliases with their resolved `protocols`.
- **Breaker keys**: peer candidates are tracked as `peer:<peer_id>/<model>` (hosts that report `target` / `peer_id` in `on-outcome`).
- **Minimum host**: `zenpie` v0.3.0 (`min_host_version`, 1.0 plugin SDK). Peer candidates need v0.2.0+; hosts v0.2.x stay on `router-core` 0.2.0.

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `router` / `exclusive` |
| Runtime Host | `zenpied` |
| Minimum Host | `zenpie` v0.3.0 (`min_host_version`) |
| Backend / Activation | `wasm` (`wasm32-unknown-unknown`) / `eager` |
| UI Layout | `form_settings` (mounted inside **Models & Routing**) |
| Capabilities | None (`http_allow_hosts = []`, `use_slots = []`, `storage = true`) |

## Build & Install

```bash
cargo xtask build
cargo xtask check
zenpied plugins pack core/router-core
zenpied plugins install --dev core/router-core
```
