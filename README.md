# zenpie-plugins

Official and community plugin repository for **ZenPie** (`ZenAppDev/zenpie-plugins`).

ZenPie is a pure-Rust microkernel plugin loader and universal Agent gateway (`zenpied` + `zenpie-agent` + Desktop App Shell). While the MCP and Skills hubs (including built-in `web_search` / `fetch` tools) are now built directly into ZenPie Core, the core binary ships **zero hardcoded model providers or agent adapters** — providers, agent adapters, middleware, observers, and optional exclusive hub overrides are loaded dynamically through the same public ABI and capability bus.

> ZenPie 官方与社区插件仓库。MCP（含内置 `web_search` / `fetch`）与 Skills 中枢现已内置进 ZenPie Core（`zenpied` / `zenpie-agent`）；ZenPie 内核仍不内置任何具体模型供应商或 Agent 适配，所有供应商、Agent 适配、中间件、观测器以及可选的独占中枢覆写插件均通过完全一致的公开接口动态加载。

---

## Microkernel Plugin Model / 微内核插件模型

ZenPie enforces **slot cardinality** natively in the loader (`zenpie-host` / `zenpie-agent`):

| Cardinality | Behavior | Slots | UI Placement |
| --- | --- | --- | --- |
| **`exclusive`** (独占总控) | Multiple packages may be installed, but **at most 1 plugin may be active per slot** globally. Switching swaps atomically. | `router`, `protocol`, `mcp`, `skills` | Control hubs (`mcp`, `skills`) mount 1 entry in the left **Capability Center** sidebar; `router` and `protocol` mount in **Models & Routing**. MCP (including built-in `web_search` / `fetch` tools) and Skills hubs are now built into ZenPie Core, while the `mcp` and `skills` slots remain open for optional third-party overrides. |
| **`multi`** (多例扩展) | **0..N plugins** may run concurrently in the same slot. | `provider`, `agent`, `middleware`, `observer` | Aggregated into fixed **Models & Routing** or **Agent Access** workspaces (never cluttering the main sidebar). |

Plugins never call each other directly. Cross-plugin collaboration goes through the host **Capability Slot Bus**, gated strictly by `[capabilities].use_slots` in `plugin.toml`.

---

## Repository Structure / 目录结构

Plugins are organized by category directory while preserving canonical plugin IDs inside each `plugin.toml` and [`registry.json`](./registry.json):

```text
zenpie-plugins/
├── core/                  # Exclusive control hubs (router, protocol; MCP & Skills hubs are now built into ZenPie Core)
│   ├── router-core/       # id = "router-core"
│   └── protocol-hub/      # id = "protocol-hub" (MxN OpenAI/Anthropic/Gemini translator)
├── providers/             # Multi-instance model & subscription providers
│   ├── std/               # id = "provider-std" (openai, anthropic, gemini)
│   ├── copilot/           # id = "provider-copilot" (GitHub Copilot OAuth)
│   ├── zenmux/            # id = "provider-zenmux" (ZenMux Builder Plan / Pay As You Go)
│   ├── minimax/           # id = "provider-minimax" (MiniMax Global / China)
│   ├── opendesign/        # id = "provider-opendesign" (Open Design Cloud API Key / OAuth)
│   └── glm/               # id = "provider-glm" (Zhipu GLM BigModel / Z.ai API Key / OAuth)
├── agents/                # Multi-instance plan-only Agent adapters
│   ├── opencode/          # id = "agent-opencode"
│   ├── claude/            # id = "agent-claude"
│   ├── codex/             # id = "agent-codex"
│   ├── pi/                # id = "agent-pi"
│   ├── dsh/               # id = "agent-dsh"
│   ├── zed/               # id = "agent-zed"
│   └── magpie-migrate/    # id = "agent-magpie-migrate" (imports providers and MCP servers from magpie)
├── middleware/            # Multi-instance request/response middleware
│   └── redact/            # id = "middleware-redact"
├── observers/             # Multi-instance read-only ledgers & metrics (empty, .keep only)
├── registry.json          # Unified catalog index consumed by ZenPie Desktop & CLI
├── kit/                   # Shared helpers for official plugins (not a plugin)
├── xtask/                 # build / check / pack / registry tooling (reuses zenpie-host)
└── rust-toolchain.toml    # Rust 1.100.1 + wasm32-unknown-unknown (Core Wasm)
```

