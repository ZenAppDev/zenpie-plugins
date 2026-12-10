<div align="center">
  <h1>ZenPie Plugins</h1>
  <p><strong>Official and community plugin catalog for ZenPie</strong></p>
  <p>Pure-Rust Core Wasm plugins for model providers, agent adapters, middleware, observers, and exclusive hubs.<br>
  ZenPie ships zero hardcoded providers or agent adapters — install only what you need with explicit permission review.</p>
  <p>
    <a href="https://github.com/ZenAppDev/zenpie-plugins/releases"><img alt="Plugin Releases" src="https://img.shields.io/badge/Plugin%20Releases-2563EB?style=for-the-badge"></a>
    <br><sub>Core Wasm (wasmi) · Zero-C Rust · SHA-256 verified</sub>
  </p>
  <p>
    <a href="#install-plugins">Install plugins</a> ·
    <a href="#plugin-catalog">Plugin catalog</a> ·
    <a href="#slot-model">Slot model</a> ·
    <a href="#development-guide">Development guide</a> ·
    <a href="#publish-a-plugin">Publish a plugin</a> ·
    <a href="https://zenappdev.com/">Website</a> ·
    <a href="https://github.com/ZenAppDev/zenpie">ZenPie</a> ·
    <a href="README-ZH.md">简体中文</a>
  </p>
</div>

## Install plugins

### From ZenPie Desktop

