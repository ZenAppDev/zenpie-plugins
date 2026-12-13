<div align="center">
  <h1>ZenPie Plugins</h1>
  <p><strong>Official and community plugin catalog for ZenPie</strong></p>
  <p>Pure-Rust WebAssembly plugins for core routing &amp; hubs, model providers, AI tool integrations, request processing, and usage tracking.<br>
  ZenPie ships zero hardcoded providers or AI tool adapters — install only what you need after reviewing every permission.</p>
  <p>
    <a href="https://github.com/ZenAppDev/zenpie-plugins/releases"><img alt="Plugin Releases" src="https://img.shields.io/badge/Plugin%20Releases-2563EB?style=for-the-badge"></a>
    <br><sub>Windows · macOS · Docker (Linux) · Pure-Rust Wasm (wasmi) · SHA-256 verified</sub>
  </p>
  <p>
    <a href="#install-plugins">Install plugins</a> ·
    <a href="#plugin-catalog">Plugin catalog</a> ·
    <a href="#how-plugin-slots-work">How plugins work</a> ·
    <a href="#development-guide">Development guide</a> ·
    <a href="#publish-a-plugin">Publish a plugin</a> ·
    <a href="https://zenappdev.com/">Website</a> ·
    <a href="https://github.com/ZenAppDev/zenpie">ZenPie</a> ·
    <a href="README-ZH.md">简体中文</a>
  </p>
</div>

## Install plugins

### From the ZenPie desktop app (Windows / macOS)

