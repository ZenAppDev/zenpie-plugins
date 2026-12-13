<div align="center">
  <h1>ZenPie Plugins</h1>
  <p><strong>ZenPie 官方与社区插件仓库</strong></p>
  <p>涵盖核心组件、模型供应商、AI 工具接入、请求处理与用量统计的纯 Rust Wasm 插件集合。<br>
  ZenPie 主程序不写死任何具体模型商或 AI 工具，需要什么装什么，启用前逐项核对权限。</p>
  <p>
    <a href="https://github.com/ZenAppDev/zenpie-plugins/releases"><img alt="插件发布" src="https://img.shields.io/badge/%E6%8F%92%E4%BB%B6%E5%8F%91%E5%B8%83-2563EB?style=for-the-badge"></a>
    <br><sub>Windows · macOS · Docker (Linux) · 纯 Rust Wasm (wasmi) · SHA-256 校验</sub>
  </p>
  <p>
    <a href="#安装插件">安装插件</a> ·
    <a href="#插件目录">插件目录</a> ·
    <a href="#插件分类与安全机制">分类与安全</a> ·
    <a href="#开发指引">开发指引</a> ·
    <a href="#发布插件">发布插件</a> ·
    <a href="https://zenappdev.com/">官网</a> ·
    <a href="https://github.com/ZenAppDev/zenpie">ZenPie 主仓</a> ·
    <a href="README.md">English</a>
  </p>
</div>

## 安装插件

### 通过 ZenPie 桌面应用安装（Windows / macOS）