Open **Plugin Marketplace** in [ZenPie](https://github.com/ZenAppDev/zenpie) to browse plugins indexed in [`registry.json`](registry.json), review requested capabilities and SHA-256 digests, and install them. Manage installed plugins, updates, and declarative settings in **Installed Plugins**.

### From the `zenpie` CLI

Use the standalone gateway CLI to discover, preview permission diffs, confirm the combined SHA-256 digest, and enable a plugin:

```bash
zenpie plugins discover
zenpie plugins install provider-std
zenpie plugins install provider-std --sha256 <new_combined_sha256>
zenpie plugins enable provider-std
```

The first `install` command prints the permission diff and `new_combined_sha256` without writing to disk. Re-run with `--sha256` to confirm and install. To test a local checkout during development, pass `--dev <plugin-dir>` instead of a plugin ID.

## Plugin catalog

Released packages are published to [GitHub Releases](https://github.com/ZenAppDev/zenpie-plugins/releases) and indexed in [`registry.json`](registry.json).

### Exclusive hubs (`core/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`router-core`](core/router-core) | `router` | `eager` | `zenpie` | Exclusive routing engine with `random`, `round_robin`, and `failover` scheduling, two-tier cross-protocol fallback, peer candidates, aliases, dynamic decision routing, session affinity, and `StatusView`. |
| [`protocol-bridge`](core/protocol-bridge) | `protocol` | `eager` | `zenpie` | Exclusive MxN protocol translator for OpenAI Chat, OpenAI Responses, Anthropic, and Gemini (non-streaming and streaming SSE) with `StatusView`. |
| [`mcp-hub`](core/mcp-hub) | `mcp` | `eager` | `zenpie` | Exclusive MCP hub aggregating remote Streamable HTTP MCP servers, built-in `web_search` / `fetch` (AnySearch, Tavily, Exa, Brave, SearXNG), and federated peer tools with per-agent targeting. |
| [`skills-hub`](core/skills-hub) | `skills` | `lazy` | `zenpie-agent` | Exclusive skills hub with per-agent assignment, static sync, and dynamic L1/L2/L3 progressive disclosure backed by read-only `$ZENPIE_SKILLS/**` lazy reads. |

> [!NOTE]
> ZenPie Core ships built-in router and four-protocol fallback out of the box, while keeping thin OS/security primitives for MCP and Skills (`KeyPool`, `HostGrants`, `SyncExecutor`, `<data>/skills/` store). Installing and activating `mcp-hub` / `skills-hub` (or any community plugin in an exclusive slot) provides standalone hub logic that updates independently via [`registry.json`](registry.json); curated MCP yellow-pages listings are published in [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json).

### Model providers (`providers/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`provider-std`](providers/std) | `provider` | `lazy` | `zenpie` | Standard OpenAI, Anthropic, and Gemini protocol adapters (plus custom instances) with multi-key `KeyPool` scheduling, live `/models` discovery, and `zenpie-decl 1.1` settings/actions. |
| [`provider-copilot`](providers/copilot) | `provider` | `lazy` | `zenpie` | GitHub Copilot subscription provider via OAuth device flow with short-lived token exchange, live `/models` discovery, and `zenpie-decl 1.1` status/test action. |
| [`provider-zenmux`](providers/zenmux) | `provider` | `lazy` | `zenpie` | ZenMux Builder Plan (`zenmux-builder`) and Pay As You Go (`zenmux-payg`) with isolated per-plan `KeyPool`s, OpenAI/Anthropic/Gemini routing, catalog metadata, and management API quota. |
| [`provider-minimax`](providers/minimax) | `provider` | `lazy` | `zenpie` | MiniMax Global (`api.minimax.io`) and China (`api.minimaxi.com` / `api.minimax.cn`) API Key provider over OpenAI Chat/Responses and Anthropic Messages, live model catalog, and Coding/Token Plan quota windows. |
| [`provider-opendesign`](providers/opendesign) | `provider` | `lazy` | `zenpie` | Open Design Cloud (Design Plan) provider supporting OAuth device authorization and API Key, OpenAI Chat/Responses and Anthropic Messages routing, live catalog, and quota/balance reporting. |
| [`provider-glm`](providers/glm) | `provider` | `lazy` | `zenpie` | Zhipu GLM (BigModel) and Z.ai selectable-region provider supporting Coding Plan and Pay As You Go via API Key or ZCode OAuth, OpenAI/Responses/Anthropic routing, and quota/balance reporting. |
| [`provider-deepseek`](providers/deepseek) | `provider` | `lazy` | `zenpie` | DeepSeek API Key provider supporting OpenAI Chat Completions and Anthropic Messages zero-copy passthrough, live `/models` discovery, and `/user/balance` quota reporting. |
| [`provider-openrouter`](providers/openrouter) | `provider` | `lazy` | `zenpie` | OpenRouter unified model gateway supporting OpenAI Chat/Responses, Anthropic Messages, Embeddings, attribution headers, live pricing metadata, and `/api/v1/credits` quota reporting. |
| [`provider-ollama`](providers/ollama) | `provider` | `lazy` | `zenpie` | Self-hosted LAN/intranet (RFC1918 / IPv6 ULA) and Ollama Cloud provider preset with zero-auth inference, optional proxy API key, `/api/tags` model discovery, and OpenAI/Anthropic compatible routing. |

### Agent adapters (`agents/`)

All official agent adapters are **Plan-Only**: they inspect configuration read-only and emit a `SyncPlan` so ZenPie Desktop can preview the diff, back up native files, and apply approved edits (`merge` or `full_takeover`).

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`agent-claude`](agents/claude) | `agent` | `lazy` | `zenpie-agent` | Claude Code — model routing, MCP, static/dynamic skills, and `CLAUDE.md` managed blocks. |
| [`agent-codex`](agents/codex) | `agent` | `lazy` | `zenpie-agent` | Codex CLI — model routing, MCP, static/dynamic skills, and `AGENTS.md` managed blocks. |
| [`agent-opencode`](agents/opencode) | `agent` | `lazy` | `zenpie-agent` | OpenCode V2 — model routing, MCP, static/dynamic skills, and `AGENTS.md` managed blocks. |
| [`agent-pi`](agents/pi) | `agent` | `lazy` | `zenpie-agent` | Pi Agent — model routing, native `mcp.json`, static/dynamic skills, and `AGENTS.md` managed blocks. |
| [`agent-dsh`](agents/dsh) | `agent` | `lazy` | `zenpie-agent` | Dsh — model routing, MCP, static/dynamic skills, and `AGENTS.md` managed blocks. |
| [`agent-zed`](agents/zed) | `agent` | `lazy` | `zenpie-agent` | Zed Editor — model routing, MCP, static/dynamic skills/prompts, and `.rules` / `AGENTS.md` managed blocks. |

### Middleware, observers, and tools (`middleware/`, `observers/`, `tools/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`middleware-redact`](middleware/redact) | `middleware` | `lazy` | `zenpie` | Replaces secrets, emails, phone and mainland China ID numbers, user/host names, IP/MAC addresses, custom words, and custom regex patterns in inference requests with stable placeholders, then restores them in JSON and SSE responses; includes `zenpie-decl 1.1` dry-run testing and `StatusView`. |
| [`observer-budget`](observers/budget) | `observer` | `lazy` | `zenpie` | Local per-model and per-agent token/spend ledger in isolated `storage` with configurable monthly/daily thresholds, optional webhook alerts, `StatusView`, and reset/test actions. |
| [`observer-otel`](observers/otel) | `observer` | `lazy` | `zenpie` | Batched OTLP/HTTP JSON trace and metric exporter for inference events via `http-send`, with configurable endpoint/headers/batching, `StatusView`, and manual flush/test actions. |

The [`tools/`](tools) directory is reserved for standalone multi-instance utility plugins (cleanup, migration, diagnostics, maintenance — independent of MCP).

## Slot model

ZenPie enforces **slot cardinality** natively in `zenpie-host` and `zenpie-agent`:

| Cardinality | Behavior | Slots | UI placement |
| --- | --- | --- | --- |
| **`exclusive`** | Multiple packages may be installed, but **at most one plugin is active per slot** globally. Switching swaps atomically. | `router`, `protocol`, `mcp`, `skills` | `router` and `protocol` mount under **Models & Routing**; `mcp` and `skills` mount one entry each in the sidebar when installed and enabled. |
| **`multi`** | **0..N plugins** run concurrently in the same slot. | `provider`, `agent`, `middleware`, `observer`, `tools` *(reserved)* | Aggregated into dedicated workspaces (**Models & Routing**, **Agent Integration**, **Installed Plugins**) without cluttering the sidebar. |

Plugins never call each other directly. Cross-plugin calls go through the host **Capability Slot Bus**, gated by `[capabilities].use_slots` in `plugin.toml`.

Trust and safety do not depend on cryptographic plugin signing. Instead, ZenPie enforces:

1. **Source provenance** — explicit GitHub repository URL for every registry source.
2. **SHA-256 digest verification** — deterministic content checksums for every `.zenpie-plugin` archive and module binary.
3. **Explicit capability confirmation** — users review `plugin.toml` `[capabilities]` (`http_allow_hosts`, `allow_private_network`, `use_slots`, `storage`, `agent_paths`, `probe_binaries`) before activation, and re-confirm whenever capabilities expand or the digest changes.

## Development guide

### Execution backends and zero-C rule

Write a single pure-Rust codebase against the `zenpie-plugin` SDK — no C/C++ compiler toolchain required:

- **Core WebAssembly (`kind = "wasm"`, recommended default)** — compiles to `wasm32-unknown-unknown` (no WASI, no `wasm-bindgen`) and runs in pure-Rust `wasmi` with memory limits, fuel slicing, wall-clock timeouts, and zero implicit I/O. One cross-platform binary covers macOS, Windows, and Linux.
- **Declarative bundle (`kind = "declarative"`)** — static manifest, declarative UI schemas, templates, or assets with no executable code.

All workspace plugins keep a strict zero-C dependency rule: avoid crates requiring `cc`, `cmake`, or native C libraries (such as `openssl-sys`, `ring`, `aws-lc-sys`, `zstd-sys`, `libz-sys`, or `libsqlite3-sys`). Network requests, TLS, proxy handling, and credential redaction go through the host `http-send` ABI.

### Build and verify locally

Install Rust through `rustup`. [`rust-toolchain.toml`](rust-toolchain.toml) pins Rust `1.100.1` with `rustfmt`, `clippy`, and the `wasm32-unknown-unknown` target.

```bash
git clone https://github.com/ZenAppDev/zenpie-plugins.git
cd zenpie-plugins
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask build
cargo xtask check
cargo xtask pack --out dist
cargo xtask verify-registry
```

`cargo xtask check` reuses `zenpie-host` directly and runs the workspace lint gate (`cargo xtask lint-gate`), so local Stage 0 manifest validation, Stage 4 `wasmi` ABI checks, Wasm size budgets, `catalogs/mcp-curated.json` validation, Rust style gates (zero `mod.rs`, zero `#[allow(...)]`, zero `dead_code`), and SVG icon hygiene match CI identically.

To scaffold a new plugin crate in seconds:

```bash
cargo xtask new provider example
# Supported slots: provider, agent, middleware, observer, tools
```

<details>
<summary><strong>Contributor setup, local SDK patching, and release flow</strong></summary>

### Format, lint, and source gate

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask lint-gate
```

### Develop against a local `zenpie` checkout

Until `zenpie-plugin` is published on crates.io, `Cargo.toml` tracks `ZenAppDev/zenpie` via git dependencies. To develop against a sibling `../zenpie` checkout, override all 6 SDK crates via an external `--config` file (see [`.agents/skills/create-zenpie-plugin/SKILL.md`](.agents/skills/create-zenpie-plugin/SKILL.md)).

### Plugin directory layout

```text
<category>/<name>/     # core/, providers/, agents/, middleware/, observers/, or tools/
├── plugin.toml        # Stage 0 static manifest (parsed with zero code execution)
├── Cargo.toml         # crate-type = ["cdylib", "rlib"], workspace dependencies & lints
├── src/lib.rs         # Pure-Rust logic + wasm32 exports + native unit tests
├── icon.svg           # Monochrome geometric icon (<= 32 KB, stroke="currentColor")
└── README.md          # Capabilities, configuration, and security notes
```

For agent-assisted scaffolding, this repository ships the [`create-zenpie-plugin`](.agents/skills/create-zenpie-plugin/SKILL.md) skill with manifest, slot, and template references.

### Automated releases

`registry.json` is generated by CI and never hand-edited. Pushing a commit whose subject contains `[release]` to `main` (or triggering [`.github/workflows/release.yml`](.github/workflows/release.yml) manually) builds and packs all plugins, creates a `<id>-v<version>` GitHub Release for each unreleased version, regenerates `registry.json`, verifies every `download_url` against its SHA-256 digest, and syncs the updated index back to `main`.

</details>

### Find the code

| Area | Start here |
| --- | --- |
| Exclusive hubs | [`core/router-core`](core/router-core) · [`core/protocol-bridge`](core/protocol-bridge) · [`core/mcp-hub`](core/mcp-hub) · [`core/skills-hub`](core/skills-hub) |
| Curated yellow pages | [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) · [`catalogs/skills-curated.json`](catalogs/skills-curated.json) |
| Model providers | [`providers/std`](providers/std) · [`providers/copilot`](providers/copilot) · [`providers/zenmux`](providers/zenmux) · [`providers/minimax`](providers/minimax) · [`providers/opendesign`](providers/opendesign) · [`providers/glm`](providers/glm) · [`providers/deepseek`](providers/deepseek) · [`providers/openrouter`](providers/openrouter) · [`providers/ollama`](providers/ollama) |
| Agent adapters | [`agents/claude`](agents/claude) · [`agents/codex`](agents/codex) · [`agents/opencode`](agents/opencode) · [`agents/pi`](agents/pi) · [`agents/dsh`](agents/dsh) · [`agents/zed`](agents/zed) |
| Middleware, observers & tools | [`middleware/redact`](middleware/redact) · [`observers/budget`](observers/budget) · [`observers/otel`](observers/otel) · [`tools/`](tools) |
| Shared kit, test harness, tooling & CI | [`kit`](kit) · [`test-support`](test-support) · [`xtask`](xtask) · [`registry.json`](registry.json) · [`validate.yml`](.github/workflows/validate.yml) · [`release.yml`](.github/workflows/release.yml) |

## Publish a plugin

### Submit a PR to `ZenAppDev/zenpie-plugins`

1. Run `cargo xtask new <slot> <name>` (or add your plugin under `core/`, `providers/`, `agents/`, `middleware/`, `observers/`, or `tools/` with `plugin.toml`, `icon.svg`, and `README.md`) and register the crate in root [`Cargo.toml`](Cargo.toml).
2. Set or bump `version` in `plugin.toml`; do not hand-edit `registry.json`.
3. Open a pull request. [`.github/workflows/validate.yml`](.github/workflows/validate.yml) runs formatting, clippy, the Rust lint gate, unit and `wasmi` tests, Core Wasm builds, Stage 0/4 validation, Wasm size budgets, deterministic packing, and registry checks.

### Publish from a standalone GitHub repository

You do not need approval in this repository to distribute a ZenPie plugin. Publish a public GitHub repository with `registry.json` and `.zenpie-plugin` release assets (you can pack any single plugin directory with `zenpie plugins pack <dir>`), then subscribe to your source from ZenPie Desktop or the CLI:

```bash
zenpie plugins sources add my-plugins https://github.com/<owner>/<repo>
zenpie plugins discover --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins --sha256 <new_combined_sha256>
zenpie plugins enable <plugin-id>
```

## License

[MIT](LICENSE)