Open **Plugins → Marketplace** in [ZenPie](https://github.com/ZenAppDev/zenpie) to browse official plugins indexed in [`registry.json`](registry.json), review requested permissions and SHA-256 checksums, and install with one click. Manage enabled plugins, updates, and settings under **Plugins → Installed**.

### From the `zenpie` CLI or Docker server (`ghcr.io/zenappdev/zenpie`)

Use the `zenpie` CLI (locally or inside your Linux Docker container) to discover plugins, preview permission changes, confirm the SHA-256 checksum, and enable them:

```bash
zenpie plugins discover
zenpie plugins install provider-std
zenpie plugins install provider-std --sha256 <new_combined_sha256>
zenpie plugins enable provider-std
```

The first `install` call prints the requested permissions and `new_combined_sha256` without modifying disk. Re-run with `--sha256` to confirm and install. To test a local checkout during development, pass `--dev <plugin-dir>` instead of a plugin ID.

## Plugin catalog

Released packages are published to [GitHub Releases](https://github.com/ZenAppDev/zenpie-plugins/releases) and indexed in [`registry.json`](registry.json).

### Core components (`core/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`router-core`](core/router-core) | `router` | `eager` | `zenpie` | Manages multi-provider model routes, automatic failover, model aliases, smart routing, and remote-server fallback models. |
| [`protocol-bridge`](core/protocol-bridge) | `protocol` | `eager` | `zenpie` | Automatically converts requests and streaming replies across OpenAI Chat, OpenAI Responses, Anthropic Claude, and Google Gemini formats. |
| [`mcp-hub`](core/mcp-hub) | `mcp` | `eager` | `zenpie` | Connects remote HTTPS and local (loopback HTTP / stdio) MCP tool servers, aggregates `Slot::Tools` reflected plugins and federated peer tools, and controls tool access per AI tool. |
| [`skills-hub`](core/skills-hub) | `skills` | `lazy` | `zenpie-agent` | Browses, reviews, and manages reusable AI skill instructions (`SKILL.md`, with bundled [`skills-curated.json`](catalogs/skills-curated.json)), syncing them on demand to each AI coding tool. |

> [!NOTE]
> ZenPie's core app provides zero-dependency request proxying, encrypted API keys, host allowlists, safe config sync, and the local skills store out of the box. Advanced multi-provider routing (`router-core`), four-format conversion & same-protocol normalization (`protocol-bridge`), MCP aggregation (`mcp-hub`), and curated skills management (`skills-hub`) run as WebAssembly plugins and update independently through [`registry.json`](registry.json). Curated directories live in [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) and [`catalogs/skills-curated.json`](catalogs/skills-curated.json).

### Model providers (`providers/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`provider-std`](providers/std) | `provider` | `lazy` | `zenpie` | Connects official OpenAI, Anthropic, and Google Gemini API keys, plus any third-party or LAN service compatible with those three formats. |
| [`provider-copilot`](providers/copilot) | `provider` | `lazy` | `zenpie` | Uses your GitHub Copilot subscription via GitHub device-code sign-in, with automatic token refresh and live model list sync. |
| [`provider-codex`](providers/codex) | `provider` | `lazy` | `zenpie` | Uses your ChatGPT Plus/Pro/Team subscription via ChatGPT OAuth (device code or browser PKCE) over OpenAI Responses, with auto token refresh, live model catalog, and multi-window quota lookup. |
| [`provider-zenmux`](providers/zenmux) | `provider` | `lazy` | `zenpie` | Connects ZenMux Builder Plan subscriptions and Pay As You Go keys, syncing models, pricing, and account quota. |
| [`provider-minimax`](providers/minimax) | `provider` | `lazy` | `zenpie` | Connects MiniMax Global and China endpoints with pay-as-you-go API keys and Coding/Token Plan quota tracking. |
| [`provider-opendesign`](providers/opendesign) | `provider` | `lazy` | `zenpie` | Connects Open Design Cloud (Design Plan) via browser device-code login or API key, with balance and quota windows. |
| [`provider-glm`](providers/glm) | `provider` | `lazy` | `zenpie` | Connects Zhipu BigModel (China) and Z.ai (Global) Coding Plan and pay-as-you-go models via API key or browser sign-in. |
| [`provider-deepseek`](providers/deepseek) | `provider` | `lazy` | `zenpie` | Connects official DeepSeek models (`deepseek-chat` / `deepseek-reasoner`) over OpenAI Chat/Responses and Anthropic Messages/`count_tokens`, with live model listing and balance lookup. |
| [`provider-openrouter`](providers/openrouter) | `provider` | `lazy` | `zenpie` | Accesses hundreds of models with a single OpenRouter key (Chat, Responses, Anthropic, Embeddings, SystemOne), live pricing, `:free` filtering, and Credits/Key quota. |
| [`provider-ollama`](providers/ollama) | `provider` | `lazy` | `zenpie` | Connects self-hosted LAN Ollama servers or Ollama Cloud, auto-discovering installed models with optional authentication. |
| [`provider-mimo`](providers/mimo) | `provider` | `lazy` | `zenpie` | Connects Xiaomi MiMo (`Token Plan` CN/SGP/AMS and Pay As You Go) over OpenAI, Responses, and Anthropic (`count_tokens`) with quota and daily usage lookup. |
| [`provider-stepfun`](providers/stepfun) | `provider` | `lazy` | `zenpie` | Connects StepFun China and Global endpoints (`Step Plan` and Pay As You Go) over OpenAI and Anthropic, with quota windows and account balance lookup. |
| [`provider-kimi`](providers/kimi) | `provider` | `lazy` | `zenpie` | Connects Moonshot Kimi Coding Plan (OAuth device-code sign-in or API key) and Pay As You Go across China and Global endpoints over OpenAI and Anthropic, with multi-window quota and balance lookup. |
| [`provider-qwen`](providers/qwen) | `provider` | `lazy` | `zenpie` | Connects Alibaba Cloud Bailian / DashScope and Qwen Token Plan (5 channels) with OpenAI, Anthropic, Embeddings, Rerank, and SystemOne passthrough. |
| [`provider-volcengine`](providers/volcengine) | `provider` | `lazy` | `zenpie` | Connects Volcengine Ark (`Coding Plan`, `Agent Plan`, and Pay As You Go) over OpenAI, Responses (with native web search), and Anthropic. |
| [`provider-siliconflow`](providers/siliconflow) | `provider` | `lazy` | `zenpie` | Connects SiliconFlow China and Global endpoints over OpenAI Chat, Embeddings, and Rerank, with model catalog and balance lookup. |
| [`provider-xai`](providers/xai) | `provider` | `lazy` | `zenpie` | Connects official xAI Grok models over OpenAI Chat, Responses (with native web search metadata), Anthropic Messages, and Embeddings. |
| [`provider-vercel`](providers/vercel) | `provider` | `lazy` | `zenpie` | Connects Vercel AI Gateway over OpenAI Chat/Responses, Anthropic Messages, Embeddings, and Decisions (`/v1/systemone`), with Credits and Token Pass quota lookup. |
| [`provider-groq`](providers/groq) | `provider` | `lazy` | `zenpie` | Connects Groq LPU fast inference over OpenAI Chat Completions and Responses with live model catalog sync. |
| [`provider-mistral`](providers/mistral) | `provider` | `lazy` | `zenpie` | Connects official Mistral AI models over OpenAI Chat, Responses, and Embeddings with live model catalog sync. |

### AI tool integrations (`agents/`)

Official AI tool plugins never edit your files directly: they read existing settings and generate a change preview so ZenPie can show every diff, create an automatic backup, and apply only approved changes (either merging with your existing setup or taking over selected sections).

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`agent-claude`](agents/claude) | `agent` | `lazy` | `zenpie-agent` | Syncs models, MCP tools, skills, and `CLAUDE.md` rules for Claude Code with diff preview and automatic backup. |
| [`agent-codex`](agents/codex) | `agent` | `lazy` | `zenpie-agent` | Syncs models, MCP tools, skills, and `AGENTS.md` rules for OpenAI Codex CLI with diff preview and automatic backup. |
| [`agent-opencode`](agents/opencode) | `agent` | `lazy` | `zenpie-agent` | Syncs model lists, MCP tools, skills, and `AGENTS.md` rules for OpenCode with diff preview and automatic backup. |
| [`agent-pi`](agents/pi) | `agent` | `lazy` | `zenpie-agent` | Syncs models, native `mcp.json` tools, skills, and `AGENTS.md` rules for Pi with diff preview and automatic backup. |
| [`agent-omp`](agents/omp) | `agent` | `lazy` | `zenpie-agent` | Syncs YAML models (`models.yml`), `modelRoles` (`config.yml`), native `mcp.json` tools, skills, and `AGENTS.md` rules for Oh My Pi (`omp`) with diff preview and automatic backup. |
| [`agent-dsh`](agents/dsh) | `agent` | `lazy` | `zenpie-agent` | Syncs models, MCP tools, skills, and `AGENTS.md` rules for Dsh with diff preview and automatic backup. |
| [`agent-zed`](agents/zed) | `agent` | `lazy` | `zenpie-agent` | Syncs models, OS keychain credentials, MCP tools, skills, and rules for Zed Editor with diff preview and automatic backup. |

### Request processing, usage & monitoring, and utility tools (`middleware/`, `observers/`, `tools/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`middleware-redact`](middleware/redact) | `middleware` | `lazy` | `zenpie` | Automatically masks keys, emails, phone numbers, ID numbers, IPs, usernames, and custom terms before sending prompts, restores them in replies, and offers an interactive before/after diff dry-run preview. |
| [`observer-budget`](observers/budget) | `observer` | `lazy` | `zenpie` | Tracks local token usage and estimated spend by model and AI tool, with daily/monthly budget thresholds and optional webhook alerts. |
| [`observer-otel`](observers/otel) | `observer` | `lazy` | `zenpie` | Exports request traces, latency, and token metrics in batches to Grafana, Jaeger, Tempo, Langfuse, or any OTLP/HTTP collector. |
| [`tools-web-search`](tools/web-search) | `tools` | `lazy` | `zenpie` | Reflects `web_search` and `fetch` as standard MCP tools with multi-source failover, mix/dedup, domain filters, and declarative `ui-decl` KeyPool settings (`AnySearch`, `Tavily`, `Exa`, `Brave`, `SearXNG`). |
| [`tools-media-gen`](tools/media-gen) | `tools` | `lazy` | `zenpie` | Reflects `generate_image`, `generate_video`, and `generation_result` as standard MCP tools with 20s sync/async hybrid polling and zero duplicated keys (delegates via `Slot::Provider`). |
| [`tools-git-sync`](tools/git-sync) | `tools` | `lazy` | `zenpie` | Syncs ZenPie configs, rules, and optional E2EE secrets to a personal private GitHub repository over pure HTTPS REST API (`api.github.com`) with zero system `git` or MSYS2 dependency. |
| [`tools-model-catalog`](tools/model-catalog) | `tools` | `lazy` | `zenpie` | Streamingly syncs `models.dev/api.json` (ETag + TTL) and enriches provider models with context/output limits, modalities, pricing, release dates, and reasoning effort ladders (exposes zero `/mcp` tools). |

### Standalone local MCP servers (`servers/`)

Companion native pure-Rust MCP servers that run outside the `wasmi` sandbox and connect to ZenPie's `mcp-hub` via loopback HTTP or `stdio` with zero changes to `zenpie` core:

| Crate | Transport | Summary |
| --- | --- | --- |
| [`zenpie-browser`](servers/zenpie-browser) | Loopback HTTP (`/mcp`) & `stdio` (`zenpie-browser mcp`) | Drives the user's own signed-in Chromium browser tabs in isolated `"ZenPie"` tab groups via a bundled MV3 extension, with stealth CDP snapshots, human-like input, and pure-Rust MP4/GIF session recording. |

## How plugin slots work

ZenPie organizes plugins into two simple categories:

| Category | How it works | Slots | Where it appears |
| --- | --- | --- | --- |
| **Core components (`exclusive`)** | You can install multiple options, but **only one is active at a time**; switching swaps seamlessly. | `router`, `protocol`, `mcp`, `skills` | `router` and `protocol` are configured under **Routing**; `mcp` and `skills` each add a sidebar section once enabled. |
| **Extensions (`multi`)** | **Zero or more plugins** run side by side at the same time. | `provider`, `agent`, `middleware`, `observer`, `tools` | Grouped into **Providers**, **Routing**, **AI Tools**, **MCP Tools** (for reflected `tools`), and **Plugins → Installed** without cluttering the sidebar. |

Plugins are isolated from each other and from your system. Every cross-plugin action and network request goes through ZenPie after passing three transparent checks:

1. **Source provenance** — every plugin source points directly to a public GitHub repository.
2. **SHA-256 verification** — every `.zenpie-plugin` package and Wasm binary is locked to a deterministic checksum.
3. **Explicit permission review** — before activation (and whenever a new version requests extra access), ZenPie shows every permission declared in `plugin.toml` (`http_allow_hosts`, `allow_private_network`, `allow_local_http`, `mcp_stdio`, `use_slots`, `storage`, `agent_paths`, `probe_binaries`) for your approval.

## Development guide

### Pure-Rust Wasm runtime and zero-C rule

Write one pure-Rust crate against the `zenpie-plugin` SDK — no C/C++ toolchain required:

- **WebAssembly (`kind = "wasm"`, recommended default)** — compiles to `wasm32-unknown-unknown` (no WASI, no `wasm-bindgen`) and runs inside pure-Rust `wasmi` with memory caps, execution budgets, timeouts, and zero implicit I/O. One binary runs on Windows, macOS, and Linux Docker.
- **Declarative bundle (`kind = "declarative"`)** — static manifest, declarative UI schemas, templates, or assets without executable code.

Workspace plugins follow a strict zero-C rule: avoid crates requiring `cc`, `cmake`, or native C libraries (such as `openssl-sys`, `ring`, `aws-lc-sys`, `zstd-sys`, `libz-sys`, or `libsqlite3-sys`). HTTP calls, TLS, proxy routing, and encrypted key storage are handled by ZenPie through the host ABI.

### Build and verify locally

Install Rust via `rustup`. [`rust-toolchain.toml`](rust-toolchain.toml) pins Rust `1.100.1` with `rustfmt`, `clippy`, and `wasm32-unknown-unknown`.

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

`cargo xtask check` reuses `zenpie-host` directly and runs `cargo xtask lint-gate`, checking manifests, `wasmi` ABI exports, Wasm size budgets, `catalogs/mcp-curated.json` and `catalogs/skills-curated.json`, Rust quality gates (zero `mod.rs`, zero `#[allow(...)]`, zero `dead_code`, max 1100 lines/file), and SVG icons — identical to CI.

Scaffold a new plugin crate in seconds:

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
├── plugin.toml        # Static manifest (parsed with zero code execution)
├── Cargo.toml         # crate-type = ["cdylib", "rlib"], workspace dependencies & lints
├── src/lib.rs         # Pure-Rust logic + wasm32 exports + native unit tests
├── icon.svg           # Monochrome geometric icon (<= 32 KB, stroke="currentColor")
└── README.md          # Permissions, configuration, and security notes
```

For AI-assisted scaffolding, this repository includes the [`create-zenpie-plugin`](.agents/skills/create-zenpie-plugin/SKILL.md) skill with manifest, slot, and template references.

### Automated releases

`registry.json` is generated by CI and never hand-edited. Pushing a commit whose subject contains `[release]` to `main` (or triggering [`.github/workflows/release.yml`](.github/workflows/release.yml) manually) builds and packs all plugins, creates a `<id>-v<version>` GitHub Release for each unreleased version, regenerates `registry.json`, verifies every `download_url` against its SHA-256 digest, and syncs the updated index back to `main`.

</details>

### Find the code

| Area | Start here |
| --- | --- |
| Core components | [`core/router-core`](core/router-core) · [`core/protocol-bridge`](core/protocol-bridge) · [`core/mcp-hub`](core/mcp-hub) · [`core/skills-hub`](core/skills-hub) |
| Curated catalogs | [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) · [`catalogs/skills-curated.json`](catalogs/skills-curated.json) |
| Model providers | [`providers/std`](providers/std) · [`providers/copilot`](providers/copilot) · [`providers/codex`](providers/codex) · [`providers/zenmux`](providers/zenmux) · [`providers/minimax`](providers/minimax) · [`providers/opendesign`](providers/opendesign) · [`providers/glm`](providers/glm) · [`providers/deepseek`](providers/deepseek) · [`providers/openrouter`](providers/openrouter) · [`providers/ollama`](providers/ollama) · [`providers/mimo`](providers/mimo) · [`providers/stepfun`](providers/stepfun) · [`providers/kimi`](providers/kimi) · [`providers/qwen`](providers/qwen) · [`providers/volcengine`](providers/volcengine) · [`providers/siliconflow`](providers/siliconflow) · [`providers/xai`](providers/xai) · [`providers/vercel`](providers/vercel) · [`providers/groq`](providers/groq) · [`providers/mistral`](providers/mistral) |
| AI tool integrations | [`agents/claude`](agents/claude) · [`agents/codex`](agents/codex) · [`agents/opencode`](agents/opencode) · [`agents/pi`](agents/pi) · [`agents/omp`](agents/omp) · [`agents/dsh`](agents/dsh) · [`agents/zed`](agents/zed) |
| Request processing, usage & tools | [`middleware/redact`](middleware/redact) · [`observers/budget`](observers/budget) · [`observers/otel`](observers/otel) · [`tools/web-search`](tools/web-search) · [`tools/media-gen`](tools/media-gen) · [`tools/git-sync`](tools/git-sync) · [`tools/model-catalog`](tools/model-catalog) |
| Standalone local MCP servers | [`servers/zenpie-browser`](servers/zenpie-browser) |
| Shared kit, test harness, tooling & CI | [`kit`](kit) · [`test-support`](test-support) · [`xtask`](xtask) · [`registry.json`](registry.json) · [`validate.yml`](.github/workflows/validate.yml) · [`release.yml`](.github/workflows/release.yml) |

## Publish a plugin

### Submit a PR to `ZenAppDev/zenpie-plugins`

1. Run `cargo xtask new <slot> <name>` (or add your plugin under `core/`, `providers/`, `agents/`, `middleware/`, `observers/`, or `tools/` with `plugin.toml`, `icon.svg`, and `README.md`) and register the crate in root [`Cargo.toml`](Cargo.toml).
2. Set or bump `version` in `plugin.toml`; do not hand-edit `registry.json`.
3. Open a pull request. [`.github/workflows/validate.yml`](.github/workflows/validate.yml) runs formatting, clippy, the Rust lint gate, unit and `wasmi` tests, Wasm builds, manifest/ABI checks, Wasm size budgets, deterministic packing, and registry verification.

### Publish from a standalone GitHub repository

You do not need approval in this repository to distribute a ZenPie plugin. Publish a public GitHub repository with `registry.json` and `.zenpie-plugin` release assets (pack any plugin directory with `zenpie plugins pack <dir>`), then add your source in ZenPie Desktop or the CLI:

```bash
zenpie plugins sources add my-plugins https://github.com/<owner>/<repo>
zenpie plugins discover --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins --sha256 <new_combined_sha256>
zenpie plugins enable <plugin-id>
```

## License

[MIT](LICENSE)
