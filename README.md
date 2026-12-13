<div align="center">
  <h1>ZenPie Plugins</h1>
  <p><strong>Official and community plugin catalog for ZenPie</strong></p>
  <p>Plugins for routing, model providers, AI tools, request processing, and usage tracking.<br>
  ZenPie does not include specific model providers or AI tool adapters. Install a plugin only after you check the permissions it asks for.</p>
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

Open **Plugins → Marketplace** in [ZenPie](https://github.com/ZenAppDev/zenpie) to browse the official plugins listed in [`registry.json`](registry.json). Check the permissions and SHA-256 checksum, then install. Manage enabled plugins, updates, and settings under **Plugins → Installed**.

### From the `zenpie` CLI or Docker server (`ghcr.io/zenappdev/zenpie`)

Use the `zenpie` CLI to browse plugins, check the permissions they request, confirm the SHA-256 checksum, and enable them:

```bash
zenpie plugins discover
zenpie plugins install provider-openai
zenpie plugins install provider-openai --sha256 <new_combined_sha256>
zenpie plugins enable provider-openai
```

The first `install` command only prints the requested permissions and `new_combined_sha256`. It does not write to disk. Run it again with `--sha256` to install. During development, pass `--dev <plugin-dir>` instead of a plugin ID to test a local folder.

## Plugin catalog

Published plugin packages are on [GitHub Releases](https://github.com/ZenAppDev/zenpie-plugins/releases) and listed in [`registry.json`](registry.json).

### Core components (`core/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`router-core`](core/router-core) | `router` | `eager` | `zenpie` | Lets you choose which provider and model handles each request, and switch automatically when one fails. |
| [`protocol-bridge`](core/protocol-bridge) | `protocol` | `eager` | `zenpie` | Converts requests and streamed replies between the four formats OpenAI Chat, OpenAI Responses, Anthropic, and Gemini. |
| [`mcp-hub`](core/mcp-hub) | `mcp` | `eager` | `zenpie` | Connects MCP tool servers and lets you decide which AI tools can use each server. |
| [`skills-hub`](core/skills-hub) | `skills` | `lazy` | `zenpie-agent` | Lets you review and manage reusable skill instructions, then send them to your AI tools. |

> [!NOTE]
> ZenPie itself provides basic request proxying, encrypted API keys, host allowlists, config sync, and a local skills store. Routing, format conversion, MCP aggregation, and skills management are separate plugins that can be updated on their own. The curated lists are in [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) and [`catalogs/skills-curated.json`](catalogs/skills-curated.json).

### Model providers (`providers/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`provider-openai`](providers/openai) | `provider` | `lazy` | `zenpie` | Lets you use official OpenAI models for chat, embeddings, images, and video. |
| [`provider-anthropic`](providers/anthropic) | `provider` | `lazy` | `zenpie` | Lets you use official Anthropic Claude models with your Anthropic API key. |
| [`provider-gemini`](providers/gemini) | `provider` | `lazy` | `zenpie` | Lets you use official Google Gemini models for chat, embeddings, images, and video. |
| [`provider-custom`](providers/custom) | `provider` | `lazy` | `zenpie` | Lets you connect any third-party relay or local server using OpenAI, Anthropic, or Gemini formats (replaces `provider-std`). |
| [`provider-copilot`](providers/copilot) | `provider` | `lazy` | `zenpie` | Lets you use your GitHub Copilot subscription after signing in with a device code. |
| [`provider-codex`](providers/codex) | `provider` | `lazy` | `zenpie` | Lets you use your ChatGPT subscription, with token refresh and quota lookup. |
| [`provider-zenmux`](providers/zenmux) | `provider` | `lazy` | `zenpie` | Lets you use ZenMux plans or pay-as-you-go keys, and check models, prices, and quota. |
| [`provider-minimax`](providers/minimax) | `provider` | `lazy` | `zenpie` | Lets you use MiniMax API keys and check Coding and Token Plan quota. |
| [`provider-opendesign`](providers/opendesign) | `provider` | `lazy` | `zenpie` | Lets you use Open Design Cloud with a browser sign-in or an API key. |
| [`provider-glm`](providers/glm) | `provider` | `lazy` | `zenpie` | Lets you use Zhipu BigModel and Z.ai models with an API key or browser sign-in. |
| [`provider-deepseek`](providers/deepseek) | `provider` | `lazy` | `zenpie` | Lets you use official DeepSeek models and check your account balance. |
| [`provider-openrouter`](providers/openrouter) | `provider` | `lazy` | `zenpie` | Lets you use many models from different providers with one OpenRouter key. |
| [`provider-ollama`](providers/ollama) | `provider` | `lazy` | `zenpie` | Lets you use a local Ollama server or Ollama Cloud, and finds installed models automatically. |
| [`provider-mimo`](providers/mimo) | `provider` | `lazy` | `zenpie` | Lets you use Xiaomi MiMo plans and check quota and daily usage. |
| [`provider-stepfun`](providers/stepfun) | `provider` | `lazy` | `zenpie` | Lets you use StepFun models and check quota windows and your balance. |
| [`provider-kimi`](providers/kimi) | `provider` | `lazy` | `zenpie` | Lets you use Kimi Coding Plan or pay-as-you-go keys in China and globally. |
| [`provider-qwen`](providers/qwen) | `provider` | `lazy` | `zenpie` | Lets you use Alibaba Cloud Bailian and Qwen Token Plan models. |
| [`provider-volcengine`](providers/volcengine) | `provider` | `lazy` | `zenpie` | Lets you use Volcengine Ark Coding Plan, Agent Plan, or pay-as-you-go models. |
| [`provider-siliconflow`](providers/siliconflow) | `provider` | `lazy` | `zenpie` | Lets you use SiliconFlow models for chat, embeddings, and reranking, and check your balance. |
| [`provider-xai`](providers/xai) | `provider` | `lazy` | `zenpie` | Lets you use official xAI Grok models. |
| [`provider-vercel`](providers/vercel) | `provider` | `lazy` | `zenpie` | Lets you use Vercel AI Gateway models and check Credits and Token Pass balance. |
| [`provider-groq`](providers/groq) | `provider` | `lazy` | `zenpie` | Lets you use Groq fast inference models. |
| [`provider-mistral`](providers/mistral) | `provider` | `lazy` | `zenpie` | Lets you use official Mistral AI models. |

### AI tool integrations (`agents/`)

AI tool plugins do not edit your files directly. They read your current settings and prepare a change plan. ZenPie shows a preview of the changes, backs up the original files, and writes only after you confirm.

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`agent-claude`](agents/claude) | `agent` | `lazy` | `zenpie-agent` | Syncs models, MCP tools, skills, and `CLAUDE.md` rules to Claude Code, with a preview and backup first. |
| [`agent-codex`](agents/codex) | `agent` | `lazy` | `zenpie-agent` | Syncs models, MCP tools, skills, and `AGENTS.md` rules to Codex CLI, with a preview and backup first. |
| [`agent-opencode`](agents/opencode) | `agent` | `lazy` | `zenpie-agent` | Syncs models, MCP tools, skills, and `AGENTS.md` rules to OpenCode, with a preview and backup first. |
| [`agent-pi`](agents/pi) | `agent` | `lazy` | `zenpie-agent` | Syncs models, native `mcp.json` tools, skills, and `AGENTS.md` rules to Pi, with a preview and backup first. |
| [`agent-omp`](agents/omp) | `agent` | `lazy` | `zenpie-agent` | Syncs models, native `mcp.json` tools, skills, and `AGENTS.md` rules to Oh My Pi, with a preview and backup first. |
| [`agent-dsh`](agents/dsh) | `agent` | `lazy` | `zenpie-agent` | Syncs models, MCP tools, skills, and `AGENTS.md` rules to Dsh, with a preview and backup first. |
| [`agent-zed`](agents/zed) | `agent` | `lazy` | `zenpie-agent` | Syncs models, MCP tools, skills, and rules to Zed, with a preview and backup first. |

### Request processing, usage, and utility tools (`middleware/`, `observers/`, `tools/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`middleware-redact`](middleware/redact) | `middleware` | `lazy` | `zenpie` | Hides keys, emails, phone numbers, and other private details before a request is sent, then restores them in the reply. |
| [`observer-budget`](observers/budget) | `observer` | `lazy` | `zenpie` | Shows token use and estimated cost, and warns you when a daily or monthly budget is reached. |
| [`observer-otel`](observers/otel) | `observer` | `lazy` | `zenpie` | Sends request timing and token use to a tracing service such as Grafana, Jaeger, or Langfuse. |
| [`tools-web-search`](tools/web-search) | `tools` | `lazy` | `zenpie` | Lets AI tools search the web and fetch pages through several search services. |
| [`tools-media-gen`](tools/media-gen) | `tools` | `lazy` | `zenpie` | Lets AI tools generate images and videos using provider keys you already added. |
| [`tools-git-sync`](tools/git-sync) | `tools` | `lazy` | `zenpie` | Backs up your ZenPie settings to a private GitHub repository over HTTPS, without a local git install. |
| [`tools-model-catalog`](tools/model-catalog) | `tools` | `lazy` | `zenpie` | Refreshes model limits, prices, and release dates so provider models stay up to date. |

### Standalone local MCP servers (`servers/`)

These are native Rust programs. They run outside the `wasmi` sandbox and connect to ZenPie's `mcp-hub` over loopback HTTP or stdio. They do not change the `zenpie` program.

| Crate | Transport | Summary |
| --- | --- | --- |
| [`zenpie-browser`](servers/zenpie-browser) | Loopback HTTP (`/mcp`) & `stdio` (`zenpie-browser mcp`) | Lets an AI tool use your signed-in Chromium tabs in separate ZenPie tab groups, over loopback HTTP or stdio. |

## How plugin slots work

ZenPie divides plugins into two categories:

| Category | How it works | Slots | Where it appears |
| --- | --- | --- | --- |
| **Core components (`exclusive`)** | You can install several options, but only one is active at a time. When you switch, the new one takes over. | `router`, `protocol`, `mcp`, `skills` | `router` and `protocol` are set under **Routing**; `mcp` and `skills` each add a sidebar section once enabled. |
| **Extensions (`multi`)** | Zero or more plugins can run at the same time. | `provider`, `agent`, `middleware`, `observer`, `tools` | Grouped under **Providers** (`provider`), **AI Tools** (`agent`), and the sidebar sections 「实用工具」 (utilities, `tools`), 「请求处理」 (request processing, `middleware`), and 「用量统计」 (usage tracking, `observer`). All of them are also listed under **Plugins → Installed**. |

Plugins are separated from each other and from your system. A plugin can only make cross-plugin calls or network requests through ZenPie, after you approve the permissions in its `plugin.toml`.

## Development guide

### How plugins run

Write one Rust crate against the `zenpie-plugin` SDK. You do not need a C or C++ compiler.

- **WebAssembly (`kind = "wasm"`, used by every plugin in this repo)** — The crate compiles to `wasm32-unknown-unknown`, without WASI or `wasm-bindgen`, and runs in `wasmi` with memory limits, execution budgets, and timeouts. The same file runs on Windows, macOS, and Linux Docker.
- **Declarative bundle (`kind = "declarative"`)** — A static manifest, UI schemas, templates, or assets, with no executable code.

Do not add crates that need `cc`, `cmake`, or native C libraries, such as `openssl-sys`, `ring`, `aws-lc-sys`, `zstd-sys`, `libz-sys`, or `libsqlite3-sys`. ZenPie handles HTTP, TLS, proxy routing, and encrypted key storage for plugins through the host interface.

### Build and verify locally

Install Rust through `rustup`. [`rust-toolchain.toml`](rust-toolchain.toml) pins Rust `1.100.1` with `rustfmt`, `clippy`, and `wasm32-unknown-unknown`.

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

`cargo xtask check` uses the code in `zenpie-host` in the main repository and runs `cargo xtask lint-gate`. It checks manifests, `wasmi` ABI exports, Wasm size budgets, [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) and [`catalogs/skills-curated.json`](catalogs/skills-curated.json), Rust rules (no `mod.rs`, no `#[allow(...)]`, no `dead_code`, at most 1100 lines per file), and SVG icons. CI runs the same checks.

Scaffold a new plugin crate:

```bash
cargo xtask new provider provider-example
# Supported slots: provider, agent, middleware, observer, tools
```

## Publish a plugin

### Submit a PR to `ZenAppDev/zenpie-plugins`

1. Run `cargo xtask new <slot> <plugin-id>`, or add your plugin under `core/`, `providers/`, `agents/`, `middleware/`, `observers/`, or `tools/` with `plugin.toml`, `icon.svg`, and `README.md`. Register the crate in [`Cargo.toml`](Cargo.toml).
2. Set or increase `version` in `plugin.toml`. Do not edit [`registry.json`](registry.json) by hand.
3. Open a pull request. [`.github/workflows/validate.yml`](.github/workflows/validate.yml) runs formatting, clippy, the Rust lint gate, unit and `wasmi` tests, Wasm builds, manifest and ABI checks, Wasm size budgets, deterministic packing, and registry verification.

### Publish from a standalone GitHub repository

You do not need approval from this repository to distribute a plugin. Publish a public GitHub repository with `registry.json` and `.zenpie-plugin` release files. Pack a plugin directory with `zenpie plugins pack <dir>`, then add your source in ZenPie Desktop or the CLI:

```bash
zenpie plugins sources add my-plugins https://github.com/<owner>/<repo>
zenpie plugins discover --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins --sha256 <new_combined_sha256>
zenpie plugins enable <plugin-id>
```

## License

[MIT](LICENSE)