---

## Seed Plugin Catalog / 种子插件

All released plugins are indexed in [`registry.json`](./registry.json):

### Exclusive Hubs (`core/`) / 独占总控插件

| Plugin ID | Path | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- | --- |
| `router-core` | [`core/router-core`](./core/router-core) | `router` | `eager` | `zenpied` | Routing engine supporting `random`, `round_robin`, and `failover` scheduling, two-tier cross-protocol fallback, automatic cooldown recovery, dynamic decision-model routing, and in-memory session affinity |
| `protocol-hub` | [`core/protocol-hub`](./core/protocol-hub) | `protocol` | `eager` | `zenpied` | Official exclusive MxN protocol translator for OpenAI Chat/Responses, Anthropic, and Gemini (non-streaming and streaming SSE) |

> **Note:** The former `mcp-hub` (`core/mcp-hub`) and `skills-hub` (`core/skills-hub`) plugins have been retired — MCP aggregation (including built-in `web_search` / `fetch`) and Skills management are now built directly into ZenPie Core (`zenpied` and `zenpie-agent`). The exclusive `mcp` and `skills` ABI slots remain available if you want to install a custom replacement hub plugin.

### Multi-Instance Model Providers (`providers/`) / 多例模型供应商插件

| Plugin ID | Path | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- | --- |
| `provider-std` | [`providers/std`](./providers/std) | `provider` | `lazy` | `zenpied` | Exports `openai`, `anthropic`, and `gemini` (plus custom instances) standard protocol adapters with multi-key `KeyPool` scheduling and live upstream `/models` discovery |
| `provider-copilot` | [`providers/copilot`](./providers/copilot) | `provider` | `lazy` | `zenpied` | Subscription provider for GitHub Copilot via OAuth device flow with short-lived token exchange and live `/models` discovery |
| `provider-zenmux` | [`providers/zenmux`](./providers/zenmux) | `provider` | `lazy` | `zenpied` | ZenMux with isolated per-plan `KeyPool`s: exports `zenmux-builder` (Builder Plan) and `zenmux-payg` (Pay As You Go) over OpenAI (Chat Completions & Responses), Anthropic, and Gemini protocols, dual-source catalog metadata, and management API quota |
| `provider-minimax` | [`providers/minimax`](./providers/minimax) | `provider` | `lazy` | `zenpied` | MiniMax Global (`api.minimax.io`) and China (`api.minimaxi.com` / `api.minimax.cn`) selectable-region API Key provider over OpenAI Chat/Responses and Anthropic Messages, live model catalog, and Coding/Token Plan quota windows |
| `provider-opendesign` | [`providers/opendesign`](./providers/opendesign) | `provider` | `lazy` | `zenpied` | Open Design Cloud (Design Plan) provider supporting OAuth device authorization and API Key (`sk-amr-*`), OpenAI Chat/Responses and Anthropic Messages routing, live catalog, and quota/balance reporting |
| `provider-glm` | [`providers/glm`](./providers/glm) | `provider` | `lazy` | `zenpied` | Zhipu GLM (China `open.bigmodel.cn`) and Z.ai (Global `api.z.ai`) selectable-region provider supporting Coding Plan and Pay As You Go via API Key or ZCode OAuth, OpenAI/Responses/Anthropic routing, and quota/balance reporting |

### Multi-Instance Agent Adapters (`agents/`) / 多例 Agent 接入插件

