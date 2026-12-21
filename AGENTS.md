# ZenPie Plugins Agent Guide

这个仓库收录官方和社区插件。插件用纯 Rust 编成 Core Wasm（目标 `wasm32-unknown-unknown`，由 `wasmi` 加载），都在同一个 Cargo workspace 里。发布时 CI 自动重建 [registry.json](registry.json)。精选 MCP 目录在 [catalogs/mcp-curated.json](catalogs/mcp-curated.json)，精选 Skills 目录在 [catalogs/skills-curated.json](catalogs/skills-curated.json)。

新建或修改插件前，先去读 [SKILL.md](.agents/skills/create-zenpie-plugin/SKILL.md)。也可以直接用脚手架生成骨架：`cargo xtask new <slot> <plugin-id>`，第二个参数是完整插件 id，例如 `cargo xtask new provider provider-foo`。根目录 [README.md](README.md) 和 [README-ZH.md](README-ZH.md) 是对外说明。WIT 接口、清单校验这些东西的原文在主仓 `ZenAppDev/zenpie`（本地路径 `../zenpie`，如果存在）：`wit/zenpie-plugin.wit`、`crates/zenpie-host/src/manifest.rs`、`crates/zenpie-plugin/`、`docs/architecture/03-plugin-abi.md`。

## 已由检查保证的规则

这些规则由 `cargo xtask`、workspace 配置或 CI 检查，违反时命令失败。

| 规则 | 检查在哪 |
| --- | --- |
| 代码格式和 Clippy 不得有警告 | [.github/workflows/validate.yml](.github/workflows/validate.yml) |
| 禁止使用 `unsafe`，禁止死代码，禁止新建 `mod.rs` | 根 [Cargo.toml](Cargo.toml) 的 `[workspace.lints]` |
| 不能新建 `mod.rs`，不能用 `#[allow(...)]` 压掉死代码告警；单个文件不能超过 1100 行，这个上限对所有文本文件生效，包括 `.md` 和 `.toml`；同时校验精选 MCP 目录和精选 Skills 目录 | `cargo xtask lint-gate`（`check` 和 CI 都会跑它） |
| 原生测试和真实 `wasmi` 端到端测试要通过（[test-support](test-support) 夹具；agent 插件自检 `agent_paths` 是否覆盖所有计划写入） | `cargo test --workspace` |
| Stage 0 清单校验（含 `license`）、Stage 4 `wasmi` ABI 校验、导入白名单、`id` 去重、目录和槽位是否匹配、Wasm 体积上限、SVG 图标安全 | `cargo xtask check`（它复用主仓 `zenpie-host` 的校验代码） |
| 打包结果是确定的，两次打包的 SHA-256 应该一致 | `validate.yml` 里的双次 `cargo xtask pack` 比对 |
| `registry.json` 的结构要对得上，而且和清单里同版本条目的关键字段（地址、标签、`abi_version`、说明、`min_host_version`、`decl_version`、`license`、槽位、`replaces`）一致；`name` 不参与比对 | `cargo xtask verify-registry` |
| Rust 工具链跟随 `nightly` 渠道，Wasm 目标固定为 `wasm32-unknown-unknown` | [rust-toolchain.toml](rust-toolchain.toml) |

提交前按 [SKILL.md 第 4 步](.agents/skills/create-zenpie-plugin/SKILL.md) 的命令跑一遍（顺序和 [.github/workflows/validate.yml](.github/workflows/validate.yml) 一样）。

## 检查覆盖不到的约定

以下没有自动检查，要靠自己守。

1. **不要手改 `registry.json`，也不要自己发版。** 它由 [.github/workflows/release.yml](.github/workflows/release.yml) 自动重建。每次合入 `main` 时，CI 会自动检测并增量发布 `plugin.toml` 中尚未建 Release 的 `<id>-v<version>` 版本（未递增版本号时跳过构建），并自动经 `release/sync-registry-*` PR Squash 合并同步 `registry.json`。不想立刻发版时不要提前递增 `plugin.toml` 的 `version`，发不发由维护者合并时定。
2. **有些标准库函数编译能过、运行时会坏。** `std::fs`、`std::net`、`std::thread` 在 `wasm32-unknown-unknown` 上运行必报错，`std::time::SystemTime::now()` 会 panic。清单里漏声明的能力也一样：检查全绿，运行时被拒。唯一例外是 `mcp_stdio`：没声明时 Stage 4 以 `AbiImportUnknown` 拦下 `mcp-stdio-call`。文件、网络、休眠、持久化都要走宿主能力。
3. **不要引入需要 C 编译的依赖，也不要用 WASI 或 `wasm-bindgen`。** 不要加依赖 `cc`、`cmake` 或原生 C 库的 crate，比如 `ring`、`openssl-sys`、`aws-lc-sys` 和其他以 `-sys` 结尾的 crate。也不要给 `getrandom`、`chrono` 打开 `js` 或 `wasmbind` 特性。
4. **ABI `1.0` 和 `1.1` 要分开写。** `1.0` 用 `abi_section!`、`export!`、`guest::host`；`1.1`（如 `protocol`）用 `abi_section_1_1!`、`export_1_1!`、`guest::v1_1::host`。不要用 Cargo feature 切换版本。
5. **能力按最小权限声明。** `[capabilities]` 填写权限时只写真正用到的项。扩大已有插件权限会触发用户重新确认，提交说明和插件 `README.md` 里要写明原因。发版时递增 `version`，依赖新能力时同时调高 `min_host_version`。改名时在顶层写 `replaces = ["old-id"]`，`cargo xtask registry` 会写入 `registry.json`，宿主据此提示用户迁移。
6. **本地联调主仓 SDK 时不要污染仓库。** 把 `[patch."https://github.com/ZenAppDev/zenpie"]` 写进仓库外临时 TOML，用 `cargo --config <file>` 传进去，覆盖全部 6 个 crate（见 [SKILL.md](.agents/skills/create-zenpie-plugin/SKILL.md)）。不要改 [.cargo/config.toml](.cargo/config.toml)，本地 patch 改的 `Cargo.lock` 不要提交。
7. **复用现成代码，双语目录表要同步，提交信息写清 scope。** 共用函数放进 [kit](kit) 并补单测，真实 `wasmi` 测试复用 [test-support](test-support)，agent 插件用 `zenpie_plugins_kit::agent_plugin!` 不要手写。新增或移除插件时同步根 [README.md](README.md) 与 [README-ZH.md](README-ZH.md) 目录表。注释和错误提示用中文。提交信息用 Conventional Commits，scope 用插件 id 或范围名，如 `feat(plugins)`、`fix(providers)`。新 crate 的 `Cargo.toml` 要写 `[lints] workspace = true` 才继承根 lint；没有任何检查提醒这件事，漏写时检查照样通过。
8. **插件 README 要和 `plugin.toml` 对得上。** 能力、主机、OAuth 步骤、版本号有变化时，逐项对照 `plugin.toml` 更新对应插件的 `README.md`。OAuth 登录步骤和各厂商的 Key 规则、限制写进 README；清单字段和构建命令直接链接 `plugin.toml` 与源码。