打开 [ZenPie](https://github.com/ZenAppDev/zenpie)，进入「插件管理 → 插件市场」浏览由 [`registry.json`](registry.json) 索引的官方插件，确认所需权限与 SHA-256 校验码后即可一键安装；在「插件管理 → 已安装」中统一启停、更新和修改设置。

### 通过 `zenpie` 命令行或 Docker 服务器安装（`ghcr.io/zenappdev/zenpie`）

在本机终端或 Linux Docker 容器中，使用 `zenpie` 命令行浏览插件、查看权限清单、确认校验码并启用：

```bash
zenpie plugins discover
zenpie plugins install provider-std
zenpie plugins install provider-std --sha256 <new_combined_sha256>
zenpie plugins enable provider-std
```

首次运行 `install` 只会展示插件申请的权限和 `new_combined_sha256`，不会写入磁盘；带上 `--sha256` 再次执行才会确认安装。本地开发调试时，可用 `--dev <插件目录>` 替代插件 ID 直接从本地目录安装。

## 插件目录

已发布的插件包托管在 [GitHub Releases](https://github.com/ZenAppDev/zenpie-plugins/releases)，并由 [`registry.json`](registry.json) 统一索引。

### 核心组件（`core/`）

| 插件 ID | 分类 | 启动方式 | 运行位置 | 说明 |
| --- | --- | --- | --- | --- |
| [`router-core`](core/router-core) | `router` | `eager` | `zenpie` | 管理多供应商模型路线、故障自动切换、模型别名、智能选路与远程服务器备用模型。 |
| [`protocol-bridge`](core/protocol-bridge) | `protocol` | `eager` | `zenpie` | 在 OpenAI Chat、OpenAI Responses、Anthropic Claude 与 Google Gemini 四种接口格式之间自动互转（支持流式输出）。 |
| [`mcp-hub`](core/mcp-hub) | `mcp` | `eager` | `zenpie` | 连接远程与本机（回环 HTTP / stdio）MCP 工具服务、聚合 `Slot::Tools` 插件反射工具与联邦对等节点，并按 AI 工具三维矩阵分配可用权限。 |
| [`skills-hub`](core/skills-hub) | `skills` | `lazy` | `zenpie-agent` | 浏览、安全审阅并管理可复用的 AI 技能指令（`SKILL.md`，内置精选目录 [`skills-curated.json`](catalogs/skills-curated.json)），按需同步给各款 AI 编程工具。 |

> [!NOTE]
> ZenPie 主程序保留开箱即用的基础请求代理、加密密钥存储、域名白名单、配置安全同步与本地技能库等核心原语；多供应商智能选路（`router-core`）、四种接口格式互转与同协议规整（`protocol-bridge`）、MCP 聚合（`mcp-hub`）与技能商店（`skills-hub`）均以纯 Rust WebAssembly 插件交付，可随 [`registry.json`](registry.json) 独立热升级；精选 MCP 工具与技能目录分别维护在 [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) 和 [`catalogs/skills-curated.json`](catalogs/skills-curated.json)。

### 模型供应商（`providers/`）

| 插件 ID | 分类 | 启动方式 | 运行位置 | 说明 |
| --- | --- | --- | --- | --- |
| [`provider-std`](providers/std) | `provider` | `lazy` | `zenpie` | 接入 OpenAI、Anthropic、Google Gemini 官方密钥，以及任意兼容这三种格式的第三方或局域网模型接口。 |
| [`provider-copilot`](providers/copilot) | `provider` | `lazy` | `zenpie` | 通过 GitHub 设备码登录复用你的 GitHub Copilot 订阅模型，自动刷新登录令牌并同步可用模型列表。 |
| [`provider-codex`](providers/codex) | `provider` | `lazy` | `zenpie` | 通过 ChatGPT OAuth（设备码或浏览器 PKCE）复用你的 ChatGPT Plus / Pro / Team 订阅模型（OpenAI Responses），支持令牌自动刷新、动态模型目录与多窗口配额查询。 |
| [`provider-zenmux`](providers/zenmux) | `provider` | `lazy` | `zenpie` | 接入 ZenMux Builder Plan 订阅与按量付费（Pay As You Go），自动同步模型目录、价格与账户额度。 |
| [`provider-minimax`](providers/minimax) | `provider` | `lazy` | `zenpie` | 接入 MiniMax 国内站与国际站模型（支持按量 API 密钥与 Coding / Token Plan 套餐额度查询）。 |
| [`provider-opendesign`](providers/opendesign) | `provider` | `lazy` | `zenpie` | 接入 Open Design Cloud（Design Plan），支持网页设备码登录或 API 密钥，并显示套餐余额与窗口额度。 |
| [`provider-glm`](providers/glm) | `provider` | `lazy` | `zenpie` | 接入智谱 BigModel（国内）与 Z.ai（国际）的 Coding Plan 套餐及按量付费模型，支持 API 密钥与网页登录。 |
| [`provider-deepseek`](providers/deepseek) | `provider` | `lazy` | `zenpie` | 接入 DeepSeek 官方模型（`deepseek-chat` / `deepseek-reasoner`），支持 OpenAI Chat/Responses 与 Anthropic Messages/`count_tokens` 直通、实时模型列表与账户余额查询。 |
| [`provider-openrouter`](providers/openrouter) | `provider` | `lazy` | `zenpie` | 通过一个 OpenRouter 密钥调用数百家模型（Chat、Responses、Anthropic、Embeddings、SystemOne），自动同步实时价格、免费模型筛选与 Credits/Key 额度。 |
| [`provider-ollama`](providers/ollama) | `provider` | `lazy` | `zenpie` | 接入局域网自建 Ollama 服务或 Ollama Cloud 云端模型，自动发现已拉取模型并支持免密调用。 |
| [`provider-mimo`](providers/mimo) | `provider` | `lazy` | `zenpie` | 接入小米 MiMo（`Token Plan` CN/SGP/AMS 套餐与按量付费），支持 OpenAI、Responses 与 Anthropic（含 `count_tokens`），并提供额度与每日用量查询。 |
| [`provider-stepfun`](providers/stepfun) | `provider` | `lazy` | `zenpie` | 接入阶跃星辰 StepFun 国内与国际站（`Step Plan` 套餐与按量付费），支持 OpenAI 与 Anthropic 协议，提供配额窗口与账户余额查询。 |
| [`provider-kimi`](providers/kimi) | `provider` | `lazy` | `zenpie` | 接入 Moonshot Kimi 开放平台与 Kimi Coding Plan（国内与国际站，支持 OAuth 设备码登录与 API 密钥），支持 OpenAI 与 Anthropic 协议、多窗口配额与余额查询。 |
| [`provider-qwen`](providers/qwen) | `provider` | `lazy` | `zenpie` | 接入阿里云百炼 DashScope 与 Qwen Token Plan 五套渠道，支持 OpenAI、Anthropic、Embeddings、Rerank 与 SystemOne 透传。 |
| [`provider-volcengine`](providers/volcengine) | `provider` | `lazy` | `zenpie` | 接入火山引擎方舟 Volcengine Ark（`Coding Plan`、`Agent Plan` 与按量付费），支持 OpenAI、Responses（含原生搜索）与 Anthropic 协议。 |
| [`provider-siliconflow`](providers/siliconflow) | `provider` | `lazy` | `zenpie` | 接入硅基流动 SiliconFlow 国内与国际站，支持 OpenAI 对话、向量嵌入、文档重排、实时模型目录与余额查询。 |
| [`provider-xai`](providers/xai) | `provider` | `lazy` | `zenpie` | 接入 xAI Grok 官方模型，支持 OpenAI Chat/Responses（含原生联网搜索能力声明）、Anthropic Messages 与 Embeddings 直通。 |
| [`provider-vercel`](providers/vercel) | `provider` | `lazy` | `zenpie` | 接入 Vercel AI Gateway，支持 OpenAI Chat/Responses、Anthropic Messages、Embeddings 与 Decisions（`/v1/systemone`），以及 Credits 与 Token Pass 余额查询。 |
| [`provider-groq`](providers/groq) | `provider` | `lazy` | `zenpie` | 接入 Groq LPU 极速推理服务，支持 OpenAI Chat Completions、Responses 与实时模型目录拉取。 |
| [`provider-mistral`](providers/mistral) | `provider` | `lazy` | `zenpie` | 接入 Mistral AI 官方模型，支持 OpenAI Chat/Responses 与 Embeddings 零拷贝直通及实时模型目录拉取。 |

### AI 工具接入（`agents/`）

所有官方 AI 工具插件都不直接修改你的本地文件：插件只负责读取现状并生成变更方案，由 ZenPie 桌面端展示完整改动预览、自动备份原文件，再按你的确认写入（支持保留原有配置合并写入，或接管已勾选配置）。

| 插件 ID | 分类 | 启动方式 | 运行位置 | 说明 |
| --- | --- | --- | --- | --- |
| [`agent-claude`](agents/claude) | `agent` | `lazy` | `zenpie-agent` | 为 Claude Code 同步模型、MCP 工具、技能库与 `CLAUDE.md` 全局规则（写入前可预览变更并自动备份）。 |
| [`agent-codex`](agents/codex) | `agent` | `lazy` | `zenpie-agent` | 为 OpenAI Codex CLI 同步模型、MCP 工具、技能库与 `AGENTS.md` 规则（写入前可预览变更并自动备份）。 |
| [`agent-opencode`](agents/opencode) | `agent` | `lazy` | `zenpie-agent` | 为 OpenCode 同步模型列表、MCP 工具、技能库与 `AGENTS.md` 规则（写入前可预览变更并自动备份）。 |
| [`agent-pi`](agents/pi) | `agent` | `lazy` | `zenpie-agent` | 为 Pi 同步模型配置、原生 `mcp.json` 工具、技能库与 `AGENTS.md` 规则（写入前可预览变更并自动备份）。 |
| [`agent-omp`](agents/omp) | `agent` | `lazy` | `zenpie-agent` | 为 Oh My Pi (`omp`) 同步 YAML 模型配置（`models.yml`）、`modelRoles`（`config.yml`）、原生 `mcp.json` 工具、技能库与 `AGENTS.md` 规则（写入前可预览变更并自动备份）。 |
| [`agent-dsh`](agents/dsh) | `agent` | `lazy` | `zenpie-agent` | 为 Dsh 同步模型、MCP 工具、技能库与 `AGENTS.md` 规则（写入前可预览变更并自动备份）。 |
| [`agent-zed`](agents/zed) | `agent` | `lazy` | `zenpie-agent` | 为 Zed 编辑器同步模型、系统钥匙串密钥、MCP 工具、技能指令与规则文件（写入前可预览变更并自动备份）。 |

### 请求处理、用量统计与实用工具（`middleware/`、`observers/`、`tools/`）

| 插件 ID | 分类 | 启动方式 | 运行位置 | 说明 |
| --- | --- | --- | --- | --- |
| [`middleware-redact`](middleware/redact) | `middleware` | `lazy` | `zenpie` | 发送请求前自动将密钥、邮箱、手机号、身份证号、IP、用户名与自定义敏感词替换为占位符，在模型回复中自动还原，并支持本地脱敏前后对比试跑预览。 |
| [`observer-budget`](observers/budget) | `observer` | `lazy` | `zenpie` | 在本地按模型与 AI 工具统计 Token 用量和预估花费，支持设置每日/每月预算上限与 Webhook 提醒。 |
| [`observer-otel`](observers/otel) | `observer` | `lazy` | `zenpie` | 将模型调用耗时、Token 指标与链路追踪批量导出到 Grafana、Jaeger、Tempo 或 Langfuse 等 OTLP 服务。 |
| [`tools-web-search`](tools/web-search) | `tools` | `lazy` | `zenpie` | 通过 `Slot::Tools` 将 `web_search` 与 `fetch` 反射为标准 MCP 工具，支持多源回退、Mix 融合去重、域名过滤与声明式 `ui-decl` 密钥池（AnySearch / Tavily / Exa / Brave / SearXNG）。 |
| [`tools-media-gen`](tools/media-gen) | `tools` | `lazy` | `zenpie` | 通过 `Slot::Tools` 将 `generate_image`、`generate_video` 与 `generation_result` 反射为标准 MCP 工具，支持 20 秒同步/异步混合轮询并复用已有供应商密钥池。 |
| [`tools-git-sync`](tools/git-sync) | `tools` | `lazy` | `zenpie` | 通过纯 HTTPS GitHub REST API（`api.github.com`）将 ZenPie 配置、规则与可选端到端加密密钥同步到个人私有仓库，零系统 `git` 与 Windows MSYS2 依赖。 |
| [`tools-model-catalog`](tools/model-catalog) | `tools` | `lazy` | `zenpie` | 流式同步 `models.dev/api.json`（ETag + TTL），并结合离线家族矩阵为供应商模型补齐上下文/输出上限、模态、价格、发布日期与推理档位阶梯（不在 `/mcp` 暴露工具）。 |

### 独立本机 MCP 服务（`servers/`）

运行在 `wasmi` 沙箱之外、通过本机回环 HTTP 或 `stdio` 标准协议接入 ZenPie `mcp-hub` 的纯 Rust 配套原生 MCP 服务（对 `zenpie` 主程序零侵入）：

| Crate | 接入协议 | 说明 |
| --- | --- | --- |
| [`zenpie-browser`](servers/zenpie-browser) | 本机回环 HTTP（`/mcp`）与 `stdio`（`zenpie-browser mcp`） | 通过内置的 Chromium MV3 扩展在独立的 `"ZenPie"` 后台标签组中操作用户已登录的真实浏览器会话，支持无痕无障碍树快照、拟人化键鼠输入与纯 Rust MP4/GIF 操作录屏。 |

## 插件分类与安全机制

ZenPie 将插件分成两大类，简单明了：

| 类型 | 运行方式 | 对应分类 | 桌面端入口 |
| --- | --- | --- | --- |
| **核心组件（`exclusive`）** | 同类型可安装多个，但同时**只启用 1 个**，切换时平滑接管。 | `router`、`protocol`、`mcp`、`skills` | `router` 与 `protocol` 在「路由与转发」配置；`mcp` 与 `skills` 启用后在左侧栏显示独立入口。 |
| **扩展插件（`multi`）** | 同类型可同时启用 **0 个或多个**并行工作。 | `provider`、`agent`、`middleware`、`observer`、`tools` | 统一归类在「模型供应商」「路由与转发」「AI 工具」「MCP 工具」（反射型工具）与「插件管理 → 已安装」中，不让侧边栏变得杂乱。 |

插件彼此隔离，不能越权读写系统文件或直连网络。ZenPie 通过三道透明把关来保障安全：

1. **来源可追溯** — 每个插件源直接对应公开的 GitHub 仓库地址。
2. **SHA-256 校验** — 每个 `.zenpie-plugin` 安装包和 Wasm 文件都有确定性的校验码。
3. **权限透明确认** — 安装或升级前，ZenPie 会逐项列出 `plugin.toml` 中声明的权限（允许访问的域名、是否访问局域网或本机回环 HTTP、是否派生本机 stdio MCP 进程、本地存储、可读取的 AI 工具配置路径等）；无需新增权限的更新可直接完成，只要新增权限就必须弹窗确认。

## 开发指引

### 纯 Rust Wasm 运行时与零 C 依赖约束

只需面向 `zenpie-plugin` SDK 写一份纯 Rust 代码，无需安装 C/C++ 编译器：

- **WebAssembly（`kind = "wasm"`，推荐默认）** — 编译为 `wasm32-unknown-unknown`（无 WASI、无 `wasm-bindgen`），运行在纯 Rust 的 `wasmi` 沙箱中，带内存上限、执行配额与超时保护；同一份产物可直接跑在 Windows、macOS 和 Linux Docker 上。
- **纯声明包（`kind = "declarative"`）** — 仅含静态清单、界面配置描述、模板或静态资源，不含可执行代码。

工作区所有插件严格遵守**零 C 依赖规则**：不得引入依赖 `cc`、`cmake` 或原生 C 库的 crate（如 `openssl-sys`、`ring`、`aws-lc-sys`、`zstd-sys`、`libz-sys`、`libsqlite3-sys`）。网络请求、TLS、代理与加密密钥统一通过宿主接口完成。

### 本地构建与校验

通过 `rustup` 安装 Rust。[`rust-toolchain.toml`](rust-toolchain.toml) 已固定工具链 `1.100.1`，包含 `rustfmt`、`clippy` 与 `wasm32-unknown-unknown` 目标。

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

`cargo xtask check` 直接复用主仓 `zenpie-host` 的校验代码，并执行源码门禁（`cargo xtask lint-gate`）：覆盖清单校验、`wasmi` 接口检查、Wasm 产物体积预算、`catalogs/mcp-curated.json` 与 `catalogs/skills-curated.json` 校验、零 `mod.rs` / 零 `#[allow(...)]` / 零 `dead_code` / 单文件不超过 1100 行约束以及 SVG 图标检查，与 CI 完全一致。

一键脚手架新建插件：

```bash
cargo xtask new provider example
# 支持分类：provider、agent、middleware、observer、tools
```

<details>
<summary><strong>贡献者检查、本地联调主仓 SDK 与自动发布流程</strong></summary>

### 格式、静态检查与源码门禁

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo xtask lint-gate
```

### 联调本地 `zenpie` 主仓

在 `zenpie-plugin` 发布到 crates.io 之前，`Cargo.toml` 通过 git 依赖锁定 `ZenAppDev/zenpie`。如需对照同级目录 `../zenpie` 本地联调，请通过仓库外的 `--config` 文件同时覆写全部 6 个 SDK crate（详见 [`.agents/skills/create-zenpie-plugin/SKILL.md`](.agents/skills/create-zenpie-plugin/SKILL.md)）。

### 插件目录规范

```text
<category>/<name>/     # core/、providers/、agents/、middleware/、observers/ 或 tools/
├── plugin.toml        # 静态清单（解析时不执行代码）
├── Cargo.toml         # crate-type = ["cdylib", "rlib"]，依赖与 lints 统一走 workspace
├── src/lib.rs         # 纯 Rust 逻辑 + wasm32 导出包装 + 原生单测
├── icon.svg           # 单色几何图标（<= 32 KB，stroke="currentColor"）
└── README.md          # 权限说明、配置示例与安全提示
```

如需借助 AI 工具快速新建插件，仓库内置了 [`create-zenpie-plugin`](.agents/skills/create-zenpie-plugin/SKILL.md) 技能，附带清单、分类与模板参考。

### 自动发布流程

`registry.json` 由 CI 自动生成，切勿手工编辑。向 `main` 推送提交主题包含 `[release]` 的 commit（或手动触发 [`.github/workflows/release.yml`](.github/workflows/release.yml)）后，工作流会自动构建并打包所有插件，为尚未发布的版本创建 `<id>-v<version>` GitHub Release，重建 `registry.json`，逐一验证所有 `download_url` 可达且 SHA-256 一致，再将更新后的索引同步回 `main`。

</details>

### 代码入口

| 开发方向 | 代码入口 |
| --- | --- |
| 核心组件 | [`core/router-core`](core/router-core) · [`core/protocol-bridge`](core/protocol-bridge) · [`core/mcp-hub`](core/mcp-hub) · [`core/skills-hub`](core/skills-hub) |
| 精选目录 | [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) · [`catalogs/skills-curated.json`](catalogs/skills-curated.json) |
| 模型供应商 | [`providers/std`](providers/std) · [`providers/copilot`](providers/copilot) · [`providers/codex`](providers/codex) · [`providers/zenmux`](providers/zenmux) · [`providers/minimax`](providers/minimax) · [`providers/opendesign`](providers/opendesign) · [`providers/glm`](providers/glm) · [`providers/deepseek`](providers/deepseek) · [`providers/openrouter`](providers/openrouter) · [`providers/ollama`](providers/ollama) · [`providers/mimo`](providers/mimo) · [`providers/stepfun`](providers/stepfun) · [`providers/kimi`](providers/kimi) · [`providers/qwen`](providers/qwen) · [`providers/volcengine`](providers/volcengine) · [`providers/siliconflow`](providers/siliconflow) · [`providers/xai`](providers/xai) · [`providers/vercel`](providers/vercel) · [`providers/groq`](providers/groq) · [`providers/mistral`](providers/mistral) |
| AI 工具接入 | [`agents/claude`](agents/claude) · [`agents/codex`](agents/codex) · [`agents/opencode`](agents/opencode) · [`agents/pi`](agents/pi) · [`agents/omp`](agents/omp) · [`agents/dsh`](agents/dsh) · [`agents/zed`](agents/zed) |
| 请求处理、用量统计与工具 | [`middleware/redact`](middleware/redact) · [`observers/budget`](observers/budget) · [`observers/otel`](observers/otel) · [`tools/web-search`](tools/web-search) · [`tools/media-gen`](tools/media-gen) · [`tools/git-sync`](tools/git-sync) · [`tools/model-catalog`](tools/model-catalog) |
| 独立本机 MCP 服务 | [`servers/zenpie-browser`](servers/zenpie-browser) |
| 共享工具、测试夹具、构建脚本与 CI | [`kit`](kit) · [`test-support`](test-support) · [`xtask`](xtask) · [`registry.json`](registry.json) · [`validate.yml`](.github/workflows/validate.yml) · [`release.yml`](.github/workflows/release.yml) |

## 发布插件

### 向 `ZenAppDev/zenpie-plugins` 提交 PR

1. 运行 `cargo xtask new <slot> <name>`（或将插件放入对应分类目录 `core/`、`providers/`、`agents/`、`middleware/`、`observers/`、`tools/`，包含 `plugin.toml`、`icon.svg` 与 `README.md`），并在根 [`Cargo.toml`](Cargo.toml) 的 `[workspace] members` 中注册该 crate。
2. 在 `plugin.toml` 中设置或递增 `version`；不要手工修改 `registry.json`。
3. 提交 Pull Request。[`.github/workflows/validate.yml`](.github/workflows/validate.yml) 会自动运行格式检查、Clippy、Rust 源码门禁、单元与 `wasmi` 测试、Wasm 编译、清单与接口校验、Wasm 体积预算、确定性打包冒烟与 `registry.json` 校验。

### 通过独立 GitHub 仓库分发

发布 ZenPie 插件无需经过本仓库审核。你可以在自己的公开 GitHub 仓库托管 `registry.json` 与 `.zenpie-plugin` 发布包（单个插件目录可通过 `zenpie plugins pack <dir>` 打包），用户即可在 ZenPie 桌面端或命令行订阅你的插件源并安装：

```bash
zenpie plugins sources add my-plugins https://github.com/<owner>/<repo>
zenpie plugins discover --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins
zenpie plugins install <plugin-id> --source my-plugins --sha256 <new_combined_sha256>
zenpie plugins enable <plugin-id>
```

## 许可证

[MIT](LICENSE)