| Plugin ID | Path | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- | --- |
| `agent-opencode` | [`agents/opencode`](./agents/opencode) | `agent` | `lazy` | `zenpie-agent` | Plan-only read-only detection and 4D config sync adapter (`merge` / `full_takeover`, default model & V2 capabilities) for OpenCode V2 (`~/.config/opencode/opencode.json`) |
| `agent-claude` | [`agents/claude`](./agents/claude) | `agent` | `lazy` | `zenpie-agent` | Plan-only read-only detection and 4D config sync adapter (`merge` / `full_takeover`) for Claude Code |
| `agent-codex` | [`agents/codex`](./agents/codex) | `agent` | `lazy` | `zenpie-agent` | Plan-only read-only detection and 4D config sync adapter (`merge` / `full_takeover`) for Codex |
| `agent-pi` | [`agents/pi`](./agents/pi) | `agent` | `lazy` | `zenpie-agent` | Plan-only read-only detection and 4D config sync adapter (`merge` / `full_takeover`) for Pi (models, settings, native `mcp.json`, skills, `AGENTS.md`) |
| `agent-dsh` | [`agents/dsh`](./agents/dsh) | `agent` | `lazy` | `zenpie-agent` | Plan-only read-only detection and 4D config sync adapter (`merge` / `full_takeover`) for Dsh |
| `agent-zed` | [`agents/zed`](./agents/zed) | `agent` | `lazy` | `zenpie-agent` | Plan-only read-only detection and 4D config sync adapter (`merge` / `full_takeover`, global `AGENTS.md`, `agent.default_model`, capabilities) for Zed |
| `agent-magpie-migrate` | [`agents/magpie-migrate`](./agents/magpie-migrate) | `agent` | `lazy` | `zenpie-agent` | Plan-only import of API-key providers (as `provider-std` instances) and remote MCP servers from magpie into `gateway.json`; never migrates secrets |

### Multi-Instance Middleware (`middleware/`) / 多例中间件插件

| Plugin ID | Path | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- | --- |
| `middleware-redact` | [`middleware/redact`](./middleware/redact) | `middleware` | `lazy` | `zenpied` | Replaces secrets, e-mail addresses, phone numbers, mainland China ID numbers, home-directory user names, host names, IP and MAC addresses, custom words and custom regex patterns in inference requests with stable HMAC placeholders or letter-only stand-ins, and restores them in JSON and SSE responses (recommended `on_error = "fail_closed"`) |

---

## Authoring Pure-Rust Plugins / 纯 Rust 插件开发

Write **one pure-Rust codebase** against the `zenpie-plugin` SDK and compile to either execution backend — **zero C/C++ compiler toolchain required**:

1. **Core WebAssembly module (`kind = "wasm"`, recommended default)**:
   - Target: `wasm32-unknown-unknown` (configured in [`rust-toolchain.toml`](./rust-toolchain.toml)); no WASI, no wasm-bindgen
   - Runtime: pure-Rust `wasmi` interpreter with the JSON field-named Core Wasm ABI (ZenPie ADR-0002 / ADR-0003); `wit/zenpie-plugin.wit` stays the interface source of truth
   - Single cross-platform binary for macOS, Windows, and Linux with linear-memory limits, fuel slicing + wall-clock timeouts, and zero implicit I/O.
2. **Pure-Rust Stable ABI Dynamic Library (`kind = "rust-dylib"`)**:
   - Target: native `cdylib` (`.dylib` / `.dll` / `.so`)
   - Runtime: `abi_stable` + `async_ffi` (`zenpie-abi::sabi`)
   - Recursive Rust type-layout verification at load time, panic-catching boundaries, zero C ABI glue.
3. **Declarative Bundle (`kind = "declarative"`)**:
   - Static manifest + templates/skills/assets with no executable code.

### Zero-C Dependency Rule

All plugins and host crates stay 100% pure Rust. Do **not** depend on crates requiring `cc`, `cmake`, or native C toolchains (such as `ring`, `aws-lc-sys`, `openssl-sys`, `zstd-sys`, `libz-sys`, `bzip2-sys`, or `libsqlite3-sys`). Network requests, TLS, proxy handling, and credential redaction are provided through the host's `http-send` ABI.

