<div align="center">
  <h1>ZenPie Plugins</h1>
  <p><strong>ZenPie 官方与社区插件仓库</strong></p>
  <p>路由、模型供应商、AI 工具、请求处理与用量统计插件。<br>
  ZenPie 主程序没有写死任何模型供应商或 AI 工具适配。安装前请先核对插件申请的权限。</p>
  <p>
    <a href="https://github.com/ZenAppDev/zenpie-plugins/releases"><img alt="插件发布" src="https://img.shields.io/badge/%E6%8F%92%E4%BB%B6%E5%8F%91%E5%B8%83-2563EB?style=for-the-badge"></a>
    <br><sub>Windows · macOS · Docker (Linux) · 纯 Rust Wasm (wasmi) · SHA-256 校验</sub>
  </p>
  <p>
    <a href="#安装插件">安装插件</a> ·
    <a href="#插件目录">插件目录</a> ·
    <a href="#插件分类机制">分类机制</a> ·
    <a href="#开发指引">开发指引</a> ·
    <a href="#发布插件">发布插件</a> ·
    <a href="https://zenappdev.com/">官网</a> ·
    <a href="https://github.com/ZenAppDev/zenpie">ZenPie 主仓</a> ·
    <a href="README.md">English</a>
  </p>
</div>

## 安装插件

### 通过 ZenPie 桌面应用安装（Windows / macOS）

