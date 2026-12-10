<div align="center">
  <h1>ZenPie Plugins</h1>
  <p><strong>ZenPie 官方与社区插件仓库</strong></p>
  <p>面向模型供应商、Agent 适配器、中间件、观察者与独占中枢的纯 Rust Core Wasm 插件目录。<br>
  ZenPie 内核不内置任何具体供应商或 Agent 适配，按需安装并在启用前透明核对权限。</p>
  <p>
    <a href="https://github.com/ZenAppDev/zenpie-plugins/releases"><img alt="插件发布" src="https://img.shields.io/badge/%E6%8F%92%E4%BB%B6%E5%8F%91%E5%B8%83-2563EB?style=for-the-badge"></a>
    <br><sub>Core Wasm (wasmi) · 零 C 依赖纯 Rust · SHA-256 校验</sub>
  </p>
  <p>
    <a href="#安装插件">安装插件</a> ·
    <a href="#插件目录">插件目录</a> ·
    <a href="#槽位模型">槽位模型</a> ·
    <a href="#开发指引">开发指引</a> ·
    <a href="#发布插件">发布插件</a> ·
    <a href="https://zenappdev.com/">官网</a> ·
    <a href="https://github.com/ZenAppDev/zenpie">ZenPie 主仓</a> ·
    <a href="README.md">English</a>
  </p>
</div>

## 安装插件

### 通过 ZenPie 桌面端安装

