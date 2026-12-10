<div align="center">
  <h1>ZenPie Plugins</h1>
  <p><strong>ZenPie 官方与社区插件仓库</strong></p>
  <p>面向模型供应商、Agent 适配器、中间件与独占中枢的纯 Rust Core Wasm 插件目录。<br>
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
    <a href="https://github.com/ZenAppDev/zenpie">ZenPie 主仓</a> ·
    <a href="README.md">English</a>
  </p>
</div>

## 安装插件

### 通过 ZenPie 桌面端安装

在 [ZenPie](https://github.com/ZenAppDev/zenpie) 中打开「插件中心」，浏览由 [`registry.json`](registry.json) 索引的官方插件，核对所需权限与 SHA-256 摘要后启用即可。

### 通过 `zenpied` 命令行安装

使用独立网关 CLI 浏览插件、预览权限 Diff、确认联合 SHA-256 摘要并启用插件：

```bash
zenpied plugins discover
zenpied plugins install provider-std
zenpied plugins install provider-std --sha256 <new_combined_sha256>
zenpied plugins enable provider-std
```

首次执行 `install` 只会打印权限 Diff 与 `new_combined_sha256`，不会落盘；带上 `--sha256` 再次执行才会确认安装。本地开发调试时，可用 `--dev <插件目录>` 替代插件 ID 直接从工作目录安装。

## 插件目录

已发布的插件包托管在 [GitHub Releases](https://github.com/ZenAppDev/zenpie-plugins/releases)，并由 [`registry.json`](registry.json) 统一索引。

### 独占中枢（`core/`）

| 插件 ID | 槽位 | 激活方式 | 运行宿主 | 说明 |
| --- | --- | --- | --- | --- |
| [`router-core`](core/router-core) | `router` | `eager` | `zenpied` | 独占路由引擎，支持 `random`、`round_robin` 与 `failover` 调度、两级跨协议回退、对等节点候选、别名、动态决策路由与会话亲和。 |
| [`protocol-bridge`](core/protocol-bridge) | `protocol` | `eager` | `zenpied` | 官方独占 MxN 协议转换插件，支持 OpenAI Chat、OpenAI Responses、Anthropic 与 Gemini 互通（含非流式与流式 SSE）。 |
| [`mcp-hub`](core/mcp-hub) | `mcp` | `eager` | `zenpied` | 独占 MCP 总控插件，统一聚合远程 Streamable HTTP MCP 服务、内置 `web_search` / `fetch`（AnySearch、Tavily、Exa、Brave、SearXNG）及联邦对等节点工具。 |
| [`skills-hub`](core/skills-hub) | `skills` | `lazy` | `zenpie-agent` | 独占 Skills 总控插件，提供按 Agent 分配、静态同步与基于 `$ZENPIE_SKILLS/**` 只读懒读的 L1/L2/L3 渐进披露。 |

> [!NOTE]
> ZenPie Core 内置路由与四协议兜底转换，并保留 MCP / Skills 所需的底层安全原语（`KeyPool`、`HostGrants`、`SyncExecutor` 与 `<data>/skills/` 托管库）。`mcp-hub` 与 `skills-hub` 作为独立独占插件随 [`registry.json`](registry.json) 独立演进；精选 MCP 黄页目录维护在 [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json)。

### 模型供应商（`providers/`）

| 插件 ID | 槽位 | 激活方式 | 运行宿主 | 说明 |
| --- | --- | --- | --- | --- |
| [`provider-std`](providers/std) | `provider` | `lazy` | `zenpied` | 标准 OpenAI、Anthropic 与 Gemini 协议适配器（支持自定义实例），提供多 Key `KeyPool` 调度与实时 `/models` 目录发现。 |
| [`provider-copilot`](providers/copilot) | `provider` | `lazy` | `zenpied` | GitHub Copilot 订阅供应商，通过 OAuth 设备码授权换取短期令牌并支持实时 `/models` 发现。 |
| [`provider-zenmux`](providers/zenmux) | `provider` | `lazy` | `zenpied` | ZenMux 供应商，按方案隔离 `KeyPool`，导出 Builder Plan（`zenmux-builder`）与 Pay As You Go（`zenmux-payg`），支持 OpenAI/Anthropic/Gemini 协议、模型目录元数据与管理 API 额度查询。 |
| [`provider-minimax`](providers/minimax) | `provider` | `lazy` | `zenpied` | MiniMax 国际站（`api.minimax.io`）与中国站（`api.minimaxi.com` / `api.minimax.cn`）API Key 供应商，支持 OpenAI Chat/Responses 与 Anthropic Messages、实时模型目录及 Coding/Token Plan 额度窗口。 |
| [`provider-opendesign`](providers/opendesign) | `provider` | `lazy` | `zenpied` | Open Design Cloud（Design Plan）供应商，支持 OAuth 设备授权与 API Key、OpenAI Chat/Responses 与 Anthropic Messages 路由、实时目录与额度/余额查询。 |
| [`provider-glm`](providers/glm) | `provider` | `lazy` | `zenpied` | 智谱 GLM（BigModel）与 Z.ai 可选区域供应商，支持 Coding Plan 与按量付费、API Key 或 ZCode OAuth、OpenAI/Responses/Anthropic 路由及额度/余额查询。 |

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

### 中间件与观察者（`middleware/`、`observers/`）

| 插件 ID | 槽位 | 激活方式 | 运行宿主 | 说明 |
| --- | --- | --- | --- | --- |
| [`middleware-redact`](middleware/redact) | `middleware` | `lazy` | `zenpied` | 在推理请求中将密钥、邮箱、手机号、中国大陆身份证号、本机用户名、主机名、IP/MAC 地址、自定义敏感词与正则替换为稳定占位符，并在 JSON 与 SSE 响应中还原。 |

[`observers/`](observers) 槽位目录已预留，用于承载只读用量账本、指标统计与审计类观察者插件。

## 槽位模型

ZenPie 在宿主加载器（`zenpie-host` / `zenpie-agent`）中原生强制执行**槽位基数（Slot Cardinality）**：

| 基数类型 | 运行机制 | 对应槽位 | 界面位置 |
| --- | --- | --- | --- |
| **`exclusive`（独占总控）** | 同槽位可安装多个插件包，但全局**最多同时启用 1 个**；切换时原子生效。 | `router`、`protocol`、`mcp`、`skills` | `router` 与 `protocol` 挂载于「路由与限制」；`mcp` 与 `skills` 安装并启用后在侧边栏挂载单入口。 |
| **`multi`（多例扩展）** | 同槽位允许 **0..N 个插件**并行运行。 | `provider`、`agent`、`middleware`、`observer` | 统一聚合在「模型与路由」或「Agent 接入」工作区中，不占用主侧边栏。 |

插件之间严禁直接互调；所有跨插件协作都通过宿主**能力槽位总线（Capability Slot Bus）**流转，并严格受 `plugin.toml` 中的 `[capabilities].use_slots` 声明约束。

ZenPie 有意**不要求密码学插件签名**，而是通过三道透明机制保障安全与信任：

1. **源码仓库溯源** — 每个订阅源显式绑定 GitHub 仓库地址。
2. **SHA-256 摘要校验** — 对每个 `.zenpie-plugin` 归档包与模块产物计算并锁定确定性摘要。
3. **显式权限确认** — 启用前由用户逐项核对 `plugin.toml` 的 `[capabilities]`（`http_allow_hosts`、`allow_private_network`、`use_slots`、`storage`、`agent_paths`、`probe_binaries`）；一旦权限扩张或摘要变化，必须重新确认。

## 开发指引

### 运行后端与零 C 依赖约束

面向 `zenpie-plugin` SDK 编写一份纯 Rust 代码即可编译到以下运行后端，无需任何 C/C++ 编译工具链：

- **Core WebAssembly（`kind = "wasm"`，推荐默认）** — 编译目标为 `wasm32-unknown-unknown`（无 WASI、无 `wasm-bindgen`），运行在纯 Rust 的 `wasmi` 解释器中，具备线性内存上限、Fuel 切片、挂钟超时与零隐式 I/O；单个产物跨 macOS、Windows 与 Linux 通用。
- **稳定 ABI 动态库（`kind = "rust-dylib"`）** — 原生 `cdylib`，基于 `abi_stable` + `async_ffi` 加载，提供加载期布局校验与 Panic 隔离边界。
- **纯声明包（`kind = "declarative"`）** — 仅含静态清单、声明式界面 Schema、模板或静态资源，不包含可执行代码。

工作区所有插件严格遵守**零 C 依赖规则**：不得引入依赖 `cc`、`cmake` 或原生 C 库的 crate（如 `openssl-sys`、`ring`、`aws-lc-sys`、`zstd-sys`、`libz-sys`、`libsqlite3-sys`）。网络请求、TLS、代理与凭据脱敏统一通过宿主 `http-send` ABI 完成。

### 本地构建与校验

通过 `rustup` 安装 Rust。[`rust-toolchain.toml`](rust-toolchain.toml) 已固定工具链 `1.100.1`，并包含 `rustfmt`、`clippy` 与 `wasm32-unknown-unknown` 目标。

```bash
git clone https://github.com/ZenAppDev/zenpie-plugins.git
cd zenpie-plugins
cargo test --workspace
cargo xtask build
cargo xtask check
cargo xtask pack --out dist
cargo xtask verify-registry
```

`cargo xtask check` 直接复用主仓 `zenpie-host` 的校验代码，本地 Stage 0 清单检查、Stage 4 `wasmi` ABI 校验与 SVG 图标规范校验与 CI 完全一致。

<details>
<summary><strong>贡献者检查、本地联调主仓 SDK 与自动发布流程</strong></summary>

### 格式与静态检查

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

### 联调本地 `zenpie` 主仓

在 `zenpie-plugin` 发布到 crates.io 之前，`Cargo.toml` 通过 git 依赖锁定 `ZenAppDev/zenpie`。如需对照同级目录 `../zenpie` 本地联调，可用 `--config` 覆写 SDK 路径（或在 `.cargo/config.toml` 中添加 `[patch."https://github.com/ZenAppDev/zenpie"]`，参考 [`.github/workflows/validate.yml`](.github/workflows/validate.yml)）：

```bash
cargo xtask build --config 'patch."https://github.com/ZenAppDev/zenpie".zenpie-plugin.path="../zenpie/crates/zenpie-plugin"'
```

### 插件目录规范

```text
<category>/<name>/     # core/、providers/、agents/、middleware/ 或 observers/
├── plugin.toml        # Stage 0 静态清单（零代码执行解析）
├── Cargo.toml         # crate-type = ["cdylib", "rlib"]，依赖统一走 workspace
├── src/lib.rs         # 纯 Rust 逻辑 + wasm32 导出包装 + 原生单测
├── icon.svg           # 单色几何图标（<= 32 KB，stroke="currentColor"）
└── README.md          # 能力声明、配置示例与安全说明
```

如需借助 AI Agent 快速脚手架新建插件，仓库已内置 [`create-zenpie-plugin`](.agents/skills/create-zenpie-plugin/SKILL.md) Skill，附带清单、槽位与模板参考。

### 自动发布流程

`registry.json` 由 CI 自动生成，切勿手工编辑。向 `main` 推送提交主题包含 `[release]` 的 commit（或手动触发 [`.github/workflows/release.yml`](.github/workflows/release.yml)）后，工作流会自动构建并打包所有插件，为尚未发布的版本创建 `<id>-v<version>` GitHub Release，重建 `registry.json`，逐一验证所有 `download_url` 可达且 SHA-256 一致，再将更新后的索引同步回 `main`。

</details>

### 代码入口

| 开发方向 | 代码入口 |
| --- | --- |
| 独占中枢 | [`core/router-core`](core/router-core) · [`core/protocol-bridge`](core/protocol-bridge) · [`core/mcp-hub`](core/mcp-hub) · [`core/skills-hub`](core/skills-hub) |
| 精选黄页目录 | [`catalogs/mcp-curated.json`](catalogs/mcp-curated.json) |
| 模型供应商 | [`providers/std`](providers/std) · [`providers/copilot`](providers/copilot) · [`providers/zenmux`](providers/zenmux) · [`providers/minimax`](providers/minimax) · [`providers/opendesign`](providers/opendesign) · [`providers/glm`](providers/glm) |
| Agent 适配器 | [`agents/claude`](agents/claude) · [`agents/codex`](agents/codex) · [`agents/opencode`](agents/opencode) · [`agents/pi`](agents/pi) · [`agents/dsh`](agents/dsh) · [`agents/zed`](agents/zed) |
| 中间件与观察者 | [`middleware/redact`](middleware/redact) · [`observers/`](observers) |
| 共享工具、构建脚本与 CI | [`kit`](kit) · [`xtask`](xtask) · [`registry.json`](registry.json) · [`validate.yml`](.github/workflows/validate.yml) · [`release.yml`](.github/workflows/release.yml) |

## 发布插件

### 向 `ZenAppDev/zenpie-plugins` 提交 PR

1. 将插件放入对应分类目录（`core/`、`providers/`、`agents/`、`middleware/` 或 `observers/`），包含 `plugin.toml`、`icon.svg` 与 `README.md`，并在根 [`Cargo.toml`](Cargo.toml) 的 `[workspace] members` 中注册该 crate。
2. 在 `plugin.toml` 中设置或递增 `version`；不要手工修改 `registry.json`。
3. 提交 Pull Request。[`.github/workflows/validate.yml`](.github/workflows/validate.yml) 会自动运行格式检查、Clippy、单元测试、Core Wasm 编译、Stage 0/4 校验、确定性打包冒烟与 `registry.json` 校验。

### 通过独立 GitHub 仓库分发

发布 ZenPie 插件无需经过本仓库审核。你可以在自己的公开 GitHub 仓库托管 `registry.json` 与 `.zenpie-plugin` 发布包（单个插件目录可通过 `zenpied plugins pack <dir>` 打包），用户即可在 ZenPie 桌面端或命令行订阅你的插件源并安装：

```bash
zenpied plugins sources add my-plugins https://github.com/<owner>/<repo>
zenpied plugins discover --source my-plugins
zenpied plugins install <plugin-id> --source my-plugins
zenpied plugins install <plugin-id> --source my-plugins --sha256 <new_combined_sha256>
zenpied plugins enable <plugin-id>
```

## 许可证

[MIT](LICENSE)