打开 [ZenPie](https://github.com/ZenAppDev/zenpie)，进入「插件管理 → 插件市场」，浏览由 `registry` 分支和 GitHub Pages 提供的 v2 分片索引 [`https://zenappdev.github.io/zenpie-plugins/index.json`](https://zenappdev.github.io/zenpie-plugins/index.json)。核对权限和 SHA-256 校验码后即可安装。在「插件管理 → 已安装」中启停、更新和修改设置。

### 通过 `zenpie` 命令行或 Docker 服务器安装（`ghcr.io/zenappdev/zenpie`）

在本机终端或 Linux Docker 容器中，用 `zenpie` 命令行浏览插件、查看申请的权限、确认 SHA-256 校验码并启用：

```bash
zenpie plugins discover
zenpie plugins install provider-openai
zenpie plugins install provider-openai --sha256 <new_combined_sha256>
zenpie plugins enable provider-openai
```

第一次运行 `install` 只会显示插件申请的权限和 `new_combined_sha256`，不会写入磁盘。带上 `--sha256` 再次运行才会安装。开发调试时，用 `--dev <插件目录>` 加插件目录代替插件 ID，从本地目录安装测试。

## 插件目录

已发布的插件包在 [GitHub Releases](https://github.com/ZenAppDev/zenpie-plugins/releases)（批次标签 `r<N>`），索引位于 [`https://zenappdev.github.io/zenpie-plugins/index.json`](https://zenappdev.github.io/zenpie-plugins/index.json)。纯配置型供应商与 AI 工具插件复用 [`runtimes/`](runtimes) 下的共享 Core Wasm 运行时，各插件目录保留 `assets/spec.json`。

### 核心组件（`core/`）

| 插件 ID | 分类 | 启动方式 | 运行位置 | 说明 |
| --- | --- | --- | --- | --- |
| [`router-core`](core/router-core) | `router` | `eager` | `zenpie` | 决定每个请求由哪个供应商和模型处理，一个供应商失败时自动换下一个。 |
| [`protocol-bridge`](core/protocol-bridge) | `protocol` | `eager` | `zenpie` | 在 OpenAI Chat、OpenAI Responses、Anthropic 与 Gemini 四种格式之间转换请求和流式回复。 |
| [`mcp-hub`](core/mcp-hub) | `mcp` | `eager` | `zenpie` | 连接 MCP 工具服务，并决定哪些 AI 工具可以使用每个服务。 |
| [`skills-hub`](core/skills-hub) | `skills` | `lazy` | `zenpie-agent` | 审阅和管理可复用的技能说明，再把它们同步给你的 AI 工具。 |

> [!NOTE]
> ZenPie 主程序自带基础请求代理、加密密钥存储、域名白名单和本地技能库。路由、格式转换、MCP 聚合、技能管理与 Git 配置同步（`tools-git-sync`）都是独立插件，可以单独更新。精选列表在 [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) 和 [`catalogs/skills-curated.json`](catalogs/skills-curated.json) 中。

### 模型供应商（`providers/`）

| 插件 ID | 分类 | 启动方式 | 运行位置 | 说明 |
| --- | --- | --- | --- | --- |
| [`provider-openai`](providers/openai) | `provider` | `lazy` | `zenpie` | 使用 OpenAI 官方的对话、向量、生图和视频模型。 |
| [`provider-anthropic`](providers/anthropic) | `provider` | `lazy` | `zenpie` | 用 Anthropic API 密钥使用官方 Claude 模型。 |
| [`provider-gemini`](providers/gemini) | `provider` | `lazy` | `zenpie` | 使用 Google Gemini 官方的对话、向量、生图和视频模型。 |
| [`provider-custom`](providers/custom) | `provider` | `lazy` | `zenpie` | 用 OpenAI、Anthropic 或 Gemini 格式连接任意第三方中转或局域网服务（替代 `provider-std`）。 |
| [`provider-copilot`](providers/copilot) | `provider` | `lazy` | `zenpie` | 用设备码登录后，使用你的 GitHub Copilot 订阅。 |
| [`provider-codex`](providers/codex) | `provider` | `lazy` | `zenpie` | 使用你的 ChatGPT 订阅，并自动刷新登录状态、查询额度。 |
| [`provider-zenmux`](providers/zenmux) | `provider` | `lazy` | `zenpie` | 使用 ZenMux Builder Plan 订阅或按量付费密钥，支持对话、生图与生视频，并同步模型、价格与额度。 |
| [`provider-minimax`](providers/minimax) | `provider` | `lazy` | `zenpie` | 使用 MiniMax 国内/国际站 API 密钥，支持对话、生图、生视频、向量与重排，并查看 Coding / Token Plan 额度。 |
| [`provider-opendesign`](providers/opendesign) | `provider` | `lazy` | `zenpie` | 用浏览器设备码登录或 API 密钥使用 Open Design Cloud，支持对话、透传、媒体生成及 Design Plan 额度查询。 |
| [`provider-glm`](providers/glm) | `provider` | `lazy` | `zenpie` | 用 API 密钥或浏览器登录使用智谱 BigModel 与 Z.ai Coding Plan / 按量付费模型，并查看额度与余额。 |
| [`provider-deepseek`](providers/deepseek) | `provider` | `lazy` | `zenpie` | 使用 DeepSeek 官方模型，并查看账户余额。 |
| [`provider-opencode`](providers/opencode) | `provider` | `lazy` | `zenpie` | 使用 OpenCode Go 订阅或按量付费（Zen）模型，支持 API 密钥或设备码 OAuth 登录，并查看 Go 额度。 |
| [`provider-openrouter`](providers/openrouter) | `provider` | `lazy` | `zenpie` | 用一个 OpenRouter 密钥使用多家供应商的模型。 |
| [`provider-ollama`](providers/ollama) | `provider` | `lazy` | `zenpie` | 使用本机 Ollama 服务或 Ollama Cloud，自动发现已安装模型，支持 Chat、Responses 与 Embeddings。 |
| [`provider-mimo`](providers/mimo) | `provider` | `lazy` | `zenpie` | 使用小米 MiMo 套餐，并查看额度和每日用量。 |
| [`provider-stepfun`](providers/stepfun) | `provider` | `lazy` | `zenpie` | 使用阶跃星辰模型，并查看额度窗口和账户余额。 |
| [`provider-kimi`](providers/kimi) | `provider` | `lazy` | `zenpie` | 在国内和国际站使用 Kimi Coding Plan（设备码 OAuth 或 API 密钥）或按量付费密钥，支持额度与余额查询。 |
| [`provider-qwen`](providers/qwen) | `provider` | `lazy` | `zenpie` | 使用阿里云百炼与 Qwen Token Plan 模型，支持对话、透传以及通义万相/Qwen-Image 生图与生视频。 |
| [`provider-volcengine`](providers/volcengine) | `provider` | `lazy` | `zenpie` | 使用火山引擎方舟 Coding Plan、Agent Plan 或按量付费模型，支持对话、Seedream 生图与 Seedance 生视频。 |
| [`provider-siliconflow`](providers/siliconflow) | `provider` | `lazy` | `zenpie` | 使用硅基流动的对话、向量和重排模型，并查看余额。 |
| [`provider-xai`](providers/xai) | `provider` | `lazy` | `zenpie` | 使用 xAI 官方 Grok 模型，支持对话、向量以及 Grok Imagine 生图与生视频。 |
| [`provider-vercel`](providers/vercel) | `provider` | `lazy` | `zenpie` | 使用 Vercel AI Gateway 模型，并查看 Credits 与 Token Pass 余额。 |
| [`provider-groq`](providers/groq) | `provider` | `lazy` | `zenpie` | 使用 Groq 的快速推理模型。 |
| [`provider-mistral`](providers/mistral) | `provider` | `lazy` | `zenpie` | 使用 Mistral AI 官方模型。 |
| [`provider-kiro`](providers/kiro) | `provider` | `lazy` | `zenpie` | 通过 AWS Builder ID 设备码、Kiro 桌面 OAuth 或 API Key 使用 Kiro 模型，内置 AWS EventStream 转 Anthropic 协议与额度查询。 |
| [`provider-baidu`](providers/baidu) | `provider` | `lazy` | `zenpie` | 使用百度千帆个人/企业 Token Plan 与 v2 按量付费端点，支持 OpenAI、Responses 与 Anthropic 格式。 |
| [`provider-tencent`](providers/tencent) | `provider` | `lazy` | `zenpie` | 使用腾讯云 TokenHub 国内/国际 Token Plan 与按量付费模型，支持 OpenAI、Responses 与 Anthropic 格式。 |
| [`provider-together`](providers/together) | `provider` | `lazy` | `zenpie` | 使用 Together AI 托管的对话、向量嵌入与重排模型。 |
| [`provider-fireworks`](providers/fireworks) | `provider` | `lazy` | `zenpie` | 使用 Fireworks AI 按量付费与 Fireworks Nexus（支持 Chat、Responses、Anthropic 及 `auto` 路由）。 |
| [`provider-nvidia`](providers/nvidia) | `provider` | `lazy` | `zenpie` | 使用 NVIDIA NIM 托管的对话与向量嵌入模型。 |
| [`provider-modelscope`](providers/modelscope) | `provider` | `lazy` | `zenpie` | 使用魔搭 ModelScope API-Inference 对话、Responses 与向量模型。 |
| [`provider-aihubmix`](providers/aihubmix) | `provider` | `lazy` | `zenpie` | 使用 AIHubMix 多模型聚合网关（OpenAI Chat、Anthropic Messages 与 Embeddings）。 |
| [`provider-302ai`](providers/302ai) | `provider` | `lazy` | `zenpie` | 使用 302.AI 多模型聚合网关（OpenAI Chat、Anthropic Messages、Embeddings 与 Rerank）。 |
| [`provider-voyage`](providers/voyage) | `provider` | `lazy` | `zenpie` | 使用 Voyage AI 专用向量嵌入（Embeddings）与文档重排（Rerank）模型。 |
| [`provider-nebius`](providers/nebius) | `provider` | `lazy` | `zenpie` | 使用 Nebius Token Factory 对话与向量嵌入模型。 |
| [`provider-azure`](providers/azure) | `provider` | `lazy` | `zenpie` | 接入你自己的 Azure OpenAI / AI Foundry 资源（`/openai/v1`、`api-key` 鉴权与部署自动发现）。 |

### AI 工具接入（`agents/`）

AI 工具插件不会直接改你的文件。它们读取你现在的设置，准备变更方案。ZenPie 先展示改动预览，自动备份原文件，你确认后才写入。

| 插件 ID | 分类 | 启动方式 | 运行位置 | 说明 |
| --- | --- | --- | --- | --- |
| [`agent-claude`](agents/claude) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把模型、MCP 工具、技能和 `CLAUDE.md` 规则同步给 Claude Code。 |
| [`agent-codex`](agents/codex) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把模型、MCP 工具、技能和 `AGENTS.md` 规则同步给 Codex CLI。 |
| [`agent-opencode`](agents/opencode) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把模型、MCP 工具、技能和 `AGENTS.md` 规则同步给 OpenCode。 |
| [`agent-pi`](agents/pi) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把模型、原生 `mcp.json` 工具、技能和 `AGENTS.md` 规则同步给 Pi。 |
| [`agent-omp`](agents/omp) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把模型、原生 `mcp.json` 工具、技能和 `AGENTS.md` 规则同步给 Oh My Pi。 |
| [`agent-dsh`](agents/dsh) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把模型、MCP 工具、技能和 `AGENTS.md` 规则同步给 Dsh。 |
| [`agent-zed`](agents/zed) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把模型、系统钥匙串密钥、MCP 工具、Prompt 模板和规则同步给 Zed Editor。 |
| [`agent-gemini-cli`](agents/gemini-cli) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把网关设置、MCP 工具、技能和 `GEMINI.md` 规则同步给 Gemini CLI。 |
| [`agent-agy`](agents/agy) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把全局 MCP 工具（`mcp_config.json`）、`GEMINI.md` 规则和原生技能目录同步给 Antigravity CLI（`agy`），不支持模型接入。 |
| [`agent-cursor`](agents/cursor) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把 MCP 工具、技能和 `zenpie.mdc` 规则同步给 Cursor。 |
| [`agent-cline`](agents/cline) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把供应商配置、MCP 工具、技能和规则同步给 Cline。 |
| [`agent-roo`](agents/roo) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把供应商配置、MCP 工具、技能和规则同步给 Roo Code。 |
| [`agent-goose`](agents/goose) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把自定义供应商配置、MCP 工具、技能与 `AGENTS.md`/`.goosehints` 规则同步给 Goose。 |
| [`agent-aider`](agents/aider) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把 `.aider.conf.yml` 网关配置和 `CONVENTIONS.md` 规则同步给 Aider。 |
| [`agent-copilot-cli`](agents/copilot-cli) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把配置、MCP 工具、技能和 `copilot-instructions.md` 规则同步给 GitHub Copilot CLI。 |
| [`agent-crush`](agents/crush) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把 `crush.json` 配置、技能和 `CRUSH.md` 规则同步给 Crush。 |
| [`agent-qwen-cli`](agents/qwen-cli) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把配置、MCP 工具、技能和 `QWEN.md` 规则同步给 Qwen Code CLI。 |
| [`agent-kimi-cli`](agents/kimi-cli) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把 `config.toml` 配置、技能和 `AGENTS.md` 规则同步给 Kimi CLI。 |
| [`agent-freehand`](agents/freehand) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把 OpenAI Responses 网关配置、连接列表、API 密钥、MCP 工具、技能和 `AGENTS.md` 规则同步给 Microsoft Freehand。 |
| [`agent-trae`](agents/trae) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把 MCP 工具、技能和规则同步给 Trae。 |
| [`agent-kiro-crew`](agents/kiro-crew) | `agent` | `lazy` | `zenpie-agent` | 先预览并备份，再把 Kiro / Kiro Crew 配置、MCP 工具、技能与 steering 规则同步到位。 |

### 请求处理、用量统计与实用工具（`middleware/`、`observers/`、`tools/`）

| 插件 ID | 分类 | 启动方式 | 运行位置 | 说明 |
| --- | --- | --- | --- | --- |
| [`middleware-redact`](middleware/redact) | `middleware` | `lazy` | `zenpie` | 发送请求前隐藏密钥、邮箱、手机号等隐私内容，回复时再还原。 |
| [`observer-budget`](observers/budget) | `observer` | `lazy` | `zenpie` | 显示 Token 用量和预估花费，达到每日或每月预算时提醒你。 |
| [`observer-usage`](observers/usage) | `observer` | `lazy` | `zenpie` | 记录请求历史、Token 与费用汇总，以及单次请求的上下文占比明细（系统提示词、各工具、技能、记忆与文件），与用量页和实时流转图联动。 |
| [`observer-otel`](observers/otel) | `observer` | `lazy` | `zenpie` | 把请求耗时和 Token 用量发给 Grafana、Jaeger 或 Langfuse 等追踪服务。 |
| [`tools-web-search`](tools/web-search) | `tools` | `lazy` | `zenpie` | 让 AI 工具通过多个搜索服务联网搜索和读取网页。 |
| [`tools-browser`](tools/browser) | `tools` | `lazy` | `zenpie` | 让获授权的 Agent 在配对的 Chrome 或 Microsoft Edge 中操作独立后台标签，读取快照、截图和录制操作。需本机桥接程序和浏览器扩展。 |
| [`tools-sessions`](tools/sessions) | `tools` | `lazy` | `zenpie` | 跨项目检索 Codex、Claude Code、Cursor、OpenCode 和 Kimi CLI 本机会话，支持前后文、可选的工具名称和分页读取。在终端启动 Node.js 只读助手，用 `--sources` 选择来源。 |
| [`tools-media-gen`](tools/media-gen) | `tools` | `lazy` | `zenpie` | 用你已添加的供应商密钥，让 AI 工具生成图片和视频。 |
| [`tools-git-sync`](tools/git-sync) | `tools` | `lazy` | `zenpie` | 通过 HTTPS 把 ZenPie 设置备份到私有 GitHub 仓库，不需要本机装 git。 |
| [`tools-model-catalog`](tools/model-catalog) | `tools` | `lazy` | `zenpie` | 刷新模型的上下文上限、价格和发布日期，让供应商模型信息保持最新。 |

### 独立本机 MCP 服务

`zenpie-browser` 已拆分为独立仓库：[ZenAppDev/zenpie-browser](https://github.com/ZenAppDev/zenpie-browser)。

## 插件分类机制

ZenPie 把插件分成两类：

| 类型 | 运行方式 | 对应分类 | 桌面端入口 |
| --- | --- | --- | --- |
| **核心组件（`exclusive`）** | 可以安装多个选项，但同时只启用 1 个。切换时，新的一个接管。 | `router`、`protocol`、`mcp`、`skills` | `router` 在「路由与转发」中设置，`protocol` 在「服务与密钥 → 快速接入代码」中设置；`mcp` 与 `skills` 启用后展示在左侧栏「工具与技能」分组下。 |
| **扩展插件（`multi`）** | 同一时间可以运行 0 个或多个插件。 | `provider`、`agent`、`middleware`、`observer`、`tools` | 分别归入「模型供应商」（`provider`）、「AI 工具」（`agent`）、「服务与密钥 → 中间件与观察器」（`middleware`、`observer`）、「用量与额度」（`observer`）、「MCPs」/「设置」（`tools`）以及「插件管理 → 已安装」的对应分类下（均不新增一级侧栏项）。 |

插件彼此隔离，也和你的系统隔离。插件进行跨插件调用或网络请求时，只能经 ZenPie 转发，并先由你确认 `plugin.toml` 里声明的权限。

## 开发指引

### 插件如何运行

用 `zenpie-plugin` SDK 写一个 Rust crate，不需要 C 或 C++ 编译器。

- WebAssembly（`kind = "wasm"`，本仓所有插件都用这个）— 编译为 `wasm32-unknown-unknown`，不使用 WASI 或 `wasm-bindgen`。在 `wasmi` 中运行时有内存上限、执行配额和超时限制。同一份文件可以在 Windows、macOS 和 Linux Docker 上运行。
- 声明式包（`kind = "declarative"`）— 只有静态清单、界面结构、模板或静态资源，没有可执行代码。

不要引入需要 `cc`、`cmake` 或原生 C 库的 crate，例如 `openssl-sys`、`ring`、`aws-lc-sys`、`zstd-sys`、`libz-sys`、`libsqlite3-sys`。插件的 HTTP 请求、TLS、代理路由和加密密钥存储由 ZenPie 通过宿主接口完成。

### 本地构建与校验

通过 `rustup` 安装 Rust `stable` 工具链，并包含 `rustfmt`、`clippy` 和 `wasm32-unknown-unknown` 目标。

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

`cargo xtask check` 直接用主仓 `zenpie-host` 的校验代码，并运行 `cargo xtask lint-gate`。它检查清单、`wasmi` 接口、Wasm 体积、[`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) 和 [`catalogs/skills-curated.json`](catalogs/skills-curated.json)、没有 `mod.rs` 等 Rust 规则（每个文件最多 1100 行）和 SVG 图标。CI 运行相同的检查。

新建插件：

```bash
cargo xtask new provider provider-example --declarative
cargo xtask new provider provider-example
# 支持分类：provider、agent、middleware、observer、tools
```

## 发布插件

### 向 ZenAppDev/zenpie-plugins 提交 PR

1. 运行 `cargo xtask new <slot> <plugin-id>`，或把插件放进 `core/`、`providers/`、`agents/`、`middleware/`、`observers/` 或 `tools/`，包含 `plugin.toml`、`icon.svg` 和 `README.md`。在根 [`Cargo.toml`](Cargo.toml) 注册这个 crate。
2. 在 `plugin.toml` 里设置或调高 `version`。不要手工修改 `registry` 分支。
3. 提交 Pull Request。[`.github/workflows/validate.yml`](.github/workflows/validate.yml) 会运行格式检查、Clippy、Rust 检查、测试、Wasm 编译、清单与接口校验、Wasm 体积预算、打包和 v2 注册表校验。
4. 维护者将 PR 合并到 `main`（或手动触发发布工作流）后，[`.github/workflows/release.yml`](.github/workflows/release.yml) 会仅编译未发布版本，打包上传至单个批次 Release `r<N>`，并更新 `registry` 分支（经 GitHub Pages 分发）。

### 通过独立 GitHub 仓库分发

分发插件不需要本仓库批准。把 `registry.json` 和 `.zenpie-plugin` 发布文件放进公开的 GitHub 仓库。用 `zenpie plugins pack <dir>` 打包插件目录，再在桌面端或命令行添加插件源：

```bash
zenpie plugins sources add my-plugins https://github.com/<owner>/<repo>
zenpie plugins discover --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins --sha256 <new_combined_sha256>
zenpie plugins enable <plugin-id>
```

## 许可证

[MIT](LICENSE)
