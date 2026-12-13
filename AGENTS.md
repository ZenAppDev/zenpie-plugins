# ZenPie Plugins Agent Guide

本仓库（`ZenAppDev/zenpie-plugins`）是 [ZenPie](https://github.com/ZenAppDev/zenpie) 的官方与社区插件目录。所有插件均在单个 Cargo workspace 中以纯 Rust 编译为 Core Wasm（`wasm32-unknown-unknown` + `wasmi`），并由发布工作流生成 [registry.json](registry.json)；精选 MCP 与 Skills 黄页目录维护在 [catalogs/mcp-curated.json](catalogs/mcp-curated.json) 与 [catalogs/skills-curated.json](catalogs/skills-curated.json)。

- 新建插件、补齐插件文件或修改 `plugin.toml` 清单前，先读 [.agents/skills/create-zenpie-plugin/SKILL.md](.agents/skills/create-zenpie-plugin/SKILL.md)，也可用 `cargo xtask new <slot> <name>` 快速生成骨架。
- 目录与对外说明见 [README.md](README.md) 与 [README-ZH.md](README-ZH.md)。
- WIT 接口、清单 Schema 与宿主校验的权威来源在主仓 `ZenAppDev/zenpie`（本地同级目录 `../zenpie`，若存在）：`wit/zenpie-plugin.wit`、`crates/zenpie-host/src/manifest.rs`、`crates/zenpie-plugin/`、`docs/architecture/03-plugin-abi.md`。

## 已由检查保证的规则

下列规则由本地 `cargo xtask`、workspace 配置或 CI 强制执行，违反时会直接失败：

| 规则 | 执行位置 |
| --- | --- |
| 代码格式与 Clippy 零告警 | [.github/workflows/validate.yml](.github/workflows/validate.yml) |
| 禁止 `unsafe`、禁止死代码、禁止 `mod.rs`；各插件须写 `[lints] workspace = true` | 根 [Cargo.toml](Cargo.toml) |
| 零 `mod.rs` / 零 `#[allow(...)]` / 零 `dead_code` 压制、单文件 ≤ 1100 行红线、精选 MCP 目录校验 | `cargo xtask lint-gate`（内置于 `check` 与 CI） |
| 原生层与真实 `wasmi` 端到端测试（含 `agent_paths` 覆盖自检、[test-support](test-support) 夹具） | `cargo test --workspace` |
| Stage 0 清单（含 `license`）、Stage 4 `wasmi` ABI、导入白名单、`id` 去重、目录/槽位匹配、Wasm 体积预算、SVG 图标安全 | `cargo xtask check`（复用主仓 `zenpie-host`） |
| 确定性打包与 SHA-256 一致性 | `validate.yml`（双次 `cargo xtask pack` 比对） |
| `registry.json` Schema 与清单全字段一致性 | `cargo xtask verify-registry` |
| 固定 Rust 工具链 `1.100.1` 与 `wasm32-unknown-unknown` | [rust-toolchain.toml](rust-toolchain.toml) |

## 检查覆盖不到的约定

1. **严禁手改 `registry.json`，严禁擅自发布**：`registry.json` 由 [.github/workflows/release.yml](.github/workflows/release.yml) 自动重建并校验。向 `main` 推送提交主题含 `[release]` 的提交会立即创建不可撤回的公开 GitHub Release——不要擅自 push，也不要在提交信息中加入 `[release]`，交由维护者决定发布时机。
2. **Wasm 运行期能力陷阱**：`std::fs`、`std::net`、`std::thread` 在 `wasm32-unknown-unknown` 上能编译但运行期必然报错，`std::time::SystemTime::now()` 会直接 panic；`plugin.toml` 中漏声明的 `[capabilities]` 同理，Stage 0/4 校验照样全绿，只在运行期被宿主拒绝——唯一例外是 `mcp_stdio`：未声明时 Stage 4 会以 `AbiImportUnknown` 拦截 `mcp-stdio-call` 导入。文件、网络、休眠与持久化必须全部走宿主能力。
3. **零 C 依赖与无 WASI / `wasm-bindgen`**：不得引入依赖 `cc` / `cmake` / 原生 C 库的 crate（如 `ring`、`openssl-sys`、`aws-lc-sys`、`*-sys`），也不得启用 `getrandom` / `chrono` 等的 `js` / `wasmbind` 特性。
4. **ABI `1.0` 与 `1.1` 显式隔离**：同一 workspace 同时编译两代插件，必须用 `zenpie-plugin` 的显式宏与模块区分（`1.0` 用 `abi_section!` / `export!` / `guest::host`；`1.1` 如 `protocol` 槽位用 `abi_section_1_1!` / `export_1_1!` / `guest::v1_1::host`），禁止用 Cargo feature 切换版本。
5. **最小权限、改名迁移与变更披露**：`[capabilities]` 按最小权限声明。修改已有插件时若扩大了权限，会触发用户重新确认，必须在插件 `README.md` 与提交/PR 说明中明确写出原因；发版时同步递增 `plugin.toml` 的 `version`（依赖新宿主能力时同时调整 `min_host_version`）；插件改名时可在 `plugin.toml` 顶层声明可选 `replaces = ["old-id"]`，`cargo xtask registry` 会同步写入 `registry.json` 供宿主提示迁移。
6. **本地联调主仓 SDK 不污染仓库**：需要联调未推送的 `../zenpie` 改动时，将 `[patch."https://github.com/ZenAppDev/zenpie"]` 写在仓库外的临时 TOML 并通过 `cargo --config <file>` 传入（覆盖全部 6 个 crate，见 `create-zenpie-plugin` Skill），不要修改被跟踪的 [.cargo/config.toml](.cargo/config.toml)，也不要把本地路径 patch 产生的 `Cargo.lock` 改动提交进仓库。
7. **复用、双语文档与仓库风格**：
   - 多插件共用的纯函数或 Wasm 封装放进 [kit](kit) 并补单测；真实 `wasmi` 集成测试复用 [test-support](test-support)；`agent` 插件必须用 `zenpie_plugins_kit::agent_plugin!` 生成导出与自检测试。
   - 新增或移除插件时，同步更新根 [README.md](README.md) 与 [README-ZH.md](README-ZH.md) 的插件目录表，保持中英结构一致。
   - 代码注释与面向用户的错误提示沿用中文；提交信息遵循 Conventional Commits（如 `feat(<id>): ...`、`fix(<id>): ...`）。

## 本地校验流程

提交改动前按与 CI 相同的顺序跑一遍完整校验，命令清单与输出判读见 [SKILL.md 第 4 步](.agents/skills/create-zenpie-plugin/SKILL.md#第-4-步校验与-ci-validateyml-同序)。打包产物 `dist/` 与各插件目录下的 `plugin.wasm` 均已列入 `.gitignore`，不要提交。

## 文档清理：开发前后各一遍

文档漂移（README 写的版本、能力、路径与 `plugin.toml` 或源码不一致）没有检查能拦，靠开发者自己清。用自己的 token、在自己的分支上跑，不要指望别人替你清：

1. **开工前**：先跑 `git diff main...HEAD --stat` 看自己会动到哪些插件目录，把目录下 README 里已经和 `plugin.toml`、源码对不上的地方先改对，再开始写功能。
2. **开发后**：提 PR 前再过一遍。本次改动若新增、改名或删除了能力、主机、OAuth 步骤、版本号，逐项对照 `plugin.toml` 更新对应 README；新增或移除插件时同步根 [README.md](README.md) 与 [README-ZH.md](README-ZH.md) 两篇的目录表。

README 只写代码里看不出来的信息（OAuth 登录步骤、厂商特有的 Key 规则与限制、默认值及原因）。清单字段、能力表、构建命令不要抄进 README，指向 `plugin.toml` 与源码即可。
