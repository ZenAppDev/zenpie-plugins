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

Open **Plugins → Marketplace** in [ZenPie](https://github.com/ZenAppDev/zenpie) to browse the official plugins served from the v2 split registry at [`https://zenappdev.github.io/zenpie-plugins/index.json`](https://zenappdev.github.io/zenpie-plugins/index.json) (hosted on the `registry` branch via GitHub Pages). Check the permissions and SHA-256 checksum, then install. Manage enabled plugins, updates, and settings under **Plugins → Installed**.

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

Published plugin packages are on [GitHub Releases](https://github.com/ZenAppDev/zenpie-plugins/releases) (batch tags `r<N>`) and indexed at [`https://zenappdev.github.io/zenpie-plugins/index.json`](https://zenappdev.github.io/zenpie-plugins/index.json). Thin config-only providers and agents share the Core Wasm runtimes in [`runtimes/`](runtimes) and store plugin-specific metadata in `assets/spec.json`.

### Core components (`core/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`router-core`](core/router-core) | `router` | `eager` | `zenpie` | Lets you choose which provider and model handles each request, and switch automatically when one fails. |
| [`protocol-bridge`](core/protocol-bridge) | `protocol` | `eager` | `zenpie` | Converts requests and streamed replies between the four formats OpenAI Chat, OpenAI Responses, Anthropic, and Gemini. |
| [`mcp-hub`](core/mcp-hub) | `mcp` | `eager` | `zenpie` | Connects MCP tool servers and lets you decide which AI tools can use each server. |
| [`skills-hub`](core/skills-hub) | `skills` | `lazy` | `zenpie-agent` | Lets you review and manage reusable skill instructions, then send them to your AI tools. |

> [!NOTE]
> ZenPie itself provides basic request proxying, encrypted API keys, host allowlists, and a local skills store. Routing, format conversion, MCP aggregation, skills management, and Git config sync (`tools-git-sync`) are separate plugins that can be updated on their own. The curated lists are in [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) and [`catalogs/skills-curated.json`](catalogs/skills-curated.json).

### Model providers (`providers/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`provider-openai`](providers/openai) | `provider` | `lazy` | `zenpie` | Lets you use official OpenAI models for chat, embeddings, images, and video. |
| [`provider-anthropic`](providers/anthropic) | `provider` | `lazy` | `zenpie` | Lets you use official Anthropic Claude models with your Anthropic API key. |
| [`provider-gemini`](providers/gemini) | `provider` | `lazy` | `zenpie` | Lets you use official Google Gemini models for chat, embeddings, images, and video. |
| [`provider-custom`](providers/custom) | `provider` | `lazy` | `zenpie` | Lets you connect any third-party relay or local server using OpenAI, Anthropic, or Gemini formats (replaces `provider-std`). |
| [`provider-copilot`](providers/copilot) | `provider` | `lazy` | `zenpie` | Lets you use your GitHub Copilot subscription after signing in with a device code. |
| [`provider-codex`](providers/codex) | `provider` | `lazy` | `zenpie` | Lets you use your ChatGPT subscription, with token refresh and quota lookup. |
| [`provider-zenmux`](providers/zenmux) | `provider` | `lazy` | `zenpie` | Lets you use ZenMux Builder Plan or pay-as-you-go keys for chat, images, and video, with model prices and quota lookup. |
| [`provider-minimax`](providers/minimax) | `provider` | `lazy` | `zenpie` | Lets you use MiniMax CN/Global API keys for chat, images, video, embeddings, and rerank, and check Coding/Token Plan quota. |
| [`provider-opendesign`](providers/opendesign) | `provider` | `lazy` | `zenpie` | Lets you use Open Design Cloud with browser device-code sign-in or an API key for chat, passthrough, and media, plus Design Plan quota. |
| [`provider-glm`](providers/glm) | `provider` | `lazy` | `zenpie` | Lets you use Zhipu BigModel and Z.ai Coding Plan or pay-as-you-go models with an API key or browser sign-in, plus quota lookup. |
| [`provider-deepseek`](providers/deepseek) | `provider` | `lazy` | `zenpie` | Lets you use official DeepSeek models and check your account balance. |
| [`provider-opencode`](providers/opencode) | `provider` | `lazy` | `zenpie` | Lets you use OpenCode Go subscription or pay-as-you-go (Zen) models with an API key or device-code OAuth, and check Go usage limits. |
| [`provider-openrouter`](providers/openrouter) | `provider` | `lazy` | `zenpie` | Lets you use many models from different providers with one OpenRouter key. |
| [`provider-ollama`](providers/ollama) | `provider` | `lazy` | `zenpie` | Lets you use a local Ollama server or Ollama Cloud, finds installed models automatically, and supports Chat, Responses, and Embeddings. |
| [`provider-mimo`](providers/mimo) | `provider` | `lazy` | `zenpie` | Lets you use Xiaomi MiMo plans and check quota and daily usage. |
| [`provider-stepfun`](providers/stepfun) | `provider` | `lazy` | `zenpie` | Lets you use StepFun models and check quota windows and your balance. |
| [`provider-kimi`](providers/kimi) | `provider` | `lazy` | `zenpie` | Lets you use Kimi Coding Plan (device-code OAuth or API key) or pay-as-you-go keys in China and globally, with quota lookup. |
| [`provider-qwen`](providers/qwen) | `provider` | `lazy` | `zenpie` | Lets you use Alibaba Cloud Bailian and Qwen Token Plan models for chat, passthrough, and Wanxiang/Qwen-Image image and video generation. |
| [`provider-volcengine`](providers/volcengine) | `provider` | `lazy` | `zenpie` | Lets you use Volcengine Ark Coding Plan, Agent Plan, or pay-as-you-go models for chat, Seedream images, and Seedance video. |
| [`provider-siliconflow`](providers/siliconflow) | `provider` | `lazy` | `zenpie` | Lets you use SiliconFlow models for chat, embeddings, and reranking, and check your balance. |
| [`provider-xai`](providers/xai) | `provider` | `lazy` | `zenpie` | Lets you use official xAI Grok models for chat, embeddings, and Grok Imagine image and video generation. |
| [`provider-vercel`](providers/vercel) | `provider` | `lazy` | `zenpie` | Lets you use Vercel AI Gateway models and check Credits and Token Pass balance. |
| [`provider-groq`](providers/groq) | `provider` | `lazy` | `zenpie` | Lets you use Groq fast inference models. |
| [`provider-mistral`](providers/mistral) | `provider` | `lazy` | `zenpie` | Lets you use official Mistral AI models. |
| [`provider-kiro`](providers/kiro) | `provider` | `lazy` | `zenpie` | Lets you use AWS Kiro (Builder ID device code, Kiro Desktop OAuth, or API key), translating AWS EventStream to Anthropic Messages with quota lookup. |
| [`provider-baidu`](providers/baidu) | `provider` | `lazy` | `zenpie` | Lets you use Baidu Qianfan Personal/Enterprise Token Plans and v2 pay-as-you-go endpoints over OpenAI, Responses, and Anthropic formats. |
| [`provider-tencent`](providers/tencent) | `provider` | `lazy` | `zenpie` | Lets you use Tencent Cloud TokenHub China/Global Token Plans and pay-as-you-go models over OpenAI, Responses, and Anthropic formats. |
| [`provider-together`](providers/together) | `provider` | `lazy` | `zenpie` | Lets you use Together AI hosted models for chat, embeddings, and reranking. |
| [`provider-fireworks`](providers/fireworks) | `provider` | `lazy` | `zenpie` | Lets you use Fireworks AI pay-as-you-go inference and Fireworks Nexus (`auto` router over Chat, Responses, and Anthropic formats). |
| [`provider-nvidia`](providers/nvidia) | `provider` | `lazy` | `zenpie` | Lets you use NVIDIA NIM hosted models for chat and embeddings. |
| [`provider-modelscope`](providers/modelscope) | `provider` | `lazy` | `zenpie` | Lets you use ModelScope API-Inference models for chat, Responses, and embeddings. |
| [`provider-aihubmix`](providers/aihubmix) | `provider` | `lazy` | `zenpie` | Lets you use AIHubMix aggregated models over OpenAI Chat, Anthropic Messages, and embeddings. |
| [`provider-302ai`](providers/302ai) | `provider` | `lazy` | `zenpie` | Lets you use 302.AI aggregated models over OpenAI Chat, Anthropic Messages, embeddings, and reranking. |
| [`provider-voyage`](providers/voyage) | `provider` | `lazy` | `zenpie` | Lets you use Voyage AI dedicated embeddings and rerank models. |
| [`provider-nebius`](providers/nebius) | `provider` | `lazy` | `zenpie` | Lets you use Nebius Token Factory models for chat and embeddings. |
| [`provider-azure`](providers/azure) | `provider` | `lazy` | `zenpie` | Lets you connect your own Azure OpenAI / AI Foundry resource over `/openai/v1` with `api-key` auth and deployment discovery. |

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
| [`agent-zed`](agents/zed) | `agent` | `lazy` | `zenpie-agent` | Syncs models, desktop keychain credentials, MCP tools, prompt templates, and rules to Zed Editor, with a preview and backup first. |
| [`agent-gemini-cli`](agents/gemini-cli) | `agent` | `lazy` | `zenpie-agent` | Syncs gateway settings, MCP tools, skills, and `GEMINI.md` rules to Gemini CLI, with a preview and backup first. |
| [`agent-agy`](agents/agy) | `agent` | `lazy` | `zenpie-agent` | Syncs global MCP tools (`mcp_config.json`), `GEMINI.md` rules, and native skills to Antigravity CLI (`agy`), with a preview and backup first (model routing is not supported). |
| [`agent-cursor`](agents/cursor) | `agent` | `lazy` | `zenpie-agent` | Syncs MCP tools, skills, and `zenpie.mdc` rules to Cursor, with a preview and backup first. |
| [`agent-cline`](agents/cline) | `agent` | `lazy` | `zenpie-agent` | Syncs provider settings, MCP tools, skills, and rules to Cline, with a preview and backup first. |
| [`agent-roo`](agents/roo) | `agent` | `lazy` | `zenpie-agent` | Syncs provider settings, MCP tools, skills, and rules to Roo Code, with a preview and backup first. |
| [`agent-goose`](agents/goose) | `agent` | `lazy` | `zenpie-agent` | Syncs custom provider config, MCP tools, skills, and `AGENTS.md` / `.goosehints` rules to Goose, with a preview and backup first. |
| [`agent-aider`](agents/aider) | `agent` | `lazy` | `zenpie-agent` | Syncs `.aider.conf.yml` gateway settings and `CONVENTIONS.md` rules to Aider, with a preview and backup first. |
| [`agent-copilot-cli`](agents/copilot-cli) | `agent` | `lazy` | `zenpie-agent` | Syncs config, MCP tools, skills, and `copilot-instructions.md` rules to GitHub Copilot CLI, with a preview and backup first. |
| [`agent-crush`](agents/crush) | `agent` | `lazy` | `zenpie-agent` | Syncs `crush.json` provider/MCP settings, skills, and `CRUSH.md` rules to Crush, with a preview and backup first. |
| [`agent-qwen-cli`](agents/qwen-cli) | `agent` | `lazy` | `zenpie-agent` | Syncs settings, MCP tools, skills, and `QWEN.md` rules to Qwen Code CLI, with a preview and backup first. |
| [`agent-kimi-cli`](agents/kimi-cli) | `agent` | `lazy` | `zenpie-agent` | Syncs `config.toml` provider/MCP settings, skills, and `AGENTS.md` rules to Kimi CLI, with a preview and backup first. |
| [`agent-freehand`](agents/freehand) | `agent` | `lazy` | `zenpie-agent` | Syncs OpenAI Responses gateway config, saved connection list, API key, MCP tools, skills, and `AGENTS.md` rules to Microsoft Freehand, with a preview and backup first. |
| [`agent-trae`](agents/trae) | `agent` | `lazy` | `zenpie-agent` | Syncs MCP tools, skills, and rules to Trae, with a preview and backup first. |
| [`agent-kiro-crew`](agents/kiro-crew) | `agent` | `lazy` | `zenpie-agent` | Syncs Kiro / Kiro Crew config, MCP tools, skills, and steering rules, with a preview and backup first. |

### Request processing, usage, and utility tools (`middleware/`, `observers/`, `tools/`)

| Plugin ID | Slot | Activation | Runtime | Summary |
| --- | --- | --- | --- | --- |
| [`middleware-redact`](middleware/redact) | `middleware` | `lazy` | `zenpie` | Hides keys, emails, phone numbers, and other private details before a request is sent, then restores them in the reply. |
| [`observer-budget`](observers/budget) | `observer` | `lazy` | `zenpie` | Shows token use and estimated cost, and warns you when a daily or monthly budget is reached. |
| [`observer-usage`](observers/usage) | `observer` | `lazy` | `zenpie` | Records request usage, token/cost totals, and per-request context breakdowns (system prompt, tools, skills, memory, files, and chat) for the Usage view and Flow Canvas. |
| [`observer-otel`](observers/otel) | `observer` | `lazy` | `zenpie` | Sends request timing and token use to a tracing service such as Grafana, Jaeger, or Langfuse. |
| [`tools-web-search`](tools/web-search) | `tools` | `lazy` | `zenpie` | Lets AI tools search the web and fetch pages through several search services. |
| [`tools-browser`](tools/browser) | `tools` | `lazy` | `zenpie` | Lets authorized agents use separate background tabs in a paired Chrome or Microsoft Edge browser, read snapshots, take screenshots, and record actions. Requires the local bridge and browser extension. |
| [`tools-sessions`](tools/sessions) | `tools` | `lazy` | `zenpie` | Search conversations across projects in authorized clients including Codex, Claude Code, Cursor, OpenCode and Kimi CLI. Includes context, optional tool names and paged reading. Start the Node.js helper from Local assistants or a terminal. |
| [`tools-media-gen`](tools/media-gen) | `tools` | `lazy` | `zenpie` | Lets AI tools generate images and videos using provider keys you already added. |
| [`tools-git-sync`](tools/git-sync) | `tools` | `lazy` | `zenpie` | Backs up your ZenPie settings to a private GitHub repository over HTTPS, without a local git install. |
| [`tools-model-catalog`](tools/model-catalog) | `tools` | `lazy` | `zenpie` | Refreshes model limits, prices, and release dates so provider models stay up to date. |

### Companion local MCP server

`zenpie-browser` lives in its own repository: [ZenAppDev/zenpie-browser](https://github.com/ZenAppDev/zenpie-browser).

## How plugin slots work

ZenPie divides plugins into two categories:

| Category | How it works | Slots | Where it appears |
| --- | --- | --- | --- |
| **Core components (`exclusive`)** | You can install several options, but only one is active at a time. When you switch, the new one takes over. | `router`, `protocol`, `mcp`, `skills` | `router` is set under **Routing** and `protocol` under **Service & Keys → Quick Start**; `mcp` and `skills` appear under **Tools & Skills** in the sidebar once enabled. |
| **Extensions (`multi`)** | Zero or more plugins can run at the same time. | `provider`, `agent`, `middleware`, `observer`, `tools` | Managed under **Providers** (`provider`), **AI Tools** (`agent`), **Service & Keys → Middleware & Observers** (`middleware`, `observer`), **Usage & Quota** (`observer`), and **MCPs** / **Settings** (`tools`), plus **Plugins → Installed** (they do not add top-level sidebar items). |

Plugins are separated from each other and from your system. A plugin can only make cross-plugin calls or network requests through ZenPie, after you approve the permissions in its `plugin.toml`.

## Development guide

### How plugins run

Write one Rust crate against the `zenpie-plugin` SDK. You do not need a C or C++ compiler.

- **WebAssembly (`kind = "wasm"`, used by every plugin in this repo)** — The crate compiles to `wasm32-unknown-unknown`, without WASI or `wasm-bindgen`, and runs in `wasmi` with memory limits, execution budgets, and timeouts. The same file runs on Windows, macOS, and Linux Docker.
- **Declarative bundle (`kind = "declarative"`)** — A static manifest, UI schemas, templates, or assets, with no executable code.

Do not add crates that need `cc`, `cmake`, or native C libraries, such as `openssl-sys`, `ring`, `aws-lc-sys`, `zstd-sys`, `libz-sys`, or `libsqlite3-sys`. ZenPie handles HTTP, TLS, proxy routing, and encrypted key storage for plugins through the host interface.

### Build and verify locally

Install Rust `stable` through `rustup` with `rustfmt`, `clippy`, and the `wasm32-unknown-unknown` target.

```bash
git clone https://github.com/ZenAppDev/zenpie-plugins.git
cd zenpie-plugins
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask build
cargo xtask check
cargo xtask pack --out dist
cargo xtask verify-registry --registry <registry-dir>
```

`cargo xtask check` uses the code in `zenpie-host` in the main repository and runs `cargo xtask lint-gate`. It checks manifests, `wasmi` ABI exports, Wasm size budgets, [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) and [`catalogs/skills-curated.json`](catalogs/skills-curated.json), Rust rules (no `mod.rs`, no `#[allow(...)]`, no `dead_code`, at most 1100 lines per file), and SVG icons. CI runs the same checks.

Scaffold a new plugin crate:

```bash
cargo xtask new provider provider-example --declarative
cargo xtask new provider provider-example
# Supported slots: provider, agent, middleware, observer, tools
```

## Publish a plugin

### Submit a PR to `ZenAppDev/zenpie-plugins`

1. Run `cargo xtask new <slot> <plugin-id>`, or add your plugin under `core/`, `providers/`, `agents/`, `middleware/`, `observers/`, or `tools/` with `plugin.toml`, `icon.svg`, and `README.md`. Register the crate in [`Cargo.toml`](Cargo.toml).
2. Set or increase `version` in `plugin.toml`. Do not edit the `registry` branch by hand.
3. Open a pull request. [`.github/workflows/validate.yml`](.github/workflows/validate.yml) runs formatting, clippy, the Rust lint gate, unit and `wasmi` tests, Wasm builds, manifest and ABI checks, Wasm size budgets, deterministic packing, and v2 registry verification.
4. When a maintainer merges the PR to `main` (or triggers the release workflow manually), [`.github/workflows/release.yml`](.github/workflows/release.yml) builds only unpublished plugin versions, uploads them in a single batch Release `r<N>`, and updates the `registry` branch (served via GitHub Pages).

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