### Typical Plugin Directory Layout

```text
<category>/<name>/     # e.g. core/<hub>, providers/<name>, agents/<name>, middleware/<name>, observers/<name>
├── plugin.toml        # Static Stage-0 manifest (parsed with zero code execution)
├── icon.svg           # Monochrome geometric icon (<= 32 KB, sanitized by usvg)
├── README.md          # Usage, capabilities, and configuration guide
└── (source / assets)  # Pure-Rust crate or declarative assets
```

### Build & Package

Official plugins use independent versions (`abi_version = "1.0"` / `"1.1"`, `decl_version = "1.0"`) and build in one Cargo workspace using `[profile.release]` (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`) via `xtask`:

```bash
cargo test --workspace            # native unit tests of plugin logic
cargo xtask build                 # compile every plugin to Core Wasm → <dir>/plugin.wasm (reproducible paths)
cargo xtask check                 # Stage 0 manifest + Stage 4 wasmi validation + icon hygiene (same rules as the host)
cargo xtask pack --out dist       # deterministic .zenpie-plugin + .sha256
cargo xtask verify-registry       # registry.json schema / manifest consistency
```

Until the SDK is published on crates.io, `zenpie-plugin` is a git dependency on `ZenAppDev/zenpie`.
To develop against a local checkout, add a `[patch."https://github.com/ZenAppDev/zenpie"]` section pointing at
`../zenpie/crates/*` (see `.github/workflows/validate.yml`).

A single community plugin can also be packed with the host CLI: `zenpied plugins pack <dir>`.

### Releasing

`registry.json` is **generated, never hand-edited**. Pushing a commit whose subject contains `[release]` to `main`
(or running the *Release Plugins* workflow) publishes a GitHub Release `<id>-v<version>` for every plugin version not yet
released, rebuilds `registry.json` from the published assets, asserts every `download_url` is reachable and matches its
SHA-256, and pushes the index back to `main` without force-pushing.

---

## Publishing & Community Contributions / 发布与社区贡献

ZenPie intentionally **does not require cryptographic plugin signing**. Trust and safety are enforced through:

1. **Source Repository URL** — explicit GitHub repository provenance.
2. **SHA-256 Digest Verification** — pinned content checksum for every package and binary.
3. **Explicit Capability Confirmation** — users review and confirm `plugin.toml` `[capabilities]` (`http_allow_hosts`, `allow_private_network`, `use_slots`, `storage`, `agent_paths`, `probe_binaries`) before activation, and re-confirm whenever capabilities expand or the SHA-256 digest changes.

### Option A: Submit a PR to `ZenAppDev/zenpie-plugins`

1. Place your plugin in the matching category directory (`core/<name>/`, `providers/<name>/`, `agents/<name>/`, `middleware/<name>/`, or `observers/<name>/`) with a valid `plugin.toml`, minimal `icon.svg`, and `README.md`.
2. Bump `version` in `plugin.toml`; do **not** edit `registry.json` (the release workflow regenerates it).
3. Open a pull request. The [`validate.yml`](./.github/workflows/validate.yml) workflow runs unit tests, builds Core Wasm, validates manifests and modules with the host's own Stage 0/4 rules, checks SVG hygiene and deterministic packing, and verifies `registry.json` consistency.

### Option B: Publish a Standalone GitHub Repository

You do not need approval in this repository to distribute a ZenPie plugin:

1. Create your own public GitHub repository containing `plugin.toml` (and optionally release `.zenpie-plugin` archives on GitHub Releases).
2. Users install directly from your repository URL via the Desktop Plugin Center or CLI:

```bash
zenpied plugins install https://github.com/<owner>/<your-zenpie-plugin>
zenpied plugins confirm <plugin-id>@<version>
zenpied plugins activate <plugin-id>
```