在 [ZenPie](https://github.com/ZenAppDev/zenpie) 中打开「插件市场」浏览由 [`registry.json`](registry.json) 索引的官方插件，核对所需权限与 SHA-256 摘要后一键安装；在「已安装插件」中统一启停、升级并配置声明式设置。

### 通过 `zenpie` 命令行安装

使用独立网关 CLI 浏览插件、预览权限 Diff、确认联合 SHA-256 摘要并启用插件：

```bash
zenpie plugins discover
zenpie plugins install provider-std
zenpie plugins install provider-std --sha256 <new_combined_sha256>
zenpie plugins enable provider-std
```

首次执行 `install` 只会打印权限 Diff 与 `new_combined_sha256`，不会落盘；带上 `--sha256` 再次执行才会确认安装。本地开发调试时，可用 `--dev <插件目录>` 替代插件 ID 直接从工作目录安装。

## 插件目录

已发布的插件包托管在 [GitHub Releases](https://github.com/ZenAppDev/zenpie-plugins/releases)，并由 [`registry.json`](registry.json) 统一索引。

### 独占中枢（`core/`）

| 插件 ID | 槽位 | 激活方式 | 运行宿主 | 说明 |
| --- | --- | --- | --- | --- |
| [`router-core`](core/router-core) | `router` | `eager` | `zenpie` | 独占路由引擎，支持 `random`、`round_robin` 与 `failover` 调度、两级跨协议回退、对等节点候选、别名、动态决策路由、会话亲和与实时 `StatusView`。 |
| [`protocol-bridge`](core/protocol-bridge) | `protocol` | `eager` | `zenpie` | 官方独占 MxN 协议转换插件，支持 OpenAI Chat、OpenAI Responses、Anthropic 与 Gemini 互通（含非流式与流式 SSE）及 `StatusView`。 |
| [`mcp-hub`](core/mcp-hub) | `mcp` | `eager` | `zenpie` | 独占 MCP 总控插件，统一聚合远程 Streamable HTTP MCP 服务、内置 `web_search` / `fetch`（AnySearch、Tavily、Exa、Brave、SearXNG）及联邦对等节点工具。 |
| [`skills-hub`](core/skills-hub) | `skills` | `lazy` | `zenpie-agent` | 独占 Skills 总控插件，提供按 Agent 分配、静态同步与基于 `$ZENPIE_SKILLS/**` 只读懒读的 L1/L2/L3 渐进披露。 |

> [!NOTE]
> ZenPie Core 内置路由与四协议兜底转换，并保留 MCP / Skills 所需的底层安全原语（`KeyPool`、`HostGrants`、`SyncExecutor` 与 `<data>/skills/` 托管库）。`mcp-hub` 与 `skills-hub` 作为独立独占插件随 [`registry.json`](registry.json) 独立演进；精选 MCP 黄页目录维护在 [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json)。

### 模型供应商（`providers/`）

| 插件 ID | 槽位 | 激活方式 | 运行宿主 | 说明 |
| --- | --- | --- | --- | --- |
| [`provider-std`](providers/std) | `provider` | `lazy` | `zenpie` | 标准 OpenAI、Anthropic 与 Gemini 协议适配器（支持自定义实例），提供多 Key `KeyPool` 调度、实时 `/models` 目录发现与 `zenpie-decl 1.1` 设置/检测动作。 |
| [`provider-copilot`](providers/copilot) | `provider` | `lazy` | `zenpie` | GitHub Copilot 订阅供应商，通过 OAuth 设备码授权换取短期令牌、实时 `/models` 发现及 `zenpie-decl 1.1` 状态与连接测试。 |
| [`provider-zenmux`](providers/zenmux) | `provider` | `lazy` | `zenpie` | ZenMux 供应商，按方案隔离 `KeyPool`，导出 Builder Plan（`zenmux-builder`）与 Pay As You Go（`zenmux-payg`），支持 OpenAI/Anthropic/Gemini 协议、模型目录元数据与管理 API 额度查询。 |
| [`provider-minimax`](providers/minimax) | `provider` | `lazy` | `zenpie` | MiniMax 国际站（`api.minimax.io`）与中国站（`api.minimaxi.com` / `api.minimax.cn`）API Key 供应商，支持 OpenAI Chat/Responses 与 Anthropic Messages、实时模型目录及 Coding/Token Plan 额度窗口。 |
| [`provider-opendesign`](providers/opendesign) | `provider` | `lazy` | `zenpie` | Open Design Cloud（Design Plan）供应商，支持 OAuth 设备授权与 API Key、OpenAI Chat/Responses 与 Anthropic Messages 路由、实时目录与额度/余额查询。 |
| [`provider-glm`](providers/glm) | `provider` | `lazy` | `zenpie` | 智谱 GLM（BigModel）与 Z.ai 可选区域供应商，支持 Coding Plan 与按量付费、API Key 或 ZCode OAuth、OpenAI/Responses/Anthropic 路由及额度/余额查询。 |
| [`provider-deepseek`](providers/deepseek) | `provider` | `lazy` | `zenpie` | DeepSeek API Key 供应商，支持 OpenAI Chat Completions 与 Anthropic Messages 零拷贝直通、实时 `/models` 发现及 `/user/balance` 余额查询。 |
| [`provider-openrouter`](providers/openrouter) | `provider` | `lazy` | `zenpie` | OpenRouter 统一模型网关供应商，支持 OpenAI Chat/Responses、Anthropic Messages 与 Embeddings、自定义来源归属头、实时定价元数据与 `/api/v1/credits` 余额查询。 |
| [`provider-ollama`](providers/ollama) | `provider` | `lazy` | `zenpie` | 自建局域网/内网（RFC1918 / IPv6 ULA）与 Ollama Cloud 预设供应商，支持免密推理、可选反向代理密钥、`/api/tags` 模型发现及 OpenAI/Anthropic 兼容路由。 |

### Agent 适配器（`agents/`）

所有官方 Agent 适配器均遵循 **Plan-Only（只读规划）** 原则：仅以只读方式探测本地配置并生成 `SyncPlan`，由 ZenPie 桌面端负责预览 Diff、自动备份原生文件并应用已确认的变更（支持 `merge` 与 `full_takeover`）。

| 插件 ID | 槽位 | 激活方式 | 运行宿主 | 说明 |
| --- | --- | --- | --- | --- |
| [`agent-claude`](agents/claude) | `agent` | `lazy` | `zenpie-agent` | Claude Code — 模型路由、MCP、静态/动态 Skills 与 `CLAUDE.md` 托管区块。 |
| [`agent-codex`](agents/codex) | `agent` | `lazy` | `zenpie-agent` | Codex CLI — 模型路由、MCP、静态/动态 Skills 与 `AGENTS.md` 托管区块。 |
| [`agent-opencode`](agents/opencode) | `agent` | `lazy` | `zenpie-agent` | OpenCode V2 — 模型路由、MCP、静态/动态 Skills 与 `AGENTS.md` 托管区块。 |
| [`agent-pi`](agents/pi) | `agent` | `lazy` | `zenpie-agent` | Pi Agent — 模型路由、原生 `mcp.json`、静态/动态 Skills 与 `AGENTS.md` 托管区块。 |
| [`agent-dsh`](agents/dsh) | `agent` | `lazy` | `zenpie-agent` | Dsh — 模型路由、MCP、静态/动态 Skills 与 `AGENTS.md` 托管区块。 |
| [`agent-zed`](agents/zed) | `agent` | `lazy` | `zenpie-agent` | Zed Editor — 模型路由、MCP、静态/动态 Skills/Prompts 与 `.rules` / `AGENTS.md` 托管区块。 |

### 中间件、观察者与独立工具（`middleware/`、`observers/`、`tools/`）

| 插件 ID | 槽位 | 激活方式 | 运行宿主 | 说明 |
| --- | --- | --- | --- | --- |
| [`middleware-redact`](middleware/redact) | `middleware` | `lazy` | `zenpie` | 在推理请求中将密钥、邮箱、手机号、中国大陆身份证号、本机用户名、主机名、IP/MAC 地址、自定义敏感词与正则替换为稳定占位符，并在 JSON 与 SSE 响应中还原；提供 `zenpie-decl 1.1` 试跑动作与 `StatusView`。 |
| [`observer-budget`](observers/budget) | `observer` | `lazy` | `zenpie` | 基于隔离 `storage` 的本地按模型/按 Agent 用量与费用账本，支持日/月预算阈值、可选 Webhook 告警、`StatusView` 与重置/测试动作。 |
| [`observer-otel`](observers/otel) | `observer` | `lazy` | `zenpie` | 通过 `http-send` 批量导出 OTLP/HTTP JSON 链路追踪与指标，支持自定义端点/请求头/批大小、`StatusView` 与手动刷新/测试动作。 |

[`tools/`](tools) 目录已预留，用于承载独立多例工具插件（清理、迁移、诊断、维护等，与 MCP 完全独立）。

## 槽位模型

ZenPie 在宿主加载器（`zenpie-host` / `zenpie-agent`）中原生强制执行**槽位基数（Slot Cardinality）**：

| 基数类型 | 运行机制 | 对应槽位 | 界面位置 |
| --- | --- | --- | --- |
| **`exclusive`（独占总控）** | 同槽位可安装多个插件包，但全局**最多同时启用 1 个**；切换时原子生效。 | `router`、`protocol`、`mcp`、`skills` | `router` 与 `protocol` 挂载于「路由与限制」；`mcp` 与 `skills` 安装并启用后在侧边栏挂载单入口。 |
| **`multi`（多例扩展）** | 同槽位允许 **0..N 个插件**并行运行。 | `provider`、`agent`、`middleware`、`observer`、`tools`（预留） | 统一聚合在「模型与路由」「Agent 接入」「已安装插件」等固定工作区中，不占用主侧边栏。 |

插件之间严禁直接互调；所有跨插件协作都通过宿主**能力槽位总线（Capability Slot Bus）**流转，并严格受 `plugin.toml` 中的 `[capabilities].use_slots` 声明约束。

ZenPie 有意**不要求密码学插件签名**，而是通过三道透明机制保障安全与信任：

1. **源码仓库溯源** — 每个订阅源显式绑定 GitHub 仓库地址。
2. **SHA-256 摘要校验** — 对每个 `.zenpie-plugin` 归档包与模块产物计算并锁定确定性摘要。
3. **显式权限确认** — 启用前由用户逐项核对 `plugin.toml` 的 `[capabilities]`（`http_allow_hosts`、`allow_private_network`、`use_slots`、`storage`、`agent_paths`、`probe_binaries`）；一旦权限扩张或摘要变化，必须重新确认。

## 开发指引

### 运行后端与零 C 依赖约束

面向 `zenpie-plugin` SDK 编写一份纯 Rust 代码即可编译到以下运行后端，无需任何 C/C++ 编译工具链：

- **Core WebAssembly（`kind = "wasm"`，推荐默认）** — 编译目标为 `wasm32-unknown-unknown`（无 WASI、无 `wasm-bindgen`），运行在纯 Rust 的 `wasmi` 解释器中，具备线性内存上限、Fuel 切片、挂钟超时与零隐式 I/O；单个产物跨 macOS、Windows 与 Linux 通用。
- **纯声明包（`kind = "declarative"`）** — 仅含静态清单、声明式界面 Schema、模板或静态资源，不包含可执行代码。

工作区所有插件严格遵守**零 C 依赖规则**：不得引入依赖 `cc`、`cmake` 或原生 C 库的 crate（如 `openssl-sys`、`ring`、`aws-lc-sys`、`zstd-sys`、`libz-sys`、`libsqlite3-sys`）。网络请求、TLS、代理与凭据脱敏统一通过宿主 `http-send` ABI 完成。

### 本地构建与校验

通过 `rustup` 安装 Rust。[`rust-toolchain.toml`](rust-toolchain.toml) 已固定工具链 `1.100.1`，并包含 `rustfmt`、`clippy` 与 `wasm32-unknown-unknown` 目标。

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

`cargo xtask check` 直接复用主仓 `zenpie-host` 的校验代码，并执行源码质量门禁（`cargo xtask lint-gate`）：覆盖 Stage 0 清单、Stage 4 `wasmi` ABI、Wasm 产物体积预算、`catalogs/mcp-curated.json` 校验、零 `mod.rs` / 零 `#[allow(...)]` / 零 `dead_code` 约束以及 SVG 图标安全，与 CI 完全一致。

一键脚手架新建插件：

```bash
cargo xtask new provider example
# 支持槽位：provider、agent、middleware、observer、tools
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
├── plugin.toml        # Stage 0 静态清单（零代码执行解析）
├── Cargo.toml         # crate-type = ["cdylib", "rlib"]，依赖与 lints 统一走 workspace
├── src/lib.rs         # 纯 Rust 逻辑 + wasm32 导出包装 + 原生单测
├── icon.svg           # 单色几何图标（<= 32 KB，stroke="currentColor"）
└── README.md          # 能力声明、配置示例与安全说明
```

如需借助 AI Agent 快速新建插件，仓库已内置 [`create-zenpie-plugin`](.agents/skills/create-zenpie-plugin/SKILL.md) Skill，附带清单、槽位与模板参考。

### 自动发布流程

`registry.json` 由 CI 自动生成，切勿手工编辑。向 `main` 推送提交主题包含 `[release]` 的 commit（或手动触发 [`.github/workflows/release.yml`](.github/workflows/release.yml)）后，工作流会自动构建并打包所有插件，为尚未发布的版本创建 `<id>-v<version>` GitHub Release，重建 `registry.json`，逐一验证所有 `download_url` 可达且 SHA-256 一致，再将更新后的索引同步回 `main`。

</details>

### 代码入口

| 开发方向 | 代码入口 |
| --- | --- |
| 独占中枢 | [`core/router-core`](core/router-core) · [`core/protocol-bridge`](core/protocol-bridge) · [`core/mcp-hub`](core/mcp-hub) · [`core/skills-hub`](core/skills-hub) |
| 精选黄页目录 | [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) · [`catalogs/skills-curated.json`](catalogs/skills-curated.json) |
| 模型供应商 | [`providers/std`](providers/std) · [`providers/copilot`](providers/copilot) · [`providers/zenmux`](providers/zenmux) · [`providers/minimax`](providers/minimax) · [`providers/opendesign`](providers/opendesign) · [`providers/glm`](providers/glm) · [`providers/deepseek`](providers/deepseek) · [`providers/openrouter`](providers/openrouter) · [`providers/ollama`](providers/ollama) |
| Agent 适配器 | [`agents/claude`](agents/claude) · [`agents/codex`](agents/codex) · [`agents/opencode`](agents/opencode) · [`agents/pi`](agents/pi) · [`agents/dsh`](agents/dsh) · [`agents/zed`](agents/zed) |
| 中间件、观察者与工具 | [`middleware/redact`](middleware/redact) · [`observers/budget`](observers/budget) · [`observers/otel`](observers/otel) · [`tools/`](tools) |
| 共享工具、测试夹具、构建脚本与 CI | [`kit`](kit) · [`test-support`](test-support) · [`xtask`](xtask) · [`registry.json`](registry.json) · [`validate.yml`](.github/workflows/validate.yml) · [`release.yml`](.github/workflows/release.yml) |

## 发布插件

### 向 `ZenAppDev/zenpie-plugins` 提交 PR

1. 运行 `cargo xtask new <slot> <name>`（或将插件放入对应分类目录 `core/`、`providers/`、`agents/`、`middleware/`、`observers/`、`tools/`，包含 `plugin.toml`、`icon.svg` 与 `README.md`），并在根 [`Cargo.toml`](Cargo.toml) 的 `[workspace] members` 中注册该 crate。
2. 在 `plugin.toml` 中设置或递增 `version`；不要手工修改 `registry.json`。
3. 提交 Pull Request。[`.github/workflows/validate.yml`](.github/workflows/validate.yml) 会自动运行格式检查、Clippy、Rust 源码门禁、单元与 `wasmi` 测试、Core Wasm 编译、Stage 0/4 校验、Wasm 体积预算、确定性打包冒烟与 `registry.json` 校验。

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
