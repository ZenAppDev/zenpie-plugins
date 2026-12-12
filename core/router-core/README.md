# Router Core (`router-core`)

**Exclusive** routing engine plugin for ZenPie (`slot = "router"`, `cardinality = "exclusive"`). Runs inside `zenpie` with eager activation (`activation = "eager"`) to provide multi-provider fallback routes, logical aliases, smart decision routing, session affinity, and circuit breakers. When uninstalled or disabled, `zenpie` keeps direct `{provider}/{model}` and `{peer}/{model}` calls working; fallback route groups and aliases go inactive but saved rules are kept for re-installation.

## Overview

`router-core` implements ZenPie's `router` WIT interface (`select-candidates` and `on-outcome`) to orchestrate route groups across registered model providers, single-hop peer candidates, and optional per-group dynamic decision routing.

### Scheduling Strategies

- **`random`**: Distributes eligible upstream candidates deterministically using a cursor-backed Fisher–Yates shuffle.
- **`round_robin`**: Rotates through candidates sequentially.
- **`failover`**: Evaluates candidates in priority order and falls back automatically when an upstream fails.
- **Automatic Failure Demotion**: Tracks consecutive target failures reported via `on-outcome` (`>= 3` demotes a candidate to the tail until it succeeds again).

### Dynamic Decision Routing & Session Affinity

A route group may optionally enable a lightweight decision backend (`kind = "systemone"` for Jev or `kind = "openai_chat"` for any OpenAI-compatible chat model) while keeping static groups at zero overhead:

- **Session Affinity (Prompt-Cache First)**:
  - Stores up to `10,000` sessions (64 FNV-1a shards in host volatile memory `mem.aff.00`..`mem.aff.63`, degrading to a single exact-LRU shard when configured capacity `< 64`).
  - Default sliding TTL is `3600s` (60 minutes), renewed on every hit with zero prompt digest extraction and zero external decision calls.
  - Breaks affinity only on target unhealthiness (`>= 3` consecutive failures or runtime `401`/`403`/`429`/`5xx`/connect/timeout), capability mismatch (`has_images` vs `supports_images: false` or protocol mismatch), context compaction (`is_compact` or changed `first_user_hash`), or switching the requested model name.
  - Failover rebinds affinity in place to the succeeding fallback target and never switches back automatically when the previous target recovers.
- **Adaptive `p50/p90` Timeout & Unified Breaker**:
  - Tracks the last `50` decision latencies in `mem.lat.<group>`.
  - After `10` samples, tightens timeout dynamically to `clamp(round(p90 * 1.5), 200, timeout_ms)`.
  - Opens a unified `30s` cooldown breaker on `3` consecutive timeouts/5xx/connect errors, `p50 > timeout_ms / 2`, or `> 30%` failure ratio; after cooldown, allows a single half-open probe at `timeout_ms` and clears the old window upon healthy fast recovery (`<= timeout_ms / 2`).
- **Permissions**: Reuses existing `storage = true` and keeps `http_allow_hosts = []`; external decision domains are authorized explicitly at runtime via host `granted_hosts`.

### Protocol Filtering & Non-Chat Passthrough (`CHAT_PROTOCOLS` / `PASSTHROUGH_PROTOCOLS`)

`router-core` normalizes inbound and candidate protocol aliases:

- **Chat protocols (`CHAT_PROTOCOLS`)**: `openai_chat` (`openai`, `chat`), `openai_responses` (`responses`), `anthropic` (`claude`, `messages`), and `gemini` (`google`). Eligible for two-tier same-protocol-first + cross-protocol Tier-2 fallback when `translatable_protocols` is supplied.
- **Passthrough protocols (`PASSTHROUGH_PROTOCOLS`)**: `embeddings` (`embedding`, `openai_embeddings`, `openai-embeddings`), `rerank` (`reranking`, `openai_rerank`, `cohere_rerank`), and `systemone` (`system_one`, `system-one`, `decisions`, `decision`, `jev`). Restricted strictly to Tier-1 same-protocol candidates, never matched by untagged chat routes or `default_route`, never used as Tier-2 fallback targets for chat requests, and always skip external decision calls and `need_prompt_digest`.
- Local `provider` candidates omitting `protocol` / `protocols` default strictly to `openai_chat`.
- `target = "peer"` candidates match all protocols unless `protocol` / `protocols` is explicitly specified.
- `select-candidates({"op": "route", ...})` always returns the structured object `{"candidates": [...], "decision": <trace or null>}`.
- `select-candidates({"op": "list-models"})` returns `[{"id": "<name>", "protocols": [...]}]` (setting `allow_protocol_translation: false` on pure passthrough routes).

### Federation: Peer Candidates, Aliases and Zone Safety

A route group may mix local providers with **single-hop peer candidates** ([08-multi-instance-federation.md §4](https://github.com/ZenAppDev/zenpie/blob/main/docs/architecture/08-multi-instance-federation.md)):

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

- **`target = "peer"`** candidates are emitted unchanged (`peer_id`, `model`, `allow_cross_zone_fallback`); `zenpie` forwards them one hop with `X-Zenpie-Hops-Remaining: 0`. The legacy compact form `{"plugin": "peer", "provider": "<peer_id>"}` is still accepted.
- **Protocol filtering**: peer candidates match every protocol (`openai`, `anthropic`, `gemini`) unless `protocol` or `protocols` is set explicitly (the peer routes by protocol itself).
- **Zone safety**: `allow_cross_zone_fallback` defaults to `false` and can be set per route group or per candidate (candidate wins). The router only passes the switch through; `zenpie` blocks silent fallback from `local`/`intranet` to `external` nodes.
- **Logical aliases** bind an unprefixed name to `<peer_id>/<model>` or to another route group. Lookup order: route name → alias → `default_route`. `list-models` returns route names followed by aliases with their resolved `protocols`.
- **Breaker keys**: peer candidates are tracked as `peer:<peer_id>/<model>` (hosts that report `target` / `peer_id` in `on-outcome`).

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `router` / `exclusive` |
| Runtime Host | `zenpie` |
| Version | `0.0.4` |
| Minimum Host | `0.0.1` |
| Backend / Activation | `wasm` (`wasm32-unknown-unknown`) / `eager` |
| UI Layout | `form_settings` (route group table, alias table, `zenpie-decl 1.1` `StatusView`, declarative `edit_route` / `edit_alias` / `set_default_route` actions, and pure `validate_route` / `validate_alias` validation actions mounted inside **Models & Routing**) |
| Capabilities | `storage = true`, `http_allow_hosts = []`, `use_slots = []` |

## Build & Install

```bash
cargo xtask build
cargo xtask check
zenpie plugins pack core/router-core
zenpie plugins install --dev core/router-core
```
